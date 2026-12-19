//! Mail ingestion: reads Apple Mail's Envelope Index SQLite database
//! (live, read-only, WAL-concurrent) and exposes aggregate counts to
//! the frontend. Feature-gated behind Full Disk Access via a
//! consent-flag file: `ingest_start` writes it once; later launches
//! auto-start quietly from it.
//!
//! PRIVACY: the emitted status never carries message-derived PII —
//! phases, a static detail string, and aggregate counts only.
//!
//! Submodules:
//! - `access`: Full Disk Access + Mail-data presence probing.
//! - `envelope`: the read-only SQLite layer (open, schema check, counts).
//! - `poll`: the 2s poll loop — access re-probe, change detection, sync.
//! - `fixture`: the synthetic test database (test builds only).

pub(crate) mod access;
pub(crate) mod emlx_path;
pub(crate) mod envelope;
#[cfg(test)]
pub(crate) mod fixture;
mod poll;

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::embeddings::{ensure_model, FetchError, FetchOutcome, PINNED_TOTAL_BYTES};
use crate::jobs::{self, JobId, JobPhase};
use crate::mlx::priority::{extraction_may_proceed, BusyClaim};
use crate::mlx::runtime::FrontDoor;
use crate::store::facts::extraction::{
    call_extraction_llm, extraction_progress, extraction_tick, TickOutcome, EXTRACTION_READ_TIMEOUT,
};
use crate::store::facts::layer1::{ExtractionInput, ExtractionTelemetry, LlmCallError, LlmOk};
use crate::store::facts::typed::{
    call_typed_facts_llm, typed_facts_tick, TypedFactsTelemetry, TypedTickOutcome,
};
use crate::store::filing::llm::{call_filing_llm, FilingRequest};
use crate::store::filing::tick::{filing_tick, FilingOutcome};
use crate::store::kb;
use crate::store::Store;
use access::AccessProbe;

const INGEST_EVENT: &str = "ingest://status";
const MAIL_ABSENT_DETAIL: &str = "apple mail Envelope Index not found";
const BODY_BACKFILL_INTERVAL: Duration = Duration::from_secs(2);
// Generation dominates each extraction cycle, so the sleep's only job
// is a short breather between requests — long enough that an arriving
// ask rarely queues behind a fresh one, short enough to matter little
// to throughput. Back-to-back (no sleep) would buy under 10% more.
const EXTRACTION_BACKFILL_INTERVAL: Duration = Duration::from_millis(500);
const EXTRACTION_TELEMETRY_EVERY: u64 = 25;
/// Same breather class as extraction: generation dominates each
/// filing cycle, and filing only claims body-ready messages, so it
/// naturally runs behind extraction's cursor rather than competing
/// for the same rows. The per-tick claim scan (2s point queries per
/// claimable message for the class sniff) is the tick's designed cost
/// and stays.
const FILING_BACKFILL_INTERVAL: Duration = Duration::from_millis(500);
/// Embeddings are pure CPU in-process work (no LLM endpoint), so the
/// loop needs no ask-yield and no model server — only the staged e5
/// model dir. The interval matches the body sweep's cadence.
const EMBEDDING_BACKFILL_INTERVAL: Duration = Duration::from_secs(2);

/// Ingest phase — serialized snake_case on the wire, matching the
/// frontend `IngestPhase` union.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestPhase {
    #[default]
    Off,
    NeedsPermission,
    Reading,
    Unavailable,
    Error,
}

/// Aggregate counts — the only data ever read out of the database.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestStats {
    pub message_count: u64,
    pub mailbox_count: u64,
    pub conversation_count: u64,
    pub address_count: u64,
    pub last_sync_unix_ms: u64,
}

/// Flat, frontend-friendly snapshot of the ingest state.
///
/// PRIVACY: never carries message-derived PII — phases, a static detail
/// string, and aggregate counts only.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestStatus {
    pub started: bool,
    pub phase: IngestPhase,
    pub detail: String,
    #[serde(flatten)]
    pub stats: IngestStats,
}

#[derive(Default)]
struct IngestInner {
    started: bool,
    phase: IngestPhase,
    detail: String,
    stats: IngestStats,
    /// Flag file recording the user's explicit one-time consent to ingest.
    flag_path: PathBuf,
}

pub struct IngestServer(Mutex<IngestInner>);

impl IngestServer {
    pub fn new(flag_path: PathBuf) -> Self {
        Self(Mutex::new(IngestInner {
            flag_path,
            ..IngestInner::default()
        }))
    }

    fn snapshot(&self) -> IngestStatus {
        status_of(&self.0.lock().unwrap())
    }
}

/// Build the frontend snapshot from a held lock, so emits serialize
/// with writes (the poll loop cannot emit out of order).
fn status_of(g: &IngestInner) -> IngestStatus {
    IngestStatus {
        started: g.started,
        phase: g.phase,
        detail: g.detail.clone(),
        stats: g.stats,
    }
}

/// Change-only phase write under the lock: set phase+detail, log
/// `line`, emit the snapshot. `line` is a static template —
/// interpolated values are counts or error codes, never message
/// content.
fn set_phase<R: tauri::Runtime>(app: &AppHandle<R>, phase: IngestPhase, detail: &str, line: &str) {
    if let Some(s) = app.try_state::<IngestServer>() {
        let mut g = s.0.lock().unwrap();
        if g.phase == phase && g.detail == detail {
            return;
        }
        g.phase = phase;
        g.detail = detail.to_string();
        eprintln!("[anymatter:ingest] {line}");
        let _ = app.emit(INGEST_EVENT, status_of(&g));
    }
}

fn phase_now<R: tauri::Runtime>(app: &AppHandle<R>) -> IngestPhase {
    app.try_state::<IngestServer>()
        .map(|s| s.0.lock().unwrap().phase)
        .unwrap_or(IngestPhase::Off)
}

/// The account-clear reset: fold the phase back to Off with cleared
/// stats (change-only) and emit the snapshot under the lock, so a
/// source swap never sees the previous account's phase or counts.
pub(crate) fn reset_state<R: tauri::Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<IngestServer>() else {
        return;
    };
    let mut g = state.0.lock().unwrap();
    if g.phase == IngestPhase::Off && g.detail.is_empty() && g.stats == IngestStats::default() {
        return;
    }
    g.phase = IngestPhase::Off;
    g.detail.clear();
    g.stats = IngestStats::default();
    eprintln!("[anymatter:ingest] state reset");
    let _ = app.emit(INGEST_EVENT, status_of(&g));
}

