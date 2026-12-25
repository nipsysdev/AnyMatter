//! Extraction + filing drains for the headless CLI: a background std
//! thread looping the layer-1 `extraction_tick` over the store until
//! idle, then looping the `filing_tick` until idle, then one layer-0
//! pass — so a corpus smaller than the tick cadence still lands its
//! deterministic facts. Both LLMs are injected as boxed closures so
//! tests drain with fakes; the CLI injects the non-streaming
//! complete_with_messages network adapters ([`network_llm`],
//! [`network_filing_llm`]).
//!
//! Both ticks have per-claim streak logic (3 retryables on one
//! message/conversation trip a transport terminal); the runner adds a
//! coarser guard per phase so a dead endpoint cannot walk the whole
//! archive stamping transport terminals: [`TRANSPORT_STREAK_LIMIT`]
//! consecutive transport-failure outcomes (Retryable or
//! TransportTerminal) stop the drain with a fixed error code.
//!
//! PRIVACY: logs stay counts-and-codes-only. The pipeline status
//! payload may additionally name the completed work — the last
//! completed email's sender and subject with its facts, the matter
//! last filed into with the subjects it received — and carry the
//! run-long fact and filing counters, surfaced only when a local
//! driver pulls pipeline_status.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::embeddings::{embedder_source, Embedder, EmbedderSource};
use crate::mlx::priority::{extraction_may_proceed, BusyClaim};
use crate::mlx::runtime::{runtime_config, FrontDoor, Runtime};
use crate::store::embedding_sync::{
    embedding_backfill_tick, embedding_state_counts, EmbeddingTick, EMBEDDING_FAILURE_STREAK_LIMIT,
};
use crate::store::facts::extraction::{
    call_extraction_llm, extraction_claimable_count, extraction_tick, layer0_pass, TickEvents,
    TickOutcome, EXTRACTION_READ_TIMEOUT,
};
use crate::store::facts::layer1::{ExtractionInput, ExtractionTelemetry, LlmCallError, LlmOk};
use crate::store::facts::typed::{
    call_typed_facts_llm, typed_facts_tick, TypedFactsTelemetry, TypedTickOutcome,
};
use crate::store::facts::Fact;
use crate::store::filing::llm::{call_filing_llm, FilingRequest};
use crate::store::filing::tick::{
    filing_counts, filing_tick_with_budget, FilingOutcome, FILING_DEFER_BUDGET,
};
use crate::store::kb::matters::matter_name;
use crate::store::{now_unix_ms, Store};

/// Consecutive transport-failure outcomes (Retryable or
/// TransportTerminal) before a drain phase stops with the fixed
/// endpoint-unavailable error. Shared with the GUI filing backfill
/// loop, which applies the same budget.
pub(crate) const TRANSPORT_STREAK_LIMIT: u32 = 10;
/// How long a skipped tick waits while a cross-process ask holds the
/// front-door ask lock; the drain otherwise runs back-to-back, so
/// this pause is what keeps the skip from hot-looping.
const ASK_PRIORITY_SKIP_PAUSE: Duration = Duration::from_millis(200);
/// How long the filing drain rests when a tick idles but claimable
/// work remains — a deferred conversation (extraction still
/// undecided) settles as extraction terminalizes, and the drain must
/// not declare itself done while its own counts show pending.
const FILING_DEFER_PAUSE: Duration = Duration::from_millis(500);
/// How long a graceful stop waits for an in-flight tick before
/// detaching the worker.
const JOIN_GRACE: Duration = Duration::from_secs(5);
/// How often a phase's progress line may print — one line per
/// interval also bounds what a downstream 64KiB stderr ring buffer
/// must absorb.
const PROGRESS_LINE_INTERVAL: Duration = Duration::from_secs(5);
/// How often the filing drain may repeat the stall heartbeat while
/// a tick idles with claimable work left — a wedge becomes visible
/// within one interval instead of staying silent.
const FILING_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Completed items before an ETA is shown: the rate over the first
/// few items is noise, and a wrong ETA is worse than none.
const ETA_WARMUP_DONE: u64 = 5;
/// How many of the last completed email's facts the status payload
/// keeps — the newest 16, oldest to newest.
pub(crate) const EMAIL_FACTS_CAP: usize = 16;
/// How many subjects filed into the last matter the status payload
/// keeps — the newest 30, oldest to newest.
pub(crate) const MATTER_EMAILS_CAP: usize = 30;

pub(crate) type PipelineLlm =
    dyn FnMut(&ExtractionInput, Option<&str>) -> Result<LlmOk, LlmCallError> + Send + 'static;
pub(crate) type PipelineFilingLlm =
    dyn FnMut(&FilingRequest) -> Result<String, LlmCallError> + Send + 'static;

/// Filing drain counts, derived from `message_filings` plus the live
/// claimable set — no separate accumulators.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineFilingState {
    pub filed: u64,
    pub tags_only: u64,
    pub pending: u64,
    pub failed: u64,
}

/// Embeddings drain counts. `skipped_no_model` records a graceful
/// no-op (no staged e5 model) so the eval harness can SEE that the
/// semantic layer did not run — a silent skip is the failure mode
/// this field exists to prevent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineEmbeddingsState {
    pub embedded: u64,
    pub skipped_no_model: bool,
    pub elapsed_ms: u64,
}

/// Additive (typed-facts stage): counts from the typed-facts sweep.
/// JSON from builds before the stage decodes with zeros.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineTypedFactsState {
    pub stamped: u64,
    pub terminal_failed: u64,
    pub retryable: u64,
}

/// The drain phase currently running, as surfaced in
/// [`PipelineState::phase`] and the progress lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelinePhase {
    Extracting,
    Filing,
    Embedding,
}

impl PipelinePhase {
    fn as_str(self) -> &'static str {
        match self {
            PipelinePhase::Extracting => "extracting",
            PipelinePhase::Filing => "filing",
            PipelinePhase::Embedding => "embedding",
        }
    }
}

/// Progress of the current drain phase: per-run done against the
/// live denominator, the whole-phase-average rate over active time
/// (ask-priority pause windows excluded), wall-clock elapsed
/// (pauses included), and an ETA once past warm-up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineProgress {
    pub done: u64,
    pub total: u64,
    pub rate_per_sec: f64,
    /// Additive: wall-clock milliseconds since the current phase
    /// began, ask-priority pause windows included — only the rate
    /// uses active time. JSON from builds before the field decodes
    /// with 0.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Null until [`ETA_WARMUP_DONE`] items completed this phase.
    pub eta_ms: Option<u64>,
}

/// The last email whose extraction completed, as the status payload
/// names it. Present only while both fields are known; replaced each
/// time the next email's facts are written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineLastEmail {
    pub sender: String,
    pub subject: String,
}

/// One extracted fact as the status payload shows it — the four core
/// strings of a model fact row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineFact {
    pub kind: String,
    pub subject: String,
    pub predicate: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineState {
    pub running: bool,
    /// Settled messages only: extracted plus terminal_failed;
    /// retryable ticks and the in-flight tick are excluded.
    pub processed: u64,
    pub extracted: u64,
    pub terminal_failed: u64,
    pub retryable: u64,
    pub idle_done: bool,
    pub last_error: Option<String>,
    /// Additive (filing stage): counts from the filing drain. JSON
    /// from builds before the filing stage decodes with zeros.
    #[serde(default)]
    pub filing: PipelineFilingState,
    /// Additive (embeddings stage): counts from the embeddings drain.
    /// JSON from builds before the stage decodes with zeros.
    #[serde(default)]
    pub embeddings: PipelineEmbeddingsState,
    /// Additive (typed-facts stage): counts from the typed-facts
    /// sweep. JSON from builds before the stage decodes with zeros.
    #[serde(default)]
    pub typed_facts: PipelineTypedFactsState,
    /// Additive (progress batch): the drain phase currently running.
    /// JSON from builds before the batch decodes with null.
    #[serde(default)]
    pub phase: Option<PipelinePhase>,
    /// Additive (progress batch): the current phase's progress, with
    /// denominators read lazily at line/snapshot time — never per
    /// tick. Null when no phase is active.
    #[serde(default)]
    pub progress: Option<PipelineProgress>,
    /// Additive (live facts): the last email whose extraction
    /// completed, replaced at each write completion. JSON from builds
    /// before the stage decodes with null.
    #[serde(default)]
    pub last_email: Option<PipelineLastEmail>,
    /// Additive (live facts): the last completed email's facts, in
    /// write order, replaced wholesale at each write completion and
    /// capped at [`EMAIL_FACTS_CAP`]. JSON from builds before the
    /// stage decodes with an empty list.
    #[serde(default)]
    pub email_facts: Vec<PipelineFact>,
    /// Additive (live facts): total facts written so far this run,
    /// saturating. JSON from builds before the stage decodes with 0.
    #[serde(default)]
    pub facts_total: u64,
    /// Additive (live facts): the matter name resolved from the last
    /// Filed outcome whose matter still resolves, replaced per
    /// filing. JSON from builds before the stage decodes with null.
    #[serde(default)]
    pub last_matter: Option<String>,
    /// Additive (live facts): the subjects filed into the last
    /// matter, in filing order, cleared when the next filing lands in
    /// a different matter (identity by matter id, not by name),
    /// capped at [`MATTER_EMAILS_CAP`]. JSON from builds before the
    /// stage decodes with an empty list.
    #[serde(default)]
    pub matter_emails: Vec<String>,
    /// Additive (live facts): total messages filed so far this run,
    /// saturating. JSON from builds before the stage decodes with 0.
    #[serde(default)]
    pub filings_total: u64,
}

/// How a phase's live (done, remaining) pair is read from the store
/// when a progress line or snapshot is due — never per tick.
#[derive(Clone)]
enum PhaseRemaining {
    /// Claimable body-ready messages; done is the drain's per-run
    /// settled counter.
    ExtractionClaimable,
    /// Filing bookkeeping in message units (one tick settles a whole
    /// conversation): done is the decided-rows delta over the
    /// phase-start baseline, remaining the live claimable set.
    Filing { baseline_decided: u64 },
    /// Embedding bookkeeping: done is the processed delta over the
    /// phase-start baseline, remaining the live claimable rows.
    Embeddings {
        model_hash: String,
        baseline_processed: u64,
    },
}

/// The phase currently draining, shared between the worker (which
/// advances it) and snapshots (which read it lazily). Ask-priority
/// pause windows are subtracted from the clock: [`PhaseRun::
/// active_elapsed`] is the only time the rate ever divides by.
#[derive(Clone)]
struct PhaseRun {
    phase: PipelinePhase,
    started: Instant,
    /// Per-run settled items — read only by the extraction source;
    /// filing and embeddings derive done from bookkeeping deltas.
    done: u64,
    remaining: PhaseRemaining,
    /// An open ask-priority pause window (a drain loop sleeping while
    /// a cross-process ask holds the front-door lock), if any.
    pause_started: Option<Instant>,
    /// Accumulated closed pause windows.
    excluded: Duration,
}

impl PhaseRun {
    /// Open a pause window; idempotent while one is open.
    fn paused(&mut self) {
        if self.pause_started.is_none() {
            self.pause_started = Some(Instant::now());
        }
    }

    /// Close the open window into `excluded`; a no-op when none is
    /// open.
    fn resumed(&mut self) {
        if let Some(started) = self.pause_started.take() {
            self.excluded += started.elapsed();
        }
    }

    /// Wall time since the phase began, pause windows included —
    /// elapsed is real time; only the rate divides by active time.
    fn wall_elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Wall time minus pause windows. While a window is open it keeps
    /// contributing nothing, so rate and ETA hold their pre-pause
    /// values instead of decaying while an ask runs.
    fn active_elapsed(&self) -> Duration {
        let mut active = self.started.elapsed().saturating_sub(self.excluded);
        if let Some(pause_started) = self.pause_started {
            active = active.saturating_sub(pause_started.elapsed());
        }
        active
    }

    fn progress(&self, store: &Store) -> Option<PipelineProgress> {
        let (done, remaining) = self.counts(store)?;
        Some(build_progress(
            done,
            remaining,
            self.active_elapsed(),
            self.wall_elapsed(),
        ))
    }

    /// (done, remaining) right now; a failed count read is None so
    /// callers report no progress rather than a fabricated
    /// denominator.
    fn counts(&self, store: &Store) -> Option<(u64, u64)> {
        match &self.remaining {
            PhaseRemaining::ExtractionClaimable => {
                extraction_claimable_count(store).map(|remaining| (self.done, remaining))
            }
            PhaseRemaining::Filing { baseline_decided } => filing_counts(store).map(|counts| {
                (
                    (counts.filed + counts.tags_only + counts.failed)
                        .saturating_sub(*baseline_decided),
                    counts.pending,
                )
            }),
            PhaseRemaining::Embeddings {
                model_hash,
                baseline_processed,
            } => embedding_state_counts(store, model_hash).map(|counts| {
                (
                    counts.processed().saturating_sub(*baseline_processed),
                    counts.claimable,
                )
            }),
        }
    }
}

/// Whole-phase average over ACTIVE time — wall time minus ask
/// priority pause windows: rate = done ÷ active, ETA = remaining ÷
/// rate once past warm-up. During a pause rate and ETA hold (the
/// remaining work did not change); after resume there is no pause
/// scar — the denominator counts only working time. Deliberately not
/// a trailing window: a windowed rate would balloon on resume.
/// Elapsed is wall time, pauses included.
fn build_progress(done: u64, remaining: u64, active: Duration, wall: Duration) -> PipelineProgress {
    let secs = active.as_secs_f64();
    let rate = if secs > 0.0 { done as f64 / secs } else { 0.0 };
    let eta_ms = (done >= ETA_WARMUP_DONE && rate > 0.0)
        .then(|| ((remaining as f64 / rate) * 1000.0) as u64);
    PipelineProgress {
        done,
        total: done + remaining,
        rate_per_sec: rate,
        elapsed_ms: wall.as_millis() as u64,
        eta_ms,
    }
}

/// Human "~time left" rendering: seconds up to two digits, whole
/// minutes below an hour, hours with leftover minutes below a day,
/// days with leftover hours above (`~90sec left`, `~4min left`,
/// `~1hr 5min left`, `~2day left`, `~1day 3hr left`).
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

