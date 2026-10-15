//! The repeat runner: one fresh CLI child, temp dir, and store per
//! repeat; phases timed into the run record; every failure path
//! (error, timeout, panic) still cleans up its temp dir.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::record::{AskRecord, RepeatRecord};
use crate::run_card::RunCardAskLast;
use crate::run_events::{RunEvent, RUN_EVENT_SCHEMA_VERSION};

use super::docs::{
    AskEnvelope, IngestDoc, LabelsDoc, PipelineProgressDoc, PipelineStatusDoc, SeedDoc, StartedDoc,
};
use super::session::{CliSession, SessionError, SharedTail, StderrTail, POLL_INTERVAL};
use super::stall::{StallDetector, StallOutcome};
use super::RepeatSpec;

const PIPELINE_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_WARMING: &str = "model warming";
/// The sibling file the emission stage writes the owner's sent mail
/// into, beside corpus.mbox.
const SENT_MBOX_NAME: &str = "sent.mbox";
/// At most one progress line per interval — the same cadence the CLI
/// child applies to its own stderr progress lines.
const PROGRESS_LINE_INTERVAL: Duration = Duration::from_secs(5);
/// Carriage return plus the ANSI erase-line sequence: rewinding to
/// column 0 and clearing the row before reprinting.
const ERASE_LINE: &[u8] = b"\r\x1b[2K";
/// Rewritten update lines truncate here. Terminal width is not
/// queried; 79 keeps the line inside even an 80-column terminal so a
/// rewrite can never soft-wrap. Chars are columns only because update
/// lines are ASCII by construction (counts, fixed vocabulary, digits).
const MAX_UPDATE_WIDTH: usize = 79;

/// The runner's single stdout voice, adaptive to where output lands.
/// On a live terminal the current phase's transient progress line
/// rewrites itself in place; in pipes, log files, and agent captures
/// every print stays a plain newline line. The run's audit trail
/// survives in both modes: headers, phase-done, and end-of-repeat
/// lines are real newline lines — only the transient samples
/// rewrite. A Ctrl-C arriving mid-update leaves at most one
/// unterminated line on screen; acceptable.
///
/// Cloned handles share one writer and one on-screen-update flag
/// (the in-flight repeat prints samples while the repeat loop prints
/// the audit lines between repeats); a poisoned lock is recovered,
/// not propagated, so a panicking repeat cannot silence the
/// end-of-repeat line.
pub struct ProgressOut<W> {
    inner: Arc<Mutex<ProgressOutInner<W>>>,
}

impl<W> Clone for ProgressOut<W> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct ProgressOutInner<W> {
    interactive: bool,
    /// A rewritten update line is on screen; the next plain line
    /// erases it first so the audit trail replaces the stale
    /// sample.
    update_on_screen: bool,
    writer: W,
    /// The machine-readable event stream; disabled (a no-op) unless
    /// the run started with --json-events.
    events: crate::run_events::RunEventLog,
}

impl ProgressOut<std::io::Stdout> {
    /// Run-start construction: whether stdout is a terminal is
    /// decided exactly once, here, and holds for the whole run.
    pub fn stdout() -> Self {
        let stdout = std::io::stdout();
        let interactive = stdout.is_terminal();
        Self::new(stdout, interactive)
    }
}

impl<W: Write> ProgressOut<W> {
    pub fn new(writer: W, interactive: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ProgressOutInner {
                interactive,
                update_on_screen: false,
                writer,
                events: crate::run_events::RunEventLog::disabled(),
            })),
        }
    }

    /// Attach the machine-readable event stream; call once before the
    /// first clone spreads the handle.
    pub fn with_events(self, events: crate::run_events::RunEventLog) -> Self {
        self.locked().events = events;
        self
    }

    /// Emit one machine-readable event — a no-op unless the run
    /// started with --json-events. Shared through every clone, so the
    /// in-flight repeat and the repeat loop emit on one stream.
    pub fn emit(&self, event: crate::run_events::RunEvent) {
        self.locked().events.emit(&event);
    }

    /// Transient progress sample: rewrites in place on a terminal —
    /// erase, then the text truncated to [`MAX_UPDATE_WIDTH`], then
    /// a mandatory flush (the stdout LineWriter never flushes
    /// without a newline) — and a plain newline line anywhere else.
    pub fn update(&self, text: &str) {
        let mut out = self.locked();
        if !out.interactive {
            plain_line(&mut out.writer, text);
            return;
        }
        let text: String = text.chars().take(MAX_UPDATE_WIDTH).collect();
        let _ = out.writer.write_all(ERASE_LINE);
        let _ = out.writer.write_all(text.as_bytes());
        let _ = out.writer.flush();
        out.update_on_screen = true;
    }

    /// Audit-trail line: a real newline line in both modes. On a
    /// terminal an on-screen update is erased first, and the update
    /// state resets with it.
    pub fn line(&self, text: &str) {
        let mut out = self.locked();
        if out.interactive && out.update_on_screen {
            let _ = out.writer.write_all(ERASE_LINE);
            out.update_on_screen = false;
        }
        plain_line(&mut out.writer, text);
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, ProgressOutInner<W>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    fn into_writer(self) -> Option<W> {
        Arc::try_unwrap(self.inner).ok().map(|mutex| {
            let inner = mutex
                .into_inner()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.writer
        })
    }
}