/// Fold one access probe into the phase state (change-only) — shared
/// by the start path and the poll loop so transitions log/emit from a
/// single place. A granted probe also opens the store: the grant can
/// arrive through any later poll tick, long after the start path's
/// probe saw Denied — the store open can never be tied to the start
/// moment alone. Generic over the runtime so the behavior pin drives
/// it through the mock-runtime test app.
fn apply_access_probe<R: tauri::Runtime>(app: &AppHandle<R>, probe: &AccessProbe) {
    match probe {
        AccessProbe::Granted(_) => {
            if crate::store::ensure_enabled(app).is_err() {
                eprintln!("[anymatter:store] open failed");
            }
            set_phase(app, IngestPhase::Reading, "", "reading started");
        }
        AccessProbe::Denied => {
            if phase_now(app) == IngestPhase::Reading {
                set_phase(
                    app,
                    IngestPhase::NeedsPermission,
                    "",
                    "permission lost — needs Full Disk Access",
                );
            } else {
                set_phase(
                    app,
                    IngestPhase::NeedsPermission,
                    "",
                    "access denied — Full Disk Access required",
                );
            }
        }
        AccessProbe::MailAbsent => set_phase(
            app,
            IngestPhase::Unavailable,
            MAIL_ABSENT_DETAIL,
            "mail data unavailable (Envelope Index not found)",
        ),
    }
}

/// Shared start path. `allow_prompt` only affects one log line — Full
/// Disk Access has no programmatic prompt; the main window's Open
/// Settings action is the path. The probe folds into the phase state
/// (a Granted probe opens the store there); the loops are guarded
/// spawns, so repeat calls never multiply threads.
fn start_internal(app: &AppHandle, allow_prompt: bool) {
    eprintln!("[anymatter:ingest] start requested");
    let probe = access::probe();
    if allow_prompt && matches!(probe, AccessProbe::Denied) {
        eprintln!("[anymatter:ingest] grant Full Disk Access manually in System Settings");
    }
    apply_access_probe(app, &probe);
    spawn_apple_loops(app.clone());
    spawn_kb_loops(app.clone());
}

/// Process-lifetime spawn guards: the loops gate on the active source
/// every tick, so they are spawned once and their work is decided by
/// the registry — an Apple start and an mbox import share them.
static APPLE_LOOPS_SPAWNED: AtomicBool = AtomicBool::new(false);
static KB_LOOPS_SPAWNED: AtomicBool = AtomicBool::new(false);

/// The Apple-mirror pair: the Envelope Index poll loop and the .emlx
/// body backfill. They only work while the active source is apple.
pub(crate) fn spawn_apple_loops(app: AppHandle) {
    if APPLE_LOOPS_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    poll::spawn(app.clone());
    spawn_body_backfill(app);
}

/// The knowledge-base sweeps: extraction, filing, embedding. They run
/// while ANY source is active — an mbox account is indexed without
/// Apple Mail consent.
pub(crate) fn spawn_kb_loops(app: AppHandle) {
    if KB_LOOPS_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    spawn_extraction_backfill(app.clone());
    spawn_filing_backfill(app.clone());
    spawn_embedding_backfill(app);
}

/// Body backfill loop: every tick re-probes access like the poll loop,
/// then drains one bounded batch of pending body rows. Denied and
/// MailAbsent skip the tick silently; errors are a fixed-string log —
/// SQLite messages can embed SQL and paths carry account UUIDs.
fn spawn_body_backfill(app: AppHandle) {
    thread::spawn(move || loop {
        thread::sleep(BODY_BACKFILL_INTERVAL);
        if !crate::account::apple_mirror_allowed(&app) {
            continue;
        }
        let AccessProbe::Granted(path) = access::probe() else {
            continue;
        };
        // The Envelope Index is at <V-store>/MailData/Envelope Index and
        // the account .mbox tree roots at the V-store dir — two parents
        // up from the database file.
        let Some(mail_root) = path.parent().and_then(Path::parent) else {
            continue;
        };
        let Some(store) = app.try_state::<Store>() else {
            continue;
        };
        // SAFETY: a panic anywhere in one tick (poison message, parser
        // bug) must not kill this thread — the next tick re-claims the
        // same batch and the per-row containment in extract_clean_body
        // turns the poison row terminal.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::store::body_sync::body_backfill_tick(&store, mail_root)
        }));
        match tick {
            Ok(Ok(())) => report_body_progress(&app, &store),
            _ => {
                eprintln!("[anymatter:store] body backfill error");
                jobs::report_error(&app, JobId::BodyBackfill);
            }
        }
    });
}

/// Body-backfill slot feed, run after each tick: counts come from SQL
/// (the honest cumulative source), and the store guard inside
/// `body_state_counts` is released before the jobs lock is taken.
fn report_body_progress(app: &AppHandle, store: &Store) {
    let Some(counts) = crate::store::body_sync::body_state_counts(store) else {
        return;
    };
    let Some((phase, processed, total)) = crate::store::body_sync::body_progress(&counts) else {
        return;
    };
    jobs::update(app, JobId::BodyBackfill, phase, processed, total);
}

/// Extraction backfill loop: one layer-1 extraction per tick over
/// body-ready messages. It skips whenever the model serves a
/// user-facing ask (`extraction_yield`) so interactive latency always
/// wins, and skips equally while any process holds the front-door ask
/// lock — asks in the GUI or the headless CLI jump this queue too.
/// The ureq agent is built once — complete_with_messages takes
/// its timeouts from the agent. Telemetry is counts-only, every
/// TELEMETRY_EVERY outcomes and on every error report.
fn spawn_extraction_backfill(app: AppHandle) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    let ask_door = FrontDoor::from_env();
    thread::spawn(move || {
        let mut telemetry = ExtractionTelemetry::default();
        let mut outcomes: u64 = 0;
        let mut typed_telemetry = TypedFactsTelemetry::default();
        let mut typed_outcomes: u64 = 0;
        let mut typed_book_ensured = false;
        loop {
            thread::sleep(EXTRACTION_BACKFILL_INTERVAL);
            if !crate::account::source_active(&app) {
                continue;
            }
            let Some(store) = app.try_state::<Store>() else {
                continue;
            };
            let Some(server) = app.try_state::<crate::mlx::MlxServer>() else {
                continue;
            };
            if extraction_paused(
                server.is_ready(),
                server.extraction_yield(),
                extraction_may_proceed(&ask_door),
            ) {
                continue;
            }
            let Some(base) = server.base_url() else {
                continue;
            };
            let Some(model) = server.model() else {
                continue;
            };
            let Some(_busy) = BusyClaim::try_claim(&ask_door) else {
                continue;
            };
            // Re-check the guards inside the claim: an ask that took
            // the door between the check above and this claim must not
            // race the server slot against this tick.
            if extraction_paused(
                server.is_ready(),
                server.extraction_yield(),
                extraction_may_proceed(&ask_door),
            ) {
                continue;
            }
            let result = extraction_tick_isolated(
                &store,
                Some(model.as_str()),
                |input, retry| call_extraction_llm(&agent, &base, &model, input, retry),
                &mut telemetry,
                now_unix_ms(),
            );
            handle_extraction_tick(
                result,
                &telemetry,
                &mut outcomes,
                &mut || report_extraction_progress(&app, &store),
                &mut || eprintln!("[anymatter:extraction] {}", telemetry.line()),
                &mut || jobs::report_error(&app, JobId::ExtractionBackfill),
            );
            // The typed pass rides the same loop body after the
            // layer-1 tick, inside the same guard window and busy
            // claim: both ticks are cheap when idle, and one endpoint
            // serves both prompts. The entity book must exist for the
            // typed claim predicate; reproject before the first tick
            // (and after it only when the sweep found nothing yet —
            // idempotent, no model cost).
            if !typed_book_ensured {
                let _ = store.with_conn(|conn| kb::rebuild_kb(conn, now_unix_ms()));
                typed_book_ensured = true;
            }
            let typed_result = typed_facts_tick_isolated(
                &store,
                Some(model.as_str()),
                |input, retry| call_typed_facts_llm(&agent, &base, &model, input, retry),
                &mut typed_telemetry,
                now_unix_ms(),
            );
            handle_typed_tick(
                typed_result,
                &mut typed_outcomes,
                &mut || eprintln!("[anymatter:typed-facts] {}", typed_telemetry.line()),
                &mut || eprintln!("[anymatter:typed-facts] typed facts backfill error"),
            );
        }
    });
}

