//! The repeat runner: one fresh CLI child, temp dir, and store per
//! repeat; phases timed into the run record; every failure path
//! (error, timeout, panic) still cleans up its temp dir.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::record::{AskRecord, RepeatRecord};

use super::docs::{
    IngestDoc, LabelsDoc, PipelineProgressDoc, PipelineStatusDoc, SeedDoc, StartedDoc,
};
use super::session::{CliSession, SessionError, SharedTail, StderrTail, POLL_INTERVAL};
use super::RepeatSpec;

const PIPELINE_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_WARMING: &str = "model warming";
/// The sibling file the emission stage writes the owner's sent mail
/// into, beside corpus.mbox.
const SENT_MBOX_NAME: &str = "sent.mbox";
/// At most one progress line per interval — the same cadence the CLI
/// child applies to its own stderr progress lines.
const PROGRESS_LINE_INTERVAL: Duration = Duration::from_secs(5);

/// Run `repeats` independent repeats sequentially, returning one
/// record per repeat (ok or failed). A panicking repeat becomes a
/// failed record — its temp-dir guard unwinds with the task — and the
/// next repeat still runs.
pub async fn run_all_repeats(spec: &RepeatSpec, repeats: usize) -> Vec<RepeatRecord> {
    let mut records = Vec::with_capacity(repeats);
    let mut durations_ms = Vec::with_capacity(repeats);
    for index in 0..repeats {
        // Run projection needs finished-repeat history, so the first
        // repeat runs without one.
        let projection = if index >= 1 {
            projection_ms(&durations_ms, repeats - index - 1)
        } else {
            None
        };
        let started = tokio::time::Instant::now();
        let handle = tokio::spawn(run_repeat(
            spec.clone(),
            index,
            RepeatProgress::new(index, repeats, projection),
        ));
        let record = match handle.await {
            Ok(record) => record,
            Err(join_error) => RepeatRecord::failed(
                index,
                if join_error.is_panic() {
                    "repeat panicked"
                } else {
                    "repeat cancelled"
                }
                .to_string(),
            ),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        durations_ms.push(duration_ms);
        let end_projection = if index >= 1 {
            projection_ms(&durations_ms, repeats - index - 1)
        } else {
            None
        };
        println!(
            "{}",
            repeat_end_text(index, &record.status, duration_ms, end_projection)
        );
        records.push(record);
    }
    records
}

async fn run_repeat(spec: RepeatSpec, index: usize, mut progress: RepeatProgress) -> RepeatRecord {
    let mut record = RepeatRecord::new(index);
    let Some(dir) = TempDirGuard::create(index) else {
        record.mark_failed("cannot create the repeat temp dir".to_string());
        return record;
    };
    let stderr_tail: SharedTail = Arc::new(Mutex::new(StderrTail::default()));
    let outcome = tokio::time::timeout(
        spec.timeouts.repeat,
        repeat_phases(
            &spec,
            dir.path(),
            stderr_tail.clone(),
            &mut record,
            &mut progress,
        ),
    )
    .await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => record.mark_failed(error),
        Err(_elapsed) => record.mark_failed("repeat timed out".to_string()),
    }
    if !record.is_ok() && record.stderr_tail.is_none() {
        if let Ok(tail) = stderr_tail.lock() {
            let text = tail.snapshot();
            if !text.is_empty() {
                record.stderr_tail = Some(text);
            }
        }
    }
    record
}

async fn repeat_phases(
    spec: &RepeatSpec,
    dir: &Path,
    stderr_tail: SharedTail,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress,
) -> Result<(), String> {
    let db_path = dir.join("store.db");

    let started = tokio::time::Instant::now();
    let session = CliSession::spawn(
        &spec.cli_path,
        &db_path,
        stderr_tail,
        spec.timeouts.handshake,
    )
    .await
    .map_err(|err| err.to_string())?;
    record.phases_ms.insert("spawn".into(), elapsed_ms(started));

    let result = phases(spec, &session, record, progress).await;
    session.shutdown().await;
    result
}