fn plain_line<W: Write>(writer: &mut W, text: &str) {
    let _ = writer.write_all(text.as_bytes());
    let _ = writer.write_all(b"\n");
}

/// Run `repeats` independent repeats sequentially, returning one
/// record per repeat (ok or failed). A panicking repeat becomes a
/// failed record — its temp-dir guard unwinds with the task — and the
/// next repeat still runs.
pub async fn run_all_repeats<W: Write + Send + 'static>(
    spec: &RepeatSpec,
    repeats: usize,
    out: ProgressOut<W>,
) -> Vec<RepeatRecord> {
    let mut records = Vec::with_capacity(repeats);
    let mut durations_ms = Vec::with_capacity(repeats);
    for index in 0..repeats {
        let started = tokio::time::Instant::now();
        let handle = tokio::spawn(run_repeat(
            spec.clone(),
            index,
            RepeatProgress::new(index, repeats, mean_ms(&durations_ms), out.clone()),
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
        let end_projection =
            end_projection_ms(&mut durations_ms, &record, duration_ms, index, repeats);
        out.line(&repeat_end_text(
            index,
            &record.status,
            duration_ms,
            end_projection,
        ));
        out.emit(crate::run_events::RunEvent::RepeatDone {
            schema_version: crate::run_events::RUN_EVENT_SCHEMA_VERSION,
            repeat: index,
            status: record.status.clone(),
            duration_ms,
            phases_ms: record.phases_ms.clone(),
        });
        records.push(record);
    }
    records
}

async fn run_repeat<W: Write + Send + 'static>(
    spec: RepeatSpec,
    index: usize,
    mut progress: RepeatProgress<W>,
) -> RepeatRecord {
    if let Some(card) = &spec.card {
        card.set_repeat(index + 1);
    }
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

async fn repeat_phases<W: Write>(
    spec: &RepeatSpec,
    dir: &Path,
    stderr_tail: SharedTail,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress<W>,
) -> Result<(), String> {
    let db_path = dir.join("store.db");

    let started = tokio::time::Instant::now();
    let session = CliSession::spawn(
        &spec.cli_path,
        &db_path,
        spec.model_base_url.as_deref(),
        spec.fixed_now.as_deref(),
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

/// The last-answered pair the card mirrors from one landed
/// envelope: the question identity plus the answer sentence, the
/// typed value, the tool label, and the routed language.
fn ask_last_pair(query_id: &str, question: &str, envelope: &AskEnvelope) -> RunCardAskLast {
    RunCardAskLast {
        qid: query_id.to_string(),
        question: question.to_string(),
        answer: envelope.answer.clone(),
        value: envelope.form.as_ref().and_then(|form| form.value.clone()),
        tool: envelope.ask_tool_label(),
        lang: envelope.form.as_ref().and_then(|form| form.lang.clone()),
    }
}

async fn phases<W: Write>(
    spec: &RepeatSpec,
    session: &CliSession,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress<W>,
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
    pipeline_phase(
        session,
        spec.timeouts.pipeline,
        spec.stall_window,
        record,
        progress,
        spec.card.as_ref(),
    )
    .await?;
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
    if std::env::var_os("ANYMATTER_EVAL_CHILD_STDERR").is_some() {
        if let Ok(tail) = session.stderr_tail().lock() {
            let recent = tail.recent(40);
            eprintln!("--- child stderr tail ({} lines) ---", recent.len());
            for line in recent {
                eprintln!("{line}");
            }
        }
    }

    let started = tokio::time::Instant::now();
    // The ask marker clears on every exit from the loop — error,
    // timeout, or completion — so a failed run's card never keeps
    // "Asking" forever.
    let _ask_guard = spec.card.as_ref().map(crate::run_card::AskGuard::arm);
    for query in &spec.queries {
        let ask_started = tokio::time::Instant::now();
        if let Some(card) = &spec.card {
            card.set_ask(&query.id, &query.question);
            // Counts land before the question runs, so the card's ask
            // phase starts ask-scoped instead of keeping the pipeline
            // phase's last sample while the first answer is in flight.
            card.set_progress(
                "ask",
                record.asks.len() as u64,
                spec.queries.len() as u64,
                0.0,
                None,
            );
        }
        let envelope = session
            .ask(&query.question, spec.timeouts.ask)
            .await
            .map_err(|err| err.to_string())?;
        let ask_last = ask_last_pair(&query.id, &query.question, &envelope);
        record.asks.push(AskRecord {
            query_id: query.id.clone(),
            question: query.question.clone(),
            answer: envelope.answer,
            status: envelope.status,
            latency_ms: elapsed_ms(ask_started),
            form: envelope.form,
        });
        if let Some(card) = &spec.card {
            card.set_ask_answer(ask_last);
        }
        progress.asks(record.asks.len(), spec.queries.len());
        if let Some(card) = &spec.card {
            card.set_progress(
                "ask",
                record.asks.len() as u64,
                spec.queries.len() as u64,
                0.0,
                None,
            );
        }
    }
    record.phases_ms.insert("asks".into(), elapsed_ms(started));

    Ok(())
}

/// Start the pipeline (retrying the CLI's retryable "model warming"
/// error within the budget) and poll status until the terminal state;
/// success requires idle_done with a null last_error. The terminal
/// status doc is recorded on both the success and failure paths, and
/// the stall path too — the frozen sample is the evidence. The stall
/// detector watches (phase, done) and kills a frozen drain at the
/// stall window; the budget behind it is the total-cap backstop.
async fn pipeline_phase<W: Write>(
    session: &CliSession,
    budget: Duration,
    stall_window: Duration,
    record: &mut RepeatRecord,
    progress: &mut RepeatProgress<W>,
    card: Option<&crate::run_card::RunCardHandle>,
) -> Result<(), String> {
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
    // The done line measures the drain itself; the warming window
    // before it can run for minutes without any pipeline work.
    let mut stall = StallDetector::new(stall_window);
    let drain_started = tokio::time::Instant::now();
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
        // Every sample mirrors, the terminal one included: the card's
        // lens must hold the drain's last state, not the poll before
        // it.
        if let Some(card) = card {
            card.set_pipeline_facts(
                status.last_email.clone(),
                status.email_facts.clone(),
                status.facts_total,
                status.last_matter.clone(),
                status.matter_emails.clone(),
                status.filings_total,
            );
        }
        if !status.running {
            record.pipeline_status = Some(status.clone());
            if status.succeeded() {
                progress.pipeline_done(elapsed_ms(drain_started));
                return Ok(());
            }
            let code = status
                .last_error
                .unwrap_or_else(|| "pipeline finished without idle_done".to_string());
            return Err(format!("pipeline failed: {code}"));
        }
        if let (Some(phase), Some(pipeline_progress)) = (&status.phase, &status.progress) {
            progress.pipeline_progress(phase, pipeline_progress);
            if let Some(card) = card {
                card.set_progress(
                    phase,
                    pipeline_progress.done,
                    pipeline_progress.total,
                    pipeline_progress.rate_per_sec,
                    pipeline_progress.eta_ms,
                );
            }
        }
        match stall.observe(
            status.phase.as_deref(),
            status.progress.as_ref().map(|p| p.done),
            std::time::Instant::now(),
        ) {
            StallOutcome::Stalled => {
                record.pipeline_status = Some(status.clone());
                let phase = status.phase.as_deref().unwrap_or("unknown");
                let done = status.progress.as_ref().map_or(0, |p| p.done);
                return Err(format!(
                    "pipeline stalled: no progress for {}s (phase {}, done {})",
                    stall_window.as_secs(),
                    phase,
                    done
                ));
            }
            StallOutcome::Suspected => {
                progress.warn(&format!(
                    "stall suspected: no pipeline progress for over {}s",
                    (stall_window / 2).as_secs()
                ));
            }
            StallOutcome::Progress => {}
        }
        if tokio::time::Instant::now() >= deadline {
            record.pipeline_status = Some(status.clone());
            return Err("pipeline did not reach a terminal state within the budget".to_string());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Human "~time left" rendering, kept in step with the CLI child's
/// own progress lines (the mirror lives in
/// src-tauri/src/headless/pipeline.rs — edit both together or the
/// crates' lines disagree): seconds below 100, whole minutes below an
/// hour, hours with leftover minutes below a day, days with leftover
/// hours above (`~90sec left`, `~4min left`, `~1hr 5min left`,
/// `~2day left`, `~1day 3hr left`).
fn human_duration_left(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    if secs < 100 {
        return format!("~{secs}sec left");
    }
    let total_minutes = (secs + 30) / 60;
    if total_minutes < 60 {
        return format!("~{total_minutes}min left");
    }
    let hours = total_minutes / 60;
    if hours < 24 {
        let minutes = total_minutes % 60;
        return if minutes == 0 {
            format!("~{hours}hr left")
        } else {
            format!("~{hours}hr {minutes}min left")
        };
    }
    let days = hours / 24;
    let leftover_hours = hours % 24;
    if leftover_hours == 0 {
        format!("~{days}day left")
    } else {
        format!("~{days}day {leftover_hours}hr left")
    }
}

/// Elapsed clock digits, floor-to-second: `0:04` and `0:59` under a
/// minute (seconds zero-padded), `4:05` and `59:59` under an hour,
/// `1:04:05` above. Mirrored in
/// src-tauri/src/headless/pipeline.rs — edit both together or the
/// crates' lines disagree.
fn clock_elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("0:{secs:02}")
    } else if secs < 3_600 {
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}:{:02}:{:02}", secs / 3_600, (secs / 60) % 60, secs % 60)
    }
}

/// Elapsed rendering for completed-phase lines (`18min 02sec`);
/// plain seconds under a minute.
fn human_duration_elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}sec")
    } else {
        format!("{}min {:02}sec", secs / 60, secs % 60)
    }
}