/// The loop's skip guard: model not ready, yielding to a user-facing
/// ask, or paused by the cross-process ask door — any one of the
/// three pauses the tick.
fn extraction_paused(is_ready: bool, yielding: bool, ask_may_proceed: bool) -> bool {
    !is_ready || yielding || !ask_may_proceed
}

/// Why an isolated extraction tick failed: a store error or a panic
/// inside the tick. The loop routes both through the same error arm;
/// the distinction exists so the panic path stays pinnable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtractionTickFailure {
    Store,
    Panicked,
}

/// One extraction tick inside the loop's panic isolation. SAFETY: a
/// panic anywhere in one tick must not kill the loop thread — nothing
/// was committed, so the next tick re-claims the same message.
fn extraction_tick_isolated<L>(
    store: &Store,
    model: Option<&str>,
    mut llm: L,
    telemetry: &mut ExtractionTelemetry,
    now_unix_ms: u64,
) -> Result<TickOutcome, ExtractionTickFailure>
where
    L: FnMut(&ExtractionInput, Option<&str>) -> Result<LlmOk, LlmCallError>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        extraction_tick(store, model, &mut llm, telemetry, now_unix_ms, &mut ())
    })) {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(_)) => Err(ExtractionTickFailure::Store),
        Err(_) => Err(ExtractionTickFailure::Panicked),
    }
}

/// One typed tick inside the loop's panic isolation, the extraction
/// tick's contract: a panic anywhere in one tick must not kill the
/// loop thread — nothing was committed, so the next tick re-claims
/// the same message.
fn typed_facts_tick_isolated<L>(
    store: &Store,
    model: Option<&str>,
    mut llm: L,
    telemetry: &mut TypedFactsTelemetry,
    now_unix_ms: u64,
) -> Result<TypedTickOutcome, ExtractionTickFailure>
where
    L: FnMut(&ExtractionInput, Option<&str>) -> Result<LlmOk, LlmCallError>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        typed_facts_tick(store, model, &mut llm, telemetry, now_unix_ms)
    })) {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(_)) => Err(ExtractionTickFailure::Store),
        Err(_) => Err(ExtractionTickFailure::Panicked),
    }
}

/// Loop-level handling of one isolated typed tick: cadence telemetry
/// on non-idle outcomes, a fixed-code error line on failure. The
/// typed pass has no jobs slot — its sweep reports through telemetry
/// lines only.
fn handle_typed_tick(
    result: Result<TypedTickOutcome, ExtractionTickFailure>,
    outcomes: &mut u64,
    on_telemetry: &mut dyn FnMut(),
    on_error: &mut dyn FnMut(),
) {
    match result {
        Ok(TypedTickOutcome::Idle) => {}
        Ok(_) => {
            *outcomes += 1;
            if telemetry_due(*outcomes) {
                on_telemetry();
            }
        }
        Err(_) => on_error(),
    }
}

/// Loop-level handling of one isolated tick: cadence telemetry on
/// non-idle outcomes, the progress feed on success, the error report
/// with the telemetry line on failure. The AppHandle edges arrive as
/// callbacks so the glue is testable without a Tauri app.
fn handle_extraction_tick(
    result: Result<TickOutcome, ExtractionTickFailure>,
    telemetry: &ExtractionTelemetry,
    outcomes: &mut u64,
    on_progress: &mut dyn FnMut(),
    on_telemetry: &mut dyn FnMut(),
    on_error: &mut dyn FnMut(),
) {
    match result {
        Ok(outcome) => {
            if !matches!(outcome, TickOutcome::Idle) {
                *outcomes += 1;
                if telemetry_due(*outcomes) {
                    on_telemetry();
                }
            }
            on_progress();
        }
        Err(_) => {
            eprintln!("[anymatter:extraction] extraction backfill error");
            eprintln!("[anymatter:extraction] {}", telemetry.line());
            on_error();
        }
    }
}

fn telemetry_due(outcomes: u64) -> bool {
    outcomes.is_multiple_of(EXTRACTION_TELEMETRY_EVERY)
}

/// Extraction-backfill slot feed, run after each tick: counts come
/// from SQL (the honest cumulative source), and the store guard inside
/// `extraction_progress` is released before the jobs lock is taken.
fn report_extraction_progress(app: &AppHandle, store: &Store) {
    let Some((phase, processed, total)) = extraction_progress(store) else {
        return;
    };
    jobs::update(app, JobId::ExtractionBackfill, phase, processed, total);
}

