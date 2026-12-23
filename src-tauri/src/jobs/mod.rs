//! Aggregated progress registry for the app's static set of
//! background jobs (extraction backfill, embedding backfill).
//! One slot per job id, updated at the owning loop's tick boundaries;
//! a `jobs://status` event (full snapshot, change-only) and the
//! `jobs_status` command expose it.
//!
//! PRIVACY: slots carry phases, aggregate counts, static ids, and
//! fixed-string messages (fetch failures) only — never
//! message-derived data. A job that hasn't advanced doesn't re-emit;
//! a timestamp-only touch is not an advance.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const JOBS_EVENT: &str = "jobs://status";

/// The static job set — wire ids are the snake_case names; labels are
/// frontend-side. `ALL` fixes both the slot order and the snapshot
/// order to the declaration order below.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobId {
    ExtractionBackfill,
    EmbeddingBackfill,
}

impl JobId {
    pub const ALL: [Self; 2] = [Self::ExtractionBackfill, Self::EmbeddingBackfill];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    Idle,
    Running,
    /// The embedding job is downloading the model weights; the slot's
    /// processed/total carry byte counts for this phase.
    FetchingModel,
    Done,
    Error,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub id: JobId,
    pub phase: JobPhase,
    pub processed: u64,
    pub total: u64,
    pub updated_at_unix_ms: u64,
    /// Plain-language error detail for Error phases that carry one
    /// (fixed strings, e.g. the model-fetch failures); absent
    /// otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobsStatus {
    pub jobs: Vec<JobProgress>,
}

struct JobsInner {
    slots: [JobProgress; 2],
}

pub struct JobsServer(Mutex<JobsInner>);

impl JobsServer {
    pub fn new() -> Self {
        Self(Mutex::new(JobsInner {
            slots: initial_slots(),
        }))
    }

    fn snapshot(&self) -> JobsStatus {
        status_of(&self.0.lock().unwrap().slots)
    }
}

impl Default for JobsServer {
    fn default() -> Self {
        Self::new()
    }
}

fn initial_slots() -> [JobProgress; 2] {
    JobId::ALL.map(|id| JobProgress {
        id,
        phase: JobPhase::Idle,
        processed: 0,
        total: 0,
        updated_at_unix_ms: 0,
        message: None,
    })
}

/// Build the snapshot from a held lock, so emits serialize with
/// writes (a feeding thread cannot emit out of order).
fn status_of(slots: &[JobProgress; 2]) -> JobsStatus {
    JobsStatus {
        jobs: slots.to_vec(),
    }
}

/// Pure slot update: mutate one job's slot, refreshing its timestamp
/// from `now_ms`, and return the full snapshot only when
/// (phase, processed, total, message) actually moved.
fn apply_slot(
    slots: &mut [JobProgress; 2],
    id: JobId,
    phase: JobPhase,
    processed: u64,
    total: u64,
    now_ms: u64,
) -> Option<JobsStatus> {
    apply_slot_with_message(slots, id, phase, processed, total, None, now_ms)
}

fn apply_slot_with_message(
    slots: &mut [JobProgress; 2],
    id: JobId,
    phase: JobPhase,
    processed: u64,
    total: u64,
    message: Option<String>,
    now_ms: u64,
) -> Option<JobsStatus> {
    let slot = &mut slots[id as usize];
    if slot.phase == phase
        && slot.processed == processed
        && slot.total == total
        && slot.message == message
    {
        return None;
    }
    slot.phase = phase;
    slot.processed = processed;
    slot.total = total;
    slot.message = message;
    slot.updated_at_unix_ms = now_ms;
    Some(status_of(slots))
}

/// Pure registry reset: drive every slot to its initial state. The
/// returned snapshot (when anything moved) is taken after the last
/// applied slot, so it already reflects every slot.
fn apply_reset(slots: &mut [JobProgress; 2], now_ms: u64) -> Option<JobsStatus> {
    let mut status = None;
    for id in JobId::ALL {
        status = apply_slot(slots, id, JobPhase::Idle, 0, 0, now_ms).or(status);
    }
    status
}

/// Change-only slot write under the lock: apply, log the transition
/// (counts only), emit the full snapshot.
fn slot_write(
    app: &AppHandle,
    server: &JobsServer,
    id: JobId,
    phase: JobPhase,
    processed: u64,
    total: u64,
    message: Option<String>,
) {
    let mut g = server.0.lock().unwrap();
    if let Some(status) = apply_slot_with_message(
        &mut g.slots,
        id,
        phase,
        processed,
        total,
        message,
        now_unix_ms(),
    ) {
        eprintln!("[anymatter:jobs] {id} {phase} {processed}/{total}");
        let _ = app.emit(JOBS_EVENT, status);
    }
}