/// Mean duration of the finished repeats; None with no history.
fn mean_ms(completed_ms: &[u64]) -> Option<u64> {
    if completed_ms.is_empty() {
        return None;
    }
    Some(completed_ms.iter().sum::<u64>() / completed_ms.len() as u64)
}

/// Feed a finished repeat's duration into the projection history
/// only when the repeat completed ok — a failed repeat's duration is
/// budget-bounded (a timeout cuts it off), not representative, and
/// would skew every later estimate.
fn record_projection_duration(history: &mut Vec<u64>, record: &RepeatRecord, duration_ms: u64) {
    if record.is_ok() {
        history.push(duration_ms);
    }
}

/// Mean duration of the finished repeats times the repeats still to
/// come; None with no history or nothing left to project.
fn projection_ms(completed_ms: &[u64], remaining: usize) -> Option<u64> {
    if remaining == 0 {
        return None;
    }
    mean_ms(completed_ms).map(|mean| mean * remaining as u64)
}

/// End-of-repeat run projection. The finished repeat's duration
/// enters the history first, so repeat 2's line already reflects
/// repeat 1; the mean then covers the repeats still queued. The
/// first repeat closes with no projection — its single sample is
/// the line just printed, not an estimate.
fn end_projection_ms(
    history: &mut Vec<u64>,
    record: &RepeatRecord,
    duration_ms: u64,
    index: usize,
    repeats: usize,
) -> Option<u64> {
    record_projection_duration(history, record, duration_ms);
    if index == 0 {
        return None;
    }
    projection_ms(history, repeats - index - 1)
}