/// Filing backfill loop: one conversation per tick through the filing
/// scheduler, mirroring the extraction loop's shape — same endpoint
/// guards, same agent timeouts, same ask-yield rule
/// (`extraction_yield` is checked before the tick AND inside it via
/// the yield closure, so an ask arriving mid-tick pauses the next
/// claim). The tick logs its own outcome lines (counts + fixed codes
/// only); only loop-level failures surface here. No jobs slot yet —
/// the registry's wire shape is frontend-pinned.
fn spawn_filing_backfill(app: AppHandle) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    // Endpoint-flap guard, the headless drain's TRANSPORT_STREAK_LIMIT
    // semantics: the first catch-up must not walk the whole backlog
    // into terminal failures against a wedged endpoint. The streak is
    // memory-only — a later spawn (endpoint healthy again) files on.
    let mut transport_streak = 0u32;
    let ask_door = FrontDoor::from_env();
    thread::spawn(move || loop {
        thread::sleep(FILING_BACKFILL_INTERVAL);
        if !crate::account::source_active(&app) {
            continue;
        }
        let Some(store) = app.try_state::<Store>() else {
            continue;
        };
        let Some(server) = app.try_state::<crate::mlx::MlxServer>() else {
            continue;
        };
        if !server.is_ready() || server.extraction_yield() || !extraction_may_proceed(&ask_door) {
            continue;
        }
        let Some(base) = server.base_url() else {
            continue;
        };
        let Some(model) = server.model() else {
            continue;
        };
        let Some(_busy) = BusyClaim::try_claim(&ask_door) else {
            continue;
        };
        // Re-check inside the claim so a just-arrived ask never
        // races the server slot against this filing tick.
        if !server.is_ready() || server.extraction_yield() || !extraction_may_proceed(&ask_door) {
            continue;
        }
        // SAFETY: a panic anywhere in one tick must not kill this
        // thread — the claim committed nothing, so the next tick
        // re-claims the same conversation.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut llm = |request: &FilingRequest| call_filing_llm(&agent, &base, &model, request);
            let yield_flag = || server.extraction_yield();
            filing_tick(
                &store,
                Some(model.as_str()),
                &mut llm,
                &yield_flag,
                now_unix_ms(),
            )
        }));
        match tick {
            Ok(Ok(outcome)) => {
                transport_streak = match outcome {
                    FilingOutcome::Filed { .. }
                    | FilingOutcome::TagsOnly { .. }
                    | FilingOutcome::TerminalLength
                    | FilingOutcome::TerminalParse
                    // A defer-budget stamp is decisive — the stamped
                    // members left the claimable set — so it resets
                    // the streak like any decisive outcome instead of
                    // walking the loop into a false transport halt.
                    | FilingOutcome::DeferTerminal => 0,
                    FilingOutcome::TransportTerminal | FilingOutcome::Retryable => {
                        transport_streak + 1
                    }
                    FilingOutcome::Idle { .. } => transport_streak,
                };
                if filing_backfill_should_halt(transport_streak) {
                    eprintln!("[anymatter:filing] backfill halted (reason=transport-streak)");
                    return;
                }
            }
            _ => eprintln!("[anymatter:filing] filing backfill error"),
        }
    });
}

/// The endpoint-flap guard's trip check, extracted so the threshold
/// carries a test even though the loop harness has none.
fn filing_backfill_should_halt(streak: u32) -> bool {
    streak >= crate::headless::pipeline::TRANSPORT_STREAK_LIMIT
}

/// Embedding backfill loop: the e5 model resolves env override →
/// bundled resource (when it verifies complete) → the app-data cache
/// (`<app-data>/models/e5-small`). An incomplete cache triggers the
/// app-managed first-run fetch before the sweep starts; ask-time
/// resolution never fetches, so the two paths share `model_resolution`
/// and differ only in what they do with `FetchableCache`. The embedder
/// is constructed inside the thread so nothing model-shaped crosses a
/// thread boundary.
fn spawn_embedding_backfill(app: AppHandle) {
    let resource_root = app
        .path()
        .resolve("resources", tauri::path::BaseDirectory::Resource)
        .ok();
    let cache_root: Option<PathBuf> = Some(crate::embeddings::models_home(
        &crate::paths::data_dir(&app),
    ));
    thread::spawn(move || {
        let mut embedder = match crate::embeddings::model_resolution(
            resource_root.as_deref(),
            cache_root.as_deref(),
        ) {
            crate::embeddings::ModelResolution::Ready(dir) => {
                match crate::embeddings::open_embedder(&dir) {
                    crate::embeddings::EmbedderSource::Available(embedder) => embedder,
                    crate::embeddings::EmbedderSource::Unavailable => {
                        jobs::report_error(&app, JobId::EmbeddingBackfill);
                        return;
                    }
                }
            }
            crate::embeddings::ModelResolution::FetchableCache(dir) => {
                match fetch_model(&app, &dir) {
                    Ok(()) => match crate::embeddings::open_embedder(&dir) {
                        crate::embeddings::EmbedderSource::Available(embedder) => embedder,
                        crate::embeddings::EmbedderSource::Unavailable => {
                            jobs::report_error(&app, JobId::EmbeddingBackfill);
                            return;
                        }
                    },
                    Err(message) => {
                        // No in-session retry: the retained .part (when
                        // any) resumes on the next launch.
                        jobs::report_error_with_message(&app, JobId::EmbeddingBackfill, &message);
                        return;
                    }
                }
            }
            // model_resolution logged the fixed reason already.
            crate::embeddings::ModelResolution::Unavailable => {
                jobs::report_error(&app, JobId::EmbeddingBackfill);
                return;
            }
        };
        // Memory-only failure budget, the filing loop's transport
        // streak shape: a persistently failing embedder parks the
        // sweep instead of hot-looping, and a restart resumes from
        // the still-claimable rows.
        let mut failure_streak = 0u32;
        use crate::store::embedding_sync::EmbeddingTick;
        loop {
            thread::sleep(EMBEDDING_BACKFILL_INTERVAL);
            if !crate::account::source_active(&app) {
                continue;
            }
            let Some(store) = app.try_state::<Store>() else {
                continue;
            };
            // SAFETY: a panic anywhere in one tick must not kill this
            // thread — nothing was committed, so the next tick
            // re-claims the same batch.
            let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::store::embedding_sync::embedding_backfill_tick(
                    &store,
                    embedder.as_mut(),
                    now_unix_ms(),
                )
            }));
            match tick {
                Ok(Ok(EmbeddingTick::DimsMismatch)) => {
                    eprintln!("[anymatter:embeddings] stored dims mismatch — parking sweep");
                    jobs::report_error(&app, JobId::EmbeddingBackfill);
                    return;
                }
                Ok(Ok(EmbeddingTick::Failed)) => {
                    failure_streak += 1;
                    if embedding_backfill_should_halt(failure_streak) {
                        eprintln!(
                            "[anymatter:embeddings] backfill halted (reason=embed-failure-streak)"
                        );
                        jobs::report_error(&app, JobId::EmbeddingBackfill);
                        return;
                    }
                    report_embedding_progress(&app, &store, embedder.model_hash());
                }
                Ok(Ok(EmbeddingTick::Ran)) => {
                    failure_streak = 0;
                    report_embedding_progress(&app, &store, embedder.model_hash());
                }
                // Rotation idles interleave with failed batches while the
                // same rows stay claimable — resetting here would let the
                // streak oscillate and never trip the halt.
                Ok(Ok(EmbeddingTick::Idle)) => {
                    report_embedding_progress(&app, &store, embedder.model_hash());
                }
                _ => {
                    eprintln!("[anymatter:embeddings] embedding backfill error");
                    jobs::report_error(&app, JobId::EmbeddingBackfill);
                }
            }
        }
    });
}