pub fn update(app: &AppHandle, id: JobId, phase: JobPhase, processed: u64, total: u64) {
    if let Some(server) = app.try_state::<JobsServer>() {
        slot_write(app, &server, id, phase, processed, total, None);
    }
}

/// Sticky error: the phase flips, the last counts stay, any earlier
/// message clears.
pub fn report_error(app: &AppHandle, id: JobId) {
    let Some(server) = app.try_state::<JobsServer>() else {
        return;
    };
    let (processed, total) = {
        let g = server.0.lock().unwrap();
        let slot = &g.slots[id as usize];
        (slot.processed, slot.total)
    };
    slot_write(app, &server, id, JobPhase::Error, processed, total, None);
}

/// Sticky error carrying a fixed-string message the UI can show
/// verbatim (e.g. why the model fetch gave up until next launch).
pub fn report_error_with_message(app: &AppHandle, id: JobId, message: &str) {
    let Some(server) = app.try_state::<JobsServer>() else {
        return;
    };
    let (processed, total) = {
        let g = server.0.lock().unwrap();
        let slot = &g.slots[id as usize];
        (slot.processed, slot.total)
    };
    slot_write(
        app,
        &server,
        id,
        JobPhase::Error,
        processed,
        total,
        Some(message.to_string()),
    );
}

/// Registry-wide reset for a wiped store: the slots described data
/// that no longer exists, so every slot returns to its initial state.
/// A registry that is already fresh emits nothing.
pub fn reset(app: &AppHandle) {
    let Some(server) = app.try_state::<JobsServer>() else {
        return;
    };
    let mut g = server.0.lock().unwrap();
    if let Some(status) = apply_reset(&mut g.slots, now_unix_ms()) {
        eprintln!("[anymatter:jobs] reset");
        let _ = app.emit(JOBS_EVENT, status);
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JobId::ExtractionBackfill => "extraction_backfill",
            JobId::EmbeddingBackfill => "embedding_backfill",
        })
    }
}

impl std::fmt::Display for JobPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JobPhase::Idle => "idle",
            JobPhase::Running => "running",
            JobPhase::FetchingModel => "fetching_model",
            JobPhase::Done => "done",
            JobPhase::Error => "error",
        })
    }
}

// ---- Tauri commands ----