/// Time left in the run at print time, while a repeat is still in
/// flight: that repeat's remaining tail (mean minus elapsed, floored
/// at zero once it has outlasted the mean) plus one mean per repeat
/// queued after it. None with no history or nothing left.
fn run_left_ms(mean: Option<u64>, repeats_after: usize, elapsed_ms: u64) -> Option<u64> {
    let mean = mean?;
    let left = mean.saturating_sub(elapsed_ms) + mean * repeats_after as u64;
    (left > 0).then_some(left)
}

/// Maps a decoded phase string onto the known vocabulary at the
/// print boundary; anything else (e.g. from a mismatched --cli
/// binary) renders as the fixed token "unknown", so a stray newline
/// cannot corrupt the line-oriented stdout.
fn print_phase_name(phase: &str) -> &str {
    match phase {
        "extracting" | "filing" | "embedding" => phase,
        _ => "unknown",
    }
}

/// Rate rendering, kept in step with the CLI child's own progress
/// lines (the mirror lives in src-tauri/src/headless/pipeline.rs —
/// edit both together): per-minute below one item per second (a slow
/// drain must not render as "0.2/sec"), one-decimal per-second at 1.0
/// and above. Whole minutes from ten per minute up, one decimal below.
fn rate_text(rate: f64) -> String {
    if rate <= 0.0 {
        return "0.0/sec".to_string();
    }
    if rate < 1.0 {
        let minutes = rate * 60.0;
        return if minutes >= 10.0 {
            format!("{minutes:.0}/min")
        } else {
            format!("{minutes:.1}/min")
        };
    }
    format!("{rate:.1}/sec")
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
        print_phase_name(phase),
        progress.done,
        progress.total
    );
    match progress.eta_ms {
        Some(eta_ms) => format!(
            "{head} ({}, {} elapsed, {})",
            rate_text(progress.rate_per_sec),
            clock_elapsed(progress.elapsed_ms),
            human_duration_left(eta_ms)
        ),
        // Warm-up: counts only, no rate, elapsed, or eta.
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

/// The runner is the run's single progress voice: throttled progress
/// samples (rewritten in place on a terminal, plain lines anywhere
/// else) built from the CLI's own pipeline_status numbers (relayed
/// verbatim, never recomputed) plus a run-level time-left computed
/// at print time from the finished repeats' mean duration.
struct RepeatProgress<W> {
    repeat: usize,
    total_repeats: usize,
    /// Mean duration of the repeats that finished ok before this
    /// one; None while there is no history to project from.
    mean_ms: Option<u64>,
    /// Repeats queued after this one.
    repeats_after: usize,
    repeat_started: tokio::time::Instant,
    last_line: Option<tokio::time::Instant>,
    out: ProgressOut<W>,
}

impl<W: Write> RepeatProgress<W> {
    fn new(repeat: usize, total_repeats: usize, mean_ms: Option<u64>, out: ProgressOut<W>) -> Self {
        Self {
            repeat,
            total_repeats,
            mean_ms,
            repeats_after: total_repeats - repeat - 1,
            repeat_started: tokio::time::Instant::now(),
            last_line: None,
            out,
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
            self.out.update(&pipeline_progress_text(
                self.repeat,
                self.total_repeats,
                phase,
                progress,
            ));
            self.out.emit(RunEvent::Progress {
                schema_version: RUN_EVENT_SCHEMA_VERSION,
                repeat: self.repeat,
                repeats: self.total_repeats,
                phase: phase.to_string(),
                done: progress.done,
                total: progress.total,
                rate_per_sec: progress.rate_per_sec,
                eta_ms: progress.eta_ms,
                elapsed_ms: progress.elapsed_ms,
            });
        }
    }

    /// Terminal marker for the phase — always prints, never throttled.
    fn pipeline_done(&mut self, pipeline_elapsed_ms: u64) {
        self.last_line = Some(tokio::time::Instant::now());
        let run_left = run_left_ms(
            self.mean_ms,
            self.repeats_after,
            elapsed_ms(self.repeat_started),
        );
        self.out.line(&pipeline_done_text(
            self.repeat,
            self.total_repeats,
            pipeline_elapsed_ms,
            run_left,
        ));
    }

    /// Audit warning line (stall suspicion): a real newline line in
    /// both modes, never throttled — a warning must not hide behind
    /// the progress cadence. The detector fires it at most once per
    /// freeze, so no extra dedup lives here.
    fn warn(&mut self, text: &str) {
        self.out.line(text);
    }

    /// The asks counter is a transient sample of the same phase:
    /// updated in place alongside the pipeline samples.
    fn asks(&mut self, done: usize, total: usize) {
        if self.line_due() {
            self.out
                .update(&asks_text(self.repeat, self.total_repeats, done, total));
            self.out.emit(RunEvent::Progress {
                schema_version: RUN_EVENT_SCHEMA_VERSION,
                repeat: self.repeat,
                repeats: self.total_repeats,
                phase: "ask".to_string(),
                done: done as u64,
                total: total as u64,
                rate_per_sec: 0.0,
                eta_ms: None,
                elapsed_ms: 0,
            });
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
        assert_eq!(human_duration_left(59_000), "~59sec left");
        assert_eq!(human_duration_left(60_000), "~60sec left");
        assert_eq!(human_duration_left(99_000), "~99sec left");
        assert_eq!(human_duration_left(100_000), "~2min left");
        assert_eq!(human_duration_left(150_000), "~3min left");
        assert_eq!(human_duration_left(240_000), "~4min left");
        assert_eq!(human_duration_left(3_599_500), "~1hr left");
        assert_eq!(human_duration_left(3_600_000), "~1hr left");
        assert_eq!(human_duration_left(3_660_000), "~1hr 1min left");
        // Day tier above 24h; zero-hour leftovers drop the hours,
        // and rounding carries into the day tier too.
        assert_eq!(human_duration_left(86_400_000), "~1day left");
        assert_eq!(human_duration_left(97_200_000), "~1day 3hr left");
        assert_eq!(human_duration_left(172_800_000), "~2day left");
        assert_eq!(human_duration_left(86_399_500), "~1day left");
    }

    /// Slow phases switch to per-minute — a slow drain rendering as
    /// "0.2/sec" hides the only signal it has.
    #[test]
    fn rate_text_switches_to_per_minute_below_one_per_second() {
        assert_eq!(rate_text(0.0), "0.0/sec");
        assert_eq!(rate_text(1.0), "1.0/sec");
        assert_eq!(rate_text(12.5), "12.5/sec");
        assert_eq!(rate_text(0.25), "15/min");
        assert_eq!(rate_text(0.1), "6.0/min");
        assert_eq!(rate_text(0.099), "5.9/min");
        assert_eq!(rate_text(0.032), "1.9/min");
        assert_eq!(rate_text(0.0032), "0.2/min");
    }

    /// Byte-identical mirror of the CLI child's clock digits — the
    /// same pins src-tauri's pipeline.rs locks.
    #[test]
    fn clock_elapsed_covers_the_boundaries() {
        assert_eq!(clock_elapsed(0), "0:00");
        assert_eq!(clock_elapsed(4_999), "0:04");
        assert_eq!(clock_elapsed(5_000), "0:05");
        assert_eq!(clock_elapsed(59_999), "0:59");
        assert_eq!(clock_elapsed(60_000), "1:00");
        assert_eq!(clock_elapsed(3_599_000), "59:59");
        assert_eq!(clock_elapsed(3_600_000), "1:00:00");
        assert_eq!(clock_elapsed(3_723_000), "1:02:03");
    }

    #[test]
    fn interactive_update_rewrites_in_place_without_a_newline() {
        let out = ProgressOut::new(Vec::new(), true);
        out.update("pipeline extracting 34/149");
        let buf = out.into_writer().expect("sole handle owns the writer");
        assert_eq!(buf, b"\r\x1b[2Kpipeline extracting 34/149");
    }

    #[test]
    fn interactive_update_truncates_at_seventy_nine_chars() {
        let out = ProgressOut::new(Vec::new(), true);
        out.update(&"x".repeat(200));
        let buf = out.into_writer().expect("sole handle owns the writer");
        assert_eq!(buf.len(), ERASE_LINE.len() + MAX_UPDATE_WIDTH);
        assert!(buf.ends_with(&[b'x'; MAX_UPDATE_WIDTH]));
    }

    #[test]
    fn plain_line_after_an_update_erases_the_stale_sample_first() {
        let out = ProgressOut::new(Vec::new(), true);
        out.update("sample");
        out.line("repeat 1: ok (21min 04sec)");
        // A later plain line has nothing on screen to erase.
        out.line("run record: /tmp/run.json");
        let buf = out.into_writer().expect("sole handle owns the writer");
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "\r\x1b[2Ksample\
             \r\x1b[2Krepeat 1: ok (21min 04sec)\n\
             run record: /tmp/run.json\n"
        );
    }

    #[test]
    fn non_interactive_output_is_plain_lines_without_escapes() {
        let out = ProgressOut::new(Vec::new(), false);
        out.update("pipeline extracting 34/149");
        out.line("repeat 1: ok");
        out.update("repeat 1/3: asks 3/10");
        let buf = out.into_writer().expect("sole handle owns the writer");
        let text = String::from_utf8(buf).unwrap();
        assert_eq!(
            text,
            "pipeline extracting 34/149\nrepeat 1: ok\nrepeat 1/3: asks 3/10\n"
        );
        assert!(
            !text.as_bytes().contains(&0x1b),
            "no escape bytes in piped output"
        );
    }

    /// Samples route through update() (in-place rewrites), markers
    /// through line() (erase, then the newline-terminated audit
    /// line) — the audit trail survives the adaptive display. The
    /// throttled ask inside the interval emits nothing; the due one
    /// rewrites in place.
    #[test]
    fn repeat_progress_routes_samples_and_markers_through_the_seam() {
        let mut progress = RepeatProgress::new(0, 3, None, ProgressOut::new(Vec::new(), true));
        progress.pipeline_progress(
            "extracting",
            &PipelineProgressDoc {
                done: 34,
                total: 149,
                rate_per_sec: 2.1,
                eta_ms: Some(90_000),
                elapsed_ms: 12_000,
            },
        );
        progress.pipeline_done(18 * 60_000 + 2_000);
        progress.asks(3, 10);
        progress.last_line = Some(tokio::time::Instant::now() - PROGRESS_LINE_INTERVAL);
        progress.asks(4, 10);
        let buf = progress
            .out
            .into_writer()
            .expect("sole handle owns the writer");
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "\r\x1b[2Krepeat 1/3: pipeline extracting 34/149 (2.1/sec, 0:12 elapsed, ~90sec left)\
             \r\x1b[2Krepeat 1/3: pipeline done (18min 02sec)\n\
             \r\x1b[2Krepeat 1/3: asks 4/10"
        );
    }

    /// The event stream rides the same throttle as the human lines:
    /// the due sample emits, the suppressed one does not, and ask
    /// samples carry the ask shape (zero rate, null eta).
    #[test]
    fn event_stream_fires_at_the_throttle_cadence_alongside_the_human_lines() {
        let (log, buffer) = crate::run_events::RunEventLog::to_buffer();
        let mut progress = RepeatProgress::new(
            2,
            3,
            None,
            ProgressOut::new(Vec::new(), false).with_events(log),
        );
        progress.pipeline_progress(
            "filing",
            &PipelineProgressDoc {
                done: 7,
                total: 42,
                rate_per_sec: 0.5,
                eta_ms: Some(45_000),
                elapsed_ms: 3_000,
            },
        );
        progress.pipeline_progress(
            "filing",
            &PipelineProgressDoc {
                done: 8,
                total: 42,
                rate_per_sec: 0.5,
                eta_ms: Some(40_000),
                elapsed_ms: 4_000,
            },
        );
        progress.asks(1, 10);
        progress.last_line = Some(tokio::time::Instant::now() - PROGRESS_LINE_INTERVAL);
        progress.asks(2, 10);
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let events: Vec<RunEvent> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("each emitted line decodes"))
            .collect();
        assert_eq!(
            events,
            vec![
                RunEvent::Progress {
                    schema_version: RUN_EVENT_SCHEMA_VERSION,
                    repeat: 2,
                    repeats: 3,
                    phase: "filing".to_string(),
                    done: 7,
                    total: 42,
                    rate_per_sec: 0.5,
                    eta_ms: Some(45_000),
                    elapsed_ms: 3_000,
                },
                RunEvent::Progress {
                    schema_version: RUN_EVENT_SCHEMA_VERSION,
                    repeat: 2,
                    repeats: 3,
                    phase: "ask".to_string(),
                    done: 2,
                    total: 10,
                    rate_per_sec: 0.0,
                    eta_ms: None,
                    elapsed_ms: 0,
                },
            ],
            "the suppressed samples emitted nothing:\n{text}"
        );
    }

    #[test]
    fn human_duration_elapsed_boundaries() {
        assert_eq!(human_duration_elapsed(0), "0sec");
        assert_eq!(human_duration_elapsed(59_999), "59sec");
        assert_eq!(human_duration_elapsed(60_000), "1min 00sec");
        assert_eq!(human_duration_elapsed(1_264_000), "21min 04sec");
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

        // Failed repeats never enter the history, so their
        // budget-bounded durations cannot move the mean.
        let ok_repeat = RepeatRecord::new(0);
        let failed_repeat = RepeatRecord::failed(1, "repeat timed out".to_string());
        let mut history = Vec::new();
        record_projection_duration(&mut history, &ok_repeat, 120_000);
        record_projection_duration(&mut history, &failed_repeat, 2_700_000);
        assert_eq!(projection_ms(&history, 1), Some(120_000));

        let mut only_failed = Vec::new();
        record_projection_duration(&mut only_failed, &failed_repeat, 2_700_000);
        assert_eq!(
            projection_ms(&only_failed, 1),
            None,
            "a run whose only completed repeat failed projects nothing"
        );
    }

    #[test]
    fn run_left_accounts_for_the_in_flight_tail() {
        let mean = Some(20 * 60_000);
        // 17m40s into the in-flight repeat, one repeat queued after
        // it: 2m20s tail plus one mean.
        assert_eq!(
            run_left_ms(mean, 1, 17 * 60_000 + 40_000),
            Some(22 * 60_000 + 20_000)
        );
        // Elapsed past the mean floors the tail at zero.
        assert_eq!(run_left_ms(mean, 1, 25 * 60_000), Some(20 * 60_000));
        // The last repeat still shows its own remaining tail.
        assert_eq!(run_left_ms(mean, 0, 15 * 60_000), Some(5 * 60_000));
        // Nothing left at all.
        assert_eq!(run_left_ms(mean, 0, 25 * 60_000), None);
        // No history: the first repeat, or every earlier repeat
        // failed.
        assert_eq!(run_left_ms(None, 2, 60_000), None);
    }

    #[test]
    fn pipeline_progress_line_shapes() {
        let warmup = PipelineProgressDoc {
            done: 3,
            total: 149,
            rate_per_sec: 0.6,
            eta_ms: None,
            elapsed_ms: 4_000,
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
            elapsed_ms: 12_000,
        };
        assert_eq!(
            pipeline_progress_text(0, 3, "extracting", &moving),
            "repeat 1/3: pipeline extracting 34/149 (2.1/sec, 0:12 elapsed, ~90sec left)",
        );
        // The line shape end to end: per-minute rate below 1/s,
        // clock elapsed, whole-minute eta.
        let steady = PipelineProgressDoc {
            done: 61,
            total: 149,
            rate_per_sec: 0.25,
            eta_ms: Some(240_000),
            elapsed_ms: 12_000,
        };
        assert_eq!(
            pipeline_progress_text(1, 3, "extracting", &steady),
            "repeat 2/3: pipeline extracting 61/149 (15/min, 0:12 elapsed, ~4min left)",
        );
        assert_eq!(
            pipeline_progress_text(0, 3, "filing", &warmup),
            "repeat 1/3: pipeline filing 3/149",
        );
        let slow = PipelineProgressDoc {
            done: 12,
            total: 149_000,
            rate_per_sec: 0.032,
            eta_ms: Some(97_200_000),
            elapsed_ms: 12_000,
        };
        assert_eq!(
            pipeline_progress_text(0, 3, "extracting", &slow),
            "repeat 1/3: pipeline extracting 12/149000 (1.9/min, 0:12 elapsed, ~1day 3hr left)",
        );
        // A phase outside the known vocabulary renders as the fixed
        // token, keeping the line intact even when the value carries
        // a newline.
        assert_eq!(
            pipeline_progress_text(0, 3, "weird\nvalue", &warmup),
            "repeat 1/3: pipeline unknown 3/149",
        );
    }

    #[test]
    fn pipeline_done_and_end_of_repeat_line_shapes() {
        assert_eq!(
            pipeline_done_text(0, 3, 18 * 60_000 + 2_000, None),
            "repeat 1/3: pipeline done (18min 02sec)",
        );
        assert_eq!(
            pipeline_done_text(1, 3, 17 * 60_000 + 40_000, Some(19 * 60_000)),
            "repeat 2/3: pipeline done (17min 40sec), ~19min left in run",
        );
        // Print-time projection with an in-flight tail: 17m40s into
        // the repeat, mean 20m, one repeat queued after it.
        assert_eq!(
            pipeline_done_text(
                1,
                3,
                17 * 60_000 + 40_000,
                run_left_ms(Some(20 * 60_000), 1, 17 * 60_000 + 40_000),
            ),
            "repeat 2/3: pipeline done (17min 40sec), ~22min left in run",
        );
        // Elapsed past the mean: only the queued repeat's mean is
        // left to report.
        assert_eq!(
            pipeline_done_text(
                1,
                3,
                25 * 60_000,
                run_left_ms(Some(20 * 60_000), 1, 25 * 60_000),
            ),
            "repeat 2/3: pipeline done (25min 00sec), ~20min left in run",
        );
        assert_eq!(
            repeat_end_text(0, "ok", 21 * 60_000 + 4_000, None),
            "repeat 1: ok (21min 04sec)",
        );
        assert_eq!(
            repeat_end_text(1, "ok", 20 * 60_000 + 55_000, Some(21 * 60_000)),
            "repeat 2: ok (20min 55sec), ~21min left in run",
        );
    }

    #[test]
    fn end_projection_composition() {
        // The first repeat closes with no projection: its single
        // sample is the line just printed, not an estimate.
        let first = 21 * 60_000 + 4_000;
        let mut history = Vec::new();
        assert_eq!(
            end_projection_ms(&mut history, &RepeatRecord::new(0), first, 0, 3),
            None
        );
        assert_eq!(
            history,
            vec![first],
            "the first repeat's duration still feeds later estimates"
        );
        // Repeat 2: the mean of both finished repeats covers the one
        // repeat queued after it.
        let second = 20 * 60_000 + 55_000;
        assert_eq!(
            end_projection_ms(&mut history, &RepeatRecord::new(1), second, 1, 3),
            Some(1_259_500)
        );
        // A failed repeat's duration never enters the mean; the
        // surviving mean still covers the remaining repeat.
        let mut after_failure = vec![first];
        let failed = RepeatRecord::failed(1, "repeat timed out".to_string());
        assert_eq!(
            end_projection_ms(&mut after_failure, &failed, 2_700_000, 1, 3),
            Some(first)
        );
        // The last repeat has nothing queued after it.
        assert_eq!(
            end_projection_ms(&mut history, &RepeatRecord::new(2), 21 * 60_000, 2, 3),
            None
        );
    }

    #[test]
    fn asks_line_shape() {
        assert_eq!(asks_text(0, 3, 3, 10), "repeat 1/3: asks 3/10");
    }

    #[test]
    fn throttle_suppresses_lines_inside_the_interval() {
        let mut progress = RepeatProgress::new(1, 3, None, ProgressOut::new(Vec::new(), false));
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