/// Fixed copy for the busy outcome: another window owns the fetch; it
/// may fail there, so this window only promises to pick the model up
/// on its next launch. Flows through the jobs error message field —
/// no frontend change.
const MODEL_FETCH_BUSY_MESSAGE: &str =
    "another AnyMatter window is downloading the search model — this window will pick it up on its next launch";

/// Pure byte-bar accumulator for the model fetch. Files contribute
/// segments (a resume offset and an already-verified file count as
/// done the moment they are observed), `processed` never dips below a
/// prior emit and never exceeds `expected_total` (a server body that
/// outgrows its declared length is clamped), and `observe` returns
/// `Some` only when the integer percent or the file name advanced —
/// callers throttle their jobs::update on exactly that.
struct ByteBar {
    expected_total: u64,
    /// Bytes credited to every file observed before the current one.
    completed: u64,
    current_file: Option<String>,
    current_done: u64,
    last_emitted: u64,
    last_percent: u64,
}

impl ByteBar {
    fn new(expected_total: u64) -> Self {
        Self {
            expected_total,
            completed: 0,
            current_file: None,
            current_done: 0,
            last_emitted: 0,
            last_percent: 0,
        }
    }

    fn observe(&mut self, file: &str, done: u64) -> Option<(u64, u64)> {
        let rollover = match &self.current_file {
            Some(current) if current == file => false,
            _ => {
                self.completed += self.current_done;
                self.current_file = Some(file.to_string());
                true
            }
        };
        self.current_done = done;
        let processed = self
            .completed
            .saturating_add(done)
            .max(self.last_emitted)
            .min(self.expected_total);
        // A zero expected total has no percent scale; only file-name
        // advances may emit.
        let percent =
            (self.expected_total > 0).then(|| (processed * 100 / self.expected_total).min(100));
        if !(rollover || percent.is_some_and(|p| p > self.last_percent)) {
            return None;
        }
        if let Some(p) = percent {
            self.last_percent = p;
        }
        self.last_emitted = processed;
        Some((processed, self.expected_total))
    }
}

/// Outcome→user-copy mapping for the model fetch: which outcomes
/// become job errors and the exact string the user reads. Tested
/// directly — the strings are the contract.
fn fetch_failure_message(outcome: &Result<FetchOutcome, FetchError>) -> Option<&'static str> {
    match outcome {
        Ok(FetchOutcome::Busy) => Some(MODEL_FETCH_BUSY_MESSAGE),
        Ok(FetchOutcome::AlreadyPresent | FetchOutcome::Fetched) => None,
        Err(error) => Some(error.user_message()),
    }
}

/// First-run model fetch, reported through the embedding job slot:
/// phase `fetching_model` with byte counts in processed/total. On
/// failure the slot flips to Error carrying the plain-language copy;
/// the diagnostic goes only to stderr.
fn fetch_model(app: &AppHandle, dir: &Path) -> Result<(), String> {
    let expected_total = PINNED_TOTAL_BYTES;
    eprintln!(
        "[anymatter:embeddings] model fetch: downloading the pinned set ({expected_total} bytes)"
    );
    jobs::update(
        app,
        JobId::EmbeddingBackfill,
        JobPhase::FetchingModel,
        0,
        expected_total,
    );
    let mut bar = ByteBar::new(expected_total);
    let mut progress = |name: &str, done: u64, _total: u64| {
        if let Some((processed, total)) = bar.observe(name, done) {
            jobs::update(
                app,
                JobId::EmbeddingBackfill,
                JobPhase::FetchingModel,
                processed,
                total,
            );
        }
    };
    let result = ensure_model(dir, &mut progress);
    match &result {
        Ok(FetchOutcome::AlreadyPresent) => return Ok(()),
        Ok(FetchOutcome::Fetched) => {
            eprintln!("[anymatter:embeddings] model fetch complete");
            return Ok(());
        }
        Ok(FetchOutcome::Busy) => {
            eprintln!("[anymatter:embeddings] model fetch deferred (code=download-lock-held)");
        }
        Err(error) => {
            eprintln!(
                "[anymatter:embeddings] model fetch failed (code={})",
                error.log_detail()
            );
        }
    }
    Err(fetch_failure_message(&result)
        .expect("every fetch failure carries a user message")
        .to_string())
}

/// The failure budget's trip check, extracted so the threshold
/// carries a test even though the loop harness has none.
fn embedding_backfill_should_halt(streak: u32) -> bool {
    streak >= crate::store::embedding_sync::EMBEDDING_FAILURE_STREAK_LIMIT
}

/// Embedding-backfill slot feed, run after each tick: counts come
/// from SQL (the honest cumulative source), and the store guard
/// inside `embedding_state_counts` is released before the jobs lock
/// is taken.
fn report_embedding_progress(app: &AppHandle, store: &Store, model_hash: &str) {
    let Some(counts) = crate::store::embedding_sync::embedding_state_counts(store, model_hash)
    else {
        return;
    };
    let Some((phase, processed, total)) = crate::store::embedding_sync::embedding_progress(&counts)
    else {
        return;
    };
    jobs::update(app, JobId::EmbeddingBackfill, phase, processed, total);
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ---- Tauri commands ----

#[tauri::command]
pub fn ingest_status(state: tauri::State<'_, IngestServer>) -> IngestStatus {
    state.snapshot()
}

/// The single owner of the consent-flag filename: every reader and
/// writer of the Apple Mail consent flag derives its path here.
pub(crate) fn consent_flag_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ingest.enabled")
}

/// The gate: start ingestion (idempotent) and persist the user's
/// consent. Consent is a user decision, so it is only writable from
/// the app's own window surfaces.
#[tauri::command]
pub fn ingest_start(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, IngestServer>,
) -> Result<(), String> {
    if !crate::store::reset_allowed_from(window.label()) {
        eprintln!("[anymatter:ingest] start rejected: not allowed from this window");
        return Err(crate::account::ERR_ACTION_NOT_ALLOWED.to_string());
    }
    if state.0.lock().unwrap().started {
        return Ok(());
    }
    start_with_consent(&app);
    Ok(())
}

/// The consent flag's one writer: user-private (0600), written in one
/// call so `start_with_consent` and `restore_consent` cannot drift.
fn write_consent_flag(flag: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(flag)
        .and_then(|mut file| file.write_all(b"1"))
}

/// The account flow's Apple-Mail start: persist consent (Apple-Mail-only —
/// never written for an mbox source), then run the shared start path.
pub(crate) fn start_with_consent(app: &AppHandle) {
    let flag = {
        let Some(state) = app.try_state::<IngestServer>() else {
            return;
        };
        let mut g = state.0.lock().unwrap();
        g.started = true;
        g.flag_path.clone()
    };
    // Persist consent OUTSIDE the state lock (disk IO must not block
    // the poll loop).
    let _ = write_consent_flag(&flag);
    start_internal(app, true);
}