async fn phases(
    spec: &RepeatSpec,
    session: &CliSession,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress,
) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let health = session
        .wait_ready(spec.timeouts.readiness)
        .await
        .map_err(|err| err.to_string())?;
    record.health = Some(health);
    record
        .phases_ms
        .insert("readiness".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    let ingest: IngestDoc = session
        .call_doc(
            "ingest",
            "ingest_corpus",
            Some(path_arg("mbox_path", &spec.corpus_path, "archive")),
            spec.timeouts.ingest,
        )
        .await
        .map_err(|err| err.to_string())?;
    record.ingest = Some(ingest);

    // The owner's sent mail lives in a fixed sibling file. Render
    // writes it unconditionally, so an owner-less scenario yields a
    // zero-byte sent.mbox whose ingest would fail with NoMessages;
    // absent (legacy shape) and empty are both skips, not failures.
    let sent_path = spec.corpus_path.with_file_name(SENT_MBOX_NAME);
    if let Some(note) = sent_skip_note(&sent_path) {
        record.notes.push(note);
    } else {
        let sent_ingest: IngestDoc = session
            .call_doc(
                "ingest",
                "ingest_corpus",
                Some(path_arg("mbox_path", &sent_path, "sent")),
                spec.timeouts.ingest,
            )
            .await
            .map_err(|err| err.to_string())?;
        record.sent_ingest = Some(sent_ingest);
    }
    record
        .phases_ms
        .insert("ingest".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    pipeline_phase(session, spec.timeouts.pipeline, record, progress).await?;
    record
        .phases_ms
        .insert("pipeline".into(), elapsed_ms(started));

    // Ground-truth sender classes land AFTER the pipeline drain: the
    // canonical newest-fact-wins precedence then makes the seeds
    // override the model's classifications, deterministically. Labels
    // and asks run after the seeds so both observe the seeded view.
    if !spec.seeds.is_empty() {
        let seed_started = tokio::time::Instant::now();
        let seed: SeedDoc = session
            .call_doc(
                "seed",
                "seed_sender_facts",
                Some(seed_args(&spec.seeds)),
                PIPELINE_CALL_TIMEOUT,
            )
            .await
            .map_err(|err| err.to_string())?;
        record.seed = Some(seed);
        record
            .phases_ms
            .insert("seed".into(), elapsed_ms(seed_started));
    }

    let started = tokio::time::Instant::now();
    let labels: LabelsDoc = session
        .call_doc("labels", "eval_labels", None, spec.timeouts.labels)
        .await
        .map_err(|err| err.to_string())?;
    record.labels = Some(labels);
    record
        .phases_ms
        .insert("labels".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    for query in &spec.queries {
        let ask_started = tokio::time::Instant::now();
        let envelope = session
            .ask(&query.question, spec.timeouts.ask)
            .await
            .map_err(|err| err.to_string())?;
        record.asks.push(AskRecord {
            query_id: query.id.clone(),
            question: query.question.clone(),
            answer: envelope.answer,
            status: envelope.status,
            latency_ms: elapsed_ms(ask_started),
            form: envelope.form,
        });
        progress.asks(record.asks.len(), spec.queries.len());
    }
    record.phases_ms.insert("asks".into(), elapsed_ms(started));

    Ok(())
}

/// Start the pipeline (retrying the CLI's retryable "model warming"
/// error within the budget) and poll status until the terminal state;
/// success requires idle_done with a null last_error. The terminal
/// status doc is recorded on both the success and failure paths.
async fn pipeline_phase(
    session: &CliSession,
    budget: Duration,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress,
) -> Result<(), String> {
    let phase_started = tokio::time::Instant::now();
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        match session
            .call_doc::<StartedDoc>("pipeline", "run_pipeline", None, PIPELINE_CALL_TIMEOUT)
            .await
        {
            Ok(started) => {
                if !started.started {
                    return Err("run_pipeline did not start the pipeline".to_string());
                }
                break;
            }
            Err(SessionError::Tool { code, .. }) if code == MODEL_WARMING => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(
                        "run_pipeline still 'model warming' after the pipeline budget".to_string(),
                    );
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    loop {
        let status = session
            .call_doc::<PipelineStatusDoc>(
                "pipeline",
                "pipeline_status",
                None,
                PIPELINE_CALL_TIMEOUT,
            )
            .await
            .map_err(|err| err.to_string())?;
        if !status.running {
            record.pipeline_status = Some(status.clone());
            if status.succeeded() {
                progress.pipeline_done(elapsed_ms(phase_started));
                return Ok(());
            }
            let code = status
                .last_error
                .unwrap_or_else(|| "pipeline finished without idle_done".to_string());
            return Err(format!("pipeline failed: {code}"));
        }
        if let (Some(phase), Some(pipeline_progress)) = (&status.phase, &status.progress) {
            progress.pipeline_progress(phase, pipeline_progress);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("pipeline did not reach a terminal state within the budget".to_string());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Human "~time left" rendering, kept in step with the CLI child's
/// own progress lines: seconds below 100, whole minutes below an
/// hour, hours with leftover minutes above (`~90s left`, `~4m left`,
/// `~1h 5m left`).
fn human_duration_left(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    if secs < 100 {
        return format!("~{secs}s left");
    }
    let total_minutes = (secs + 30) / 60;
    if total_minutes < 60 {
        return format!("~{total_minutes}m left");
    }
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if minutes == 0 {
        format!("~{hours}h left")
    } else {
        format!("~{hours}h {minutes}m left")
    }
}

/// Elapsed rendering for completed-phase lines (`18m 02s`); plain
/// seconds under a minute.
fn human_duration_elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// Mean duration of the finished repeats times the repeats still to
/// come; None with no history or nothing left to project.
fn projection_ms(completed_ms: &[u64], remaining: usize) -> Option<u64> {
    if completed_ms.is_empty() || remaining == 0 {
        return None;
    }
    let mean_ms = completed_ms.iter().sum::<u64>() / completed_ms.len() as u64;
    Some(mean_ms * remaining as u64)
}

fn pipeline_progress_text(
    repeat: usize,
    total_repeats: usize,
    phase: &str,
    progress: &PipelineProgressDoc,
) -> String {
    let head = format!(
        "repeat {}/{}: pipeline {} {}/{}",
        repeat + 1,
        total_repeats,
        phase,
        progress.done,
        progress.total
    );
    match progress.eta_ms {
        Some(eta_ms) => format!(
            "{head} ({:.1}/s, {})",
            progress.rate_per_sec,
            human_duration_left(eta_ms)
        ),
        None => head,
    }
}

fn pipeline_done_text(
    repeat: usize,
    total_repeats: usize,
    elapsed_ms: u64,
    projection: Option<u64>,
) -> String {
    let base = format!(
        "repeat {}/{}: pipeline done ({})",
        repeat + 1,
        total_repeats,
        human_duration_elapsed(elapsed_ms)
    );
    match projection {
        Some(ms) => format!("{base}, {} in run", human_duration_left(ms)),
        None => base,
    }
}

fn asks_text(repeat: usize, total_repeats: usize, done: usize, total: usize) -> String {
    format!(
        "repeat {}/{}: asks {}/{}",
        repeat + 1,
        total_repeats,
        done,
        total
    )
}

fn repeat_end_text(
    repeat: usize,
    status: &str,
    duration_ms: u64,
    projection: Option<u64>,
) -> String {
    let base = format!(
        "repeat {}: {} ({})",
        repeat + 1,
        status,
        human_duration_elapsed(duration_ms)
    );
    match projection {
        Some(ms) => format!("{base}, {} in run", human_duration_left(ms)),
        None => base,
    }
}

/// The runner is the run's single progress voice: throttled stdout
/// lines built from the CLI's own pipeline_status numbers (relayed
/// verbatim, never recomputed) plus a run-level projection snapshot
/// taken when earlier repeats have finished.
struct RepeatProgress {
    repeat: usize,
    total_repeats: usize,
    projection: Option<u64>,
    last_line: Option<tokio::time::Instant>,
}

impl RepeatProgress {
    fn new(repeat: usize, total_repeats: usize, projection: Option<u64>) -> Self {
        Self {
            repeat,
            total_repeats,
            projection,
            last_line: None,
        }
    }

    /// One line per PROGRESS_LINE_INTERVAL; the first line of a
    /// repeat always prints.
    fn line_due(&mut self) -> bool {
        let due = self
            .last_line
            .is_none_or(|at| at.elapsed() >= PROGRESS_LINE_INTERVAL);
        if due {
            self.last_line = Some(tokio::time::Instant::now());
        }
        due
    }

    fn pipeline_progress(&mut self, phase: &str, progress: &PipelineProgressDoc) {
        if self.line_due() {
            println!(
                "{}",
                pipeline_progress_text(self.repeat, self.total_repeats, phase, progress)
            );
        }
    }

    /// Terminal marker for the phase — always prints, never throttled.
    fn pipeline_done(&mut self, elapsed_ms: u64) {
        self.last_line = Some(tokio::time::Instant::now());
        println!(
            "{}",
            pipeline_done_text(self.repeat, self.total_repeats, elapsed_ms, self.projection,)
        );
    }

    fn asks(&mut self, done: usize, total: usize) {
        if self.line_due() {
            println!(
                "{}",
                asks_text(self.repeat, self.total_repeats, done, total)
            );
        }
    }
}

fn elapsed_ms(started: tokio::time::Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Why the sent-mail ingest is skipped, or None when it should run:
/// the sibling file is absent (a legacy scenario shape) or exists but
/// carries no messages (render writes sent.mbox unconditionally, so
/// an owner-less scenario produces a zero-byte file). Either way an
/// ingest call would fail with NoMessages and kill the repeat.
fn sent_skip_note(path: &Path) -> Option<String> {
    let is_empty_file = std::fs::metadata(path)
        .ok()
        .filter(|meta| meta.is_file())
        .is_some_and(|meta| meta.len() == 0);
    if is_empty_file {
        Some(format!("{SENT_MBOX_NAME} empty; sent-mail ingest skipped"))
    } else if path.is_file() {
        None
    } else {
        Some(format!("{SENT_MBOX_NAME} absent; sent-mail ingest skipped"))
    }
}

fn path_arg(
    key: &str,
    value: &Path,
    mailbox_kind: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert(
        key.to_string(),
        serde_json::Value::String(value.to_string_lossy().into_owned()),
    );
    map.insert(
        "mailbox_kind".to_string(),
        serde_json::Value::String(mailbox_kind.to_string()),
    );
    map
}

fn seed_args(
    seeds: &[super::seeds::SenderClassSeed],
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert(
        "seeds".to_string(),
        serde_json::to_value(seeds).expect("seed payload serializes"),
    );
    map
}

/// Fresh repeat workspace under the system temp dir; removal runs on
/// Drop — success, error, timeout, and panic alike.
struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn create(index: usize) -> Option<Self> {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-run-{}-r{index}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok().map(|()| Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_duration_left_boundaries() {
        assert_eq!(human_duration_left(59_000), "~59s left");
        assert_eq!(human_duration_left(60_000), "~60s left");
        assert_eq!(human_duration_left(99_000), "~99s left");
        assert_eq!(human_duration_left(100_000), "~2m left");
        assert_eq!(human_duration_left(3_600_000), "~1h left");
        assert_eq!(human_duration_left(3_660_000), "~1h 1m left");
    }

    #[test]
    fn human_duration_elapsed_boundaries() {
        assert_eq!(human_duration_elapsed(0), "0s");
        assert_eq!(human_duration_elapsed(59_999), "59s");
        assert_eq!(human_duration_elapsed(60_000), "1m 00s");
        assert_eq!(human_duration_elapsed(1_264_000), "21m 04s");
    }

    #[test]
    fn projection_is_mean_times_remaining() {
        assert_eq!(projection_ms(&[], 3), None, "no history");
        assert_eq!(
            projection_ms(&[120_000], 0),
            None,
            "nothing left to project"
        );
        assert_eq!(projection_ms(&[120_000], 2), Some(240_000));
        assert_eq!(projection_ms(&[120_000, 180_000], 1), Some(150_000));
    }

    #[test]
    fn pipeline_progress_line_shapes() {
        let warmup = PipelineProgressDoc {
            done: 3,
            total: 149,
            rate_per_sec: 0.6,
            eta_ms: None,
        };
        assert_eq!(
            pipeline_progress_text(0, 3, "extracting", &warmup),
            "repeat 1/3: pipeline extracting 3/149",
        );
        let moving = PipelineProgressDoc {
            done: 34,
            total: 149,
            rate_per_sec: 2.1,
            eta_ms: Some(90_000),
        };
        assert_eq!(
            pipeline_progress_text(0, 3, "extracting", &moving),
            "repeat 1/3: pipeline extracting 34/149 (2.1/s, ~90s left)",
        );
    }

    #[test]
    fn pipeline_done_and_end_of_repeat_line_shapes() {
        assert_eq!(
            pipeline_done_text(0, 3, 18 * 60_000 + 2_000, None),
            "repeat 1/3: pipeline done (18m 02s)",
        );
        assert_eq!(
            pipeline_done_text(1, 3, 17 * 60_000 + 40_000, Some(19 * 60_000)),
            "repeat 2/3: pipeline done (17m 40s), ~19m left in run",
        );
        assert_eq!(
            repeat_end_text(0, "ok", 21 * 60_000 + 4_000, None),
            "repeat 1: ok (21m 04s)",
        );
        assert_eq!(
            repeat_end_text(1, "ok", 20 * 60_000 + 55_000, Some(21 * 60_000)),
            "repeat 2: ok (20m 55s), ~21m left in run",
        );
    }

    #[test]
    fn asks_line_shape() {
        assert_eq!(asks_text(0, 3, 3, 10), "repeat 1/3: asks 3/10");
    }

    #[test]
    fn throttle_suppresses_lines_inside_the_interval() {
        let mut progress = RepeatProgress::new(1, 3, None);
        assert!(progress.line_due(), "the first line always prints");
        assert!(
            !progress.line_due(),
            "an immediate second line is suppressed"
        );
        progress.last_line = Some(tokio::time::Instant::now() - Duration::from_secs(4));
        assert!(!progress.line_due(), "still inside the interval");
        progress.last_line = Some(tokio::time::Instant::now() - PROGRESS_LINE_INTERVAL);
        assert!(progress.line_due(), "due again once the interval passed");
    }

    #[test]
    fn temp_dir_guard_creates_and_drop_removes() {
        let observed = {
            let guard = TempDirGuard::create(0).expect("create guard");
            let path = guard.path().to_path_buf();
            assert!(path.is_dir());
            path
        };
        assert!(!observed.exists(), "Drop removed the repeat temp dir");
    }

    #[test]
    fn guard_reuses_a_stale_directory_name() {
        let first = TempDirGuard::create(1).expect("first guard");
        let stale = first.path().join("stale.txt");
        std::fs::write(&stale, "leftover").unwrap();
        drop(first);
        let second = TempDirGuard::create(1).expect("second guard");
        assert!(
            !second.path().join("stale.txt").exists(),
            "stale dir cleared"
        );
    }

    #[test]
    fn sent_skip_note_distinguishes_absent_empty_and_ingestable() {
        let guard = TempDirGuard::create(2).expect("create guard");
        let absent = guard.path().join("sent.mbox");
        assert_eq!(
            sent_skip_note(&absent),
            Some("sent.mbox absent; sent-mail ingest skipped".to_string())
        );

        let empty = guard.path().join("sent-empty.mbox");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            sent_skip_note(&empty),
            Some("sent.mbox empty; sent-mail ingest skipped".to_string())
        );

        let populated = guard.path().join("sent-full.mbox");
        std::fs::write(&populated, b"From a@example.test\n\nbody\n").unwrap();
        assert_eq!(sent_skip_note(&populated), None, "a real mbox ingests");

        let directory = guard.path().join("sent-dir.mbox");
        std::fs::create_dir_all(&directory).unwrap();
        assert_eq!(
            sent_skip_note(&directory),
            Some("sent.mbox absent; sent-mail ingest skipped".to_string()),
            "a non-file is not ingestable"
        );
    }
}