/// Rate rendering, kept in step with the eval client's own progress
/// lines (the mirror lives in anymatter_eval/src/client/runner.rs —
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

/// Elapsed clock digits, floor-to-second: `0:04` and `0:59` under a
/// minute (seconds zero-padded), `4:05` and `59:59` under an hour,
/// `1:04:05` above. Mirrored in anymatter_eval/src/client/runner.rs
/// — edit both together.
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

/// The exact stderr line for one progress sample. Pure so tests can
/// assert the text without capturing stderr.
fn progress_line_text(run: &PhaseRun, progress: &PipelineProgress) -> String {
    if let Some(eta_ms) = progress.eta_ms {
        format!(
            "[anymatter:cli] pipeline {} {}/{} ({}, {} elapsed, {})",
            run.phase.as_str(),
            progress.done,
            progress.total,
            rate_text(progress.rate_per_sec),
            clock_elapsed(progress.elapsed_ms),
            human_duration_left(eta_ms)
        )
    } else {
        format!(
            "[anymatter:cli] pipeline {} {}/{}",
            run.phase.as_str(),
            progress.done,
            progress.total
        )
    }
}

/// The exact stderr line for one filing-stall heartbeat: the
/// phase-wide pending count, elapsed clock digits, and the
/// just-deferred conversation's internal id (the count covers the
/// whole phase; the id names only the conversation this tick
/// deferred) — never message-derived text. Pure so tests can assert
/// the text without capturing stderr.
fn stall_line_text(pending_total: u64, idle_for: Duration, conversation: i64) -> String {
    format!(
        "[anymatter:cli] pipeline filing stalled: pending_total={pending_total} idle={} conversation={conversation}",
        clock_elapsed(idle_for.as_millis() as u64)
    )
}

/// Per-phase stderr progress lines plus the shared run state
/// snapshots read: at most one line per [`PROGRESS_LINE_INTERVAL`],
/// counts first, then rate, elapsed, and warm-up-gated ETA. Nothing
/// prints while idle.
/// Where a progress line goes: stderr in production, an injected
/// collector in tests. Called with the phase_run lock held; must
/// not re-enter the reporter or snapshot().
type LineSink = Box<dyn FnMut(&str) + Send>;

struct PhaseReporter {
    run: Arc<Mutex<Option<PhaseRun>>>,
    last_line: Option<Instant>,
    /// Throttle window for the filing-stall heartbeat; defaults to
    /// [`FILING_HEARTBEAT_INTERVAL`], shortened by tests.
    stall_interval: Duration,
    last_stall_line: Option<Instant>,
    sink: LineSink,
}

impl PhaseReporter {
    fn new(run: Arc<Mutex<Option<PhaseRun>>>) -> Self {
        Self {
            run,
            last_line: None,
            stall_interval: FILING_HEARTBEAT_INTERVAL,
            last_stall_line: None,
            sink: Box::new(|line| eprintln!("{line}")),
        }
    }

    /// Enter a phase: the shared run starts reporting again and the
    /// line throttle resets.
    fn begin(&mut self, phase: PipelinePhase, remaining: PhaseRemaining) {
        *self.run.lock().unwrap() = Some(PhaseRun {
            phase,
            started: Instant::now(),
            done: 0,
            remaining,
            pause_started: None,
            excluded: Duration::ZERO,
        });
        self.last_line = None;
        self.last_stall_line = None;
    }

    /// One settled extraction item: bump the per-run counter and
    /// maybe print.
    fn settled(&mut self, store: &Store) {
        self.record(store, 1);
    }

    /// A tick whose progress is bookkeeping-derived (filing,
    /// embeddings) or settled nothing (retryable): maybe print.
    fn ticked(&mut self, store: &Store) {
        self.record(store, 0);
    }

    /// Leave the phase: snapshots stop reporting progress. Runs at
    /// every phase boundary — post-extraction before filing begins,
    /// post-filing before embeddings resolution, post-embeddings
    /// before the layer-0 pass — and on every drain exit path.
    fn end(&mut self) {
        *self.run.lock().unwrap() = None;
    }

    /// A drain loop is sleep-waiting on ask priority: open a pause
    /// window so the phase's rate and ETA hold steady instead of
    /// decaying with the wall clock.
    fn paused(&mut self) {
        if let Some(run) = self.run.lock().unwrap().as_mut() {
            run.paused();
        }
    }

    /// Ask priority released: close the pause window.
    fn resumed(&mut self) {
        if let Some(run) = self.run.lock().unwrap().as_mut() {
            run.resumed();
        }
    }

    fn record(&mut self, store: &Store, settled: u64) {
        let due = self.line_due(Instant::now());
        let mut guard = self.run.lock().unwrap();
        let Some(run) = guard.as_mut() else {
            return;
        };
        run.done += settled;
        if !due {
            return;
        }
        // A failed denominator read skips the line entirely — no
        // fabricated "N/0" totals.
        if let Some(progress) = run.progress(store) {
            (self.sink)(&progress_line_text(run, &progress));
        }
    }

    /// True at most once per [`PROGRESS_LINE_INTERVAL`]; a phase's
    /// first line prints on its first recorded event.
    fn line_due(&mut self, now: Instant) -> bool {
        if self
            .last_line
            .is_some_and(|last| now.duration_since(last) < PROGRESS_LINE_INTERVAL)
        {
            return false;
        }
        self.last_line = Some(now);
        true
    }

    /// A filing tick idled with claimable work left: maybe print the
    /// stall heartbeat naming the wedged conversation. The throttle
    /// is its own clock, separate from the progress lines.
    fn stalled(&mut self, pending: u64, idle_for: Duration, conversation: i64) {
        let now = Instant::now();
        if self
            .last_stall_line
            .is_some_and(|last| now.duration_since(last) < self.stall_interval)
        {
            return;
        }
        self.last_stall_line = Some(now);
        (self.sink)(&stall_line_text(pending, idle_for, conversation));
    }
}

/// How the drain obtains its embedder: tests inject one (the fake);
/// the CLI resolves from the env contract inside the worker thread,
/// so nothing model-shaped crosses a thread boundary.
pub(crate) enum EmbedderPlan {
    /// Test seam only — the lib itself never injects.
    #[allow(dead_code)]
    Injected(Box<dyn Embedder + Send>),
    EnvResolved,
}

pub struct PipelineRunner {
    store: Arc<Store>,
    state: Arc<Mutex<PipelineState>>,
    phase_run: Arc<Mutex<Option<PhaseRun>>>,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PipelineRunner {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            state: Arc::new(Mutex::new(PipelineState::default())),
            phase_run: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }

    /// Start a drain run. Counts reset per run; a still-live worker
    /// from a previous run rejects the call. All three LLMs and the
    /// embedder are injected so tests drain with fakes. `ask_door`
    /// wires the cross-process ask lock: Some(door) makes each tick
    /// pause while any ask holds the door's lock, None runs
    /// lock-free (tests; external endpoints).
    pub(crate) fn start(
        &self,
        model_id: Option<String>,
        llm: Box<PipelineLlm>,
        typed_llm: Box<PipelineLlm>,
        filing_llm: Box<PipelineFilingLlm>,
        embedder: EmbedderPlan,
        ask_door: Option<FrontDoor>,
    ) -> Result<(), &'static str> {
        // Shutdown holds this lock for up to JOIN_GRACE; a start racing
        // EOF teardown waits out the grace and then dies with the
        // process — the client has already closed stdin, so no response
        // is owed.
        let mut worker = self.worker.lock().unwrap();
        if worker.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return Err("pipeline already running");
        }
        *self.state.lock().unwrap() = PipelineState {
            running: true,
            ..PipelineState::default()
        };
        self.stop.store(false, Ordering::Release);
        let store = self.store.clone();
        let state = self.state.clone();
        let phase_run = self.phase_run.clone();
        let stop = self.stop.clone();
        *worker = Some(thread::spawn(move || {
            drain(
                store, state, phase_run, stop, model_id, llm, typed_llm, filing_llm, embedder,
                ask_door,
            )
        }));
        Ok(())
    }

    /// Start a drain run against the real model endpoint: builds the
    /// non-streaming complete_with_messages network LLMs (extraction +
    /// typed facts + filing) and resolves the embedder from the env
    /// contract, then defers to [`start`]. This is the CLI-facing
    /// entry point.
    pub fn start_network(&self, base_url: &str, model: &str) -> Result<(), &'static str> {
        // The ask lock only coordinates consumers of a shared sidecar;
        // an external endpoint is someone else's server and runs
        // lock-free.
        let ask_door =
            (!matches!(runtime_config(), Runtime::External { .. })).then(FrontDoor::from_env);
        self.start(
            Some(model.to_string()),
            network_llm(base_url.to_string(), model.to_string()),
            network_typed_llm(base_url.to_string(), model.to_string()),
            network_filing_llm(base_url.to_string(), model.to_string()),
            EmbedderPlan::EnvResolved,
            ask_door,
        )
    }

    /// Signal stop, then join with [`JOIN_GRACE`]. On timeout the
    /// worker is deliberately left detached — the CLI is exiting, and
    /// process teardown kills it.
    pub fn stop_and_join(&self) {
        self.stop_and_join_within(JOIN_GRACE);
    }

    pub(crate) fn stop_and_join_within(&self, grace: Duration) {
        self.stop.store(true, Ordering::Release);
        let Some(handle) = self.worker.lock().unwrap().take() else {
            return;
        };
        let (joined, waiter) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            let _ = handle.join();
            let _ = joined.send(());
        });
        if waiter.recv_timeout(grace).is_err() {
            // SAFETY: the detached worker dies with the process at CLI
            // exit; the store's transactions keep its in-flight tick
            // atomic, so detachment cannot corrupt state.
            eprintln!("[anymatter:cli] pipeline join timed out");
        }
    }

    pub fn snapshot(&self) -> PipelineState {
        let mut state = self.state.lock().unwrap().clone();
        // Denominators are read lazily here (never per tick) so the
        // doc reports the phase's live progress at snapshot time; a
        // failed read reports progress null, not a 0-total object.
        if state.running {
            let run = self.phase_run.lock().unwrap().clone();
            if let Some(run) = run {
                state.phase = Some(run.phase);
                state.progress = run.progress(&self.store);
            }
        }
        state
    }
}

/// The drain's tick listener: mirrors the completed work into the
/// shared state as it happens. The claim is buffered so the write
/// completion can name the email it belongs to — the header only ever
/// names a completed email, never the one still in flight — and each
/// write replaces the lens: that email's identity and its facts,
/// wholesale. A claim missing its sender or subject replaces the
/// buffer with nothing, so a write can never stamp the previous
/// email's identity beside another email's facts; a blank string is
/// as good as missing.
struct LiveFacts<'a> {
    state: &'a Mutex<PipelineState>,
    claimed: Option<PipelineLastEmail>,
}

impl TickEvents for LiveFacts<'_> {
    fn claimed(&mut self, input: &ExtractionInput) {
        self.claimed = match (&input.sender, &input.subject) {
            (Some(sender), Some(subject))
                if !sender.trim().is_empty() && !subject.trim().is_empty() =>
            {
                Some(PipelineLastEmail {
                    sender: sender.clone(),
                    subject: subject.clone(),
                })
            }
            _ => None,
        };
    }

    fn written(&mut self, facts: &[Fact]) {
        let mut g = self.state.lock().unwrap();
        g.facts_total = g.facts_total.saturating_add(facts.len() as u64);
        let Some(email) = self.claimed.take() else {
            return;
        };
        g.last_email = Some(email);
        g.email_facts = facts
            .iter()
            .map(|fact| PipelineFact {
                kind: fact.kind.clone(),
                subject: fact.subject.clone(),
                predicate: fact.predicate.clone(),
                value: fact.value.clone(),
            })
            .collect();
        let overflow = g.email_facts.len().saturating_sub(EMAIL_FACTS_CAP);
        g.email_facts.drain(..overflow);
    }
}