/// Startup consent restoration: an active apple registry row is the
/// user's recorded choice, so a missing consent flag (a crash between
/// the row insert and the flag write, or a hand-deleted flag) is
/// re-created through the same writer as a manual start. The failure
/// is answered, not swallowed: the startup executor must skip the
/// Apple Mail autostart when the flag could not be written, or the
/// account sits active with no loops running until a later launch.
pub(crate) fn restore_consent<R: tauri::Runtime>(app: &AppHandle<R>) -> Result<(), std::io::Error> {
    let Some(flag) = app
        .try_state::<IngestServer>()
        .map(|state| state.0.lock().unwrap().flag_path.clone())
    else {
        return Ok(());
    };
    match write_consent_flag(&flag) {
        Ok(()) => {
            eprintln!("[anymatter:ingest] consent flag restored from the active apple source");
            Ok(())
        }
        Err(error) => {
            eprintln!(
                "[anymatter:ingest] consent flag restore failed ({})",
                error.kind()
            );
            Err(error)
        }
    }
}

/// The account-clear path: drop the started marker and delete the
/// consent flag file so a later launch never auto-starts.
pub(crate) fn forget_consent(app: &AppHandle) {
    let Some(state) = app.try_state::<IngestServer>() else {
        return;
    };
    let flag = {
        let mut g = state.0.lock().unwrap();
        g.started = false;
        g.flag_path.clone()
    };
    match std::fs::remove_file(&flag) {
        Ok(()) => eprintln!("[anymatter:ingest] consent flag removed"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("[anymatter:ingest] consent flag removal failed ({e})"),
    }
}

/// Whether the persisted Apple Mail consent flag exists on disk.
pub(crate) fn consent_flag_present(app: &AppHandle) -> bool {
    app.try_state::<IngestServer>()
        .map(|state| state.0.lock().unwrap().flag_path.exists())
        .unwrap_or(false)
}

/// Launch-time auto-start when the persisted consent flag exists. Never
/// prompts — Full Disk Access is granted manually if missing.
pub fn autostart(app: AppHandle) {
    {
        let Some(state) = app.try_state::<IngestServer>() else {
            return;
        };
        let mut g = state.0.lock().unwrap();
        if g.started || !g.flag_path.exists() {
            return;
        }
        g.started = true;
    }
    start_internal(&app, false);
}

/// One-shot live read for the envelope_probe dev bin: resolve, open,
/// schema-check, count — counts only, never message content.
pub fn probe_live() -> Result<IngestStats, String> {
    let path = access::resolve_envelope_index()
        .ok_or("apple mail Envelope Index not found".to_string())?;
    let conn = envelope::open_read_only(&path).map_err(|e| e.to_string())?;
    envelope::schema_check(&conn)?;
    envelope::read_snapshot(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_full_disk_access_settings() -> Result<String, String> {
    // Absolute path: never resolve `open` through a manipulable PATH.
    std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
        .spawn()
        .map(|_| "opened".to_string())
        .map_err(|e| format!("failed to open Full Disk Access settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::{crafted, llm_ok, ready_row};

    /// The consent flag has one filename owner; every consumer must
    /// derive the path through `consent_flag_path`.
    #[test]
    fn consent_flag_path_is_the_single_derivation() {
        let dir = crate::store::testutil::scratch("consent-flag-owner");
        let flag = consent_flag_path(&dir);
        std::fs::write(&flag, b"1").unwrap();
        assert!(flag.exists(), "the flag lives at <data_dir>/ingest.enabled");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The startup restoration re-creates a lost flag through the same
    /// writer as a manual start, user-private.
    #[test]
    fn restore_consent_recreates_a_lost_flag_user_private() {
        use std::os::unix::fs::PermissionsExt;

        let app = tauri::test::mock_app();
        let dir = crate::account::test_support::ScratchGuard::new("restore-consent");
        app.manage(IngestServer::new(consent_flag_path(dir.path())));
        restore_consent(app.handle()).unwrap();
        let flag = consent_flag_path(dir.path());
        assert!(flag.exists(), "the flag is re-created");
        let mode = std::fs::metadata(&flag).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the restored flag is user-private");
    }

    /// A failing flag write is answered, never swallowed: the startup
    /// executor skips the autostart on this Err, so the launch does
    /// not present an apple account that would never mirror.
    #[test]
    fn restore_consent_answers_err_when_the_flag_write_fails() {
        use std::os::unix::fs::PermissionsExt;

        // The chmod-0o500 failure injection needs a non-root euid:
        // root reads and writes straight through the mode bits.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let app = tauri::test::mock_app();
        let dir = crate::account::test_support::ScratchGuard::new("restore-consent-denied");
        let unwritable = dir.path().join("locked");
        std::fs::create_dir_all(&unwritable).unwrap();
        app.manage(IngestServer::new(consent_flag_path(&unwritable)));
        let mut permissions = std::fs::metadata(&unwritable).unwrap().permissions();
        permissions.set_mode(0o500);
        std::fs::set_permissions(&unwritable, permissions).unwrap();
        let outcome = restore_consent(app.handle());
        let mut restore = std::fs::metadata(&unwritable).unwrap().permissions();
        restore.set_mode(0o755);
        std::fs::set_permissions(&unwritable, restore).unwrap();
        assert!(
            outcome.is_err(),
            "a failed consent write must be answered so the autostart is skipped"
        );
        assert!(!consent_flag_path(&unwritable).exists(), "no flag appeared");
    }

    const GOOD_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;

    /// The endpoint-flap guard trips exactly at the headless drain's
    /// transport-streak budget.
    #[test]
    fn filing_backfill_halts_at_the_drain_streak_limit() {
        assert!(!filing_backfill_should_halt(0));
        assert!(!filing_backfill_should_halt(
            crate::headless::pipeline::TRANSPORT_STREAK_LIMIT - 1
        ));
        assert!(filing_backfill_should_halt(
            crate::headless::pipeline::TRANSPORT_STREAK_LIMIT
        ));
    }

    /// The failure budget trips exactly at the embedding sweep's
    /// streak limit.
    #[test]
    fn embedding_backfill_halts_at_the_failure_streak_limit() {
        let limit = crate::store::embedding_sync::EMBEDDING_FAILURE_STREAK_LIMIT;
        assert!(!embedding_backfill_should_halt(0));
        assert!(!embedding_backfill_should_halt(limit - 1));
        assert!(embedding_backfill_should_halt(limit));
    }

    /// First callback, resume offsets, and file rollover: the first
    /// observation of any file emits, a resume offset counts as done,
    /// and a rollover credits the previous file's final position.
    #[test]
    fn byte_bar_emits_first_callback_resume_offsets_and_rollover() {
        let mut bar = ByteBar::new(2000);
        assert_eq!(bar.observe("model.onnx", 500), Some((500, 2000)));
        assert_eq!(bar.observe("model.onnx", 640), Some((640, 2000)));
        assert_eq!(bar.observe("model.onnx", 1000), Some((1000, 2000)));
        // New file: the model's full 1000 is credited, then the
        // tokenizer's position lands on top of it.
        assert_eq!(bar.observe("tokenizer.json", 40), Some((1040, 2000)));
        assert_eq!(
            bar.observe("tokenizer.json", 40),
            None,
            "no advance, no emit"
        );
    }

    /// A per-file restart (from-zero retry) must never emit a lower
    /// processed than the last emit — the bar holds its high-water
    /// mark until the re-download climbs past it.
    #[test]
    fn byte_bar_clamps_the_restart_dip() {
        let mut bar = ByteBar::new(1000);
        bar.observe("model.onnx", 0);
        assert_eq!(bar.observe("model.onnx", 800), Some((800, 1000)));
        // The from-zero retry restarts the same file.
        assert_eq!(bar.observe("model.onnx", 0), None);
        assert_eq!(
            bar.observe("model.onnx", 799),
            None,
            "still under the high-water mark"
        );
        assert_eq!(bar.observe("model.onnx", 810), Some((810, 1000)));
    }

    /// Emission throttles to integer-percent steps: a byte advance
    /// inside the same percent bucket emits nothing.
    #[test]
    fn byte_bar_throttles_to_integer_percent_steps() {
        let mut bar = ByteBar::new(1000);
        assert_eq!(bar.observe("model.onnx", 0), Some((0, 1000)));
        assert_eq!(bar.observe("model.onnx", 100), Some((100, 1000)));
        assert_eq!(bar.observe("model.onnx", 109), None, "same 10% bucket");
        assert_eq!(bar.observe("model.onnx", 110), Some((110, 1000)));
        assert_eq!(bar.observe("model.onnx", 119), None);
        assert_eq!(bar.observe("model.onnx", 120), Some((120, 1000)));
    }

    /// A zero expected total has no percent scale; only file-name
    /// changes emit, nothing divides by zero, and every byte count is
    /// an overrun clamped to the cap.
    #[test]
    fn byte_bar_with_zero_expected_total_emits_only_name_changes() {
        let mut bar = ByteBar::new(0);
        assert_eq!(bar.observe("model.onnx", 0), Some((0, 0)));
        assert_eq!(bar.observe("model.onnx", 5000), None);
        // The rollover still emits on the name change, pinned at the
        // cap a zero total imposes.
        assert_eq!(bar.observe("tokenizer.json", 0), Some((0, 0)));
    }

    /// A server body larger than its declared length drives done past
    /// the pin; the emitted (processed, total) must never exceed
    /// (expected_total, expected_total), including after rollover
    /// credits the oversized file.
    #[test]
    fn byte_bar_clamps_total_overruns_to_the_expected_total() {
        let mut bar = ByteBar::new(1000);
        assert_eq!(
            bar.observe("model.onnx", 1200),
            Some((1000, 1000)),
            "done past the pin pins at the total"
        );
        assert_eq!(bar.observe("model.onnx", 5000), None, "held at the cap");
        assert_eq!(
            bar.observe("tokenizer.json", 800),
            Some((1000, 1000)),
            "credited overrun plus the next file's position stays capped"
        );
        assert_eq!(bar.observe("tokenizer.json", 900), None);
    }

    /// The outcome→user-copy mapping is pinned: the busy copy and the
    /// fetch-error messages are the user-visible contract.
    #[test]
    fn fetch_failure_messages_pin_the_user_copy() {
        assert_eq!(
            fetch_failure_message(&Ok(FetchOutcome::Busy)),
            Some(MODEL_FETCH_BUSY_MESSAGE)
        );
        assert_eq!(
            fetch_failure_message(&Ok(FetchOutcome::AlreadyPresent)),
            None
        );
        assert_eq!(fetch_failure_message(&Ok(FetchOutcome::Fetched)), None);
        assert_eq!(
            fetch_failure_message(&Err(FetchError::NetworkFailure("status 503".into()))),
            Some("couldn't reach the server — we'll try again next launch")
        );
        assert_eq!(
            fetch_failure_message(&Err(FetchError::UpstreamChanged { file: "model.onnx" })),
            Some("the model file changed upstream — this app needs an update")
        );
        assert_eq!(
            fetch_failure_message(&Err(FetchError::Io("disk full".into()))),
            Some("couldn't save the model files — check available disk space")
        );
    }

    fn decided_rows(store: &Store) -> i64 {
        store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM message_extractions", [], |r| r.get(0))
            })
            .unwrap()
            .unwrap()
    }

    /// The loop's panic containment: a panicking tick fails the tick,
    /// not the loop, and because nothing was committed the next tick
    /// re-claims the same message.
    #[test]
    fn panicking_tick_is_contained_and_the_next_tick_reclaims_the_same_message() {
        let (store, _dir) = crafted("extraction-panic-reclaim");
        ready_row(&store, 1, 101, "Hello,\n\nA plain body.");

        let panicked = extraction_tick_isolated(
            &store,
            Some("test-model"),
            |_, _| panic!("model adapter exploded"),
            &mut ExtractionTelemetry::default(),
            5_000,
        );
        assert_eq!(panicked, Err(ExtractionTickFailure::Panicked));
        assert_eq!(decided_rows(&store), 0);

        let mut telemetry = ExtractionTelemetry::default();
        let mut reclaimed_message = None;
        let recovered = extraction_tick_isolated(
            &store,
            Some("test-model"),
            |input, _| {
                reclaimed_message = Some(input.message_id);
                Ok(llm_ok(GOOD_JSON))
            },
            &mut telemetry,
            6_000,
        );
        assert_eq!(recovered, Ok(TickOutcome::Extracted));
        assert_eq!(reclaimed_message, Some(101));
        assert_eq!(telemetry.extracted, 1);
        assert_eq!(decided_rows(&store), 1);
    }

    /// A store error inside the tick surfaces as the Store failure —
    /// distinct from a panic, routed through the same error arm.
    #[test]
    fn store_error_inside_a_tick_surfaces_as_the_store_failure() {
        let (store, _dir) = crafted("extraction-store-failure");
        ready_row(&store, 1, 101, "Hello,\n\nA plain body.");
        store
            .with_conn(|conn| conn.execute("DROP TABLE sync_state", []))
            .unwrap()
            .unwrap();
        let failed = extraction_tick_isolated(
            &store,
            Some("test-model"),
            |_, _| Ok(llm_ok(GOOD_JSON)),
            &mut ExtractionTelemetry::default(),
            5_000,
        );
        assert_eq!(failed, Err(ExtractionTickFailure::Store));
    }

    /// Idle ticks feed progress without touching the cadence counter;
    /// non-idle outcomes advance it and fire the telemetry line
    /// exactly on cadence; any failure fires the error report.
    #[test]
    fn tick_results_route_to_progress_cadence_and_error_report() {
        use std::cell::Cell;

        let telemetry = ExtractionTelemetry::default();
        let progressed = Cell::new(0u32);
        let errors = Cell::new(0u32);
        let telemetry_lines = Cell::new(0u32);
        let mut on_progress = || progressed.set(progressed.get() + 1);
        let mut on_error = || errors.set(errors.get() + 1);
        let mut on_telemetry = || telemetry_lines.set(telemetry_lines.get() + 1);
        let mut outcomes = 0u64;

        handle_extraction_tick(
            Ok(TickOutcome::Idle),
            &telemetry,
            &mut outcomes,
            &mut on_progress,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!(
            (
                outcomes,
                progressed.get(),
                telemetry_lines.get(),
                errors.get()
            ),
            (0, 1, 0, 0)
        );

        for _ in 0..EXTRACTION_TELEMETRY_EVERY - 1 {
            handle_extraction_tick(
                Ok(TickOutcome::Extracted),
                &telemetry,
                &mut outcomes,
                &mut on_progress,
                &mut on_telemetry,
                &mut on_error,
            );
        }
        assert_eq!(
            (outcomes, telemetry_lines.get()),
            (EXTRACTION_TELEMETRY_EVERY - 1, 0)
        );

        handle_extraction_tick(
            Ok(TickOutcome::Extracted),
            &telemetry,
            &mut outcomes,
            &mut on_progress,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!(
            (
                outcomes,
                progressed.get(),
                telemetry_lines.get(),
                errors.get()
            ),
            (
                EXTRACTION_TELEMETRY_EVERY,
                1 + EXTRACTION_TELEMETRY_EVERY as u32,
                1,
                0
            )
        );

        handle_extraction_tick(
            Err(ExtractionTickFailure::Panicked),
            &telemetry,
            &mut outcomes,
            &mut on_progress,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!(errors.get(), 1);
        assert_eq!(outcomes, EXTRACTION_TELEMETRY_EVERY);
    }

    #[test]
    fn telemetry_cadence_fires_only_every_25th_non_idle_outcome() {
        assert!(!telemetry_due(1));
        assert!(!telemetry_due(EXTRACTION_TELEMETRY_EVERY - 1));
        assert!(telemetry_due(EXTRACTION_TELEMETRY_EVERY));
        assert!(!telemetry_due(EXTRACTION_TELEMETRY_EVERY + 1));
        assert!(telemetry_due(2 * EXTRACTION_TELEMETRY_EVERY));
    }

    /// The typed tick rides the same cadence: non-idle outcomes
    /// advance the counter, the telemetry line fires on the 25th, and
    /// a failure fires the error report.
    #[test]
    fn typed_tick_results_route_to_cadence_and_error_report() {
        use std::cell::Cell;

        let errors = Cell::new(0u32);
        let telemetry_lines = Cell::new(0u32);
        let mut on_error = || errors.set(errors.get() + 1);
        let mut on_telemetry = || telemetry_lines.set(telemetry_lines.get() + 1);
        let mut outcomes = 0u64;

        handle_typed_tick(
            Ok(TypedTickOutcome::Idle),
            &mut outcomes,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!((outcomes, telemetry_lines.get(), errors.get()), (0, 0, 0));

        handle_typed_tick(
            Ok(TypedTickOutcome::Stamped),
            &mut outcomes,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!((outcomes, telemetry_lines.get(), errors.get()), (1, 0, 0));

        handle_typed_tick(
            Err(ExtractionTickFailure::Panicked),
            &mut outcomes,
            &mut on_telemetry,
            &mut on_error,
        );
        assert_eq!((outcomes, telemetry_lines.get(), errors.get()), (1, 0, 1));
    }

    #[test]
    fn extraction_pauses_when_any_single_guard_trips() {
        assert!(!extraction_paused(true, false, true));
        assert!(extraction_paused(false, false, true));
        assert!(extraction_paused(true, true, true));
        assert!(extraction_paused(true, false, false));
    }

    /// Regression pin for the mid-session Full Disk Access recovery:
    /// a Granted probe opens the store, whatever the start-time probe
    /// saw — the grant arrives through a poll tick long after start.
    #[test]
    fn granted_probe_opens_the_store() {
        let app = tauri::test::mock_app();
        let dir = crate::store::testutil::scratch("granted-probe-opens-store");
        assert!(
            app.manage(Store::new(dir.join("anymatter.db"))),
            "manage the store once"
        );
        apply_access_probe(
            app.handle(),
            &AccessProbe::Granted(std::path::PathBuf::from(
                "/tmp/mail/V10/MailData/Envelope Index",
            )),
        );
        let store = app.state::<Store>();
        assert!(
            store
                .with_conn(|conn| conn
                    .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0)))
                .is_some(),
            "a granted probe opens the store"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Regression pin for the source swap: the state a previous
    /// account leaves behind folds back to Off with cleared stats, the
    /// status event carries the reset snapshot, and a second reset
    /// emits nothing (change-only).
    #[test]
    fn clear_reset_folds_the_phase_off_and_emits_the_status() {
        use std::sync::{Arc, Mutex};

        use tauri::Listener;

        let app = tauri::test::mock_app();
        let dir = crate::store::testutil::scratch("ingest-clear-reset");
        app.manage(IngestServer::new(consent_flag_path(&dir)));
        {
            let state = app.state::<IngestServer>();
            let mut g = state.0.lock().unwrap();
            g.phase = IngestPhase::Reading;
            g.stats.message_count = 42;
        }
        let payloads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&payloads);
        app.listen(INGEST_EVENT, move |event| {
            sink.lock().unwrap().push(event.payload().to_string());
        });

        reset_state(app.handle());
        assert_eq!(
            app.state::<IngestServer>().0.lock().unwrap().phase,
            IngestPhase::Off
        );
        {
            let state = app.state::<IngestServer>();
            let g = state.0.lock().unwrap();
            assert_eq!(
                g.stats,
                IngestStats::default(),
                "stats clear with the phase"
            );
        }
        let events = payloads.lock().unwrap();
        assert_eq!(events.len(), 1, "one status event was emitted");
        assert!(
            events[0].contains(r#""phase":"off""#),
            "the event carries the reset phase: {}",
            events[0]
        );
        assert!(
            events[0].contains(r#""messageCount":0"#),
            "the event carries cleared stats: {}",
            events[0]
        );
        drop(events);

        reset_state(app.handle());
        assert_eq!(
            payloads.lock().unwrap().len(),
            1,
            "an already-fresh state emits nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