#[tauri::command]
pub fn jobs_status(state: tauri::State<'_, JobsServer>) -> JobsStatus {
    state.snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_snapshot_has_all_idle_slots_in_order() {
        let status = JobsServer::new().snapshot();
        let ids: Vec<JobId> = status.jobs.iter().map(|j| j.id).collect();
        assert_eq!(
            ids,
            vec![JobId::ExtractionBackfill, JobId::EmbeddingBackfill]
        );
        for job in &status.jobs {
            assert_eq!(job.phase, JobPhase::Idle);
            assert_eq!(
                (job.processed, job.total, job.updated_at_unix_ms),
                (0, 0, 0)
            );
        }
    }

    #[test]
    fn apply_returns_none_when_nothing_advanced() {
        let mut slots = initial_slots();
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            1,
            4,
            100
        )
        .is_some());
        // Timestamp-only touch: not an advance, slot stays untouched.
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            1,
            4,
            999
        )
        .is_none());
        assert_eq!(slots[0].updated_at_unix_ms, 100);
        assert_eq!(slots[1].phase, JobPhase::Idle);
    }

    #[test]
    fn apply_emits_on_each_dimension_of_change() {
        let mut slots = initial_slots();
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            1,
            4,
            100
        )
        .is_some());
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            2,
            4,
            101
        )
        .is_some());
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            2,
            5,
            102
        )
        .is_some());
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Done,
            5,
            5,
            103
        )
        .is_some());
    }

    #[test]
    fn done_moves_back_to_running_when_new_pending_arrives() {
        let mut slots = initial_slots();
        apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Done,
            4,
            4,
            100,
        );
        let snap = apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            4,
            5,
            200,
        )
        .unwrap();
        assert_eq!(snap.jobs[0].phase, JobPhase::Running);
        assert_eq!((snap.jobs[0].processed, snap.jobs[0].total), (4, 5));
    }

    #[test]
    fn error_is_sticky_and_retains_counts() {
        let mut slots = initial_slots();
        apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            3,
            4,
            100,
        );
        let snap = apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Error,
            3,
            4,
            200,
        )
        .unwrap();
        assert_eq!(snap.jobs[0].phase, JobPhase::Error);
        assert_eq!((snap.jobs[0].processed, snap.jobs[0].total), (3, 4));
        assert!(apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Error,
            3,
            4,
            300
        )
        .is_none());
    }

    #[test]
    fn reset_drives_every_slot_to_initial_and_rereset_is_no_diff() {
        let mut slots = initial_slots();
        assert!(apply_reset(&mut slots, 50).is_none());

        apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Done,
            7,
            7,
            100,
        );
        apply_slot(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Running,
            2,
            9,
            100,
        );
        let snap = apply_reset(&mut slots, 500).unwrap();
        for job in &snap.jobs {
            assert_eq!(job.phase, JobPhase::Idle);
            assert_eq!(
                (job.processed, job.total, job.updated_at_unix_ms),
                (0, 0, 500)
            );
        }
        assert!(apply_reset(&mut slots, 999).is_none());
        assert_eq!(slots[0].updated_at_unix_ms, 500);
    }

    #[test]
    fn jobs_status_serializes_to_the_frozen_wire_shape() {
        let mut slots = initial_slots();
        apply_slot(
            &mut slots,
            JobId::ExtractionBackfill,
            JobPhase::Running,
            3,
            4,
            1_756_000_000_000,
        );
        apply_slot(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Done,
            10,
            10,
            1_756_000_001_234,
        );
        assert_eq!(
            serde_json::to_string(&JobsStatus {
                jobs: slots.to_vec()
            })
            .unwrap(),
            r#"{"jobs":[{"id":"extraction_backfill","phase":"running","processed":3,"total":4,"updatedAtUnixMs":1756000000000},{"id":"embedding_backfill","phase":"done","processed":10,"total":10,"updatedAtUnixMs":1756000001234}]}"#
        );
    }

    /// The embedding slot reports progress through the same apply path
    /// as its sibling.
    #[test]
    fn embedding_backfill_slot_updates_and_resets() {
        let mut slots = initial_slots();
        let snap = apply_slot(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Running,
            2,
            10,
            100,
        )
        .unwrap();
        assert_eq!(snap.jobs[1].id, JobId::EmbeddingBackfill);
        assert_eq!((snap.jobs[1].processed, snap.jobs[1].total), (2, 10));
        let snap = apply_reset(&mut slots, 200).unwrap();
        assert_eq!(snap.jobs[1].phase, JobPhase::Idle);
        assert_eq!((snap.jobs[1].processed, snap.jobs[1].total), (0, 0));
    }

    #[test]
    fn fetching_model_carries_bytes_and_serializes_additively() {
        let mut slots = initial_slots();
        let snap = apply_slot(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::FetchingModel,
            100,
            470_268_510,
            100,
        )
        .unwrap();
        assert_eq!(snap.jobs[1].phase, JobPhase::FetchingModel);
        assert_eq!(
            (snap.jobs[1].processed, snap.jobs[1].total),
            (100, 470_268_510)
        );
        let wire = serde_json::to_string(&JobsStatus {
            jobs: slots.to_vec(),
        })
        .unwrap();
        assert!(
            wire.contains(r#""id":"embedding_backfill","phase":"fetching_model","processed":100,"total":470268510,"updatedAtUnixMs":100"#),
            "wire shape: {wire}"
        );
        assert!(
            !wire.contains("message"),
            "no message key when unset: {wire}"
        );
    }

    #[test]
    fn error_message_round_trips_and_clears_on_plain_error() {
        let mut slots = initial_slots();
        let snap = apply_slot_with_message(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::FetchingModel,
            10,
            100,
            None,
            100,
        )
        .unwrap();
        assert!(snap.jobs[1].message.is_none());

        let snap = apply_slot_with_message(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Error,
            10,
            100,
            Some("couldn't reach the server — we'll try again next launch".to_string()),
            200,
        )
        .unwrap();
        assert_eq!(
            snap.jobs[1].message.as_deref(),
            Some("couldn't reach the server — we'll try again next launch")
        );
        let wire = serde_json::to_string(&JobsStatus {
            jobs: slots.to_vec(),
        })
        .unwrap();
        assert!(
            wire.contains(r#""phase":"error","processed":10,"total":100,"updatedAtUnixMs":200,"message":"couldn't reach the server — we'll try again next launch"}"#),
            "wire shape: {wire}"
        );

        // Same error twice emits nothing; a later plain update clears
        // the message.
        assert!(apply_slot_with_message(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Error,
            10,
            100,
            Some("couldn't reach the server — we'll try again next launch".to_string()),
            300,
        )
        .is_none());
        let snap = apply_slot(
            &mut slots,
            JobId::EmbeddingBackfill,
            JobPhase::Running,
            0,
            50,
            400,
        )
        .unwrap();
        assert_eq!(snap.jobs[1].message, None);
    }
}