/// The drain loop: extraction until idle, then filing until idle,
/// then the embeddings drain, then the layer-0 pass. Divergences
/// from the GUI loops: no in-process yield guard (GUI asks cannot
/// preempt the drain), no inter-tick pacing except the pause while a
/// cross-process ask holds the front-door ask lock, a fresh
/// transport-streak budget per phase, and the combined idle flag
/// landing only after every post-filing phase completed.
#[allow(clippy::too_many_arguments)]
fn drain(
    store: Arc<Store>,
    state: Arc<Mutex<PipelineState>>,
    phase_run: Arc<Mutex<Option<PhaseRun>>>,
    stop: Arc<AtomicBool>,
    model_id: Option<String>,
    mut llm: Box<PipelineLlm>,
    mut typed_llm: Box<PipelineLlm>,
    mut filing_llm: Box<PipelineFilingLlm>,
    embedder: EmbedderPlan,
    ask_door: Option<FrontDoor>,
) {
    let mut telemetry = ExtractionTelemetry::default();
    let mut report = PhaseReporter::new(phase_run);
    let mut events = LiveFacts {
        state: &state,
        claimed: None,
    };
    'drain: {
        let mut transport_streak = 0u32;
        report.begin(
            PipelinePhase::Extracting,
            PhaseRemaining::ExtractionClaimable,
        );
        'extraction: while !stop.load(Ordering::Acquire) {
            if ask_priority_blocks(ask_door.as_ref()) {
                report.paused();
                thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
                continue;
            }
            let _busy = if let Some(door) = ask_door.as_ref() {
                match BusyClaim::try_claim(door) {
                    Some(claim) => Some(claim),
                    None => {
                        // Another background call holds the model —
                        // retry shortly.
                        thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
                        continue 'extraction;
                    }
                }
            } else {
                None
            };
            // Re-check the ask guards inside the claim so an ask that
            // took the door mid-claim never races the server slot.
            if ask_priority_blocks(ask_door.as_ref()) {
                drop(_busy);
                report.paused();
                thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
                continue;
            }
            report.resumed();
            // SAFETY: a panic anywhere in one tick must not kill this
            // thread — nothing was committed, so the next tick re-claims
            // the same message (same containment contract as the app's
            // extraction loop).
            let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                extraction_tick(
                    &store,
                    model_id.as_deref(),
                    &mut llm,
                    &mut telemetry,
                    now_unix_ms(),
                    &mut events,
                )
            }));
            let outcome = match tick {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => {
                    finish(&state, Some("pipeline store error"));
                    break 'drain;
                }
                Err(_) => {
                    finish(&state, Some("pipeline panic"));
                    break 'drain;
                }
            };
            let mut g = state.lock().unwrap();
            match outcome {
                TickOutcome::Extracted => {
                    g.extracted += 1;
                    transport_streak = 0;
                }
                TickOutcome::TerminalLength | TickOutcome::TerminalParse => {
                    g.terminal_failed += 1;
                    transport_streak = 0;
                }
                TickOutcome::TransportTerminal => {
                    g.terminal_failed += 1;
                    transport_streak += 1;
                }
                TickOutcome::Retryable => {
                    g.retryable += 1;
                    transport_streak += 1;
                }
                TickOutcome::Idle => {
                    drop(g);
                    break 'extraction;
                }
            }
            g.processed = g.extracted + g.terminal_failed;
            if transport_streak >= TRANSPORT_STREAK_LIMIT {
                g.last_error = Some("pipeline endpoint unavailable".to_string());
                g.running = false;
                break 'drain;
            }
            drop(g);
            if matches!(outcome, TickOutcome::Retryable) {
                report.ticked(&store);
            } else {
                report.settled(&store);
            }
        }
        // Extraction is over on every loop exit (idle, stop): a
        // snapshot in the handoff window before filing begins must
        // not report a stale extracting phase while running stays
        // true. The last-completed lens stays standing — the reading
        // surfaces phase-gate what they show.
        report.end();
        let filing_ok = drain_filing(
            &store,
            &state,
            &stop,
            model_id.as_deref(),
            &mut filing_llm,
            embedder,
            ask_door.as_ref(),
            &mut report,
            FILING_DEFER_BUDGET,
        );
        // Filing's phase work is over on every exit (idle, stop,
        // streak, error): the typed sweep and embeddings drain are
        // neither extraction nor filing work. The last-filed lens
        // stays standing for the same phase-gate reason.
        if filing_ok && !stop.load(Ordering::Acquire) {
            // The typed-facts sweep runs after filing so the entity
            // book already resolves senders: the claim predicate
            // requires a booked sender. It must also complete before
            // idle_done — that flip is what tells polling clients
            // the store is settled.
            if !drain_typed_facts(
                &store,
                &state,
                &stop,
                model_id.as_deref(),
                &mut typed_llm,
                ask_door.as_ref(),
            ) {
                break 'drain;
            }
            let mut g = state.lock().unwrap();
            g.idle_done = true;
            drop(g);
        }
        finish(&state, None);
    }
    report.end();
    // Counts only — safe under the PII rule.
    eprintln!("[anymatter:cli] pipeline telemetry ({})", telemetry.line());
}

/// The cross-process skip check for one tick's model work: an ask in
/// flight in any process means this tick pauses.
fn ask_priority_blocks(ask_door: Option<&FrontDoor>) -> bool {
    match ask_door {
        Some(door) => !extraction_may_proceed(door),
        None => false,
    }
}

/// The typed-facts sweep: one message per tick until idle, under the
/// extraction phase's guards (cross-process ask lock, busy claim,
/// per-tick panic containment) and its own transport-streak budget.
/// Returns false when the drain must stop (streak tripped, store
/// error, panic) — state carries the fixed error code.
fn drain_typed_facts(
    store: &Store,
    state: &Arc<Mutex<PipelineState>>,
    stop: &AtomicBool,
    model_id: Option<&str>,
    typed_llm: &mut Box<PipelineLlm>,
    ask_door: Option<&FrontDoor>,
) -> bool {
    let mut telemetry = TypedFactsTelemetry::default();
    let mut transport_streak = 0u32;
    // The typed claim predicate needs senders in the entity book,
    // which in a single CLI session is never built otherwise (the
    // KB projection rebuilds on mail rebuild and at store-open heal,
    // both before the corpus import). Reproject once — idempotent,
    // no model cost — so the sweep sees the mail it is about to read.
    let _ = store.with_conn(|conn| {
        crate::store::kb::rebuild_kb(conn, now_unix_ms()).inspect_err(|_| {
            eprintln!("[anymatter:cli] typed facts kb reproject failed");
        })
    });
    while !stop.load(Ordering::Acquire) {
        if ask_priority_blocks(ask_door) {
            thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
            continue;
        }
        let _busy = if let Some(door) = ask_door {
            match BusyClaim::try_claim(door) {
                Some(claim) => Some(claim),
                None => {
                    thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
                    continue;
                }
            }
        } else {
            None
        };
        // Re-check the ask guards inside the claim so a just-arrived
        // ask never races the server slot against this tick.
        if ask_priority_blocks(ask_door) {
            drop(_busy);
            thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
            continue;
        }
        // SAFETY: same per-tick containment contract — a panicked tick
        // committed nothing and the next tick re-claims the same
        // message.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            typed_facts_tick(
                store,
                model_id,
                &mut **typed_llm,
                &mut telemetry,
                now_unix_ms(),
            )
        }));
        let outcome = match tick {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => {
                finish(state, Some("pipeline store error"));
                return false;
            }
            Err(_) => {
                finish(state, Some("pipeline panic"));
                return false;
            }
        };
        {
            let mut g = state.lock().unwrap();
            match outcome {
                TypedTickOutcome::Stamped => {
                    g.typed_facts.stamped += 1;
                    transport_streak = 0;
                }
                TypedTickOutcome::TerminalLength | TypedTickOutcome::TerminalParse => {
                    g.typed_facts.terminal_failed += 1;
                    transport_streak = 0;
                }
                TypedTickOutcome::TransportTerminal => {
                    g.typed_facts.terminal_failed += 1;
                    transport_streak += 1;
                }
                TypedTickOutcome::Retryable => {
                    g.typed_facts.retryable += 1;
                    transport_streak += 1;
                }
                TypedTickOutcome::Idle => break,
            }
            if transport_streak >= TRANSPORT_STREAK_LIMIT {
                g.last_error = Some("pipeline endpoint unavailable".to_string());
                g.running = false;
                drop(g);
                eprintln!(
                    "[anymatter:cli] typed facts telemetry ({})",
                    telemetry.line()
                );
                return false;
            }
        }
    }
    // Counts only — safe under the PII rule. A drain that claimed
    // nothing prints no telemetry line; the transport-trip line above
    // stays unconditional.
    if telemetry != TypedFactsTelemetry::default() {
        eprintln!(
            "[anymatter:cli] typed facts telemetry ({})",
            telemetry.line()
        );
    }
    true
}

/// Phase two: the filing drain. Filing prefers settled bodies, so it
/// runs after extraction reaches idle; its own idle hands off to the
/// embeddings drain and the layer-0 pass, and only then lands the
/// combined idle flag. `defer_budget` injects the tick's defer budget
/// — the production path passes [`FILING_DEFER_BUDGET`], tests shrink
/// it.
#[allow(clippy::too_many_arguments)]
fn drain_filing(
    store: &Store,
    state: &Arc<Mutex<PipelineState>>,
    stop: &AtomicBool,
    model_id: Option<&str>,
    filing_llm: &mut Box<PipelineFilingLlm>,
    embedder: EmbedderPlan,
    ask_door: Option<&FrontDoor>,
    report: &mut PhaseReporter,
    defer_budget: Duration,
) -> bool {
    refresh_filing_counts(store, state);
    let baseline_decided = {
        let g = state.lock().unwrap();
        g.filing.filed + g.filing.failed
    };
    report.begin(
        PipelinePhase::Filing,
        PhaseRemaining::Filing { baseline_decided },
    );
    let mut transport_streak = 0u32;
    // The lens's matter identity for this drain run: the Filed
    // outcome's matter id, so same-titled matters stay distinct.
    let mut lens_matter: Option<i64> = None;
    // Filing rows written at or after this instant are this run's
    // filings; older rows belong to earlier runs over the same store.
    let run_started_ms = now_unix_ms();
    // When the wedge clock started: the first deferred tick with
    // claimable work left, cleared by any tick that decides or
    // progresses.
    let mut idle_since: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) {
        if ask_priority_blocks(ask_door) {
            report.paused();
            thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
            continue;
        }
        let _busy = if let Some(door) = ask_door.as_ref() {
            match BusyClaim::try_claim(door) {
                Some(claim) => Some(claim),
                None => {
                    // Another background call holds the model — retry
                    // shortly.
                    thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
                    continue;
                }
            }
        } else {
            None
        };
        // Re-check inside the claim so a just-arrived ask never races
        // the server slot against this filing tick.
        if ask_priority_blocks(ask_door) {
            drop(_busy);
            report.paused();
            thread::sleep(ASK_PRIORITY_SKIP_PAUSE);
            continue;
        }
        report.resumed();
        // SAFETY: same per-tick containment contract — a panicked tick
        // committed nothing and the next tick re-claims the same
        // conversation.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            filing_tick_with_budget(
                store,
                model_id,
                filing_llm,
                &|| false,
                now_unix_ms(),
                defer_budget,
            )
        }));
        let outcome = match tick {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => {
                finish(state, Some("pipeline store error"));
                return false;
            }
            Err(_) => {
                finish(state, Some("pipeline panic"));
                return false;
            }
        };
        if let FilingOutcome::Filed {
            matter_id,
            conversation_id,
            ..
        } = outcome
        {
            let name = store
                .with_conn(|conn| matter_name(conn, matter_id))
                .and_then(Result::ok)
                .flatten();
            let landed = store.with_conn(|conn| {
                filed_conversation(conn, matter_id, conversation_id, run_started_ms)
            });
            let mut g = state.lock().unwrap();
            apply_filed_outcome(
                &mut g,
                &mut lens_matter,
                matter_id,
                name,
                landed.and_then(|landed| landed.ok()),
            );
        }
        match outcome {
            FilingOutcome::Filed { .. }
            | FilingOutcome::TagsOnly { .. }
            | FilingOutcome::TerminalLength
            | FilingOutcome::TerminalParse
            // A defer-budget stamp is decisive: the stamped members
            // left the claimable set, so it counts as progress —
            // never toward a transport abort.
            | FilingOutcome::DeferTerminal => transport_streak = 0,
            FilingOutcome::TransportTerminal | FilingOutcome::Retryable => transport_streak += 1,
            FilingOutcome::Idle { deferred } => {
                // Idle covers "nothing claimable" AND "claimable but
                // deferred": the drain is done only when no claimable
                // work remains. A deferred conversation sleeps here
                // and is re-claimed once extraction settles it.
                if let Some(counts) = filing_counts(store) {
                    if counts.pending > 0 {
                        // The wedged conversation names itself in the
                        // throttled heartbeat; the clock keeps running
                        // through ask pauses by design.
                        if let Some(conversation) = deferred {
                            let since = idle_since.get_or_insert_with(Instant::now);
                            report.stalled(counts.pending, since.elapsed(), conversation);
                        }
                        thread::sleep(FILING_DEFER_PAUSE);
                        continue;
                    }
                }
                refresh_filing_counts(store, state);
                let filing = state.lock().unwrap().filing.clone();
                eprintln!(
                    "[anymatter:cli] filing drained (filed={} tags_only={} pending={} failed={})",
                    filing.filed, filing.tags_only, filing.pending, filing.failed
                );
                // Filing's phase work is over: embeddings resolution
                // (which may load a model) and the layer-0 pass run
                // phase-less until the embeddings phase begins.
                report.end();
                let embeddings_ok = drain_embeddings(store, state, stop, embedder, report);
                if !embeddings_ok {
                    return false;
                }
                run_layer0_at_drain_end(store);
                // The typed sweep in the caller runs before the
                // pipeline may report idle: a client that polls
                // running=false here would snapshot labels and tear
                // down while the sweep is still storing facts.
                refresh_filing_counts(store, state);
                return true;
            }
        }
        // Any non-defer tick ended the wedge: the next defer starts
        // its clock fresh.
        idle_since = None;
        refresh_filing_counts(store, state);
        if transport_streak >= TRANSPORT_STREAK_LIMIT {
            let mut g = state.lock().unwrap();
            g.last_error = Some("pipeline endpoint unavailable".to_string());
            g.running = false;
            return false;
        }
        report.ticked(store);
    }
    false
}

fn refresh_filing_counts(store: &Store, state: &Arc<Mutex<PipelineState>>) {
    if let Some(counts) = filing_counts(store) {
        state.lock().unwrap().filing = PipelineFilingState {
            filed: counts.filed,
            tags_only: counts.tags_only,
            pending: counts.pending,
            failed: counts.failed,
        };
    }
}

/// Phase three: the embeddings drain. Pure CPU, no LLM endpoint —
/// sweeps embedding ticks to quiescence after filing idles. No
/// ask-priority branch here: the embedder never touches the
/// front-door lock, so there is no pause window to mark. No staged
/// model (env contract) records skipped_no_model and still counts as
/// success; failed embeds write nothing and stay claimable, so Idle
/// only ends the phase once the claimable set is actually drained,
/// and a persistently failing embedder (or a dims mismatch the
/// embedder cannot produce) stops the drain with a fixed code instead
/// of walking it forever. Returns false when the drain must not
/// report idle (stop requested or a fatal error already recorded).
fn drain_embeddings(
    store: &Store,
    state: &Arc<Mutex<PipelineState>>,
    stop: &AtomicBool,
    plan: EmbedderPlan,
    report: &mut PhaseReporter,
) -> bool {
    let started = Instant::now();
    let mut embedder: Box<dyn Embedder> = match plan {
        EmbedderPlan::Injected(embedder) => embedder,
        EmbedderPlan::EnvResolved => match embedder_source(None, None) {
            EmbedderSource::Available(embedder) => embedder,
            EmbedderSource::Unavailable => {
                eprintln!("[anymatter:cli] embeddings skipped (code=no-model)");
                let mut g = state.lock().unwrap();
                g.embeddings.skipped_no_model = true;
                g.embeddings.elapsed_ms = elapsed_ms(&started);
                return true;
            }
        },
    };
    let model_hash = embedder.model_hash().to_string();
    let baseline_processed = embedding_state_counts(store, &model_hash)
        .map(|counts| counts.processed())
        .unwrap_or(0);
    report.begin(
        PipelinePhase::Embedding,
        PhaseRemaining::Embeddings {
            model_hash: model_hash.clone(),
            baseline_processed,
        },
    );
    let mut failure_streak = 0u32;
    while !stop.load(Ordering::Acquire) {
        // SAFETY: same per-tick containment contract — a panicked tick
        // committed nothing and the next tick re-claims the batch.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            embedding_backfill_tick(store, embedder.as_mut(), now_unix_ms())
        }));
        match tick {
            Ok(Ok(EmbeddingTick::Idle)) => {
                // A rotation tick idles with claimable work still
                // waiting above the cursor (failed rows retry later);
                // only a drained claimable set ends the phase.
                let drained = embedding_state_counts(store, &model_hash)
                    .map(|counts| counts.claimable == 0)
                    .unwrap_or(true);
                if drained {
                    break;
                }
            }
            Ok(Ok(EmbeddingTick::DimsMismatch)) => {
                eprintln!("[anymatter:cli] embeddings drain stopped (code=dims-mismatch)");
                finish(state, Some("pipeline embedder dims mismatch"));
                return false;
            }
            Ok(Ok(EmbeddingTick::Ran)) => {
                failure_streak = 0;
                report.ticked(store);
            }
            Ok(Ok(EmbeddingTick::Failed)) => {
                failure_streak += 1;
                if failure_streak >= EMBEDDING_FAILURE_STREAK_LIMIT {
                    eprintln!("[anymatter:cli] embeddings drain stopped (code=embed-failed)");
                    finish(state, Some("pipeline embedder failed"));
                    return false;
                }
            }
            Ok(Err(_)) => {
                finish(state, Some("pipeline store error"));
                return false;
            }
            Err(_) => {
                finish(state, Some("pipeline panic"));
                return false;
            }
        }
    }
    // The embeddings phase ended (drained or stopped): the final
    // bookkeeping, the layer-0 pass, and the idle landing run
    // phase-less while running stays true.
    report.end();
    let embedded = embedding_state_counts(store, &model_hash)
        .map(|counts| counts.embedded)
        .unwrap_or(0);
    {
        let mut g = state.lock().unwrap();
        g.embeddings.embedded = embedded;
        g.embeddings.elapsed_ms = elapsed_ms(&started);
    }
    if stop.load(Ordering::Acquire) {
        return false;
    }
    eprintln!(
        "[anymatter:cli] embeddings drained (embedded={} ms={})",
        embedded,
        elapsed_ms(&started)
    );
    true
}

fn elapsed_ms(started: &Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Join one filed email's subject to the last matter's bounded list,
/// oldest to newest, keeping only the newest [`MATTER_EMAILS_CAP`].
fn push_matter_email(state: &mut PipelineState, subject: String) {
    state.matter_emails.push(subject);
    let overflow = state.matter_emails.len().saturating_sub(MATTER_EMAILS_CAP);
    state.matter_emails.drain(..overflow);
}

/// One Filed outcome's lens update. The lens is one MATTER wide —
/// its identity is the Filed outcome's matter id and the name is
/// display only, so two matters that share a title still swap the
/// list. A filing whose matter name fails to resolve still counts its
/// rows but never contributes subjects: they would land beside the
/// previous matter's list.
fn apply_filed_outcome(
    state: &mut PipelineState,
    lens_matter: &mut Option<i64>,
    matter_id: i64,
    name: Option<String>,
    landed: Option<(u64, Vec<String>)>,
) {
    let resolved = name.is_some();
    if resolved {
        if *lens_matter != Some(matter_id) {
            state.matter_emails.clear();
        }
        *lens_matter = Some(matter_id);
        state.last_matter = name;
    }
    if let Some((filed, subjects)) = landed {
        state.filings_total = state.filings_total.saturating_add(filed);
        if resolved {
            for subject in subjects {
                push_matter_email(state, subject);
            }
        }
    }
}

/// The subjects — and filed-row count, this run's rows only — of the
/// conversation a Filed tick just landed in the matter: exactly this
/// conversation's members whose filing row reads filed for exactly
/// this matter at or after `run_started_ms`. Subject order follows
/// the message ids the claim collected, the conversation's read
/// order. The conversation key mirrors the filing claim's own key,
/// so singleton (unthreaded) messages match their synthetic negative
/// id.
fn filed_conversation(
    conn: &rusqlite::Connection,
    matter_id: i64,
    conversation_id: i64,
    run_started_ms: u64,
) -> rusqlite::Result<(u64, Vec<String>)> {
    let sql = "SELECT m.subject \
                  FROM messages m \
                  JOIN message_filings f ON f.message_id = m.message_id \
                 WHERE f.state = 'filed' \
                   AND f.matter_id = ?1 \
                   AND f.updated_ms >= ?3 \
                   AND CASE WHEN m.conversation_id IS NULL OR m.conversation_id <= 0 \
                            THEN -ABS(m.message_id) ELSE m.conversation_id END = ?2 \
                 ORDER BY m.message_id";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(
        rusqlite::params![matter_id, conversation_id, run_started_ms as i64],
        |row| row.get::<_, Option<String>>(0),
    )?;
    let mut filed = 0u64;
    let mut subjects = Vec::new();
    for row in rows {
        let subject: Option<String> = row?;
        filed += 1;
        if let Some(subject) = subject.filter(|subject| !subject.trim().is_empty()) {
            subjects.push(subject);
        }
    }
    Ok((filed, subjects))
}

fn finish(state: &Arc<Mutex<PipelineState>>, error: Option<&str>) {
    let mut g = state.lock().unwrap();
    if let Some(code) = error {
        g.last_error = Some(code.to_string());
    }
    g.running = false;
}

/// The drain's single combined idle is the deterministic layer-0
/// moment: a corpus smaller than the tick cadence would otherwise
/// never see a pass. Count-only log; failures collapse to a fixed
/// code.
fn run_layer0_at_drain_end(store: &Store) {
    // SAFETY: layer0 is idempotent, so a panic here only skips the
    // final pass — the same per-tick containment contract.
    let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        layer0_pass(store, now_unix_ms())
    }));
    match pass {
        Ok(Some(counts)) => eprintln!(
            "[anymatter:cli] drain layer0 facts (addresses={} contacts={} identity={})",
            counts.addresses_examined, counts.contact_facts, counts.own_identity_facts
        ),
        _ => eprintln!("[anymatter:cli] drain layer0 failed"),
    }
}

/// The real LLM adapters over `call_extraction_llm` /
/// `call_filing_llm`, with the extraction agent's timeouts. Owned
/// agent + endpoint so each box is Send + 'static.
pub(crate) fn network_llm(base_url: String, model: String) -> Box<PipelineLlm> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    Box::new(move |input, retry| call_extraction_llm(&agent, &base_url, &model, input, retry))
}

pub(crate) fn network_filing_llm(base_url: String, model: String) -> Box<PipelineFilingLlm> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    Box::new(move |request| call_filing_llm(&agent, &base_url, &model, request))
}

pub(crate) fn network_typed_llm(base_url: String, model: String) -> Box<PipelineLlm> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    Box::new(move |input, retry| call_typed_facts_llm(&agent, &base_url, &model, input, retry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::{crafted, llm_ok, ready_row};
    use std::time::Instant;

    const GOOD_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
    const FILING_CREATE: &str = r#"{"action":"create","title":"Filed matter","observations":[]}"#;

    fn crafted_arc(tag: &str) -> (Arc<Store>, std::path::PathBuf) {
        let (store, dir) = crafted(tag);
        (Arc::new(store), dir)
    }

    fn filing_fake() -> Box<PipelineFilingLlm> {
        Box::new(|_| Ok(FILING_CREATE.to_string()))
    }

    fn file_into_matter(matter_id: i64) -> Box<PipelineFilingLlm> {
        Box::new(move |_| {
            Ok(format!(
                r#"{{"action":"file","matter_id":{matter_id},"observations":[]}}"#
            ))
        })
    }

    /// The drain reprojections the entity book at sweep start, so
    /// every crafted-store sender resolves and the typed sweep claims
    /// each message. Tests that don't drive typed facts answer with
    /// an empty candidate list — the model finding nothing to type.
    fn typed_idle_fake() -> Box<PipelineLlm> {
        Box::new(|_, _: Option<&str>| -> Result<LlmOk, LlmCallError> { Ok(llm_ok("[]")) })
    }

    fn injected_fake() -> EmbedderPlan {
        use crate::embeddings::FakeEmbedder;
        EmbedderPlan::Injected(Box::new(FakeEmbedder::new()))
    }

    fn wait_until_done(runner: &PipelineRunner) -> PipelineState {
        let deadline = std::time::SystemTime::now() + Duration::from_secs(5);
        loop {
            let state = runner.snapshot();
            if !state.running {
                return state;
            }
            if std::time::SystemTime::now() > deadline {
                panic!("pipeline did not finish within 5s: {state:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn drain_extracts_all_messages_then_goes_idle() {
        let (store, dir) = crafted_arc("pipeline-idle");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.extracted, 2);
        assert_eq!(state.terminal_failed, 0);
        assert_eq!(state.processed, 2);
        assert_eq!(state.retryable, 0);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The sweep only sees senders the entity book has, and nothing
    /// in a single CLI session builds that book (the KB projection
    /// rebuilds on mail rebuild and store-open heal, both outside the
    /// drain). The drain therefore reprojections once before its
    /// first claim — a deadline candidate against a book-less store
    /// still lands its typed fact.
    #[test]
    fn drain_typedsweep_reprojects_the_entity_book_and_lands_facts() {
        let (store, dir) = crafted_arc("pipeline-typed-book");
        ready_row(
            &store,
            1,
            101,
            "Hello,\n\nThe annual-report draft will be delivered by 8 May 2026.\n\nBye",
        );
        let deadline_json = "[{\"kind\":\"deadline\",\"subject\":\"annual-report\",\"predicate\":\"delivery-date\",\"span\":\"The annual-report draft will be delivered by 8 May 2026.\",\"value_text\":\"8 May 2026\"}]";
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                Box::new(|_, _: Option<&str>| -> Result<LlmOk, LlmCallError> {
                    Ok(llm_ok(deadline_json))
                }),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        let typed: Vec<(String, Option<String>)> = store
            .with_conn(|conn| {
                let mut stmt =
                    conn.prepare("SELECT kind, value_date FROM facts WHERE kind = 'deadline'")?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            typed,
            vec![("deadline".to_string(), Some("2026-05-08".to_string()))],
            "the deadline candidate must land with its typed ISO date"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pipeline may not report idle (running=false) while the
    /// typed sweep is still working: a polling client snapshots
    /// labels and tears down at that flip, so the sweep's facts would
    /// never be visible to it.
    #[test]
    fn pipeline_stays_running_through_the_typed_sweep() {
        use std::sync::mpsc;
        let (store, dir) = crafted_arc("pipeline-typed-running");
        ready_row(&store, 1, 101, "Hello,\n\nNothing factual here.\n\nBye");
        let (sweep_seen_tx, sweep_seen_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen_in_fake = seen.clone();
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                Box::new(move |_, _: Option<&str>| -> Result<LlmOk, LlmCallError> {
                    if !*seen_in_fake.lock().unwrap() {
                        *seen_in_fake.lock().unwrap() = true;
                        let _ = sweep_seen_tx.send(());
                        // Hold the sweep open until the main thread has
                        // asserted on the status.
                        let _ = release_rx.recv();
                    }
                    Ok(llm_ok("[]"))
                }),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        sweep_seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the typed sweep must claim the message");
        let state = runner.snapshot();
        assert!(
            state.running,
            "running must stay true while the typed sweep holds the message"
        );
        assert!(!state.idle_done);
        let _ = release_tx.send(());
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The lens is write-completion shaped: while the model call
    /// runs, no header stands (the claim alone changes nothing), and
    /// once the write commits the header names that email with its
    /// facts beside it — and both survive the run's end.
    #[test]
    fn write_completion_names_the_email_and_swaps_the_facts() {
        use std::sync::mpsc;
        let (store, dir) = crafted_arc("pipeline-last-email");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        let (claimed_tx, claimed_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(move |_, _| -> Result<LlmOk, LlmCallError> {
                    let _ = claimed_tx.send(());
                    let _ = release_rx.recv();
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        claimed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("extraction claimed the message");
        let state = runner.snapshot();
        assert_eq!(
            state.last_email, None,
            "the claim alone must not stand the header up"
        );
        assert!(state.email_facts.is_empty());
        assert_eq!(state.facts_total, 0);
        let _ = release_tx.send(());
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(
            state.last_email,
            Some(PipelineLastEmail {
                sender: "someone@example.test".to_string(),
                subject: "A subject".to_string(),
            })
        );
        let mut facts = state
            .email_facts
            .iter()
            .map(|fact| (fact.kind.as_str(), fact.predicate.as_str()))
            .collect::<Vec<_>>();
        facts.sort();
        assert_eq!(
            facts,
            vec![
                ("message_meta", "language"),
                ("message_meta", "sender_class"),
            ]
        );
        assert_eq!(state.facts_total, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each write replaces the lens wholesale: after two emails, the
    /// facts beside the header are the last email's rows only, and
    /// the run-long counter has counted both.
    #[test]
    fn email_facts_hold_only_the_last_completed_email() {
        let (store, dir) = crafted_arc("pipeline-email-facts");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        // Which message claims first is the cursor's business; the
        // lens must hold exactly one email's rows — one shared
        // subject, the two message_meta rows.
        let subjects = state
            .email_facts
            .iter()
            .map(|fact| fact.subject.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(subjects.len(), 1, "one email's rows: {subjects:?}");
        assert_eq!(state.email_facts.len(), 2);
        assert_eq!(state.facts_total, 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The lens keeps exactly the newest EMAIL_FACTS_CAP facts, in
    /// write order, when one email's write overruns the cap — and the
    /// run-long counter still counts every fact.
    #[test]
    fn email_facts_cap_at_sixteen() {
        let state = Mutex::new(PipelineState::default());
        let mut events = LiveFacts {
            state: &state,
            claimed: Some(PipelineLastEmail {
                sender: "s@example.test".to_string(),
                subject: "Subject".to_string(),
            }),
        };
        let total = EMAIL_FACTS_CAP + 5;
        let facts = (0..total)
            .map(|i| Fact {
                kind: "kind".to_string(),
                subject: format!("s{i}"),
                predicate: "predicate".to_string(),
                value: format!("v{i}"),
                status: crate::store::facts::FactStatus::Candidate,
                evidence: Vec::new(),
            })
            .collect::<Vec<_>>();
        events.written(&facts);
        let g = state.lock().unwrap();
        assert_eq!(g.email_facts.len(), EMAIL_FACTS_CAP);
        assert_eq!(g.email_facts.first().unwrap().subject, "s5");
        assert_eq!(
            g.email_facts.last().unwrap().subject,
            format!("s{}", total - 1)
        );
        assert_eq!(g.facts_total, total as u64);
    }

    /// The matter lens keeps exactly the newest MATTER_EMAILS_CAP
    /// subjects, in filing order, when filings overrun the cap.
    #[test]
    fn matter_emails_cap_at_thirty() {
        let mut state = PipelineState::default();
        let total = MATTER_EMAILS_CAP + 5;
        for i in 0..total {
            push_matter_email(&mut state, format!("m{i}"));
        }
        assert_eq!(state.matter_emails.len(), MATTER_EMAILS_CAP);
        assert_eq!(state.matter_emails.first().unwrap(), "m5");
        assert_eq!(
            state.matter_emails.last().unwrap(),
            &format!("m{}", total - 1)
        );
    }

    fn extraction_input(sender: Option<&str>, subject: Option<&str>) -> ExtractionInput {
        ExtractionInput {
            message_id: 1,
            sender: sender.map(str::to_string),
            recipients: None,
            subject: subject.map(str::to_string),
            body_text: String::new(),
            attachment_count: 0,
        }
    }

    fn one_fact(subject: &str) -> Vec<Fact> {
        vec![Fact {
            kind: "kind".to_string(),
            subject: subject.to_string(),
            predicate: "predicate".to_string(),
            value: "v".to_string(),
            status: crate::store::facts::FactStatus::Candidate,
            evidence: Vec::new(),
        }]
    }

    /// The identity buffer holds the CURRENT claim, never the last
    /// completion's: a claim whose sender or subject is missing
    /// replaces the buffer with nothing, so the next write can never
    /// stamp the previous email's header beside this email's facts.
    #[test]
    fn a_claim_without_identity_never_carries_the_previous_email_over() {
        let state = Mutex::new(PipelineState::default());
        let mut events = LiveFacts {
            state: &state,
            claimed: None,
        };
        events.claimed(&extraction_input(Some("a@example.test"), Some("A subject")));
        // Email A's extraction never completes a write (an error ate
        // it), so its identity is still in the buffer when B claims.
        events.claimed(&extraction_input(Some("b@example.test"), None));
        events.written(&one_fact("sB"));
        let g = state.lock().unwrap();
        assert_eq!(
            g.last_email, None,
            "email B's write has no identity of its own, so no header may stand"
        );
    }

    /// A blank sender or subject names nobody — blank strings count
    /// as missing, and the write that follows stamps nothing.
    #[test]
    fn a_blank_identity_counts_as_missing() {
        let state = Mutex::new(PipelineState::default());
        let mut events = LiveFacts {
            state: &state,
            claimed: None,
        };
        events.claimed(&extraction_input(Some("   "), Some("Subject")));
        events.written(&one_fact("s"));
        events.claimed(&extraction_input(Some("b@example.test"), Some("  ")));
        events.written(&one_fact("s2"));
        let g = state.lock().unwrap();
        assert_eq!(g.last_email, None, "no blank identity ever stands up");
        assert!(g.email_facts.is_empty());
        assert_eq!(g.facts_total, 2, "the run-long counter still counts");
    }

    /// A Filed outcome names the matter and lists the subjects it
    /// just received. The next filing into a DIFFERENT matter clears
    /// the subject list — the lens is one matter wide.
    #[test]
    fn filing_names_the_matter_and_its_emails() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::mpsc;
        let (store, dir) = crafted_arc("pipeline-last-matter");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let (filed_tx, filed_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let tick = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&tick);
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                Box::new(move |_| -> Result<String, LlmCallError> {
                    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Ok(FILING_CREATE.to_string());
                    }
                    let _ = filed_tx.send(());
                    let _ = release_rx.recv();
                    Ok(
                        r#"{"action":"create","title":"Second matter","observations":[]}"#
                            .to_string(),
                    )
                }),
                injected_fake(),
                None,
            )
            .unwrap();
        filed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second filing tick claimed a conversation");
        let snapshot = runner.snapshot();
        let named = snapshot.last_matter;
        let _ = release_tx.send(());
        assert_eq!(
            named.as_deref(),
            Some("Filed matter"),
            "the first filing's lens still stands while the second call runs"
        );
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.last_matter.as_deref(), Some("Second matter"));
        assert_eq!(
            state.matter_emails,
            vec!["A subject".to_string()],
            "the matter change cleared the first matter's subjects"
        );
        assert_eq!(state.filings_total, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Filings into the SAME matter accumulate their subjects in
    /// filing order: the first conversation is pre-filed into a
    /// matter, and later conversations with shared content reach the
    /// same matter as an FTS candidate, so two lens events land on
    /// one matter id.
    #[test]
    fn filings_into_one_matter_accumulate_their_subjects() {
        let (store, dir) = crafted_arc("pipeline-matter-accumulate");
        ready_row(&store, 1, 101, "Zephyr project kickoff.\n\nOne.");
        ready_row(&store, 2, 102, "Zephyr project follow-up.\n\nTwo.");
        ready_row(&store, 3, 103, "Zephyr project wrap-up.\n\nThree.");
        let matter_id = store
            .with_conn(|conn| {
                let matter = crate::store::kb::matters::create_matter(
                    conn,
                    "Filed matter",
                    "",
                    0,
                    crate::store::kb::matters::KbSource::Model,
                )?;
                // The first conversation is already filed into the
                // matter; the drain's conversations reach it through
                // the FTS candidates their shared content produces.
                conn.execute(
                    "INSERT INTO message_filings
                         (message_id, state, filing_version, matter_id, updated_ms)
                     VALUES (101, 'filed', ?1, ?2, ?3)",
                    rusqlite::params![
                        crate::store::schema::FILING_VERSION as i64,
                        matter,
                        now_unix_ms() as i64,
                    ],
                )?;
                Ok::<_, rusqlite::Error>(matter)
            })
            .unwrap()
            .unwrap();
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                file_into_matter(matter_id),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.last_matter.as_deref(), Some("Filed matter"));
        assert_eq!(
            state.matter_emails,
            vec!["A subject".to_string(), "A subject".to_string()],
            "two filings into one matter accumulate"
        );
        assert_eq!(state.filings_total, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The matter lens is one MATTER wide, not one name wide: two
    /// created matters that happen to share a title are distinct
    /// matters, and the second filing swaps the lens — the first
    /// matter's subjects never linger under the second's identical
    /// name.
    #[test]
    fn same_name_different_id_matters_swap_their_email_lists() {
        let (store, dir) = crafted_arc("pipeline-matter-twin-names");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                Box::new(|_| {
                    Ok(
                        r#"{"action":"create","title":"Twin matter","observations":[]}"#
                            .to_string(),
                    )
                }),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.last_matter.as_deref(), Some("Twin matter"));
        assert_eq!(
            state.matter_emails,
            vec!["A subject".to_string()],
            "the twin-named first matter's list is gone with the lens swap"
        );
        assert_eq!(state.filings_total, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A filing whose matter name fails to resolve counts its rows
    /// but contributes no subjects — they would land beside the
    /// previous matter's list.
    #[test]
    fn an_unresolved_matter_name_counts_rows_but_never_pushes_subjects() {
        let mut state = PipelineState {
            last_matter: Some("Earlier matter".to_string()),
            matter_emails: vec!["Earlier subject".to_string()],
            ..PipelineState::default()
        };
        let mut lens_matter = Some(7);
        apply_filed_outcome(
            &mut state,
            &mut lens_matter,
            9,
            None,
            Some((3, vec!["s".into()])),
        );
        assert_eq!(state.filings_total, 3, "the rows still count");
        assert_eq!(
            state.matter_emails,
            vec!["Earlier subject".to_string()],
            "the subjects never land on another matter's list"
        );
        assert_eq!(state.last_matter.as_deref(), Some("Earlier matter"));
        assert_eq!(lens_matter, Some(7), "an unresolved name swaps nothing");
    }

    /// The filed-conversation lens reads this run's rows only: a row
    /// an earlier run filed into the same matter and conversation
    /// (older updated_ms) stays out of the count and the subjects.
    #[test]
    fn filed_conversation_counts_only_this_runs_rows() {
        let (store, dir) = crafted_arc("pipeline-filed-conversation-run-scope");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let run_started_ms = now_unix_ms();
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let _ = wait_until_done(&runner);
        let matter_id = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT matter_id FROM message_filings WHERE message_id = 102",
                    [],
                    |row| row.get::<_, i64>(0),
                )
            })
            .unwrap()
            .unwrap();
        // Backdate one row into a previous run.
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE message_filings SET updated_ms = ?1 WHERE message_id = 101",
                    rusqlite::params![run_started_ms as i64 - 1_000],
                )
            })
            .unwrap()
            .unwrap();
        let (backdated_count, backdated_subjects) = store
            .with_conn(|conn| filed_conversation(conn, matter_id, -101, run_started_ms))
            .unwrap()
            .unwrap();
        assert_eq!(
            (backdated_count, backdated_subjects.as_slice()),
            (0, [].as_slice()),
            "a previous run's row is not this run's filing"
        );
        let (fresh_count, fresh_subjects) = store
            .with_conn(|conn| filed_conversation(conn, matter_id, -102, run_started_ms))
            .unwrap()
            .unwrap();
        assert_eq!(fresh_count, 1);
        assert_eq!(fresh_subjects, vec!["A subject".to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// First snapshot where the drain reports the given phase with the
    /// given per-run done count.
    fn poll_progress(runner: &PipelineRunner, phase: PipelinePhase, done: u64) -> PipelineState {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let state = runner.snapshot();
            if state.running
                && state.phase == Some(phase)
                && state.progress.as_ref().is_some_and(|p| p.done == done)
            {
                return state;
            }
            if Instant::now() > deadline {
                panic!("never observed {phase:?} done={done}: {state:?}");
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// A cross-process ask holding the front-door ask lock pauses the
    /// drain's model work AND its clock: no LLM call runs while the
    /// guard lives, and the phase's rate — sampled with one row
    /// settled before the hold and again two skip-intervals into it —
    /// repeats its pre-pause value instead of decaying with the wall
    /// clock. After release the resumed rate counts only working
    /// time, then the drain idles.
    #[test]
    fn drain_pauses_while_a_cross_process_ask_holds_the_lock() {
        use crate::mlx::priority::AskPriorityGuard;
        use crate::mlx::runtime::FrontDoor;

        let (store, dir) = crafted_arc("pipeline-ask-priority");
        for rowid in 1..=3 {
            ready_row(&store, rowid, 100 + rowid, "Hello,\n\nBody.");
        }
        let door_dir = crate::store::testutil::scratch("pipeline-ask-priority-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let (c1_started_tx, c1_started_rx) = std::sync::mpsc::channel::<()>();
        let (c1_release_tx, c1_release_rx) = std::sync::mpsc::channel::<()>();
        let (c3_started_tx, c3_started_rx) = std::sync::mpsc::channel::<()>();
        let (c3_release_tx, c3_release_rx) = std::sync::mpsc::channel::<()>();
        // Call 1 settles its row only after the test holds the lock;
        // call 2 burns one second of measurable active time; call 3
        // parks mid-tick so done=2 is sampleable on a live clock.
        let order = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(0u32));
        let counting = Arc::clone(&calls);
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(move |_, _| {
                    *counting.lock().unwrap() += 1;
                    match order.fetch_add(1, Ordering::SeqCst) {
                        0 => {
                            thread::sleep(Duration::from_millis(500));
                            c1_started_tx.send(()).unwrap();
                            c1_release_rx.recv().unwrap();
                        }
                        1 => thread::sleep(Duration::from_secs(1)),
                        _ => {
                            c3_started_tx.send(()).unwrap();
                            c3_release_rx.recv().unwrap();
                        }
                    }
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                Some(door.clone()),
            )
            .unwrap();
        c1_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first extraction call started");
        let guard = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
        c1_release_tx.send(()).unwrap();
        let before = poll_progress(&runner, PipelinePhase::Extracting, 1)
            .progress
            .expect("pre-pause progress");
        thread::sleep(ASK_PRIORITY_SKIP_PAUSE * 2);
        let during = runner.snapshot().progress.expect("mid-pause progress");
        assert_eq!(
            *calls.lock().unwrap(),
            1,
            "no tick ran while the ask held the lock"
        );
        assert_eq!(during.done, 1, "no row settles during the hold");
        assert_eq!(during.total, 3);
        // Two skip intervals of wall clock would drop a one-row rate
        // by two thirds; the open pause window freezes active time, so
        // the sampled rate (and the warm-up-suppressed ETA) repeat.
        assert!(
            during.rate_per_sec > before.rate_per_sec * 0.8,
            "rate must not decay through the pause: {} -> {}",
            before.rate_per_sec,
            during.rate_per_sec
        );
        assert!(
            during.rate_per_sec < before.rate_per_sec * 1.2,
            "rate must not grow while paused: {} -> {}",
            before.rate_per_sec,
            during.rate_per_sec
        );
        assert_eq!(during.eta_ms, before.eta_ms);

        drop(guard);
        c3_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("third extraction call started after the guard dropped");
        let parked = poll_progress(&runner, PipelinePhase::Extracting, 2)
            .progress
            .expect("post-resume progress");
        // The mid-tick row stays in the live denominator until its
        // decision commits (claim_one writes nothing at claim time —
        // if claims ever become exclusive, the row leaves the
        // denominator and this pin must flip), so the total still
        // carries it.
        assert_eq!(parked.total, 3, "row three is mid-tick");
        // Done doubled over a second of fresh active time, so the
        // rate sits below the pre-pause single-row pace; a clock that
        // never resumed would freeze at exactly double it.
        assert!(
            parked.rate_per_sec < before.rate_per_sec,
            "resumed rate must count working time: {} vs {}",
            parked.rate_per_sec,
            before.rate_per_sec
        );
        c3_release_tx.send(()).unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.extracted, 3);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// The filing loop carries the same ask-priority pause wiring:
    /// with one conversation decided before the hold, a cross-process
    /// ask freezes the filing phase's rate for the duration and no
    /// filing call runs; release resumes the phase to a normal idle.
    #[test]
    fn filing_drain_pauses_while_a_cross_process_ask_holds_the_lock() {
        use crate::mlx::priority::AskPriorityGuard;
        use crate::mlx::runtime::FrontDoor;

        let (store, dir) = crafted_arc("pipeline-filing-ask-priority");
        for rowid in 1..=3 {
            ready_row(&store, rowid, 100 + rowid, "Hello,\n\nBody.");
        }
        let door_dir = crate::store::testutil::scratch("pipeline-filing-ask-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let (c1_started_tx, c1_started_rx) = std::sync::mpsc::channel::<()>();
        let (c1_release_tx, c1_release_rx) = std::sync::mpsc::channel::<()>();
        let (c3_started_tx, c3_started_rx) = std::sync::mpsc::channel::<()>();
        let (c3_release_tx, c3_release_rx) = std::sync::mpsc::channel::<()>();
        let order = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(0u32));
        let counting = Arc::clone(&calls);
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                Box::new(move |_| {
                    *counting.lock().unwrap() += 1;
                    match order.fetch_add(1, Ordering::SeqCst) {
                        0 => {
                            thread::sleep(Duration::from_millis(500));
                            c1_started_tx.send(()).unwrap();
                            c1_release_rx.recv().unwrap();
                        }
                        1 => thread::sleep(Duration::from_secs(1)),
                        _ => {
                            c3_started_tx.send(()).unwrap();
                            c3_release_rx.recv().unwrap();
                        }
                    }
                    Ok(FILING_CREATE.to_string())
                }),
                injected_fake(),
                Some(door.clone()),
            )
            .unwrap();
        c1_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first filing call started");
        let guard = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
        c1_release_tx.send(()).unwrap();
        let before = poll_progress(&runner, PipelinePhase::Filing, 1)
            .progress
            .expect("pre-pause progress");
        thread::sleep(ASK_PRIORITY_SKIP_PAUSE * 2);
        let during = runner.snapshot().progress.expect("mid-pause progress");
        assert_eq!(
            *calls.lock().unwrap(),
            1,
            "no filing call ran while the ask held the lock"
        );
        assert_eq!(during.done, 1, "no conversation settles during the hold");
        assert_eq!(during.total, 3);
        assert!(
            during.rate_per_sec > before.rate_per_sec * 0.8,
            "filing rate must not decay through the pause: {} -> {}",
            before.rate_per_sec,
            during.rate_per_sec
        );
        assert!(
            during.rate_per_sec < before.rate_per_sec * 1.2,
            "filing rate must not grow while paused: {} -> {}",
            before.rate_per_sec,
            during.rate_per_sec
        );
        assert_eq!(during.eta_ms, before.eta_ms);

        drop(guard);
        c3_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("third filing call started after the guard dropped");
        let parked = poll_progress(&runner, PipelinePhase::Filing, 2)
            .progress
            .expect("post-resume progress");
        // The claim writes nothing that removes the conversation from
        // the pending set — if that ever changes, the row leaves the
        // denominator and this pin must flip.
        assert_eq!(parked.total, 3, "conversation three is mid-tick");
        assert!(
            parked.rate_per_sec < before.rate_per_sec,
            "resumed filing rate must count working time: {} vs {}",
            parked.rate_per_sec,
            before.rate_per_sec
        );
        c3_release_tx.send(()).unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.filing.filed, 3);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// The filing phase drains after extraction idles: every ready
    /// message lands a filed bookkeeping row, pending reaches zero,
    /// and the combined drain still finishes idle.
    #[test]
    fn drain_files_all_conversations_after_extraction_idle() {
        let (store, dir) = crafted_arc("pipeline-filing");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        // ready_row leaves conversation_id NULL, so each message is
        // its own singleton conversation: two filing calls, two filed
        // rows, nothing pending or failed.
        assert_eq!(state.filing.filed, 2);
        assert_eq!(state.filing.pending, 0);
        assert_eq!(state.filing.failed, 0);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Drain ordering: no filing call happens before the extraction
    /// drain reaches idle — both fakes append to one shared recorder
    /// and the sequence must be all extraction labels, then all
    /// filing labels.
    #[test]
    fn filing_drain_starts_only_after_extraction_idle() {
        let (store, dir) = crafted_arc("pipeline-order");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let extraction_calls = Arc::clone(&calls);
        let filing_calls = Arc::clone(&calls);
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(move |_, _| {
                    extraction_calls.lock().unwrap().push("extraction");
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                Box::new(move |_| {
                    filing_calls.lock().unwrap().push("filing");
                    Ok(FILING_CREATE.to_string())
                }),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        let calls = calls.lock().unwrap();
        let first_filing = calls.iter().position(|call| *call == "filing");
        let last_extraction = calls.iter().rposition(|call| *call == "extraction");
        let (Some(first_filing), Some(last_extraction)) = (first_filing, last_extraction) else {
            panic!("drain never issued both call kinds: {calls:?}");
        };
        assert!(
            first_filing > last_extraction,
            "every extraction call precedes every filing call: {calls:?}"
        );
        assert_eq!(
            calls.iter().filter(|call| **call == "extraction").count(),
            2
        );
        assert_eq!(calls.iter().filter(|call| **call == "filing").count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Additive contract: PipelineState JSON from a pre-filing build
    /// (no `filing` key) decodes with zeroed filing counts.
    #[test]
    fn old_pipeline_state_json_decodes_with_default_filing() {
        let old = serde_json::json!({
            "running": false,
            "processed": 2,
            "extracted": 2,
            "terminal_failed": 0,
            "retryable": 0,
            "idle_done": true,
            "last_error": null,
        });
        let state: PipelineState =
            serde_json::from_str(&old.to_string()).expect("old state JSON must decode");
        assert!(state.idle_done);
        assert_eq!(state.extracted, 2);
        assert_eq!(state.filing, PipelineFilingState::default());
        assert_eq!(state.embeddings, PipelineEmbeddingsState::default());
    }

    /// Additive contract: PipelineState JSON from a pre-progress
    /// build (no `phase`/`progress` keys) decodes with both null.
    #[test]
    fn old_pipeline_state_json_decodes_with_null_phase_and_progress() {
        let old = serde_json::json!({
            "running": false,
            "processed": 2,
            "extracted": 2,
            "terminal_failed": 0,
            "retryable": 0,
            "idle_done": true,
            "last_error": null,
            "filing": { "filed": 2, "pending": 0, "failed": 0 },
            "embeddings": { "embedded": 2, "skipped_no_model": false, "elapsed_ms": 5 },
        });
        let state: PipelineState =
            serde_json::from_str(&old.to_string()).expect("old state JSON must decode");
        assert!(state.idle_done);
        assert_eq!(state.phase, None);
        assert_eq!(state.progress, None);
    }

    /// Additive contract: PipelineState JSON from a pre-live-facts
    /// build (no lens keys) decodes with the empty defaults.
    #[test]
    fn old_pipeline_state_json_decodes_with_live_fact_defaults() {
        let old = serde_json::json!({
            "running": false,
            "processed": 2,
            "extracted": 2,
            "terminal_failed": 0,
            "retryable": 0,
            "idle_done": true,
            "last_error": null,
            "phase": null,
            "progress": null,
        });
        let state: PipelineState =
            serde_json::from_str(&old.to_string()).expect("old state JSON must decode");
        assert_eq!(state.last_email, None);
        assert_eq!(state.last_matter, None);
        assert!(state.email_facts.is_empty());
        assert!(state.matter_emails.is_empty());
        assert_eq!(state.facts_total, 0);
        assert_eq!(state.filings_total, 0);
    }

    /// The renamed lens is a replacement, not an alias: a payload from
    /// the old dual-tail shape decodes with the new defaults and its
    /// current_email/facts_tail/matters_tail/current_matter keys drop
    /// silently — correct for the pre-merge window only.
    #[test]
    fn dual_tail_shape_json_drops_the_old_keys_for_new_defaults() {
        let old = serde_json::json!({
            "running": false,
            "processed": 2,
            "extracted": 2,
            "terminal_failed": 0,
            "retryable": 0,
            "idle_done": true,
            "last_error": null,
            "current_email": {"sender": "a@b.example", "subject": "old"},
            "current_matter": "Old matter",
            "matters_tail": ["Old matter"],
            "facts_tail": [{"kind": "k", "subject": "s", "predicate": "p", "value": "v"}],
        });
        let state: PipelineState =
            serde_json::from_str(&old.to_string()).expect("old-shape JSON must decode");
        assert_eq!(state.last_email, None);
        assert_eq!(state.last_matter, None);
        assert!(state.email_facts.is_empty());
        assert!(state.matter_emails.is_empty());
    }

    /// Additive contract: PipelineProgress JSON from a pre-elapsed
    /// build (no `elapsed_ms` key) decodes with zero elapsed.
    #[test]
    fn old_progress_json_decodes_with_zero_elapsed() {
        let old = serde_json::json!({
            "done": 6,
            "total": 149,
            "rate_per_sec": 0.25,
            "eta_ms": 90_000,
        });
        let progress: PipelineProgress =
            serde_json::from_str(&old.to_string()).expect("old progress JSON must decode");
        assert_eq!(progress.elapsed_ms, 0);
        assert_eq!(progress.done, 6);
        assert_eq!(progress.eta_ms, Some(90_000));
    }

    #[test]
    fn human_duration_left_covers_the_boundaries() {
        assert_eq!(human_duration_left(59_000), "~59sec left");
        assert_eq!(human_duration_left(60_000), "~60sec left");
        // The seconds→minutes threshold: 99s stays seconds, 100s
        // rounds up to two minutes.
        assert_eq!(human_duration_left(99_000), "~99sec left");
        assert_eq!(human_duration_left(100_000), "~2min left");
        assert_eq!(human_duration_left(150_000), "~3min left");
        assert_eq!(human_duration_left(240_000), "~4min left");
        assert_eq!(human_duration_left(3_600_000), "~1hr left");
        assert_eq!(human_duration_left(3_660_000), "~1hr 1min left");
        // Rounding carries: just under an hour renders as the hour.
        assert_eq!(human_duration_left(3_599_500), "~1hr left");
        // Day tier above 24h; zero-hour leftovers drop the hours.
        assert_eq!(human_duration_left(86_400_000), "~1day left");
        assert_eq!(human_duration_left(97_200_000), "~1day 3hr left");
        assert_eq!(human_duration_left(172_800_000), "~2day left");
        // Rounding carries into the day tier too.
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

    /// The composed eta-bearing line, byte-pinned: the rate carries
    /// its own unit and the elapsed its clock digits.
    #[test]
    fn progress_line_text_composes_rate_unit_and_eta() {
        let run = PhaseRun {
            phase: PipelinePhase::Extracting,
            started: Instant::now(),
            done: 6,
            remaining: PhaseRemaining::ExtractionClaimable,
            pause_started: None,
            excluded: Duration::ZERO,
        };
        let progress = PipelineProgress {
            done: 6,
            total: 149,
            rate_per_sec: 0.25,
            elapsed_ms: 12_000,
            eta_ms: Some(90_000),
        };
        assert_eq!(
            progress_line_text(&run, &progress),
            "[anymatter:cli] pipeline extracting 6/149 (15/min, 0:12 elapsed, ~90sec left)"
        );
    }

    /// Warm-up suppression: no ETA before ETA_WARMUP_DONE items — a
    /// wrong number is worse than no number. Elapsed is honest from
    /// the first item; only the line withholds it.
    #[test]
    fn eta_stays_hidden_until_warmup_then_appears() {
        let warm = build_progress(4, 96, Duration::from_secs(4), Duration::from_secs(4));
        assert_eq!(warm.eta_ms, None);
        assert_eq!(warm.total, 100);
        assert_eq!(warm.rate_per_sec, 1.0);
        assert_eq!(warm.elapsed_ms, 4_000);
        let warm = build_progress(5, 95, Duration::from_secs(5), Duration::from_secs(5));
        assert_eq!(warm.eta_ms, Some(95_000));
    }

    /// Rate and ETA divide by active time, not wall time. An
    /// ask-priority pause window leaves the clock: sampled during
    /// the pause, rate and ETA equal their pre-pause values (the
    /// remaining work did not change); after resume, the rate
    /// reflects only new work — no diluted denominator, no scar.
    /// Elapsed deliberately counts the wall clock straight through
    /// the pause.
    #[test]
    fn rate_and_eta_hold_steady_through_pause_windows() {
        let mut run = PhaseRun {
            phase: PipelinePhase::Extracting,
            started: Instant::now() - Duration::from_secs(10),
            done: 10,
            remaining: PhaseRemaining::ExtractionClaimable,
            pause_started: None,
            excluded: Duration::ZERO,
        };
        // Pre-pause: ten settled in ten active seconds.
        let before = build_progress(10, 90, run.active_elapsed(), Duration::from_secs(10));
        assert!(
            (before.rate_per_sec - 1.0).abs() < 1e-3,
            "pre-pause rate: {}",
            before.rate_per_sec
        );
        assert!((before.eta_ms.unwrap() as f64 - 90_000.0).abs() < 200.0);

        // Ten wall seconds pass inside a still-open pause: active
        // time is unchanged, so a mid-pause snapshot repeats the
        // pre-pause rate and ETA instead of decaying toward zero.
        run.started = Instant::now() - Duration::from_secs(20);
        run.pause_started = Some(Instant::now() - Duration::from_secs(10));
        let during = build_progress(10, 90, run.active_elapsed(), Duration::from_secs(20));
        assert!(
            (during.rate_per_sec - before.rate_per_sec).abs() < 1e-2,
            "mid-pause rate must hold: {}",
            during.rate_per_sec
        );
        assert!((during.eta_ms.unwrap() as f64 - 90_000.0).abs() < 900.0);
        assert_eq!(
            during.elapsed_ms, 20_000,
            "elapsed counts wall time through the pause"
        );
        // The same wall clock WITHOUT pause accounting would halve
        // the rate and double the ETA — the decay this guards
        // against.
        let wall_only = build_progress(10, 90, Duration::from_secs(20), Duration::from_secs(20));
        assert_eq!(wall_only.rate_per_sec, 0.5);
        assert_eq!(wall_only.eta_ms, Some(180_000));

        // Resume folds the window into `excluded`; ten more settle in
        // ten more active seconds (thirty wall): rate back at ~1/s —
        // an unpaused run's numbers, with no pause term.
        run.resumed();
        assert!(run.excluded >= Duration::from_secs(10));
        run.started = Instant::now() - Duration::from_secs(30);
        run.done = 20;
        let resumed = build_progress(20, 80, run.active_elapsed(), Duration::from_secs(30));
        assert!(
            (resumed.rate_per_sec - 1.0).abs() < 1e-2,
            "post-resume rate must carry no pause term: {}",
            resumed.rate_per_sec
        );
        assert!((resumed.eta_ms.unwrap() as f64 - 80_000.0).abs() < 800.0);
        assert_eq!(resumed.elapsed_ms, 30_000);
    }

    /// The skip loop calls paused() on every iteration; a repeat call
    /// must keep the first window open, not restart it.
    #[test]
    fn paused_twice_keeps_one_continuous_window() {
        let mut run = PhaseRun {
            phase: PipelinePhase::Extracting,
            started: Instant::now(),
            done: 0,
            remaining: PhaseRemaining::ExtractionClaimable,
            pause_started: None,
            excluded: Duration::ZERO,
        };
        run.paused();
        let opened = run.pause_started.unwrap();
        thread::sleep(Duration::from_millis(30));
        run.paused();
        assert_eq!(
            run.pause_started,
            Some(opened),
            "the second pause must not restart the window"
        );
        thread::sleep(Duration::from_millis(30));
        run.resumed();
        assert!(
            run.excluded >= Duration::from_millis(50),
            "one continuous window folds, not a restarted one: {:?}",
            run.excluded
        );
    }

    #[test]
    fn resumed_without_a_pause_is_a_noop() {
        let mut run = PhaseRun {
            phase: PipelinePhase::Extracting,
            started: Instant::now(),
            done: 0,
            remaining: PhaseRemaining::ExtractionClaimable,
            pause_started: None,
            excluded: Duration::ZERO,
        };
        run.resumed();
        assert_eq!(run.excluded, Duration::ZERO);
        assert!(run.pause_started.is_none());
    }

    /// Pause and resume after the phase ends are no-ops on the empty
    /// slot, and the reporter stays usable for a fresh phase.
    #[test]
    fn paused_and_resumed_after_the_phase_ends_are_noops() {
        let run = Arc::new(Mutex::new(None));
        let mut report = PhaseReporter::new(run.clone());
        report.begin(
            PipelinePhase::Extracting,
            PhaseRemaining::ExtractionClaimable,
        );
        report.paused();
        report.end();
        report.resumed();
        report.paused();
        assert!(run.lock().unwrap().is_none());
        report.begin(
            PipelinePhase::Filing,
            PhaseRemaining::Filing {
                baseline_decided: 0,
            },
        );
        report.paused();
        report.resumed();
        assert!(run.lock().unwrap().is_some());
    }

    #[test]
    fn progress_lines_throttle_to_one_per_interval() {
        let mut report = PhaseReporter::new(Arc::new(Mutex::new(None)));
        report.begin(
            PipelinePhase::Extracting,
            PhaseRemaining::ExtractionClaimable,
        );
        let t0 = Instant::now();
        assert!(report.line_due(t0), "a phase's first line is due");
        assert!(!report.line_due(t0 + Duration::from_secs(1)));
        assert!(
            !report.line_due(t0 + PROGRESS_LINE_INTERVAL - Duration::from_millis(1)),
            "still inside the interval"
        );
        assert!(
            report.line_due(t0 + PROGRESS_LINE_INTERVAL),
            "the next line is due after the interval"
        );
    }

    /// A failed denominator read degrades honestly: counts() returns
    /// None, so a due line emits nothing and snapshot() keeps the
    /// phase while progress reports null — the pipeline_status tool
    /// description's promise. A fabricated zero denominator fails
    /// here.
    #[test]
    fn failed_denominator_read_skips_the_line_and_nulls_progress() {
        let (store, dir) = crafted_arc("pipeline-counts-failure");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        let runner = PipelineRunner::new(store.clone());
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let recording = Arc::clone(&lines);
        let mut report = PhaseReporter::new(runner.phase_run.clone());
        report.sink = Box::new(move |line| recording.lock().unwrap().push(line.to_string()));
        *runner.state.lock().unwrap() = PipelineState {
            running: true,
            ..PipelineState::default()
        };
        report.begin(
            PipelinePhase::Extracting,
            PhaseRemaining::ExtractionClaimable,
        );
        let healthy = runner.snapshot();
        assert_eq!(healthy.phase, Some(PipelinePhase::Extracting));
        assert_eq!(
            healthy
                .progress
                .expect("healthy store reports progress")
                .total,
            1
        );
        report.settled(&store);
        assert_eq!(
            *lines.lock().unwrap(),
            vec!["[anymatter:cli] pipeline extracting 1/2".to_string()],
            "a healthy read prints the phase's first line"
        );
        report.settled(&store);
        assert_eq!(
            lines.lock().unwrap().len(),
            1,
            "a second settle inside the throttle interval prints nothing"
        );
        // With the messages table gone, the denominator read fails —
        // the store-failure probe must degrade, not panic.
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages", []))
            .unwrap()
            .unwrap();
        assert_eq!(extraction_claimable_count(&store), None);
        let broken = runner.snapshot();
        assert!(broken.running);
        assert_eq!(
            broken.phase,
            Some(PipelinePhase::Extracting),
            "the phase survives a failed read"
        );
        assert_eq!(broken.progress, None, "progress reports null, not 0/0");
        report.last_line = None;
        report.settled(&store);
        assert_eq!(
            lines.lock().unwrap().len(),
            1,
            "a due line against a failed read emits nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Spawns the filing drain over a one-message store whose
    /// extraction stays undecided: every tick defers, pending stays
    /// 1, and the drain wedges until stopped — the filing model must
    /// never be reached. Returns the stop flag, the collected sink
    /// lines, and the worker handle.
    fn spawn_stalling_drain(
        store: &Arc<Store>,
        door: Option<FrontDoor>,
        stall_interval: Duration,
    ) -> (
        Arc<AtomicBool>,
        Arc<Mutex<Vec<String>>>,
        thread::JoinHandle<()>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let state = Arc::new(Mutex::new(PipelineState {
            running: true,
            ..PipelineState::default()
        }));
        let mut report = PhaseReporter::new(Arc::new(Mutex::new(None)));
        report.stall_interval = stall_interval;
        let recording = Arc::clone(&lines);
        report.sink = Box::new(move |line| recording.lock().unwrap().push(line.to_string()));
        let mut filing_llm: Box<PipelineFilingLlm> =
            Box::new(|_: &FilingRequest| -> Result<String, LlmCallError> {
                panic!("a deferred conversation must never reach the model")
            });
        let embedder = injected_fake();
        let stop_flag = Arc::clone(&stop);
        let store = Arc::clone(store);
        let worker = thread::spawn(move || {
            drain_filing(
                &store,
                &state,
                &stop_flag,
                Some("test-model"),
                &mut filing_llm,
                embedder,
                door.as_ref(),
                &mut report,
                FILING_DEFER_BUDGET,
            );
        });
        (stop, lines, worker)
    }

    /// A conversation whose extraction stays undecidable wedges the
    /// drain on Idle-with-pending ticks: the heartbeat names the
    /// wedged conversation on the first such tick, and the throttle
    /// hides the per-tick repeats behind the interval.
    #[test]
    fn filing_wedge_heartbeat_names_the_conversation_and_throttles() {
        let (store, dir) = crafted_arc("pipeline-filing-stall-wedge");
        ready_row(
            &store,
            1,
            101,
            "Hello,\n\nA body extraction has not decided.",
        );
        let (stop, lines, worker) = spawn_stalling_drain(&store, None, Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "no stall heartbeat within 5s of the wedge"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let first = lines.lock().unwrap()[0].clone();
        assert!(first.contains("pipeline filing stalled"), "{first}");
        assert!(first.contains("pending_total=1"), "{first}");
        assert!(first.contains("conversation=-101"), "{first}");
        assert!(first.contains("idle=0:00"), "{first}");
        // Ticks keep repeating every FILING_DEFER_PAUSE; the 2s
        // throttle must swallow them all.
        thread::sleep(Duration::from_millis(1_200));
        assert_eq!(
            lines.lock().unwrap().len(),
            1,
            "the throttle must hide the per-tick repeats: {:?}",
            *lines.lock().unwrap()
        );
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// While a cross-process ask holds the lock the drain sits in
    /// the ask-pause branch — no tick runs and the heartbeat stays
    /// silent; releasing the ask lets the wedge tick and speak.
    #[test]
    fn ask_pause_holds_the_filing_stall_heartbeat() {
        use crate::mlx::priority::AskPriorityGuard;

        let (store, dir) = crafted_arc("pipeline-filing-stall-ask-pause");
        ready_row(
            &store,
            1,
            101,
            "Hello,\n\nA body extraction has not decided.",
        );
        let door_dir = crate::store::testutil::scratch("pipeline-filing-stall-ask-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let guard = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
        let (stop, lines, worker) =
            spawn_stalling_drain(&store, Some(door.clone()), Duration::ZERO);
        thread::sleep(ASK_PRIORITY_SKIP_PAUSE * 3);
        assert!(
            lines.lock().unwrap().is_empty(),
            "no stall line while the ask holds the lock: {:?}",
            *lines.lock().unwrap()
        );
        drop(guard);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "no stall heartbeat after the ask released"
            );
            thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// While another background call holds the busy lock the drain
    /// takes the busy-claim skip branch — no tick runs and the
    /// heartbeat stays silent; releasing the claim lets the wedge
    /// tick and speak.
    #[test]
    fn busy_claim_skip_holds_the_filing_stall_heartbeat() {
        let (store, dir) = crafted_arc("pipeline-filing-stall-busy");
        ready_row(
            &store,
            1,
            101,
            "Hello,\n\nA body extraction has not decided.",
        );
        let door_dir = crate::store::testutil::scratch("pipeline-filing-stall-busy-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let claim = BusyClaim::try_claim(&door).expect("busy lock claimed");
        let (stop, lines, worker) =
            spawn_stalling_drain(&store, Some(door.clone()), Duration::ZERO);
        thread::sleep(ASK_PRIORITY_SKIP_PAUSE * 3);
        assert_eq!(
            crate::mlx::priority::busy_probe_degrades(&door),
            0,
            "the test's busy hold must be a real lock, not a degrade"
        );
        assert!(
            lines.lock().unwrap().is_empty(),
            "no stall line while the busy claim is held: {:?}",
            *lines.lock().unwrap()
        );
        drop(claim);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "no stall heartbeat after the busy claim released"
            );
            thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// A drain that files to completion never prints a stall line,
    /// even with the heartbeat interval shortened to zero.
    #[test]
    fn healthy_filing_drain_never_prints_a_stall_line() {
        let (store, dir) = crafted_arc("pipeline-filing-stall-healthy");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        // Extraction settled before filing claims, matching the real
        // drain order.
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                         (message_id, state, extraction_version, created_at_unix_ms, updated_at_unix_ms)
                     VALUES (101, 'extracted', 1, 1, 1)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let state = Arc::new(Mutex::new(PipelineState {
            running: true,
            ..PipelineState::default()
        }));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let recording = Arc::clone(&lines);
        let mut report = PhaseReporter::new(Arc::new(Mutex::new(None)));
        report.stall_interval = Duration::ZERO;
        report.sink = Box::new(move |line| recording.lock().unwrap().push(line.to_string()));
        let mut filing_llm = filing_fake();
        let ok = drain_filing(
            &store,
            &state,
            &AtomicBool::new(false),
            Some("test-model"),
            &mut filing_llm,
            injected_fake(),
            None,
            &mut report,
            FILING_DEFER_BUDGET,
        );
        assert!(ok, "a healthy drain reports idle");
        assert_eq!(filing_counts(&store).unwrap().pending, 0);
        assert!(
            !lines
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("pipeline filing stalled")),
            "a healthy drain never stalls: {:?}",
            *lines.lock().unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// End to end over the drain: a budgeted defer wedge (decided
    /// extraction, FTS search broken) with a tiny injected budget
    /// ages to the `DeferTerminal` stamp — the heartbeat fired while
    /// it wedged and stays silent after the stamp, the drain exits
    /// idle with nothing pending, and the transport streak never
    /// tripped. The stamp is progress, not a transport failure.
    #[test]
    fn defer_budget_stamps_the_wedge_and_the_drain_exits_idle() {
        let (store, dir) = crafted_arc("pipeline-defer-budget-e2e");
        ready_row(
            &store,
            1,
            101,
            "Hello,\n\nA body extraction has not decided.",
        );
        // Extraction settled before filing claims, matching the real
        // drain order.
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                         (message_id, state, extraction_version, created_at_unix_ms, updated_at_unix_ms)
                      VALUES (101, 'extracted', 1, 1, 1)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages_fts", []))
            .unwrap()
            .unwrap();
        let state = Arc::new(Mutex::new(PipelineState {
            running: true,
            ..PipelineState::default()
        }));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let recording = Arc::clone(&lines);
        let mut report = PhaseReporter::new(Arc::new(Mutex::new(None)));
        report.stall_interval = Duration::ZERO;
        report.sink = Box::new(move |line| recording.lock().unwrap().push(line.to_string()));
        let mut filing_llm: Box<PipelineFilingLlm> =
            Box::new(|_: &FilingRequest| -> Result<String, LlmCallError> {
                panic!("a deferred or stamped wedge must never reach the model")
            });
        let ok = drain_filing(
            &store,
            &state,
            &AtomicBool::new(false),
            Some("test-model"),
            &mut filing_llm,
            injected_fake(),
            None,
            &mut report,
            Duration::ZERO,
        );
        assert!(ok, "the stamped wedge lets the drain exit idle");
        {
            let g = state.lock().unwrap();
            assert!(
                g.last_error.is_none(),
                "the transport streak never tripped: {:?}",
                g.last_error
            );
            assert_eq!(g.filing.pending, 0);
            assert_eq!(g.filing.failed, 1);
        }
        let defer_stamps: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings
                      WHERE message_id = 101 AND state = 'terminal_failed'
                        AND fail_reason = 'defer'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(defer_stamps, 1, "the wedge landed exactly one defer stamp");
        let lines = lines.lock().unwrap();
        let stalls: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("pipeline filing stalled"))
            .collect();
        // One line suffices: the stamp drops pending to zero, so the
        // drain leaves idle-with-pending and no further heartbeat can
        // fire.
        assert_eq!(
            stalls.len(),
            1,
            "one heartbeat before the stamp, none after (idle_since cleared): {:?}",
            *lines
        );
        assert!(stalls[0].contains("pending_total=1"), "{}", stalls[0]);
        assert!(stalls[0].contains("conversation=-101"), "{}", stalls[0]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stall_line_text_renders_pending_idle_and_conversation() {
        assert_eq!(
            stall_line_text(3, Duration::from_millis(65_000), -501),
            "[anymatter:cli] pipeline filing stalled: pending_total=3 idle=1:05 conversation=-501"
        );
        assert_eq!(
            stall_line_text(1, Duration::from_millis(999), 7),
            "[anymatter:cli] pipeline filing stalled: pending_total=1 idle=0:00 conversation=7"
        );
    }

    /// The heartbeat's throttle is its own clock: inside the
    /// interval it is silent, a zero interval is always due, and the
    /// line carries the pending count and the conversation id.
    #[test]
    fn stall_heartbeat_throttles_to_one_per_interval() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let recording = Arc::clone(&lines);
        let mut report = PhaseReporter::new(Arc::new(Mutex::new(None)));
        report.stall_interval = Duration::from_secs(3_600);
        report.sink = Box::new(move |line| recording.lock().unwrap().push(line.to_string()));
        report.stalled(2, Duration::from_secs(5), 42);
        report.stalled(2, Duration::from_secs(6), 42);
        assert_eq!(
            lines.lock().unwrap().len(),
            1,
            "inside the interval the heartbeat is silent"
        );
        report.stall_interval = Duration::ZERO;
        report.stalled(2, Duration::from_secs(7), 42);
        assert_eq!(
            lines.lock().unwrap().len(),
            2,
            "a zero interval is always due"
        );
        assert!(lines.lock().unwrap()[0].contains("pending_total=2"));
        assert!(lines.lock().unwrap()[0].contains("conversation=42"));
    }

    /// The serde names and the stderr-line names are the same
    /// vocabulary; drifting apart would split the contract.
    #[test]
    fn phase_serializes_as_the_line_vocabulary() {
        assert_eq!(
            serde_json::to_string(&PipelinePhase::Extracting).unwrap(),
            "\"extracting\""
        );
        assert_eq!(
            serde_json::to_string(&PipelinePhase::Filing).unwrap(),
            "\"filing\""
        );
        assert_eq!(
            serde_json::to_string(&PipelinePhase::Embedding).unwrap(),
            "\"embedding\""
        );
        assert_eq!(PipelinePhase::Extracting.as_str(), "extracting");
        assert_eq!(PipelinePhase::Filing.as_str(), "filing");
        assert_eq!(PipelinePhase::Embedding.as_str(), "embedding");
    }

    /// The doc's progress mirrors the drain: while extraction runs,
    /// phase/progress report per-run done against the live claimable
    /// denominator; once the drain lands idle, both go null. Phases
    /// only ever move forward — a stale phase surviving into its
    /// successor's window would regress the observed sequence.
    #[test]
    fn snapshot_reports_phase_and_progress_while_draining_then_nulls_at_idle() {
        let (store, dir) = crafted_arc("pipeline-progress-snapshot");
        for rowid in 1..=12 {
            ready_row(&store, rowid, 100 + rowid, "Hello,\n\nBody.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(25));
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_live_progress = false;
        let mut seen_phases: Vec<PipelinePhase> = Vec::new();
        while Instant::now() < deadline {
            let state = runner.snapshot();
            if !state.running {
                break;
            }
            if let (Some(phase), Some(progress)) = (state.phase, state.progress) {
                if phase == PipelinePhase::Extracting && progress.done >= 1 {
                    // One row may be mid-tick — its decision committed
                    // out of the claimable set but the reporter's done
                    // counter hasn't settled it yet — so the live total
                    // dips by one between commit and settle.
                    assert!(
                        (11..=12).contains(&progress.total),
                        "per-run done + live claimable: {progress:?}"
                    );
                    assert!(progress.total >= progress.done);
                    saw_live_progress = true;
                }
                if seen_phases.last() != Some(&phase) {
                    seen_phases.push(phase);
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(saw_live_progress, "never observed a live phase snapshot");
        let order = [
            PipelinePhase::Extracting,
            PipelinePhase::Filing,
            PipelinePhase::Embedding,
        ];
        let mut floor = 0;
        for phase in seen_phases {
            let index = order.iter().position(|known| *known == phase).unwrap();
            assert!(
                index >= floor,
                "phase sequence regressed (stale phase survived): {phase:?}"
            );
            floor = index;
        }
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.phase, None);
        assert_eq!(state.progress, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// After the last drain phase ends, the finishing work (layer-0
    /// pass, idle landing) runs with running=true and no phase: the
    /// run ends exactly the way [`drain_embeddings`] leaves it.
    #[test]
    fn snapshot_reports_no_phase_after_the_last_drain_phase_ends() {
        let (store, dir) = crafted_arc("pipeline-phase-null-after-embeddings");
        let runner = PipelineRunner::new(store);
        let mut report = PhaseReporter::new(runner.phase_run.clone());
        *runner.state.lock().unwrap() = PipelineState {
            running: true,
            ..PipelineState::default()
        };
        report.begin(
            PipelinePhase::Embedding,
            PhaseRemaining::Embeddings {
                model_hash: "unused".to_string(),
                baseline_processed: 0,
            },
        );
        let live = runner.snapshot();
        assert_eq!(live.phase, Some(PipelinePhase::Embedding));
        report.end();
        let landed = runner.snapshot();
        assert!(
            landed.running,
            "the layer-0 finishing pass and idle landing still run"
        );
        assert_eq!(landed.phase, None);
        assert_eq!(landed.progress, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The embeddings phase drains after filing idle: with a fake
    /// embedder injected, every ready message lands current bookkeeping
    /// and the state carries the cumulative embedded count.
    #[test]
    fn drain_embeds_all_messages_after_filing_idle() {
        let (store, dir) = crafted_arc("pipeline-embed");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert!(!state.embeddings.skipped_no_model);
        assert_eq!(state.embeddings.embedded, 2);
        let embedded_rows: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_embeddings WHERE chunk_count > 0",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(embedded_rows, 2);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No staged embeddings model: the drain still succeeds with
    /// idle_done, and the state records the skip visibly instead of
    /// failing silently.
    #[test]
    fn drain_without_embeddings_model_skips_and_still_succeeds() {
        use crate::embeddings::ENV_MODEL_DIR;
        let _guard = crate::embeddings::ENV_LOCK.lock().unwrap();
        // An absolute nonexistent dir is ignored by resolution, so the
        // env contract resolves to Unavailable regardless of the
        // ambient shell.
        std::env::set_var(ENV_MODEL_DIR, "/nonexistent/anymatter-e5-small");

        let (store, dir) = crafted_arc("pipeline-embed-no-model");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                EmbedderPlan::EnvResolved,
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert!(state.embeddings.skipped_no_model);
        assert_eq!(state.embeddings.embedded, 0);
        assert_eq!(state.last_error, None);

        std::env::remove_var(ENV_MODEL_DIR);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    struct FailingEmbedder;

    impl crate::embeddings::Embedder for FailingEmbedder {
        fn dims(&self) -> usize {
            crate::embeddings::E5_DIMS
        }
        fn model_hash(&self) -> &str {
            "failing-e5"
        }
        fn embed_passages(
            &mut self,
            _: &[&str],
        ) -> Result<Vec<Vec<f32>>, crate::embeddings::EmbedError> {
            Err(crate::embeddings::EmbedError::new("injected failure"))
        }
        fn embed_query(&mut self, _: &str) -> Result<Vec<f32>, crate::embeddings::EmbedError> {
            Err(crate::embeddings::EmbedError::new("injected failure"))
        }
    }

    /// A persistently failing embedder stops the embeddings drain
    /// with the fixed code and no idle_done — and because failures
    /// write nothing, a second run with a healthy embedder re-claims
    /// and embeds the same rows.
    #[test]
    fn persistent_embed_failure_stops_the_drain_then_a_rerun_recovers() {
        let (store, dir) = crafted_arc("pipeline-embed-fail");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                EmbedderPlan::Injected(Box::new(FailingEmbedder)),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(!state.idle_done);
        assert_eq!(
            state.last_error.as_deref(),
            Some("pipeline embedder failed")
        );
        assert_eq!(state.embeddings.embedded, 0);

        let rerun = PipelineRunner::new(store.clone());
        rerun
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&rerun);
        assert!(state.idle_done);
        assert_eq!(state.embeddings.embedded, 2);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stored dims stamp the embedder cannot produce stops the
    /// embeddings drain with the fixed code, no idle_done, and no
    /// row touched.
    #[test]
    fn dims_mismatch_stops_the_drain_without_idle() {
        let (store, dir) = crafted_arc("pipeline-embed-dims");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO meta (k, v) VALUES ('derivation.embeddings', ?1)",
                    [serde_json::json!({"model_hash": "other", "dims": 512}).to_string()],
                )
            })
            .unwrap()
            .unwrap();
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(!state.idle_done);
        assert_eq!(
            state.last_error.as_deref(),
            Some("pipeline embedder dims mismatch")
        );
        let rows: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM message_embeddings", [], |r| r.get(0))
            })
            .unwrap()
            .unwrap();
        assert_eq!(rows, 0, "the parked drain touched no row");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A corpus far below the 150-tick layer-0 cadence still gets its
    /// deterministic contact facts: the combined drain's single idle
    /// (after filing) runs one layer-0 pass.
    #[test]
    fn drain_runs_layer0_at_first_idle() {
        let (store, dir) = crafted_arc("pipeline-layer0");
        ready_row(&store, 1, 101, "Hello,\n\nA body.");
        ready_row(&store, 2, 102, "Hello,\n\nAnother body.");
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET sender_name = 'Marie Curie'
                      WHERE message_id IN (101, 102)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let runner = PipelineRunner::new(store.clone());
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        let contacts = store
            .with_conn(|conn| {
                crate::store::facts::live_facts(conn, "contact_name", "someone@example.test")
            })
            .unwrap()
            .unwrap();
        assert!(
            !contacts.is_empty(),
            "layer0 landed a display-name fact at drain idle"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tick whose LLM call outlives the join grace must not stall
    /// teardown: stop_and_join returns within the budget and the
    /// worker is left detached.
    #[test]
    fn stop_and_join_returns_within_the_grace_despite_a_hung_tick() {
        let (store, dir) = crafted_arc("pipeline-join-timeout");
        ready_row(&store, 1, 101, "Body.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(800));
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        runner.stop_and_join_within(Duration::from_millis(100));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "join returned within ~2x grace, took {:?}",
            started.elapsed()
        );
        // The detached worker finishes its tick on its own; wait it
        // out before deleting the scratch dir it still writes to.
        let deadline = Instant::now() + Duration::from_secs(5);
        while runner.snapshot().running {
            assert!(Instant::now() < deadline, "detached worker never finished");
            thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stop_flag_halts_before_idle() {
        let (store, dir) = crafted_arc("pipeline-stop");
        for rowid in 1..=20 {
            ready_row(&store, rowid, 100 + rowid, "Hello,\n\nBody.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(20));
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        thread::sleep(Duration::from_millis(60));
        runner.stop_and_join();
        let state = runner.snapshot();
        assert!(!state.running);
        assert!(!state.idle_done);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dead_endpoint_stops_at_the_transport_streak_limit() {
        let (store, dir) = crafted_arc("pipeline-dead");
        for rowid in 1..=4 {
            ready_row(&store, rowid, 100 + rowid, "Body.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| Err(LlmCallError::Retryable)),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert_eq!(
            state.last_error.as_deref(),
            Some("pipeline endpoint unavailable")
        );
        assert!(!state.idle_done);
        // Each message burns two retryables before its transport
        // terminal; the streak trips at ten, one retryable into the
        // fourth message.
        assert_eq!(state.retryable, 7);
        assert_eq!(state.terminal_failed, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The filing phase keeps the runner's coarse dead-endpoint guard:
    /// a filing transport that never succeeds stops the drain with the
    /// fixed code instead of walking every conversation to terminal.
    #[test]
    fn dead_filing_endpoint_stops_at_the_transport_streak_limit() {
        let (store, dir) = crafted_arc("pipeline-filing-dead");
        for rowid in 1..=4 {
            ready_row(&store, rowid, 100 + rowid, "Body.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                Box::new(|_| Err(LlmCallError::Retryable)),
                injected_fake(),
                None,
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert_eq!(state.extracted, 4);
        assert_eq!(
            state.last_error.as_deref(),
            Some("pipeline endpoint unavailable")
        );
        assert!(!state.idle_done);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_start_while_running_is_rejected() {
        let (store, dir) = crafted_arc("pipeline-double");
        ready_row(&store, 1, 101, "Body.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(20));
                    Ok(llm_ok(GOOD_JSON))
                }),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap();
        let err = runner
            .start(
                None,
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .unwrap_err();
        assert_eq!(err, "pipeline already running");
        runner.stop_and_join();
        assert!(runner
            .start(
                None,
                Box::new(|_, _| Ok(llm_ok(GOOD_JSON))),
                typed_idle_fake(),
                filing_fake(),
                injected_fake(),
                None,
            )
            .is_ok());
        runner.stop_and_join();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
