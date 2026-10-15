//! Grounded Q&A over the local mail store: a router LLM call turns
//! the question into a lookup decision via native function calling,
//! and Rust executes it against the mirror. Search, counts, and plain
//! sender-list answers are deterministic typed forms rendered by code
//! — the model never narrates them; only tool-less questions
//! (chit-chat) get model prose, and a terms-narrowed sender list adds
//! the verified picking seams. Router failures are honest: a transport failure answers
//! with an unavailability message, a reply with no usable tool call
//! gets one corrective retry and then a couldn't-decide message, and
//! a usable decision missing its language tag gets the same single
//! retry — whose failure falls back to the first decision in English,
//! so a missing tag never discards an otherwise-good answer. PII
//! rule: the question, prompts, and retrieved content stay in process
//! and reach only the local model — never logs, error strings, or
//! events.

pub(crate) mod context;
#[cfg(test)]
mod emission_rate;
pub(crate) mod executor;
pub(crate) mod facts;
pub(crate) mod fixed;
pub(crate) mod form;
pub(crate) mod greeting;
pub(crate) mod hybrid;
pub(crate) mod identity;
#[cfg(test)]
mod livecheck;
/// Source-neutral fused one-liner verdict for already-selected rows:
/// the narrowed sender-list answer is the consumer.
pub(crate) mod oneliner;
#[cfg(test)]
mod pick_stress;
/// Source-neutral sectioned selection over pre-rendered digest lines:
/// the narrowed sender-list answer is the consumer.
pub(crate) mod picker;
pub(crate) mod router;
pub(crate) mod sender_list;
pub(crate) mod senders;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::NaiveDate;
use serde::Serialize;
use tauri::Manager;

use crate::ask::context::plain_messages;
use crate::ask::facts::{FactsLookup, ResolvedFact};
use crate::ask::form::{
    AnswerForm, CountBreakdown, FormRow, FormValue, Lang, NoteLine, Outcome, RowKind,
};
use crate::ask::router::{
    apply_conversation_backstop, apply_who_is_backstop, corrective_instruction,
    missing_lang_instruction, parse_tool_arguments, router_prompt, router_tools, tool_action,
    Action, FactVersion, Mailbox, RouterDecision,
};
use crate::embeddings::{embedder_source, Embedder, EmbedderSource};
use crate::mlx::complete::{complete_outcome_with_tools, CompletionOutcome};
use crate::mlx::priority::{
    model_call_in_flight, wait_model_free, AskPriorityGuard, ModelFreeWait,
};
use crate::mlx::runtime::{runtime_config, FrontDoor, Runtime};
use crate::store::facts::layer1::{TYPED_KIND_AMOUNT, TYPED_KIND_DEADLINE};
use crate::store::search::SearchHit;

/// How many hits ground an answer — the form's row cap.
const HIT_LIMIT: u32 = 8;

/// Listing questions are sender-diverse: every slot is a DIFFERENT
/// sender, so the cap counts senders, not messages — and a window can
/// hold dozens of distinct automated senders between its human mail.
const LISTING_HIT_LIMIT: u32 = 16;
/// Sized for the tool-call envelope (name + arguments JSON), not bare
/// JSON; a 96-token budget clipped envelopes.
pub(crate) const ROUTER_MAX_TOKENS: u32 = 192;
/// Router decode is ~192 tokens plus prefill; anything beyond this is
/// a wedged sidecar, not a slow one — answer honestly instead of
/// freezing the chat panel.
pub(crate) const ROUTER_READ_TIMEOUT: Duration = Duration::from_secs(12);
pub(crate) const RESPONDER_MAX_TOKENS: u32 = 512;
pub(crate) const MAX_QUESTION_CHARS: usize = 1000;
const ERR_LOCAL_MODEL: &str = "ask requires the local model";
const ERR_EMPTY_QUESTION: &str = "empty question";
const ERR_STORE_INACTIVE: &str = "store inactive";
const ERR_SEARCH_FAILED: &str = "search failed";

/// The fixed error strings grounded_ask may return, byte-pinned by
/// tests and matched on by callers; any other error is transport
/// text.
pub(crate) const GROUNDED_ASK_FIXED_ERRORS: [&str; 4] = [
    ERR_LOCAL_MODEL,
    ERR_EMPTY_QUESTION,
    ERR_STORE_INACTIVE,
    ERR_SEARCH_FAILED,
];

/// The ask was cancelled through its abort flag. Only the GUI ask
/// command passes an abort flag — the headless CLI passes none and
/// can never see this string.
pub(crate) const ERR_ASK_CANCELLED: &str = "ask cancelled";

/// Safety net for waiting out one in-flight background model call.
/// `EXTRACTION_READ_TIMEOUT` (120s) bounds one LLM read and the parse
/// retry ladder runs two attempts, so a healthy tick can legitimately
/// hold the busy claim for about 240s — the cap sits above that so
/// only a genuinely stuck call trips it. The abort flag stays the
/// user's exit for the whole wait.
const WAIT_MODEL_FREE_CAP: std::time::Duration = std::time::Duration::from_secs(300);

/// Cooperative cancellation for in-flight asks: the panel registers
/// one flag per request id, `ask_cancel` arms it, and the ask path
/// honors it at phase boundaries and between stream lines — the model
/// work stops, not just the rendering. A cancel that arrives before
/// the ask registers plants an armed flag so the race closes; a flag
/// retires when its ask settles. Cancels for ids that never register
/// (a stop racing the ask's own settle) leave an armed entry behind —
/// unbounded in principle, one tiny flag per stray click in practice.
#[derive(Default)]
pub struct AskAborts(Mutex<HashMap<u64, Arc<AtomicBool>>>);

impl AskAborts {
    fn flag_for(&self, id: u64) -> Arc<AtomicBool> {
        self.0
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone()
    }

    fn cancel(&self, id: u64) {
        let mut map = self.0.lock().unwrap();
        let flag = map
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)));
        flag.store(true, Ordering::Relaxed);
    }

    fn retire(&self, id: u64) {
        self.0.lock().unwrap().remove(&id);
    }
}

fn ask_cancelled(abort: Option<&AtomicBool>) -> bool {
    abort.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Arm an ask's cancellation flag. Unknown or already-settled ids are
/// no-ops from the caller's perspective — the ask that owns the id
/// observes the flag or never sees it at all.
#[tauri::command]
pub fn ask_cancel(aborts: tauri::State<'_, AskAborts>, request_id: u64) {
    aborts.cancel(request_id);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskPhase {
    SearchingMail,
    Generating,
}

// The Form variant carries the whole typed form inline on purpose:
// events are short-lived in-process, and boxing would ripple through
// every emit site for no latency win.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AskEvent {
    /// `text` is the phase sentence rendered from `fixed.rs`:
    /// English before routing, the routed question language
    /// afterward.
    Status {
        phase: AskPhase,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Delta {
        text: String,
    },
    /// The typed answer form, emitted once finalized — before `Done`,
    /// whose text is the legacy bridge rendering of the same form.
    Form {
        form: AnswerForm,
    },
    Done {
        text: String,
    },
    /// The ask was stopped: no answer exists, the model work was
    /// aborted, and the panel resets to a clean ask state. Terminal —
    /// nothing follows it on the channel.
    Cancelled,
}

/// Grounded chat over the mirror. Router failures answer honestly
/// (unavailability / couldn't-decide messages), never error; only
/// readiness and store state fail hard.
#[tauri::command]
pub async fn ask(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::mlx::MlxServer>,
    aborts: tauri::State<'_, AskAborts>,
    request_id: u64,
    question: String,
    on_event: tauri::ipc::Channel<AskEvent>,
) -> Result<String, String> {
    if !state.is_ready() {
        // A failed spawn and a slow warmup are different truths; the
        // panel's error copy for each says so.
        let failed = state.snapshot().phase == crate::mlx::MlxPhase::Failed;
        return Err(if failed {
            "MLX server failed"
        } else {
            "MLX server is not ready"
        }
        .into());
    }
    let base = state
        .base_url()
        .ok_or_else(|| "MLX server has no base URL".to_string())?;
    let model = state.model().ok_or_else(|| "no model loaded".to_string())?;
    // The ask stage's embedding model resolves env override → bundled
    // resource → the app-data cache (`fetch` never runs here: an
    // incomplete cache means keyword-only, never a download). Resolved
    // here, constructed inside grounded_ask (nothing model-shaped
    // crosses threads).
    let resource_root = app
        .path()
        .resolve("resources", tauri::path::BaseDirectory::Resource)
        .ok();
    let cache_root = app
        .path()
        .app_data_dir()
        .ok()
        .as_deref()
        .map(crate::embeddings::models_home);
    let abort = aborts.flag_for(request_id);

    tauri::async_runtime::spawn_blocking(move || {
        let server = app.try_state::<crate::mlx::MlxServer>();
        let _user_ask = server.as_ref().map(|s| s.yield_guard());
        // External-mode asks point at someone else's server and must
        // take no cross-process ask lock.
        let ask_door =
            (!matches!(runtime_config(), Runtime::External { .. })).then(FrontDoor::from_env);
        let mut emit = |ev: AskEvent| {
            let _ = on_event.send(ev);
        };
        let mut responder = StreamResponder {
            base_url: base.clone(),
            model: model.clone(),
            abort: Some(abort.clone()),
        };
        let store = app.state::<crate::store::Store>();
        let mut trace = None;
        let mut form = None;
        let result = grounded_ask(
            &store,
            &base,
            &model,
            &question,
            resource_root.as_deref(),
            cache_root.as_deref(),
            &mut responder,
            &mut emit,
            &mut trace,
            &mut form,
            ask_door.as_ref(),
            Some(&abort),
        );
        if let Some(aborts) = app.try_state::<AskAborts>() {
            aborts.retire(request_id);
        }
        if matches!(&result, Err(e) if e == ERR_ASK_CANCELLED) {
            emit(AskEvent::Cancelled);
            return Ok(String::new());
        }
        if let Some(trace) = &trace {
            // PII rule: shape fields only — never the question, terms,
            // or contact names. hits=- when no search ran (counts and
            // none actions); outcome=- when the ask failed before one
            // existed. Absence must not log as a zero.
            let hits = match trace.hit_count {
                Some(count) => count.to_string(),
                None => "-".to_string(),
            };
            let outcome = form
                .as_ref()
                .map(|form| outcome_label(form.outcome))
                .unwrap_or("-");
            eprintln!(
                "[anymatter:ask] router action={} provenance={} degraded={} hits={} outcome={}",
                trace.action, trace.provenance, trace.degraded, hits, outcome
            );
        }
        if let Ok(text) = &result {
            emit(AskEvent::Done { text: text.clone() });
        }
        result
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}

/// Ask-stage query embedder: a separate instance from the backfill
/// thread's (nothing model-shaped crosses a thread boundary), resolved
/// lazily on the first term search and held for the ask's lifetime.
/// Every failure — no staged model, open failure, embed failure —
/// answers None and the search runs keyword-only; hybrid search never
/// fails the ask. PII law: only fixed codes reach logs, never the
/// query text.
struct AskEmbedder {
    resource_root: Option<PathBuf>,
    cache_root: Option<PathBuf>,
    embedder: Option<Box<dyn Embedder>>,
    resolved: bool,
}

impl AskEmbedder {
    fn new(resource_root: Option<&Path>, cache_root: Option<&Path>) -> Self {
        Self {
            resource_root: resource_root.map(Path::to_path_buf),
            cache_root: cache_root.map(Path::to_path_buf),
            embedder: None,
            resolved: false,
        }
    }

    /// The query vector for a term search, or None. RouterDecision
    /// carries no raw question text, so the topic is the router's
    /// terms joined by spaces — the same words the keyword arm
    /// searches, minus the FTS quoting (quote syntax would pollute the
    /// embedding input). Scope-only decisions (no terms) have no topic
    /// text and stay keyword-shaped. Resolution is read-only: an
    /// incomplete model cache degrades to keyword-only here, exactly
    /// like a missing model — the download belongs to the backfill
    /// thread alone.
    fn query_vector(&mut self, decision: &RouterDecision) -> Option<Vec<f32>> {
        if decision.action != Action::Search || decision.terms.is_empty() {
            return None;
        }
        if !self.resolved {
            self.resolved = true;
            if let EmbedderSource::Available(embedder) =
                embedder_source(self.resource_root.as_deref(), self.cache_root.as_deref())
            {
                self.embedder = Some(embedder);
            }
        }
        let query = decision.terms.join(" ");
        match self.embedder.as_mut()?.embed_query(&query) {
            Ok(vector) => Some(vector),
            Err(_) => {
                eprintln!("[anymatter:ask] query embed failed (code=ask-embed); keyword-only");
                None
            }
        }
    }
}

/// The ask path's observation clock: wall time, or the instant pinned
/// by ANYMATTER_FIXED_NOW (RFC 3339, e.g. `2026-09-25T00:00:00Z`)
/// for deterministic corpus runs. The env var is this seam's only pin
/// channel; the eval client and the livecheck corpus battery source it
/// from the corpus manifest's `observed_as_of` by default and set it
/// before asking, so operators no longer pin from memory. The value is
/// trimmed before parsing, an honoured pin prints one notice per
/// process (the GUI shares this seam, so a stale inherited pin must be
/// visible), and an unparseable value warns with the raw text only and
/// falls back to wall time — a broken pin must never break asking.
const FIXED_NOW_ENV: &str = "ANYMATTER_FIXED_NOW";

fn ask_now_unix() -> i64 {
    if let Ok(raw) = std::env::var(FIXED_NOW_ENV) {
        match parse_rfc3339_unix(raw.trim()) {
            Some(unix) => {
                notice_fixed_now(raw.trim());
                return unix;
            }
            None => eprintln!(
                "[anymatter:ask] {FIXED_NOW_ENV} is not an RFC 3339 timestamp (\"{raw}\"); using wall clock"
            ),
        }
    }
    wall_now_unix()
}

/// One-time notice per process that the pinned ask clock is active.
/// The eprintln covers every terminal-launched context (where stderr
/// is visible); a Finder/Dock-launched GUI has no visible stderr.
/// That residual is accepted because the env var is operator test
/// tooling — GUI launches don't inherit a shell environment, so a
/// stray pin cannot reach them.
fn notice_fixed_now(pinned: &str) {
    static NOTICED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !NOTICED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("[anymatter:ask] {FIXED_NOW_ENV} pin honored (\"{pinned}\"); ask clock pinned");
    }
}

fn wall_now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Restores `ANYMATTER_FIXED_NOW` to its prior state on drop: test
/// and battery code pins the ask clock through the process
/// environment, and a panic between pin and reset must not leak the
/// pin into whatever runs after the failing scope.
#[cfg(test)]
struct FixedNowGuard {
    prior: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl FixedNowGuard {
    /// Pin the ask clock, restoring the prior value on drop.
    fn set(pin: &str) -> Self {
        let prior = std::env::var_os(FIXED_NOW_ENV);
        std::env::set_var(FIXED_NOW_ENV, pin);
        Self { prior }
    }

    /// Force the wall clock by unsetting the pin, restoring the
    /// prior value on drop.
    fn absent() -> Self {
        let prior = std::env::var_os(FIXED_NOW_ENV);
        std::env::remove_var(FIXED_NOW_ENV);
        Self { prior }
    }
}

#[cfg(test)]
impl Drop for FixedNowGuard {
    fn drop(&mut self) {
        match self.prior.as_ref() {
            Some(value) => std::env::set_var(FIXED_NOW_ENV, value),
            None => std::env::remove_var(FIXED_NOW_ENV),
        }
    }
}

/// A fixed-width ASCII-digit field (`YYYY`, `HH`, …) to its number;
/// anything else, including signs and short fields, is a parse
/// failure. Byte-based so hostile UTF-8 never panics a slice.
fn digit_field(field: &[u8], width: usize) -> Option<i64> {
    if field.len() == width && field.iter().all(|b| b.is_ascii_digit()) {
        std::str::from_utf8(field).ok()?.parse().ok()
    } else {
        None
    }
}

/// Howard Hinnant's days-from-civil — the inverse of fixed.rs's
/// `civil_from_days`: (y, m, d) to days since 1970-01-01.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD` with real calendar bounds (leap years included) to
/// days since the epoch.
fn date_to_days(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year = digit_field(parts.next()?.as_bytes(), 4)?;
    let month = digit_field(parts.next()?.as_bytes(), 2)?;
    let day = digit_field(parts.next()?.as_bytes(), 2)?;
    if parts.next().is_some() {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_len = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=month_len).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// `HH:MM:SS` with optional fractional seconds and a `Z`/`z` or
/// `±HH:MM` zone to (seconds of day, zone offset seconds). A zone is
/// required — a local time pins no clock. All byte-based: the env
/// value is untrusted input and must never panic a str slice.
fn time_and_zone(rest: &str) -> Option<(i64, i64)> {
    let bytes = rest.as_bytes();
    if bytes.len() < 9 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let hour = digit_field(&bytes[..2], 2)?;
    let minute = digit_field(&bytes[3..5], 2)?;
    let second = digit_field(&bytes[6..8], 2)?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let tail = &bytes[8..];
    let zone: &[u8] = if tail.first() == Some(&b'.') {
        let frac = &tail[1..];
        let end = frac
            .iter()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(frac.len());
        if end == 0 {
            return None;
        }
        &frac[end..]
    } else {
        tail
    };
    let offset = match zone {
        b"Z" | b"z" => 0,
        _ => {
            let sign = match zone.first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return None,
            };
            let body = &zone[1..];
            if body.len() != 5 || body[2] != b':' {
                return None;
            }
            let h = digit_field(&body[..2], 2)?;
            let m = digit_field(&body[3..5], 2)?;
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 3600 + m * 60)
        }
    };
    Some((hour * 3600 + minute * 60 + second, offset))
}

/// An RFC 3339 timestamp to unix seconds; `None` for any other shape.
/// Lower-case `t`/`z` separators are accepted, fractional seconds are
/// truncated, and numeric zone offsets denote the same instant as
/// their UTC spelling.
fn parse_rfc3339_unix(raw: &str) -> Option<i64> {
    let (date, rest) = raw.split_once(['T', 't'])?;
    let days = date_to_days(date)?;
    let (seconds_of_day, offset) = time_and_zone(rest)?;
    Some(days * 86_400 + seconds_of_day - offset)
}

/// Every ask after readiness: the loopback gate, question truncation
/// and empty check, store check, router and retrieval wiring, and the
/// ask_once call — the wiring shared by the app command and the
/// headless CLI. `resource_root` and `cache_root` locate the embedding
/// model for hybrid search (env override → bundled resource →
/// app-data cache; read-only — an incomplete cache never downloads
/// here, and the headless CLI passes None for both and falls back to
/// the env override alone). `ask_door` is Some only for sidecar-mode asks: the
/// cross-process ask lock is held across the ask's model calls so
/// extraction loops elsewhere pause; external-mode callers pass None
/// and stay lock-free. `abort` arms cooperative cancellation at the
/// phase boundaries (the GUI passes a flag; the headless CLI passes
/// None) — a cancelled ask returns [`ERR_ASK_CANCELLED`] without an
/// answer. Fixed error strings callers may match on are
/// [`GROUNDED_ASK_FIXED_ERRORS`]; any other error is transport text.
#[allow(clippy::too_many_arguments)]
pub(crate) fn grounded_ask(
    store: &crate::store::Store,
    base_url: &str,
    model: &str,
    question: &str,
    resource_root: Option<&Path>,
    cache_root: Option<&Path>,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
    trace: &mut Option<RouterTrace>,
    form: &mut Option<AnswerForm>,
    ask_door: Option<&FrontDoor>,
    abort: Option<&AtomicBool>,
) -> Result<String, String> {
    if ask_cancelled(abort) {
        return Err(ERR_ASK_CANCELLED.to_string());
    }
    if !is_loopback_base_url(base_url) {
        // Retrieved mail may only reach a loopback model — an
        // external base URL (dev override) must never receive a
        // grounding card.
        return Err(ERR_LOCAL_MODEL.to_string());
    }
    let question: String = question.chars().take(MAX_QUESTION_CHARS).collect();
    if question.trim().is_empty() {
        return Err(ERR_EMPTY_QUESTION.to_string());
    }
    if store.with_conn(|_| ()).is_none() {
        return Err(ERR_STORE_INACTIVE.to_string());
    }
    let now_unix = ask_now_unix();
    // The mirror's import gap, read at ask time: an empty search
    // answers with the still-reading caveat while it is open. None
    // when caught up or no mail database is attached.
    let import_gap = store.with_conn(crate::store::sync::mirror_gap).flatten();

    let mut router = ToolsRouter { base_url, model };
    let mut selector = picker::MlxSectionSelector::new(base_url, model);
    let mut oneliner = oneliner::MlxOneLinerSelector::new(base_url, model);
    let mut ask_embedder = AskEmbedder::new(resource_root, cache_root);
    let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
        // The ONNX embed runs outside the store hold; knn and
        // hydration run inside it (short-hold contract).
        let query_vector = ask_embedder.query_vector(decision);
        store
            .with_conn(|conn| execute(conn, decision, now_unix, query_vector.as_deref()))
            .ok_or_else(|| ERR_STORE_INACTIVE.to_string())?
            .map_err(|_| ERR_SEARCH_FAILED.to_string())
    };
    let _ask_priority = ask_door.and_then(|door| AskPriorityGuard::acquire_responsive(door, abort));
    if ask_cancelled(abort) {
        return Err(ERR_ASK_CANCELLED.to_string());
    }
    if let Some(result) =
        ask_door.and_then(|door| wait_out_busy_model(door, abort, WAIT_MODEL_FREE_CAP, emit, form))
    {
        return result;
    }
    ask_once(
        &question,
        &mut exec,
        &mut router,
        responder,
        &mut selector,
        &mut oneliner,
        emit,
        trace,
        form,
        import_gap,
    )
}

/// The ask-side busy wait: the ask lock stops background loops from
/// STARTING new calls, but the single-slot server may still be
/// computing one that started earlier — wait it out instead of racing
/// the slot and dying on the router call's read timeout. Emits the
/// waiting status (re-emitted periodically so a long wait reads as
/// alive), honors the abort flag on the wait's own poll cadence, and
/// on the safety-net cap delivers the busy advisory like any other
/// fixed sentence. `None` means the slot was free — proceed normally.
#[allow(clippy::manual_is_multiple_of)]
fn wait_out_busy_model(
    door: &FrontDoor,
    abort: Option<&AtomicBool>,
    cap: Duration,
    emit: &mut dyn FnMut(AskEvent),
    form: &mut Option<AnswerForm>,
) -> Option<Result<String, String>> {
    if !model_call_in_flight(door) {
        return None;
    }
    emit(AskEvent::Status {
        phase: AskPhase::SearchingMail,
        text: Some(fixed::phase_waiting_model(Lang::En)),
    });
    // Re-emit the waiting status every ~10s (50 poll intervals) so a
    // long wait stays visibly alive.
    let mut polls: u32 = 0;
    let mut on_poll = || {
        polls += 1;
        if polls % 50 == 0 {
            emit(AskEvent::Status {
                phase: AskPhase::SearchingMail,
                text: Some(fixed::phase_waiting_model(Lang::En)),
            });
        }
    };
    match wait_model_free(door, abort, cap, &mut on_poll) {
        ModelFreeWait::Free => None,
        ModelFreeWait::Aborted => Some(Err(ERR_ASK_CANCELLED.to_string())),
        ModelFreeWait::TimedOut => {
            deliver_form(bare_form(Outcome::Unavailable, Lang::En), emit, form);
            Some(Ok(fixed::busy(Lang::En)))
        }
    }
}

/// Loopback-only base URLs: http scheme, host exactly `127.0.0.1`,
/// `localhost`, or `::1` (bracketed or bare), any port. A suffix or
/// subdomain lookalike (`127.0.0.1.evil.com`) is a different host and
/// rejected; https is rejected.
pub(crate) fn is_loopback_base_url(base_url: &str) -> bool {
    let Some(authority) = base_url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
    else {
        return false;
    };
    if let Some(bracketed) = authority.strip_prefix('[') {
        return bracketed
            .split_once(']')
            .is_some_and(|(host, _)| host == "::1");
    }
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    match host.rsplit_once(':') {
        // host:port with a colon-free host — an unbracketed IPv6
        // literal (two or more colons) falls through as the whole
        // host, since real host:port IPv6 is always bracketed.
        Some((named, port)) if !named.is_empty() && !port.is_empty() && !named.contains(':') => {
            matches!(named, "127.0.0.1" | "localhost")
        }
        _ => matches!(host, "127.0.0.1" | "localhost" | "::1"),
    }
}

/// Streams the responder call over the shared mlx SSE path. A trait
/// (not a closure) because closures taking `&mut dyn FnMut` arguments
/// cannot coerce to the higher-ranked trait object ask_once needs.
pub(crate) trait Responder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String>;
}

struct StreamResponder {
    base_url: String,
    model: String,
    /// Cancellation flag checked between stream lines: a stopped ask
    /// drops the stream instead of reading the generation out.
    abort: Option<Arc<AtomicBool>>,
}

impl Responder for StreamResponder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "max_tokens": RESPONDER_MAX_TOKENS,
            "stream": true,
        });
        crate::mlx::stream_completion(&self.base_url, body, on_delta, self.abort.as_deref())
    }
}

pub(crate) enum Retrieval {
    Hits {
        hits: Vec<SearchHit>,
        total_matched: usize,
        directory: identity::Directory,
        order: HitOrder,
    },
    Counts(executor::CountsSummary),
    Senders(senders::rollup::SenderRollup),
    Facts(FactsLookup),
}

/// Which retrieval shape produced the hits — row capping depends on
/// it: a conversation keeps its newest tail, a listing goes wider;
/// every other shape's rows already arrive newest-first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HitOrder {
    Newest,
    Conversation,
    Listing,
}

/// Decision provenance: where the executed decision came from — the
/// model's first tool call, the corrective retry's, or the two
/// honest terminals (endpoint unavailable / model could not decide).
pub(crate) const ROUTE_MODEL: &str = "model";
pub(crate) const ROUTE_RETRIED: &str = "retried";
pub(crate) const ROUTE_UNAVAILABLE: &str = "unavailable";
pub(crate) const ROUTE_UNDECIDED: &str = "undecided";

/// The router LLM call with the corrective-retry seam: `None` is the
/// first shot; `Some((failed, instruction))` sends the failed
/// assistant reply back for one correction under the given
/// instruction. Injected so tests can script outcomes.
pub(crate) trait Router {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String>;
}

/// The live router over the tools seam: prompt + function-calling
/// menu, `enable_thinking: false`, and deliberately no tool_choice
/// (no local runtime honors it — forcing is structural: menu + one
/// corrective retry + honest failure).
pub(crate) struct ToolsRouter<'a> {
    pub(crate) base_url: &'a str,
    pub(crate) model: &'a str,
}

impl Router for ToolsRouter<'_> {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        let mut messages = vec![serde_json::json!({ "role": "user", "content": prompt })];
        if let Some((failed, instruction)) = corrective_for {
            // Protocol-correct echo of the failed turn. A prose reply
            // echoes as plain assistant content; a tool attempt echoes
            // as the assistant turn carrying its tool_calls, followed
            // by a tool-role message keyed to the call id — the OpenAI
            // conversation shape a tool call obligates. The tool-role
            // string matches the instruction class: a call that was
            // valid minus the language tag is told exactly that, not
            // that its arguments were invalid.
            let tool_reply = if instruction == missing_lang_instruction() {
                crate::ask::router::MISSING_LANG_TOOL_REPLY
            } else {
                crate::ask::router::INVALID_TOOL_REPLY
            };
            match &failed.tool_calls {
                Some(call) => {
                    messages.push(serde_json::json!({
                        "role": "assistant", "content": failed.content,
                        "tool_calls": [ { "id": "c0", "type": "function",
                            "function": { "name": call.name, "arguments": call.arguments } } ]
                    }));
                    messages.push(serde_json::json!({
                        "role": "tool", "tool_call_id": "c0",
                        "content": tool_reply
                    }));
                }
                None => {
                    messages.push(
                        serde_json::json!({ "role": "assistant", "content": failed.content }),
                    );
                }
            }
            messages.push(serde_json::json!({
                "role": "user", "content": instruction
            }));
        }
        complete_outcome_with_tools(
            self.base_url,
            self.model,
            serde_json::Value::Array(messages),
            ROUTER_MAX_TOKENS,
            ROUTER_READ_TIMEOUT,
            0.0,
            &router_tools(),
        )
    }
}

/// The routed outcome for one question: a decision with its
/// provenance, or one of the two honest terminals.
pub(crate) enum RouteOutcome {
    Decided {
        decision: RouterDecision,
        provenance: &'static str,
        degraded: bool,
    },
    Unavailable,
    Undecided,
}

/// Turn a tool-call reply into a decision: the tool NAME selects the
/// action; the arguments STRING climbs the parse ladder. `None` is
/// bad output — unknown tool, unsalvageable arguments, or no tool
/// call at all (prose reply).
fn decide(outcome: &CompletionOutcome) -> Option<RouterDecision> {
    let call = outcome.tool_calls.as_ref()?;
    let action = tool_action(&call.name)?;
    parse_tool_arguments(action, &call.arguments)
}

/// One router call plus at most one corrective retry. A transport
/// failure never retries — Unavailable. A reply with no usable tool
/// call gets exactly one retry carrying the failure back, then
/// Undecided. A usable decision missing its language tag gets the
/// same single retry, and that retry can only improve it: a retry
/// that fails at the transport or comes back unusable proceeds with
/// the FIRST decision in English — a missing tag never discards an
/// otherwise-good answer. A decision from a length-truncated reply
/// keeps the degraded flag.
pub(crate) fn route_question(question: &str, router: &mut dyn Router) -> RouteOutcome {
    let prompt = router_prompt(question);
    let truncated =
        |outcome: &CompletionOutcome| outcome.finish_reason.as_deref() == Some("length");
    let first = match router.call(&prompt, None) {
        Ok(outcome) => outcome,
        Err(_) => return RouteOutcome::Unavailable,
    };
    match decide(&first) {
        Some(decision) if decision.lang.is_some() => RouteOutcome::Decided {
            decision,
            provenance: ROUTE_MODEL,
            degraded: truncated(&first),
        },
        usable => {
            // A usable decision missing its language tag is
            // correctable like an unusable reply — the instruction
            // names the gap. `usable` doubles as the floor: Some means
            // a first decision exists to fall back to when the retry
            // cannot improve on it.
            let missing_lang = usable.is_some();
            let instruction = if missing_lang {
                missing_lang_instruction()
            } else {
                corrective_instruction()
            };
            let retry = match router.call(&prompt, Some((&first, instruction))) {
                Ok(outcome) => outcome,
                Err(_) => return retry_floor(usable, truncated(&first), true),
            };
            match (usable, decide(&retry)) {
                (_, Some(decision)) => RouteOutcome::Decided {
                    decision,
                    provenance: ROUTE_RETRIED,
                    degraded: truncated(&retry),
                },
                (first_decision, None) => retry_floor(first_decision, truncated(&first), false),
            }
        }
    }
}

/// Where a failed retry lands: the missing-lang class proceeds with
/// its first (usable, languageless) decision under the retried
/// provenance — the English default happens at the caller. The
/// unusable-call class has no first decision to keep, so its honest
/// terminals stand: Undecided for a bad retry, Unavailable for a
/// transport failure.
fn retry_floor(
    usable: Option<RouterDecision>,
    degraded: bool,
    transport_failed: bool,
) -> RouteOutcome {
    match usable {
        Some(decision) => RouteOutcome::Decided {
            decision,
            provenance: ROUTE_RETRIED,
            degraded,
        },
        None if transport_failed => RouteOutcome::Unavailable,
        None => RouteOutcome::Undecided,
    }
}

/// The decision trace for one ask: what the router decided, where the
/// decision came from, and what retrieval found. Travels in the
/// headless envelope; the GUI logs only its non-PII shape fields
/// (never question text, terms, or contact names).
#[derive(Clone, Debug, Serialize)]
pub(crate) struct RouterTrace {
    pub(crate) action: &'static str,
    pub(crate) sender: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) mailbox: &'static str,
    pub(crate) order: Option<&'static str>,
    pub(crate) since_days: Option<u32>,
    pub(crate) terms: Vec<String>,
    pub(crate) unread_only: bool,
    pub(crate) conversation: bool,
    /// model | retried | unavailable | undecided — where the outcome
    /// came from.
    pub(crate) provenance: &'static str,
    /// The deterministic who-is guard rewrote the decision: the
    /// shape is the guard's, not the model's.
    pub(crate) backstop: bool,
    /// The decision should not be fully trusted: its source reply was
    /// truncated mid-decision, or no decision exists at all
    /// (unavailable/undecided terminals).
    pub(crate) degraded: bool,
    pub(crate) hit_count: Option<usize>,
    /// Narrowed sender-list verification counts: how many rows the
    /// picker selected, how many the one-liner verified into the
    /// answer, and how many verdicts filtered out (off-topic or
    /// fail-closed). None on every other path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) picked: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verified: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) filtered: Option<u32>,
}

/// Trace for the two unrouted terminals: no decision fields exist,
/// so the action slot carries the terminal name.
fn unrouted_trace(action: &'static str, provenance: &'static str) -> RouterTrace {
    RouterTrace {
        action,
        sender: None,
        to: None,
        mailbox: "any",
        order: None,
        since_days: None,
        terms: Vec::new(),
        unread_only: false,
        conversation: false,
        provenance,
        backstop: false,
        degraded: true,
        hit_count: None,
        picked: None,
        verified: None,
        filtered: None,
    }
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::None => "none",
        Action::Search => "search",
        Action::Counts => "counts",
        Action::Senders => "senders",
        Action::Facts => "facts",
    }
}

fn mailbox_label(mailbox: Mailbox) -> &'static str {
    match mailbox {
        Mailbox::Any => "any",
        Mailbox::Inbox => "inbox",
        Mailbox::Sent => "sent",
    }
}

fn order_label(order: crate::ask::router::Order) -> &'static str {
    match order {
        crate::ask::router::Order::Recent => "recent",
    }
}

/// Which retrieval shape the decision produces: conversations are
/// chronological, listings sender-diverse, every other search
/// newest-first.
fn hit_order(listing: bool, thread_shaped: bool) -> HitOrder {
    if thread_shaped {
        HitOrder::Conversation
    } else if listing {
        HitOrder::Listing
    } else {
        HitOrder::Newest
    }
}

/// Resolve the router's named sender/to against the directory into
/// address scopes (raw values pass through when unresolved).
fn scopes_for(
    directory: &identity::Directory,
    decision: &RouterDecision,
) -> executor::ContactScopes {
    executor::ContactScopes {
        senders: directory.scope_for(decision.sender.as_deref()),
        recipients: directory.scope_for(decision.to.as_deref()),
    }
}

/// "Mail I sent" from anyone but the user is a router field mix-up:
/// sent mail is FROM the user, TO the contact. When the sent mailbox
/// is scoped and the named sender is not one of the user's own
/// addresses, the contact belongs on the recipient side.
fn swap_misfiled_sent_sender(
    scopes: &mut executor::ContactScopes,
    mailbox: crate::ask::router::Mailbox,
    own_addresses: &[String],
) {
    let sender_is_own = scopes.senders.iter().any(|sender| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(sender))
    });
    if mailbox == crate::ask::router::Mailbox::Sent
        && !scopes.senders.is_empty()
        && scopes.recipients.is_empty()
        && !sender_is_own
    {
        scopes.recipients = std::mem::take(&mut scopes.senders);
    }
}

/// When the router fills BOTH fields, it often names the user as the
/// sender — and sender columns hold addresses, so a persona name (or
/// a redundant own address) ANDs the query to zero beside an already
/// named recipient. A recipient-side own filter is also redundant:
/// "to me" is the mailbox's business. Standalone, an own sender scope
/// stays — it means "from my alt address".
fn drop_redundant_own_scopes(
    scopes: &mut executor::ContactScopes,
    directory: &identity::Directory,
    own_addresses: &[String],
) {
    if scopes.recipients.is_empty() {
        return;
    }
    let is_own = |value: &str| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(value))
            || directory.own().iter().any(|(address, name)| {
                address.eq_ignore_ascii_case(value) || name.eq_ignore_ascii_case(value)
            })
    };
    scopes.senders.retain(|sender| !is_own(sender));
    scopes.recipients.retain(|recipient| !is_own(recipient));
}

fn listing_or_default(decision: &RouterDecision, scopes: &executor::ContactScopes) -> u32 {
    if executor::is_listing_decision(decision, scopes) {
        LISTING_HIT_LIMIT
    } else {
        HIT_LIMIT
    }
}

/// Contact-scoped search with a degradation ladder for router noise:
/// incidental terms ("forgot", "reply", "content") drop when the
/// result is empty AND some real filter remains to make the retry
/// meaningful — a contact scope, a mailbox hint, an unread filter, or
/// a time window. A bare keyword search that finds nothing keeps its
/// honest "no match". Lower rungs: a FABRICATED address — the router
/// doubling a bare name into a domain ("zorbia@zorbia.com", local
/// part equals the domain label) — relaxes to that name.
fn search_with_term_fallback(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    scopes: &executor::ContactScopes,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    // The flag reports whether the hits came from the sender-diverse
    // listing path — the card header must describe the retrieval that
    // actually ran, and the term-drop retry turns a scoped query into
    // a listing mid-ladder.
    let limit_for = |d: &RouterDecision| listing_or_default(d, scopes);
    let outcome = executor::search_decision(
        conn,
        decision,
        scopes,
        now_unix,
        limit_for(decision),
        query_vector,
    )?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    let has_contact = !(scopes.senders.is_empty() && scopes.recipients.is_empty());
    let meaningful_retry = has_contact
        || decision.mailbox != crate::ask::router::Mailbox::Any
        || decision.unread_only
        || decision.since_days.is_some();
    if decision.terms.is_empty() || !meaningful_retry {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    // The retry rungs drop the terms, so the vector arm has no topic
    // text — they run keyword/listing shaped exactly as before.
    let relaxed = RouterDecision {
        terms: Vec::new(),
        ..decision.clone()
    };
    let listing = executor::is_listing_decision(&relaxed, scopes);
    let outcome =
        executor::search_decision(conn, &relaxed, scopes, now_unix, limit_for(&relaxed), None)?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, listing));
    }
    let loosened = defabricated_scopes(scopes);
    if loosened.senders != scopes.senders || loosened.recipients != scopes.recipients {
        return executor::search_decision(
            conn,
            &relaxed,
            &loosened,
            now_unix,
            limit_for(&relaxed),
            None,
        )
        .map(|outcome| (outcome, listing));
    }
    Ok((outcome, listing))
}
/// "name@name.tld" is the router inventing an address from a bare
/// name; the name itself is what the question used.
fn defabricated_scopes(scopes: &executor::ContactScopes) -> executor::ContactScopes {
    fn defabricate(values: &[String]) -> Vec<String> {
        values
            .iter()
            .map(|value| match value.split_once('@') {
                Some((local, domain))
                    if !local.is_empty()
                        && local
                            .eq_ignore_ascii_case(domain.split('.').next().unwrap_or_default()) =>
                {
                    local.to_string()
                }
                _ => value.clone(),
            })
            .collect()
    }
    executor::ContactScopes {
        senders: defabricate(&scopes.senders),
        recipients: defabricate(&scopes.recipients),
    }
}

/// Conversation retrieval with a router-rescue ladder: a lost contact
/// is mined from the decision's terms (a term naming a known person —
/// or any name-like word — scopes the thread via involvement
/// matching), and a mined thread that comes back empty falls through
/// to the ordinary term search, so topic-shaped questions never
/// regress.
fn conversation_retrieval(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    directory: &identity::Directory,
    scopes: &executor::ContactScopes,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    let mut conv_scopes = executor::ContactScopes {
        senders: scopes.senders.clone(),
        recipients: scopes.recipients.clone(),
    };
    if conv_scopes.senders.is_empty() && conv_scopes.recipients.is_empty() {
        for term in &decision.terms {
            let mined = directory.scope_for(Some(term));
            if !mined.is_empty() {
                conv_scopes.senders = mined;
                break;
            }
        }
    }
    if !conv_scopes.senders.is_empty() || !conv_scopes.recipients.is_empty() {
        let hits = executor::conversation_hits(conn, &conv_scopes)?;
        if !hits.is_empty() {
            // A conversation is the whole retrieval — its hit list is
            // the match count, not a truncation of a wider set.
            let total = hits.len();
            return Ok((
                executor::SearchOutcome {
                    hits,
                    total_matched: total,
                },
                true,
            ));
        }
    }
    search_with_term_fallback(conn, decision, scopes, now_unix, query_vector)
}

pub(crate) fn execute(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<Retrieval, rusqlite::Error> {
    match decision.action {
        Action::Counts => {
            let directory = identity::Directory::load(conn)?;
            let scopes = scopes_for(&directory, decision);
            Ok(Retrieval::Counts(executor::counts(
                conn, decision, &scopes, now_unix,
            )?))
        }
        Action::Senders => {
            let window_days = decision
                .since_days
                .unwrap_or(senders::rollup::DEFAULT_WINDOW_DAYS);
            Ok(Retrieval::Senders(senders::rollup::sender_rollup(
                conn,
                now_unix,
                window_days,
            )?))
        }
        Action::Facts => {
            let kind = decision.kind.as_deref().unwrap_or_default();
            let subject = decision.subject.as_deref().unwrap_or_default();
            let version = decision.version.unwrap_or(FactVersion::Current);
            Ok(Retrieval::Facts(facts::lookup_facts(
                conn, kind, subject, version,
            )?))
        }
        Action::Search => {
            let directory = identity::Directory::load(conn)?;
            let own = executor::own_addresses(conn)?;
            let mut scopes = scopes_for(&directory, decision);
            swap_misfiled_sent_sender(&mut scopes, decision.mailbox, &own);
            drop_redundant_own_scopes(&mut scopes, &directory, &own);
            let (outcome, order) = if decision.conversation {
                let (outcome, thread_shaped) = conversation_retrieval(
                    conn,
                    decision,
                    &directory,
                    &scopes,
                    now_unix,
                    query_vector,
                )?;
                (outcome, hit_order(false, thread_shaped))
            } else {
                let (outcome, listing) =
                    search_with_term_fallback(conn, decision, &scopes, now_unix, query_vector)?;
                (outcome, hit_order(listing, false))
            };
            Ok(Retrieval::Hits {
                hits: outcome.hits,
                total_matched: outcome.total_matched,
                directory,
                order,
            })
        }
        // ask_once answers "none" questions without retrieving.
        Action::None => Ok(Retrieval::Hits {
            hits: Vec::new(),
            total_matched: 0,
            directory: identity::Directory::from_rows(Vec::new(), Vec::new()),
            order: HitOrder::Newest,
        }),
    }
}

/// The full ask flow with every effect injected: store access, the
/// router LLM call, the sender-list selection/one-liner seams, the
/// one remaining responder call, and event emission. Search, counts,
/// and plain sender-list decisions answer as typed forms rendered by
/// code — no narration call; only the tool-less answer_directly path
/// (and the narrowed sender-list verification) produce model calls.
/// Routing is honest: a transport failure answers with the
/// unavailability message (never retried); a reply with no usable
/// tool call gets ONE corrective retry, then the couldn't-decide
/// message; a usable decision missing its language tag gets the same
/// single retry, and when that retry fails or turns unusable the
/// FIRST decision proceeds in English. A routed decision whose
/// reply stopped at the token limit is still executed when the parse
/// ladder repairs it, but the trace keeps the degraded flag.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_once(
    question: &str,
    exec: &mut dyn FnMut(&RouterDecision) -> Result<Retrieval, String>,
    router: &mut dyn Router,
    responder: &mut dyn Responder,
    selector: &mut dyn picker::SectionSelector,
    oneliner: &mut dyn oneliner::OneLinerSelector,
    emit: &mut dyn FnMut(AskEvent),
    trace: &mut Option<RouterTrace>,
    form: &mut Option<AnswerForm>,
    import_gap: Option<(u64, u64)>,
) -> Result<String, String> {
    // The routed language arrives only with a decision; until then
    // the standing sentence is English.
    emit(AskEvent::Status {
        phase: AskPhase::SearchingMail,
        text: Some(fixed::phase_searching(Lang::En)),
    });
    let (decision, provenance, degraded) = match route_question(question, router) {
        RouteOutcome::Decided {
            decision,
            provenance,
            degraded,
        } => (decision, provenance, degraded),
        RouteOutcome::Unavailable => {
            *trace = Some(unrouted_trace("unavailable", ROUTE_UNAVAILABLE));
            deliver_form(bare_form(Outcome::Unavailable, Lang::En), emit, form);
            return Ok(fixed::unavailable(Lang::En));
        }
        RouteOutcome::Undecided => {
            *trace = Some(unrouted_trace("undecided", ROUTE_UNDECIDED));
            deliver_form(bare_form(Outcome::Undecided, Lang::En), emit, form);
            return Ok(fixed::undecided(Lang::En));
        }
    };
    let (decision, backstop) = apply_who_is_backstop(question, decision);
    let (decision, conversation_backstop) = apply_conversation_backstop(question, decision);
    let lang = decision.lang.unwrap_or(Lang::En);
    *trace = Some(RouterTrace {
        action: action_label(decision.action),
        sender: decision.sender.clone(),
        to: decision.to.clone(),
        mailbox: mailbox_label(decision.mailbox),
        order: decision.order.map(order_label),
        since_days: decision.since_days,
        terms: decision.terms.clone(),
        unread_only: decision.unread_only,
        conversation: decision.conversation,
        provenance,
        backstop: backstop || conversation_backstop,
        degraded,
        hit_count: None,
        picked: None,
        verified: None,
        filtered: None,
    });
    if decision.action == Action::None {
        emit(AskEvent::Status {
            phase: AskPhase::Generating,
            text: Some(fixed::phase_generating(lang)),
        });
        let messages = plain_messages(question);
        let answer = stream_answer(&messages.system, &messages.user, responder, emit)?;
        let mut direct = bare_form(Outcome::Answered, lang);
        direct.tool = Some("answer_directly".to_string());
        direct.plain_text = Some(answer.clone());
        deliver_form(direct, emit, form);
        return Ok(answer);
    }
    let retrieval = exec(&decision)?;
    if let (Some(trace), Retrieval::Hits { total_matched, .. }) = (trace.as_mut(), &retrieval) {
        trace.hit_count = Some(*total_matched);
    }
    if let (Some(trace), Retrieval::Senders(rollup)) = (trace.as_mut(), &retrieval) {
        trace.hit_count = Some(rollup.people.len());
    }
    match retrieval {
        Retrieval::Counts(c) => {
            let breakdown = CountBreakdown {
                total: c.total.max(0) as u64,
                unread: c.unread.max(0) as u64,
                sender: decision.sender.clone(),
                to: decision.to.clone(),
                since_days: decision.since_days,
                unread_only: decision.unread_only,
                mailbox: Some(mailbox_label(decision.mailbox).to_string()),
            };
            let answer = fixed::counts_sentence(
                lang,
                breakdown.total,
                breakdown.unread,
                decision.sender.as_deref(),
                decision.to.as_deref(),
                decision.since_days,
                decision.unread_only,
                Some(mailbox_label(decision.mailbox)),
            );
            let mut counted = bare_form(Outcome::Answered, lang);
            counted.tool = Some("count_mail".to_string());
            counted.counts = Some(breakdown);
            deliver_form(counted, emit, form);
            Ok(answer)
        }
        Retrieval::Facts(lookup) => {
            let Some(fact) = lookup.found else {
                let mut empty = bare_form(Outcome::NoMatch, lang);
                empty.tool = Some("lookup_facts".to_string());
                deliver_form(empty, emit, form);
                return Ok(fixed::no_match(lang));
            };
            let value_line = match fact.kind.as_str() {
                TYPED_KIND_DEADLINE => fact.value_date.as_deref().unwrap_or(&fact.value),
                _ => fact.value.as_str(),
            };
            let answer = match decision.version {
                Some(FactVersion::Previous) => fixed::facts_previous_sentence(lang, value_line),
                Some(FactVersion::Current) | None => fixed::facts_sentence(lang, value_line),
            };
            let mut answered = bare_form(Outcome::Answered, lang);
            answered.tool = Some("lookup_facts".to_string());
            answered.value = Some(facts_form_value(&fact));
            let mut note = match decision.version {
                Some(FactVersion::Previous) => fixed::facts_previous_note(
                    lang,
                    &fact.kind,
                    fact.source_subject.as_deref(),
                    fact.source_date_unix_s,
                ),
                Some(FactVersion::Current) | None => fixed::facts_note(
                    lang,
                    &fact.kind,
                    fact.source_subject.as_deref(),
                    fact.source_date_unix_s,
                ),
            };
            // The serve stays — rejections never serve — but the note
            // tells the truth about the newer dismissed value.
            if lookup.newer_rejected {
                note.push_str(" — ");
                note.push_str(fixed::rejected_newer_note(lang));
            }
            answered.notes = vec![NoteLine {
                row_index: 0,
                text: note,
            }];
            deliver_form(answered, emit, form);
            Ok(answer)
        }
        Retrieval::Senders(rollup) => Ok(sender_list_outcome(
            rollup,
            &decision.terms,
            lang,
            decision
                .since_days
                .unwrap_or(senders::rollup::DEFAULT_WINDOW_DAYS),
            selector,
            oneliner,
            emit,
            form,
            trace,
            import_gap,
        )),
        // A question about a person that retrieved nothing is answered
        // by code — the literal refusal, no model call to confabulate.
        // While the mirror still has an import gap, every empty
        // terminal carries the still-reading caveat with live counts.
        Retrieval::Hits { hits, .. } if hits.is_empty() => {
            let answer = match person_named(&decision) {
                Some(name) => match import_gap {
                    Some((mirrored, total)) => format!(
                        "{}\n{}",
                        fixed::person_refusal(lang, name),
                        fixed::still_reading_note(lang, mirrored, total)
                    ),
                    None => fixed::person_refusal(lang, name),
                },
                None => match import_gap {
                    Some((mirrored, total)) => fixed::no_match_still_reading(lang, mirrored, total),
                    None => fixed::no_match(lang),
                },
            };
            let mut empty = bare_form(Outcome::NoMatch, lang);
            empty.tool = Some("search_mail".to_string());
            deliver_form(empty, emit, form);
            Ok(answer)
        }
        Retrieval::Hits {
            hits,
            directory,
            order,
            ..
        } => {
            let rows = form_rows(&hits, order, &directory);
            let answer = fixed::search_rows(lang, &rows);
            let mut found = bare_form(Outcome::Answered, lang);
            found.tool = Some("search_mail".to_string());
            found.rows = rows;
            deliver_form(found, emit, form);
            Ok(answer)
        }
    }
}

/// The typed slot a resolved fact fills, straight from stored values:
/// a deadline's ISO date, an amount's parsed canonical number, a
/// promise/status as the stored text. A missing or off-contract typed
/// value degrades to the sanitized stored text — a hit never ships an
/// empty value, and a date slot never carries a string the
/// "YYYY-MM-DD" envelope contract would refuse.
fn facts_form_value(fact: &ResolvedFact) -> FormValue {
    match fact.kind.as_str() {
        TYPED_KIND_DEADLINE => match fact.value_date.as_deref() {
            Some(date) if NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() => {
                FormValue::date(date)
            }
            _ => FormValue::text(&fixed::sanitize_line(&fact.value)),
        },
        TYPED_KIND_AMOUNT => fact
            .value_number
            .as_deref()
            .and_then(|number| number.parse::<f64>().ok())
            .map(FormValue::number)
            .unwrap_or_else(|| FormValue::text(&fixed::sanitize_line(&fact.value))),
        _ => FormValue::text(&fixed::sanitize_line(&fact.value)),
    }
}

/// A form with no payload: the terminal and refusal shape shared by
/// every outcome that carries neither rows, counts, nor prose.
fn bare_form(outcome: Outcome, lang: Lang) -> AnswerForm {
    AnswerForm {
        outcome,
        lang,
        tool: None,
        rows: Vec::new(),
        counts: None,
        plain_text: None,
        notes: Vec::new(),
        dropped_rows: 0,
        value: None,
    }
}

/// Deliver the sender-list answer for a decided `list_senders` call.
/// Without terms the answer is deterministic — a people-count lead,
/// every person row, and the automated-mail sentence, zero model
/// calls. With terms the picker selects and the one-liner verifies;
/// the two honest picker terminals (unusable, unavailable) answer
/// with their fixed sentences and never fake rows. `window_days` is
/// the window actually used (post-clamp, default included) — the
/// lead and window sentences state it.
#[allow(clippy::too_many_arguments)]
fn sender_list_outcome(
    rollup: senders::rollup::SenderRollup,
    terms: &[String],
    lang: Lang,
    window_days: u32,
    selector: &mut dyn picker::SectionSelector,
    oneliner: &mut dyn oneliner::OneLinerSelector,
    emit: &mut dyn FnMut(AskEvent),
    form: &mut Option<AnswerForm>,
    trace: &mut Option<RouterTrace>,
    import_gap: Option<(u64, u64)>,
) -> String {
    if terms.is_empty() {
        let rows = sender_list::person_rows(&rollup);
        let automated = fixed::automated_counts_line(lang, &rollup.automated);
        if rows.is_empty() {
            // Zero people is the no-match sentence shape: a
            // people-count lead would promise rows that never come.
            // Automated mail, when present, still ships under it.
            let mut answer = fixed::sender_no_match(lang);
            if let Some((mirrored, total)) = import_gap {
                answer.push('\n');
                answer.push_str(&fixed::still_reading_note(lang, mirrored, total));
            }
            let mut plain = None;
            if let Some(automated) = automated.as_deref() {
                answer.push('\n');
                answer.push_str(automated);
                plain = Some(answer.clone());
            }
            let mut no_people = bare_form(
                if automated.is_some() {
                    Outcome::Answered
                } else {
                    Outcome::NoMatch
                },
                lang,
            );
            no_people.tool = Some("list_senders".to_string());
            no_people.plain_text = plain;
            deliver_form(no_people, emit, form);
            return answer;
        }
        let lead = fixed::people_count_lead(lang, rows.len() as u64, window_days);
        let bridge = fixed::sender_list_bridge(lang, &rows, &[], automated.as_deref());
        let answer = format!("{lead}\n{bridge}");
        let mut answered = bare_form(Outcome::Answered, lang);
        answered.tool = Some("list_senders".to_string());
        answered.rows = rows;
        // The GUI replaces the bridge text with the form, so the
        // lead sentence rides plain_text to stay visible there.
        let mut plain = lead;
        if let Some(automated) = automated.as_deref() {
            plain.push('\n');
            plain.push_str(automated);
        }
        answered.plain_text = Some(plain);
        deliver_form(answered, emit, form);
        return answer;
    }
    let criterion = terms
        .iter()
        .map(|term| fixed::sanitize_line(term))
        .collect::<Vec<_>>()
        .join(" ");
    match sender_list::narrowed(&rollup, &criterion, lang, selector, oneliner) {
        sender_list::Narrowed::Unavailable => {
            let mut unavailable = bare_form(Outcome::Unavailable, lang);
            unavailable.tool = Some("list_senders".to_string());
            deliver_form(unavailable, emit, form);
            fixed::unavailable(lang)
        }
        sender_list::Narrowed::Unusable => {
            let mut undecided = bare_form(Outcome::Undecided, lang);
            undecided.tool = Some("list_senders".to_string());
            deliver_form(undecided, emit, form);
            fixed::undecided(lang)
        }
        sender_list::Narrowed::NoMatch {
            dropped_rows,
            picked,
            filtered,
        } => {
            record_sender_verification(trace, picked, 0, filtered);
            let mut empty = bare_form(Outcome::NoMatch, lang);
            empty.tool = Some("list_senders".to_string());
            empty.dropped_rows = dropped_rows;
            let mut answer = fixed::narrowed_sender_no_match(lang);
            if dropped_rows > 0 {
                answer.push('\n');
                answer.push_str(&fixed::dropped_entries_note(lang, dropped_rows));
            }
            if let Some((mirrored, total)) = import_gap {
                answer.push('\n');
                answer.push_str(&fixed::still_reading_note(lang, mirrored, total));
            }
            deliver_form(empty, emit, form);
            answer
        }
        sender_list::Narrowed::Answer {
            rows,
            notes,
            dropped_rows,
            picked,
            filtered,
        } => {
            record_sender_verification(trace, picked, rows.len() as u32, filtered);
            let mut answer = fixed::sender_list_bridge(lang, &rows, &notes, None);
            answer.push('\n');
            answer.push_str(&fixed::sender_window_note(lang, window_days));
            if dropped_rows > 0 {
                answer.push('\n');
                answer.push_str(&fixed::dropped_entries_note(lang, dropped_rows));
            }
            if filtered > 0 {
                answer.push('\n');
                answer.push_str(&fixed::filtered_picks_note(lang, filtered));
            }
            let mut answered = bare_form(Outcome::Answered, lang);
            answered.tool = Some("list_senders".to_string());
            answered.rows = rows;
            answered.notes = notes;
            answered.dropped_rows = dropped_rows;
            // The GUI replaces the bridge text with the form, so the
            // window line rides plain_text to stay visible there,
            // with the filtered note appended when verdicts dropped
            // rows.
            let mut plain = fixed::sender_window_note(lang, window_days);
            if filtered > 0 {
                plain.push('\n');
                plain.push_str(&fixed::filtered_picks_note(lang, filtered));
            }
            answered.plain_text = Some(plain);
            deliver_form(answered, emit, form);
            answer
        }
    }
}

/// Stamp the narrowed path's verification counts onto the trace;
/// every other path leaves them absent.
fn record_sender_verification(
    trace: &mut Option<RouterTrace>,
    picked: u32,
    verified: u32,
    filtered: u32,
) {
    if let Some(trace) = trace.as_mut() {
        trace.picked = Some(picked);
        trace.verified = Some(verified);
        trace.filtered = Some(filtered);
    }
}

/// Hand the finished form to both consumers: the event channel (GUI)
/// and the envelope slot (headless). An invalid typed value never
/// crosses this boundary: it would serialize a NaN/inf payload as
/// JSON null. Current producers cannot build one, but the contract is
/// enforced here rather than trusted. The kind is named for diagnosis;
/// the payload never is.
fn deliver_form(form: AnswerForm, emit: &mut dyn FnMut(AskEvent), out: &mut Option<AnswerForm>) {
    let mut form = form;
    if form.value.as_ref().is_some_and(|value| !value.is_valid()) {
        eprintln!(
            "ask: answer form carried an invalid typed value (kind {:?}); dropped",
            form.value.as_ref().map(|value| value.kind)
        );
        form.value = None;
    }
    emit(AskEvent::Form { form: form.clone() });
    *out = Some(form);
}

fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Answered => "answered",
        Outcome::NoTool => "no_tool",
        Outcome::NoMatch => "no_match",
        Outcome::Undecided => "undecided",
        Outcome::Unavailable => "unavailable",
    }
}

/// Hits as form rows under the retrieval shape's cap: a conversation
/// keeps its newest tail (still presented oldest-first), everything
/// else takes the first slots. Row text fields are sanitized here so
/// every consumer inherits clean one-line values.
fn form_rows(hits: &[SearchHit], order: HitOrder, directory: &identity::Directory) -> Vec<FormRow> {
    let max = match order {
        HitOrder::Listing => LISTING_HIT_LIMIT as usize,
        _ => HIT_LIMIT as usize,
    };
    let selected: Vec<&SearchHit> = match order {
        HitOrder::Conversation if hits.len() > max => hits.iter().skip(hits.len() - max).collect(),
        _ => hits.iter().take(max).collect(),
    };
    selected
        .into_iter()
        .map(|hit| FormRow {
            kind: RowKind::Message,
            subject: hit.subject.as_deref().map(fixed::sanitize_line),
            sender_display: Some(fixed::sanitize_line(&sender_display(hit, directory))),
            sender_address: hit.sender.as_deref().map(fixed::sanitize_line),
            date_unix_s: hit.date_received,
            message_count: None,
            group: None,
        })
        .collect()
}

/// Who sent a hit, for display: the directory's fact-extracted name
/// first, the mirror's stored sender_name second, the bare address
/// last.
fn sender_display(hit: &SearchHit, directory: &identity::Directory) -> String {
    if let Some(name) = hit
        .sender
        .as_deref()
        .and_then(|address| directory.display_name(address))
    {
        return name.to_string();
    }
    hit.sender_display
        .clone()
        .or_else(|| hit.sender.clone())
        .unwrap_or_default()
}

/// The person a question is about, if it names one — the router's
/// sender takes precedence over to. Reference words ("me", "us",
/// "you") name no one: the router sometimes files them as a sender.
fn person_named(decision: &RouterDecision) -> Option<&str> {
    let reference_words = [
        "me", "myself", "my", "mine", "us", "our", "ours", "you", "your", "yourself", "i", "we",
    ];
    [decision.sender.as_deref(), decision.to.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !name.is_empty() && !reference_words.contains(&name.to_lowercase().as_str()))
}

fn stream_answer(
    system: &str,
    user: &str,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
) -> Result<String, String> {
    let mut forward = |text: &str| {
        emit(AskEvent::Delta {
            text: text.to_string(),
        })
    };
    responder.respond(system, user, &mut forward)
}

/// Test-only reply builders shared by the ask tests and the
/// livecheck harness: tool_calls-shaped outcomes in the wire shape.
#[cfg(test)]
pub(crate) fn tool_reply(name: &str, arguments: &str) -> CompletionOutcome {
    CompletionOutcome {
        content: String::new(),
        finish_reason: Some("tool_calls".to_string()),
        tool_calls: Some(crate::mlx::complete::ToolCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        }),
    }
}

/// Test-only scripted router: pops one reply per call, recording how
/// many calls ran and how the corrective retry was framed.
#[cfg(test)]
pub(crate) struct FakeRouter {
    replies: Vec<Result<CompletionOutcome, String>>,
    pub(crate) calls: usize,
    pub(crate) retry_prompts: Vec<String>,
    pub(crate) corrective_instructions: Vec<&'static str>,
    pub(crate) corrective_argument_prefixes: Vec<String>,
}

#[cfg(test)]
impl FakeRouter {
    pub(crate) fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
        Self {
            replies,
            calls: 0,
            retry_prompts: Vec::new(),
            corrective_instructions: Vec::new(),
            corrective_argument_prefixes: Vec::new(),
        }
    }
}

#[cfg(test)]
impl Router for FakeRouter {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        self.calls += 1;
        if let Some((failed, instruction)) = corrective_for {
            self.retry_prompts.push(prompt.to_string());
            self.corrective_instructions.push(instruction);
            if let Some(call) = &failed.tool_calls {
                self.corrective_argument_prefixes
                    .push(call.arguments.clone());
            }
        }
        let wanted = match corrective_for {
            Some((_, instruction)) if instruction == missing_lang_instruction() => {
                "a missing-lang corrective retry"
            }
            Some(_) => "an unusable-call corrective retry",
            None => "a first router call",
        };
        if self.replies.is_empty() {
            // Shape-only message: the scripted strings are test data,
            // but naming the call class pinpoints which seam broke.
            return Err(format!(
                "no scripted replies left: call #{} wanted {wanted}",
                self.calls
            ));
        }
        self.replies.remove(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: None,
            tool_calls: None,
        }
    }

    fn hit(
        id: &str,
        sender: Option<&str>,
        date: i64,
        subject: &str,
        recipients: Option<&str>,
        sent: bool,
    ) -> SearchHit {
        SearchHit {
            message_id: id.to_string(),
            mail_rowid: format!("r{id}"),
            subject: Some(subject.to_string()),
            sender: sender.map(str::to_string),
            summary: None,
            recipients: recipients.map(str::to_string),
            date_received: Some(date),
            sent,
            rank: -1.0,
            snippet: format!("snippet-{id}"),
            body_excerpt: None,
            sender_display: None,
        }
    }

    fn searching_event() -> AskEvent {
        AskEvent::Status {
            phase: AskPhase::SearchingMail,
            text: Some("Looking through what I know…".to_string()),
        }
    }

    fn generating_event() -> AskEvent {
        AskEvent::Status {
            phase: AskPhase::Generating,
            text: Some("Generating…".to_string()),
        }
    }

    struct FakeResponder {
        reply: &'static str,
        deltas: &'static [&'static str],
        called: bool,
        system: String,
        user: String,
    }

    fn unused_responder() -> FakeResponder {
        FakeResponder {
            reply: "",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        }
    }

    impl Responder for FakeResponder {
        fn respond(
            &mut self,
            system: &str,
            user: &str,
            on_delta: &mut dyn FnMut(&str),
        ) -> Result<String, String> {
            self.called = true;
            self.system = system.to_string();
            self.user = user.to_string();
            for delta in self.deltas {
                on_delta(delta);
            }
            Ok(self.reply.to_string())
        }
    }

    /// Scripted seam fake for the picker: pops one reply per call,
    /// recording every prompt. An empty script errors shape-only, so
    /// a test that never narrows fails loudly if the seam fires.
    struct FakeSectionSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        prompts: Vec<String>,
    }

    impl FakeSectionSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                prompts: Vec::new(),
            }
        }
    }

    impl picker::SectionSelector for FakeSectionSelector {
        fn select(
            &mut self,
            prompt: &str,
            corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.prompts.push(prompt.to_string());
            if self.replies.is_empty() {
                return Err(format!(
                    "no scripted selection replies left: call #{} corrective={}",
                    self.calls,
                    corrective_for.is_some()
                ));
            }
            self.replies.remove(0)
        }
    }

    /// Scripted seam fake for the one-liner: pops one reply per call,
    /// recording every digest it was asked to verify.
    struct FakeOneLinerSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        digests: Vec<String>,
    }

    impl FakeOneLinerSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                digests: Vec::new(),
            }
        }
    }

    impl oneliner::OneLinerSelector for FakeOneLinerSelector {
        fn describe(
            &mut self,
            _system: &str,
            user: &str,
            _corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.digests.push(user.to_string());
            if self.replies.is_empty() {
                return Err(format!(
                    "no scripted one-liner replies left: call #{}",
                    self.calls
                ));
            }
            self.replies.remove(0)
        }
    }

    #[test]
    fn counts_question_answers_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "how many unread this week?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        assert!(!responder.called);
        assert_eq!(
            form,
            Some(AnswerForm {
                outcome: Outcome::Answered,
                lang: Lang::En,
                tool: Some("count_mail".to_string()),
                rows: Vec::new(),
                counts: Some(CountBreakdown {
                    total: 40,
                    unread: 12,
                    sender: None,
                    to: None,
                    since_days: Some(7),
                    unread_only: true,
                    mailbox: Some("any".to_string()),
                }),
                plain_text: None,
                notes: Vec::new(),
                dropped_rows: 0,
                value: None,
            })
        );
        assert_eq!(
            events,
            vec![
                searching_event(),
                AskEvent::Form {
                    form: form.clone().unwrap()
                }
            ]
        );
    }

    /// The counts form carries the raw scope the count ran under —
    /// the renderer restates the scope, not just the numbers.
    #[test]
    fn counts_form_carries_scope_fields() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "how many unread from Alice this month?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "count_mail",
                r#"{"sender":"Alice","since_days":30,"unread_only":true,"mailbox":"inbox","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("count_mail"));
        let counts = form.counts.unwrap();
        assert_eq!(counts.sender.as_deref(), Some("Alice"));
        assert_eq!(counts.to, None);
        assert_eq!(counts.since_days, Some(30));
        assert!(counts.unread_only);
        assert_eq!(counts.mailbox.as_deref(), Some("inbox"));
        assert_eq!(
            result,
            "From Alice: 12 unread of 40 messages in your inbox. (last 30 days)"
        );
    }

    /// The facts answer fills the typed slot by code and never calls
    /// the responder: the value is stored data, the sentence and note
    /// are fixed.
    #[test]
    fn facts_question_fills_the_value_without_responder() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the deadline for the fascia project?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "deadline".to_string(),
                        value_date: Some("2026-11-15".to_string()),
                        value_number: None,
                        value: "November 15".to_string(),
                        source_subject: Some("Entrance fascia project".to_string()),
                        source_date_unix_s: Some(1_740_000_000),
                    }),
                    grain: facts::Grain::Conversation,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"deadline","subject":"fascia project","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: 2026-11-15.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("lookup_facts"));
        assert_eq!(form.value, Some(FormValue::date("2026-11-15")));
        assert_eq!(form.rows, Vec::new());
        assert_eq!(form.notes.len(), 1);
        assert_eq!(
            form.notes[0].text,
            "Deadline — Entrance fascia project (2025-02-19)"
        );
    }

    /// An amount fills the number slot from the parsed canonical
    /// decimal; the sentence line stays the stored value text.
    #[test]
    fn facts_amount_fills_a_number_value() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "combien coûte la façade ?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "amount".to_string(),
                        value_date: None,
                        value_number: Some("1450.00".to_string()),
                        value: "USD 1,450.00".to_string(),
                        source_subject: None,
                        source_date_unix_s: None,
                    }),
                    grain: facts::Grain::Matter,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"amount","subject":"la façade","lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "D'après la couche de faits : USD 1,450.00.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::number(1450.0)));
        assert_eq!(form.notes[0].text, "Montant");
    }

    /// A lookup miss is the plain no-match sentence over a bare form
    /// — no responder call, no mail-search fallback.
    #[test]
    fn facts_miss_answers_the_no_match_sentence_without_responder() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the status of the roof?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: None,
                    grain: facts::Grain::Matter,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"status","subject":"the roof","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("lookup_facts"));
        assert_eq!(form.value, None);
        assert_eq!(form.notes, Vec::new());
    }

    /// A deadline whose stored value_date is not an ISO date never
    /// ships in the typed date slot: the slot falls back to the
    /// sanitized stored text, while the sentence keeps the stored
    /// line.
    #[test]
    fn facts_deadline_non_iso_date_falls_back_to_sanitized_text() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the deadline?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "deadline".to_string(),
                        value_date: Some("Nov 15".to_string()),
                        value_number: None,
                        value: "due\nNovember 15".to_string(),
                        source_subject: None,
                        source_date_unix_s: None,
                    }),
                    grain: facts::Grain::Person,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"deadline","subject":"x","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: Nov 15.");
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::text("due November 15")));
    }

    /// A newer user-rejected row at the matched grain never changes
    /// the served value, but the note says a newer value was
    /// dismissed as wrong.
    #[test]
    fn newer_rejection_annotates_the_fact_note() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the status?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "status".to_string(),
                        value_date: None,
                        value_number: None,
                        value: "on track".to_string(),
                        source_subject: Some("Quarterly report".to_string()),
                        source_date_unix_s: Some(1_740_000_500),
                    }),
                    grain: facts::Grain::Person,
                    newer_rejected: true,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"status","subject":"x","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: on track.");
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::text("on track")));
        assert_eq!(form.notes.len(), 1);
        assert_eq!(
            form.notes[0].text,
            "Status — Quarterly report (2025-02-19) — a newer value on file was dismissed as wrong"
        );
    }

    /// A usable decision missing its language tag gets the same one
    /// corrective retry as an unusable call, under an instruction
    /// that names the missing parameter; the retried call's language
    /// is the one that renders.
    #[test]
    fn langless_decision_gets_one_corrective_retry_and_uses_the_retried_lang() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true}"#,
            )),
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true,"lang":"fr"}"#,
            )),
        ]);
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(router.calls, 2, "exactly one corrective retry");
        assert_eq!(router.corrective_instructions.len(), 1);
        assert_eq!(
            router.corrective_instructions[0],
            crate::ask::router::missing_lang_instruction()
        );
        assert_eq!(form.unwrap().lang, Lang::Fr);
        assert_eq!(
            result,
            "12 non lus sur 40 messages dans votre messagerie indexée. (7 derniers jours)"
        );
        assert_eq!(trace.unwrap().provenance, ROUTE_RETRIED);
    }

    /// Language missing on BOTH attempts is not an undecided: the
    /// decision is otherwise usable, so the honest degradation for
    /// this field is the English default.
    #[test]
    fn langless_decision_on_a_french_question_renders_english() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The first-decision floor: a missing-lang retry that returns an
    /// UNUSABLE call proceeds with the first (usable, languageless)
    /// decision in English — the good answer is never discarded.
    #[test]
    fn missing_lang_retry_returning_unusable_proceeds_with_the_first_decision() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true}"#,
            )),
            Ok(reply("no tool this time, sorry")),
        ]);
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(router.calls, 2, "the retry ran");
        assert_eq!(
            router.corrective_instructions[0],
            missing_lang_instruction()
        );
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The floor also covers a missing-lang retry that dies at the
    /// transport: the first decision answers in English, never the
    /// unavailability terminal.
    #[test]
    fn missing_lang_retry_transport_error_proceeds_with_the_first_decision() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
                Err("completion request failed".to_string()),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The floor belongs to the missing-lang class alone: an UNUSABLE
    /// first reply whose retry is also unusable stays Undecided.
    #[test]
    fn unusable_first_reply_with_unusable_retry_stays_undecided() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply("delete_mail", r#"{"everything":true}"#)),
                Ok(tool_reply("purge_mail", r#"{"everything":true}"#)),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form.unwrap().outcome, Outcome::Undecided);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_UNDECIDED);
    }

    /// Script exhaustion surfaces as a readable error naming the call
    /// class, instead of a remove(0) panic.
    #[test]
    fn fake_router_exhaustion_names_the_wanted_call() {
        let mut router = FakeRouter::new(vec![Ok(tool_reply("count_mail", r#"{"since_days":7}"#))]);
        let first = router.call("p", None).unwrap();
        let err = router
            .call("p", Some((&first, missing_lang_instruction())))
            .unwrap_err();
        assert_eq!(
            err,
            "no scripted replies left: call #2 wanted a missing-lang corrective retry"
        );
    }

    /// A one-reply router fake: every POST gets the count_mail
    /// tool-call response, so an ask completes without further model
    /// calls. Records whether extraction may proceed at each request.
    /// Hardened core in `crate::testhttp`.
    fn spawn_counts_router(
        door: &crate::mlx::runtime::FrontDoor,
    ) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<bool>>>) {
        const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;

        let observations: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&observations);
        let server_door = door.clone();
        let port = crate::testhttp::spawn_responder(move |_| {
            seen.lock()
                .unwrap()
                .push(crate::mlx::priority::extraction_may_proceed(&server_door));
            ("HTTP/1.1 200 OK".to_string(), ROUTER_COUNTS.to_string())
        });
        (port, observations)
    }

    /// The ask-side cross-process wiring: with a door threaded in,
    /// grounded_ask holds the front-door ask lock across its model
    /// calls (the router call observes extraction blocked mid-ask)
    /// and releases it when the ask returns.
    #[test]
    fn grounded_ask_holds_the_ask_priority_lock_across_model_calls() {
        use crate::mlx::priority::extraction_may_proceed;
        use crate::mlx::runtime::FrontDoor;

        let door_dir = crate::store::testutil::scratch("ask-priority-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let (port, observations) = spawn_counts_router(&door);

        let store_dir = crate::store::testutil::scratch("ask-priority-store");
        let store = crate::store::Store::new(store_dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        let mut responder = unused_responder();
        let mut form = None;
        let result = grounded_ask(
            &store,
            &format!("http://127.0.0.1:{port}"),
            "test-model",
            "how many messages do I have?",
            None,
            None,
            &mut responder,
            &mut |_| {},
            &mut None,
            &mut form,
            Some(&door),
            None,
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::Answered);
        let observations = observations.lock().unwrap();
        assert!(
            !observations.is_empty() && observations.iter().all(|may_proceed| !may_proceed),
            "extraction must see the ask lock held during every model call: {observations:?}"
        );
        drop(observations);
        assert!(
            extraction_may_proceed(&door),
            "the lock released at ask end"
        );
        drop(store);
        std::fs::remove_dir_all(&store_dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// The busy wait: with a background call's busy claim held when the
    /// ask starts, grounded_ask emits the waiting status, waits out the
    /// claim, and answers normally once the slot frees.
    #[test]
    fn grounded_ask_waits_out_an_in_flight_background_call() {
        use crate::mlx::priority::{model_call_in_flight, BusyClaim};
        use crate::mlx::runtime::FrontDoor;
        use std::time::Instant;

        let door_dir = crate::store::testutil::scratch("ask-busy-wait-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let degrades_before = crate::mlx::priority::busy_probe_degrades(&door);
        let claim = BusyClaim::try_claim(&door).expect("claim for the in-flight call");
        assert!(model_call_in_flight(&door), "the claim engaged");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            drop(claim);
        });
        let (port, observations) = spawn_counts_router(&door);

        let store_dir = crate::store::testutil::scratch("ask-busy-wait-store");
        let store = crate::store::Store::new(store_dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        let mut responder = unused_responder();
        let mut form = None;
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let started = Instant::now();
        let result = grounded_ask(
            &store,
            &format!("http://127.0.0.1:{port}"),
            "test-model",
            "how many messages do I have?",
            None,
            None,
            &mut responder,
            &mut emit,
            &mut None,
            &mut form,
            Some(&door),
            None,
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(form.unwrap().outcome, Outcome::Answered);
        // A degraded busy probe reports not-busy, so the ask may have
        // skipped the wait legitimately — strict wait evidence only
        // when no degrade happened.
        let skipped_by_degrade = crate::mlx::priority::busy_probe_degrades(&door) > degrades_before;
        if !skipped_by_degrade {
            assert!(
                started.elapsed() >= Duration::from_millis(500),
                "the ask waited out the held claim"
            );
            assert!(
                events
                    .iter()
                    .any(|ev| matches!(ev, AskEvent::Status { text, .. }
                    if text.as_deref().is_some_and(|t| t.contains("background")))),
                "a waiting status was emitted"
            );
            assert_eq!(
                observations.lock().unwrap().len(),
                1,
                "the ask makes exactly one router call"
            );
        }
        // Join before probing: the releaser drops the claim here, so
        // the lock is provably free and the probe reads false whether
        // clean or degraded.
        releaser.join().unwrap();
        assert!(!model_call_in_flight(&door));
        drop(store);
        std::fs::remove_dir_all(&store_dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// A stop during the busy wait cancels within a poll interval —
    /// the wait must never outlive the user's patience.
    #[test]
    fn grounded_ask_cancels_while_waiting_for_a_busy_model() {
        use crate::mlx::priority::BusyClaim;
        use crate::mlx::runtime::FrontDoor;
        use std::sync::atomic::Ordering;
        use std::sync::Arc;
        use std::time::Instant;

        let door_dir = crate::store::testutil::scratch("ask-busy-abort-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let degrades_before = crate::mlx::priority::busy_probe_degrades(&door);
        let _claim = BusyClaim::try_claim(&door).expect("claim for the in-flight call");
        let abort = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let armer = {
            let abort = abort.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                abort.store(true, Ordering::Relaxed);
            })
        };

        let store_dir = crate::store::testutil::scratch("ask-busy-abort-store");
        let store = crate::store::Store::new(store_dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        let mut responder = unused_responder();
        let mut form = None;
        let started = Instant::now();
        let result = grounded_ask(
            &store,
            // Loopback but never dialed: the wait fires first.
            "http://127.0.0.1:1",
            "test-model",
            "anything?",
            None,
            None,
            &mut responder,
            &mut |_| {},
            &mut None,
            &mut form,
            Some(&door),
            Some(&abort),
        );
        // A degraded busy probe reports not-busy, so the ask may have
        // skipped the wait and dialed the dead port instead — the
        // cancellation is then unobservable.
        let skipped_by_degrade = crate::mlx::priority::busy_probe_degrades(&door) > degrades_before;
        if !skipped_by_degrade {
            assert_eq!(result.unwrap_err(), ERR_ASK_CANCELLED);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "abort cancels the wait promptly"
            );
        }
        armer.join().unwrap();
        drop(store);
        std::fs::remove_dir_all(&store_dir).unwrap();
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    /// The safety-net cap: past it the ask returns the busy advisory
    /// with a delivered form — the same surface as every other fixed
    /// sentence.
    #[test]
    fn a_wait_past_the_cap_returns_the_busy_advisory_with_a_form() {
        use crate::mlx::priority::BusyClaim;
        use crate::mlx::runtime::FrontDoor;

        let door_dir = crate::store::testutil::scratch("ask-busy-cap-door");
        let door = FrontDoor {
            port: 0,
            state_dir: door_dir.clone(),
        };
        let degrades_before = crate::mlx::priority::busy_probe_degrades(&door);
        let _claim = BusyClaim::try_claim(&door).expect("claim for the in-flight call");
        let mut form = None;
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let result = wait_out_busy_model(
            &door,
            None,
            Duration::from_millis(150),
            &mut emit,
            &mut form,
        );
        // A degraded busy probe reports not-busy, so the helper may
        // have returned None instead of waiting to the cap.
        let skipped_by_degrade = crate::mlx::priority::busy_probe_degrades(&door) > degrades_before;
        if !skipped_by_degrade {
            let answer = result
                .expect("the cap path returns an early result")
                .unwrap();
            assert_eq!(answer, fixed::busy(Lang::En));
            assert_eq!(form.expect("form delivered").outcome, Outcome::Unavailable);
            assert!(
                events
                    .iter()
                    .any(|ev| matches!(ev, AskEvent::Status { text, .. }
                    if text.as_deref().is_some_and(|t| t.contains("background")))),
                "a waiting status was emitted"
            );
        }
        std::fs::remove_dir_all(&door_dir).unwrap();
    }

    #[test]
    fn grounded_search_answers_with_typed_form_rows() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "what did sarah send about the contract?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: vec![
                        hit(
                            "1",
                            Some("sarah@x.test"),
                            1_740_000_000,
                            "Contract",
                            None,
                            false,
                        ),
                        hit(
                            "2",
                            Some("me@x.test"),
                            1_740_008_600,
                            "Re: Contract",
                            Some("sarah@x.test"),
                            true,
                        ),
                    ],
                    total_matched: 5,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["contract"],"sender":"sarah","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        // No narration: the answer is the bridge rendering of the
        // typed rows, sender display falling back to bare addresses.
        assert_eq!(
            result,
            "sarah@x.test — Contract (2025-02-19)\nme@x.test — Re: Contract (2025-02-19)"
        );
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert_eq!(
            form.rows,
            vec![
                FormRow {
                    kind: RowKind::Message,
                    subject: Some("Contract".to_string()),
                    sender_display: Some("sarah@x.test".to_string()),
                    sender_address: Some("sarah@x.test".to_string()),
                    date_unix_s: Some(1_740_000_000),
                    message_count: None,
                    group: None,
                },
                FormRow {
                    kind: RowKind::Message,
                    subject: Some("Re: Contract".to_string()),
                    sender_display: Some("me@x.test".to_string()),
                    sender_address: Some("me@x.test".to_string()),
                    date_unix_s: Some(1_740_008_600),
                    message_count: None,
                    group: None,
                },
            ]
        );
        assert_eq!(form.counts, None);
        assert_eq!(form.plain_text, None);
        assert_eq!(
            events,
            vec![searching_event(), AskEvent::Form { form: form.clone() }]
        );
    }

    /// The listing cap is sixteen sender-diverse slots, not the eight
    /// of a scoped search.
    #[test]
    fn listing_rows_cap_at_sixteen() {
        let hits: Vec<SearchHit> = (0..20)
            .map(|i| {
                hit(
                    &format!("L{i}"),
                    Some(&format!("s{i}@x.test")),
                    1_740_000_000 + i,
                    "Listing",
                    None,
                    false,
                )
            })
            .collect();
        let rows = form_rows(
            &hits,
            HitOrder::Listing,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows.len(), 16, "the listing cap is LISTING_HIT_LIMIT");
        assert_eq!(
            rows.first().and_then(|r| r.sender_address.as_deref()),
            Some("s0@x.test"),
            "the first sixteen slots are kept in order"
        );
    }

    /// A conversation over the cap keeps its newest tail — the LAST
    /// eight hits, still presented oldest-first.
    #[test]
    fn conversation_rows_keep_the_newest_tail_chronological() {
        let hits: Vec<SearchHit> = (0..20)
            .map(|i| {
                hit(
                    &format!("C{i}"),
                    Some("peer@x.test"),
                    1_740_000_000 + i,
                    &format!("Turn {i}"),
                    None,
                    false,
                )
            })
            .collect();
        let rows = form_rows(
            &hits,
            HitOrder::Conversation,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows.len(), 8, "a conversation caps at HIT_LIMIT");
        let subjects: Vec<String> = rows.iter().filter_map(|r| r.subject.clone()).collect();
        assert_eq!(
            subjects,
            (12..20).map(|i| format!("Turn {i}")).collect::<Vec<_>>(),
            "the newest tail is kept, oldest-first"
        );
    }

    /// Row text is sanitized at construction: newlines and control
    /// characters folded in subject, sender display, and sender
    /// address, so no later consumer can inherit a forged second
    /// line.
    #[test]
    fn form_rows_sanitize_row_text_at_construction() {
        let mut hostile = hit(
            "1",
            Some("a@x.test\nX-Mailer: evil"),
            1_740_000_000,
            "line one\nline two\ttabbed",
            None,
            false,
        );
        hostile.sender_display = Some("Display\nName".to_string());
        let rows = form_rows(
            &[hostile],
            HitOrder::Newest,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows[0].subject.as_deref(), Some("line one line two tabbed"));
        assert_eq!(rows[0].sender_display.as_deref(), Some("Display Name"));
        assert_eq!(
            rows[0].sender_address.as_deref(),
            Some("a@x.test X-Mailer: evil")
        );
    }

    /// The unrouted surfaces are English regardless of question
    /// accents: the pre-route status and both terminals render the
    /// default with no decision to carry a language.
    #[test]
    fn french_question_gets_english_pre_route_status_and_terminals() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Err("completion request failed".to_string())]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            events.first(),
            Some(&AskEvent::Status {
                phase: AskPhase::SearchingMail,
                text: Some(fixed::phase_searching(Lang::En))
            })
        );

        let mut form = None;
        let result = ask_once(
            "combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![
                Ok(reply("je préfère répondre directement.")),
                Ok(reply("toujours pas d'outil.")),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form.unwrap().lang, Lang::En);
    }

    /// Row sender display prefers the directory's fact-extracted name,
    /// then the mirror's stored sender_name, then the bare address.
    #[test]
    fn search_rows_carry_sender_display_with_directory_precedence() {
        let directory = crate::ask::identity::Directory::from_rows(
            vec![("b@example.test".to_string(), "Rollo Dupont".to_string())],
            Vec::new(),
        );
        let mut with_column = hit(
            "1",
            Some("b@example.test"),
            1_740_000_000,
            "Quarterly",
            None,
            false,
        );
        with_column.sender_display = Some("Mirror Column Name".to_string());
        let mut unknown_with_column = hit(
            "2",
            Some("org@example.test"),
            1_740_000_000,
            "Receipt",
            None,
            false,
        );
        unknown_with_column.sender_display = Some("Northlight Studio".to_string());
        let bare = hit(
            "3",
            Some("who@example.test"),
            1_740_000_000,
            "Hello",
            None,
            false,
        );
        let rows = form_rows(
            &[with_column, unknown_with_column, bare],
            HitOrder::Newest,
            &directory,
        );
        let displays: Vec<&str> = rows
            .iter()
            .map(|row| row.sender_display.as_deref().unwrap())
            .collect();
        assert_eq!(
            displays,
            vec!["Rollo Dupont", "Northlight Studio", "who@example.test"]
        );
    }

    /// An empty search while the mirror still has an import gap
    /// answers with the still-reading sentence carrying the live
    /// counts — the miss is reported, never gated on completion.
    #[test]
    fn empty_retrieval_with_import_gap_answers_still_reading() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "anything about project zeta?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["zeta"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            Some((2_300, 18_000)),
        )
        .unwrap();
        assert_eq!(
            result,
            "I haven't found anything on that — and I'm still reading your mail (2300 of 18000 messages so far), so it may just not have reached me. It's worth asking again later."
        );
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
    }

    /// The person-shaped refusal carries the same import-gap caveat as
    /// a standalone second line.
    #[test]
    fn person_refusal_with_import_gap_appends_the_note() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who is Zorblax?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Zorblax","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            Some((9, 12)),
        )
        .unwrap();
        assert_eq!(
            result,
            "I don't have any messages with Zorblax.\nI'm still reading your mail (9 of 12 messages so far) — it may just not have reached me. It's worth asking again later."
        );
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
    }

    /// A pre-armed abort cancels before any model or store work runs.
    #[test]
    fn grounded_ask_returns_cancelled_when_pre_armed() {
        let store_dir = crate::store::testutil::scratch("ask-cancel-prearmed");
        let store = crate::store::Store::new(store_dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        let abort = AtomicBool::new(true);
        let mut responder = unused_responder();
        let mut form = None;
        let result = grounded_ask(
            &store,
            "http://127.0.0.1:9",
            "test-model",
            "anything?",
            None,
            None,
            &mut responder,
            &mut |_| {},
            &mut None,
            &mut form,
            None,
            Some(&abort),
        );
        assert_eq!(result.unwrap_err(), ERR_ASK_CANCELLED);
        assert!(!responder.called);
        assert!(form.is_none());
        drop(store);
        std::fs::remove_dir_all(&store_dir).unwrap();
    }

    /// Flag lifecycle: register arms nothing, cancel arms, retire
    /// forgets — and a cancel that races ahead of registration plants
    /// an armed flag the later registration inherits.
    #[test]
    fn ask_aborts_flag_cancel_and_tombstone_semantics() {
        let aborts = AskAborts::default();
        let flag = aborts.flag_for(7);
        assert!(!flag.load(Ordering::Relaxed));
        aborts.cancel(7);
        assert!(flag.load(Ordering::Relaxed));
        aborts.retire(7);
        aborts.cancel(8);
        assert!(
            aborts.flag_for(8).load(Ordering::Relaxed),
            "a pre-registration cancel plants an armed flag"
        );
    }

    /// A cancellation the stream loop surfaces (simulated at the
    /// responder seam) propagates out of ask_once as the fixed
    /// cancelled error, unchanged and formless.
    struct CancelledResponder;
    impl Responder for CancelledResponder {
        fn respond(
            &mut self,
            _system: &str,
            _user: &str,
            _on_delta: &mut dyn FnMut(&str),
        ) -> Result<String, String> {
            Err(ERR_ASK_CANCELLED.to_string())
        }
    }

    #[test]
    fn a_mid_stream_cancellation_propagates_unchanged_and_formless() {
        let mut form = None;
        let result = ask_once(
            "tell me a joke",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut CancelledResponder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        );
        assert_eq!(result.unwrap_err(), ERR_ASK_CANCELLED);
        assert!(form.is_none());
    }

    #[test]
    fn empty_retrieval_returns_canned_reply_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "anything about ninjas?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["ninjas"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(form.rows.is_empty());
        assert_eq!(
            events,
            vec![searching_event(), AskEvent::Form { form: form.clone() }]
        );
    }

    #[test]
    fn person_named_skips_reference_words() {
        // The router filed the literal word "me" as sender: the person
        // the question is about is Rollo, and the refusal sentence must
        // never read "I don't have any messages with me."
        let decision = RouterDecision {
            sender: Some("me".to_string()),
            to: Some("Rollo".to_string()),
            ..Default::default()
        };
        assert_eq!(person_named(&decision), Some("Rollo"));

        let decision = RouterDecision {
            sender: Some("ME".to_string()),
            ..Default::default()
        };
        assert_eq!(person_named(&decision), None);
    }

    #[test]
    fn incidental_terms_drop_beside_real_filters_but_not_alone() {
        let (conn, dir, fix) = synced_store("ask-term-ladder");
        // "emails I forgot to reply to": the router put structural
        // words into terms and set unread_only. The terms AND to zero,
        // but the unread filter alone is a meaningful retry.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["forgot".to_string(), "reply".to_string()],
            unread_only: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        let mut ids: Vec<&str> = hits.iter().map(|h| h.message_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["1001", "1003"]);

        // A bare keyword search with no filters that finds nothing
        // keeps its honest empty result.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["xyzzy".to_string()],
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(hits.is_empty());
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn misfiled_sent_sender_moves_to_recipients() {
        let contact = vec!["info@zorbia.example".to_string()];
        let own = vec!["me@x.test".to_string()];

        // The router filed the contact as sender inside the sent
        // mailbox: the contact moves to the recipient side.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, contact);

        // The user's own address as sender is legitimate ("what did I
        // send from my alt address") and stays.
        let mut scopes = executor::ContactScopes {
            senders: vec!["me@x.test".to_string()],
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, vec!["me@x.test".to_string()]);

        // Outside the sent mailbox, a contact as sender is "mail from
        // them" and is untouched.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Any, &own);
        assert_eq!(scopes.senders, contact);

        // An explicit recipient already names the contact: no swap.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: vec!["other@x.test".to_string()],
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, contact);
    }

    /// A synced store with a named contact, for execute() integration.
    fn synced_store(
        tag: &str,
    ) -> (
        rusqlite::Connection,
        std::path::PathBuf,
        crate::ingest::fixture::Fixture,
    ) {
        let dir = crate::store::testutil::scratch(tag);
        let conn = crate::store::schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = crate::ingest::fixture::build();
        crate::store::sync::sync_with(&conn, &fix.db, 100, 100).unwrap();
        crate::store::facts::record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[crate::store::facts::Fact {
                kind: "contact_name".to_string(),
                subject: "b@example.test".to_string(),
                predicate: "display_name".to_string(),
                value: "Rollo Dupont".to_string(),
                status: crate::store::facts::FactStatus::AutoAccepted,
                evidence: vec![],
            }],
            1_000,
        )
        .unwrap();
        (conn, dir, fix)
    }

    #[test]
    fn conversation_mines_a_lost_contact_from_terms() {
        let (conn, dir, fix) = synced_store("ask-conv-mine");
        // The router dropped sender/to and left only the name term.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["Rollo".to_string()],
            order: Some(crate::ask::router::Order::Recent),
            conversation: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        let ids: Vec<&str> = hits.iter().map(|h| h.message_id.as_str()).collect();
        assert_eq!(ids, vec!["1003"], "thread of the mined contact");
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn conversation_with_a_topic_term_falls_through_to_search() {
        let (conn, dir, fix) = synced_store("ask-conv-topic");
        // No contact anywhere: the mined "quarterly" involvement finds
        // no thread, and the ladder lands on ordinary term search.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["quarterly".to_string()],
            conversation: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(
            !hits.is_empty(),
            "term search fallback keeps topic questions working"
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fabricated_addresses_relax_to_the_bare_name() {
        let (conn, dir, fix) = synced_store("ask-defab");
        // The router doubled the name into a domain; the term ladder
        // alone cannot rescue it, the defabrication rung can.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["content".to_string()],
            to: Some("example@example.com".to_string()),
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(
            !hits.is_empty(),
            "the defabricated local part matches the fixture addresses"
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn redundant_own_scopes_drop_only_beside_a_recipient() {
        let own = vec!["me@x.test".to_string()];
        let directory = crate::ask::identity::Directory::from_rows(
            Vec::new(),
            vec![("me@x.test".to_string(), "Lex Person".to_string())],
        );

        // Router filled both fields: the user as sender (by persona
        // name) AND the contact as recipient — the own side drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: vec!["info@zorbia.example".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, vec!["info@zorbia.example".to_string()]);

        // An own recipient ("did zorbia write to me") drops too.
        let mut scopes = executor::ContactScopes {
            senders: vec!["info@zorbia.example".to_string()],
            recipients: vec!["me@x.test".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["info@zorbia.example".to_string()]);
        assert!(scopes.recipients.is_empty());

        // Standalone, an own sender scope stays ("from my alt
        // address") — with no recipient, nothing drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: Vec::new(),
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["Lex Person".to_string()]);
    }

    #[test]
    fn unknown_person_with_zero_hits_gets_deterministic_refusal() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who is Zorblax?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Zorblax","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        // The literal refusal sentence, straight from code — the
        // model is never asked, so it cannot confabulate.
        assert_eq!(result, "I don't have any messages with Zorblax.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.lang, Lang::En);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(form.rows.is_empty());
    }

    /// The same refusal in French: the router's lang hint picks the
    /// fixed sentence's language.
    #[test]
    fn zero_hits_person_refusal_renders_in_the_questions_language() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "qui est Zorblax ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Zorblax","lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "Je n'ai aucun message avec Zorblax.");
        assert_eq!(form.unwrap().lang, Lang::Fr);
    }

    #[test]
    fn who_is_trap_routes_to_the_person_refusal() {
        // The router files a who-is question as a "none" decision
        // naming nobody; the backstop rescopes it to the named
        // person, and zero hits then produce the literal refusal
        // instead of an ungrounded responder answer.
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "Who is Jean Perron, mentioned in the newsletter?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with Jean Perron.");
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Search);
        assert_eq!(decision.sender.as_deref(), Some("Jean Perron"));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "search");
        assert_eq!(trace.sender.as_deref(), Some("Jean Perron"));
        assert_eq!(trace.provenance, ROUTE_MODEL);
        assert!(trace.backstop);
        assert!(!trace.degraded);
        assert_eq!(trace.hit_count, Some(0));
    }

    #[test]
    fn who_is_with_mail_answers_from_rows() {
        // The named person HAS mail: the same who-is routing answers
        // from their messages' typed rows, not the refusal.
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "Who is Sarah Chen?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("sarah@x.test"),
                        1_740_000_000,
                        "Onboarding",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "sarah@x.test — Onboarding (2025-02-19)");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.rows.len(), 1);
        assert_eq!(form.rows[0].subject.as_deref(), Some("Onboarding"));
    }

    /// A who-is about an organization known only by its sender display
    /// name: the sender scope reaches sender_name, retrieval finds the
    /// mail, and the row's sender display carries the stored name.
    #[test]
    fn who_is_org_known_only_by_sender_name_answers_from_rows() {
        let (conn, dir, fix) = synced_store("ask-whois-org-name");
        {
            let writer = rusqlite::Connection::open(&fix.db).unwrap();
            writer
                .execute(
                    "INSERT INTO subjects (subject) VALUES ('Brand asset delivery')",
                    [],
                )
                .unwrap();
            let subject: i64 = writer
                .query_row(
                    "SELECT ROWID FROM subjects WHERE subject = 'Brand asset delivery'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            writer
                .execute(
                    "INSERT INTO addresses (address, comment)
                     VALUES ('info@northlightstudio.example', 'Northlight Studio')",
                    [],
                )
                .unwrap();
            let sender: i64 = writer
                .query_row(
                    "SELECT ROWID FROM addresses WHERE address = 'info@northlightstudio.example'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, sender, subject, summary,
                        date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                     VALUES (3001, 3001, ?1, ?2, NULL, 1740001200, 1740001300, 1, 0, 0, 0, 0, 512)",
                    rusqlite::params![sender, subject],
                )
                .unwrap();
        }
        crate::store::sync::sync_with(&conn, &fix.db, 100, 100).unwrap();

        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "Who is Northlight Studio?",
            &mut |decision: &RouterDecision| {
                execute(&conn, decision, 1_740_086_900, None).map_err(|e| e.to_string())
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Northlight Studio","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.rows.len(), 1);
        // The directory has no fact for this address, so the row's
        // display falls to the mirror's stored sender_name.
        assert_eq!(
            form.rows[0].sender_display.as_deref(),
            Some("Northlight Studio")
        );
        assert_eq!(
            form.rows[0].subject.as_deref(),
            Some("Brand asset delivery")
        );
        assert!(result.contains("Northlight Studio — Brand asset delivery"));
        assert!(!responder.called);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn none_action_skips_retrieval_entirely() {
        let mut exec_called = false;
        let mut responder = FakeResponder {
            reply: "I am your local mail assistant.",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "who are you?",
            &mut |_| {
                exec_called = true;
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I am your local mail assistant.");
        assert!(!exec_called);
        assert!(responder.system.starts_with("You are AnyMatter"));
        assert!(responder.system.contains("never deny it"));
        assert!(!responder.user.contains("RETRIEVED_MAIL"));
        assert_eq!(responder.user, "who are you?");
        // The direct answer rides the form as plain text.
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("answer_directly"));
        assert_eq!(
            form.plain_text.as_deref(),
            Some("I am your local mail assistant.")
        );
        assert!(form.rows.is_empty());
        assert_eq!(form.counts, None);
        assert_eq!(
            events,
            vec![
                searching_event(),
                generating_event(),
                AskEvent::Form { form }
            ]
        );
    }

    #[test]
    fn prose_reply_gets_one_corrective_retry_then_decides() {
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("Sure! I would rather just answer in prose.")),
            Ok(tool_reply("search_mail", r#"{"terms":["quarterly"]}"#)),
        ]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers overview",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("b@x.test"),
                        1_740_000_000,
                        "Quarterly report",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "b@x.test — Quarterly report (2025-02-19)");
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::Answered);
        assert_eq!(router.calls, 2, "exactly one corrective retry");
        assert_eq!(router.retry_prompts.len(), 1);
        // The retry reuses the original question prompt verbatim.
        assert_eq!(
            router.retry_prompts[0],
            router_prompt("quarterly numbers overview")
        );
        let decision = captured_decision.unwrap();
        assert_eq!(decision.terms, vec!["quarterly".to_string()]);
        assert_eq!(decision.action, Action::Search);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert!(!trace.degraded);
        assert_eq!(trace.hit_count, Some(1));
    }

    #[test]
    fn double_failure_answers_undecided_after_exactly_one_retry() {
        let mut trace = None;
        let mut exec_called = false;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("I can answer that without any tools!")),
            Ok(reply("Still prefer chatting, sorry.")),
        ]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                exec_called = true;
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form, Some(bare_form(Outcome::Undecided, Lang::En)));
        assert_eq!(router.calls, 2);
        assert!(!exec_called, "no retrieval runs without a decision");
        assert!(!responder.called);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "undecided");
        assert_eq!(trace.provenance, ROUTE_UNDECIDED);
        assert!(trace.degraded);
        assert_eq!(trace.hit_count, None);
    }

    #[test]
    fn transport_error_answers_unavailable_without_retry() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![Err("completion request failed".to_string())]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form, Some(bare_form(Outcome::Unavailable, Lang::En)));
        assert_eq!(router.calls, 1, "transport failures never retry");
        assert!(!responder.called);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "unavailable");
        assert_eq!(trace.provenance, ROUTE_UNAVAILABLE);
        assert!(trace.degraded);
    }

    #[test]
    fn empty_tool_calls_reply_retries_instead_of_unavailable() {
        // A recognizable assistant reply with no usable channel
        // (null content, empty tool_calls) is responded-but-useless:
        // the corrective retry fires, never the unavailability
        // terminal.
        let mut router = FakeRouter::new(vec![
            Ok(CompletionOutcome {
                content: String::new(),
                finish_reason: Some("tool_calls".to_string()),
                tool_calls: None,
            }),
            Ok(tool_reply("count_mail", r#"{"since_days":7}"#)),
        ]);
        let outcome = route_question("how many this week?", &mut router);
        match outcome {
            RouteOutcome::Decided { provenance, .. } => assert_eq!(provenance, ROUTE_RETRIED),
            RouteOutcome::Unavailable => panic!("empty tool_calls must not read as unavailable"),
            RouteOutcome::Undecided => panic!("expected the retry to decide"),
        }
        assert_eq!(router.calls, 2);
    }

    #[test]
    fn transport_error_on_the_retry_is_unavailable() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("prose instead of a tool call")),
            Err("completion request failed".to_string()),
        ]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form.unwrap().outcome, Outcome::Unavailable);
        assert_eq!(router.calls, 2);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_UNAVAILABLE);
    }

    #[test]
    fn unknown_tool_name_is_bad_output_and_retries() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply("delete_mail", r#"{"everything":true}"#)),
            Ok(tool_reply("search_mail", r#"{"terms":["x"]}"#)),
        ]);
        let mut form = None;
        let result = ask_once(
            "anything about x?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        assert_eq!(router.calls, 2);
        assert_eq!(
            router.corrective_argument_prefixes,
            vec![r#"{"everything":true}"#.to_string()]
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
    }

    #[test]
    fn truncated_router_reply_degrades_even_when_repaired() {
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what did sarah send about the contract?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(CompletionOutcome {
                content: String::new(),
                finish_reason: Some("length".to_string()),
                tool_calls: Some(crate::mlx::complete::ToolCall {
                    name: "search_mail".to_string(),
                    arguments: r#"{"lang":"en","terms":["contract"],"sender":"sarah""#.to_string(),
                }),
            })]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with sarah.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        // The repair rung closed the JSON, so the decision is the
        // model's — but the trace records the truncated source.
        let decision = captured_decision.unwrap();
        assert_eq!(decision.sender.as_deref(), Some("sarah"));
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_MODEL);
        assert!(trace.degraded);
        assert_eq!(trace.hit_count, Some(0));
    }

    #[test]
    fn exec_error_propagates_without_responder_or_form() {
        let mut responder = unused_responder();
        let mut form = None;
        let err = ask_once(
            "anything?",
            &mut |_| Err("store inactive".to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["anything"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap_err();
        assert_eq!(err, "store inactive");
        assert!(!responder.called);
        assert_eq!(form, None, "a failed ask produced no outcome form");
    }

    #[test]
    fn ask_event_serializes_to_the_frozen_wire_shape() {
        assert_eq!(
            serde_json::to_string(&AskEvent::Status {
                phase: AskPhase::SearchingMail,
                text: None
            })
            .unwrap(),
            r#"{"event":"status","data":{"phase":"searching_mail"}}"#
        );
        assert_eq!(
            serde_json::to_string(&AskEvent::Status {
                phase: AskPhase::SearchingMail,
                text: Some("Looking through what I know…".to_string())
            })
            .unwrap(),
            r#"{"event":"status","data":{"phase":"searching_mail","text":"Looking through what I know…"}}"#
        );
        assert_eq!(
            serde_json::to_string(&AskEvent::Delta {
                text: "hi".to_string()
            })
            .unwrap(),
            r#"{"event":"delta","data":{"text":"hi"}}"#
        );
        assert_eq!(
            serde_json::to_string(&AskEvent::Form {
                form: bare_form(Outcome::NoMatch, Lang::Fr)
            })
            .unwrap(),
            r#"{"event":"form","data":{"form":{"outcome":"no_match","lang":"fr","tool":null,"rows":[],"counts":null,"plainText":null,"notes":[],"droppedRows":0}}}"#
        );
        assert_eq!(
            serde_json::to_string(&AskEvent::Status {
                phase: AskPhase::Generating,
                text: None
            })
            .unwrap(),
            r#"{"event":"status","data":{"phase":"generating"}}"#
        );
        // Done is the only authoritative final reply — pin it hardest.
        assert_eq!(
            serde_json::to_string(&AskEvent::Done {
                text: "full answer".to_string()
            })
            .unwrap(),
            r#"{"event":"done","data":{"text":"full answer"}}"#
        );
        // Cancelled is terminal and carries no data.
        assert_eq!(
            serde_json::to_string(&AskEvent::Cancelled).unwrap(),
            r#"{"event":"cancelled"}"#
        );
    }

    #[test]
    fn loopback_gate_accepts_exactly_the_local_hosts() {
        assert!(is_loopback_base_url("http://127.0.0.1:8080"));
        assert!(is_loopback_base_url("http://127.0.0.1"));
        assert!(is_loopback_base_url("http://localhost:9"));
        assert!(is_loopback_base_url("http://localhost"));
        assert!(is_loopback_base_url("http://[::1]:1234"));
        assert!(is_loopback_base_url("http://[::1]"));
        assert!(is_loopback_base_url("http://::1"));
        assert!(is_loopback_base_url("http://127.0.0.1:8080/v1"));
    }

    #[test]
    fn loopback_gate_rejects_lookalikes_and_https() {
        // A prefix match would accept the evil suffix host.
        assert!(!is_loopback_base_url("http://127.0.0.1.evil.com"));
        assert!(!is_loopback_base_url("http://localhost.evil.com"));
        assert!(!is_loopback_base_url("http://192.168.1.4:8080"));
        assert!(!is_loopback_base_url("http://0.0.0.0:1"));
        assert!(!is_loopback_base_url("http://[::2]:1"));
        assert!(!is_loopback_base_url("https://127.0.0.1:8080"));
        assert!(!is_loopback_base_url("localhost:8080"));
    }

    // ---- clock pin ----

    /// RFC 3339 pins resolve to exact unix instants: offsets and
    /// fractions denote the same instant as their UTC spelling, and
    /// impossible dates reject instead of pinning a wrong clock.
    #[test]
    fn rfc3339_pins_parse_to_exact_unix_instants() {
        assert_eq!(parse_rfc3339_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_unix("2025-02-19T21:20:00Z"),
            Some(1_740_000_000)
        );
        assert_eq!(
            parse_rfc3339_unix("2026-03-13T00:00:00Z"),
            Some(1_773_360_000)
        );
        assert_eq!(
            parse_rfc3339_unix("2026-03-13T01:30:00+01:30"),
            parse_rfc3339_unix("2026-03-13T00:00:00Z")
        );
        assert_eq!(
            parse_rfc3339_unix("2026-03-12T23:45:00-00:15"),
            parse_rfc3339_unix("2026-03-13T00:00:00Z")
        );
        assert_eq!(
            parse_rfc3339_unix("2025-02-19t21:20:00.123z"),
            parse_rfc3339_unix("2025-02-19T21:20:00Z")
        );
        // 2024 is a leap year; 2025 is not.
        assert_eq!(
            parse_rfc3339_unix("2024-02-29T00:00:00Z"),
            Some(1_709_164_800)
        );
        // The calendar ceiling: no i64-day overflow on the last
        // representable four-digit year.
        assert_eq!(
            parse_rfc3339_unix("9999-12-31T23:59:59Z"),
            Some(253_402_300_799)
        );
        // The largest zone offset denotes the same instant as its UTC
        // spelling.
        assert_eq!(
            parse_rfc3339_unix("2026-03-13T14:00:00+14:00"),
            parse_rfc3339_unix("2026-03-13T00:00:00Z")
        );
        for raw in [
            "2025-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-03-32T00:00:00Z",
            "2026-03-13T24:00:00Z",
            "2026-03-13T00:60:00Z",
            "2026-03-13",
            "2026-03-13T00:00:00",
            "2026-3-13T00:00:00Z",
            "yesterday",
            "",
        ] {
            assert_eq!(parse_rfc3339_unix(raw), None, "{raw} must not pin");
        }
        // Hostile multi-byte shapes must reject, never panic a slice.
        for raw in [
            "2026-03-13T00:00:0\u{a0}Z",
            "2026-03-13T00:00:00.\u{fffd}Z",
            "20\u{fffd}6-03-13T00:00:00Z",
        ] {
            assert_eq!(parse_rfc3339_unix(raw), None, "{raw:?} must not pin");
        }
    }

    /// The observation clock seam: a parseable ANYMATTER_FIXED_NOW
    /// pins the exact instant; an absent or garbage value falls back
    /// to wall time without panicking. One sequential test because
    /// the process environment is shared across parallel tests; the
    /// guard restores the pre-test environment even on panic.
    #[test]
    fn fixed_now_env_pins_or_falls_back_to_wall_clock() {
        let _restore = FixedNowGuard::absent();
        let before = wall_now_unix();
        let wall = ask_now_unix();
        let after = wall_now_unix();
        assert!(
            wall >= before && wall <= after,
            "absent env reads wall clock"
        );

        std::env::set_var(FIXED_NOW_ENV, "2026-03-13T00:00:00Z");
        assert_eq!(ask_now_unix(), 1_773_360_000);

        // Trailing shell whitespace must not silently degrade a pin
        // to wall clock.
        std::env::set_var(FIXED_NOW_ENV, "  2026-03-13T00:00:00Z \n");
        assert_eq!(ask_now_unix(), 1_773_360_000);

        std::env::set_var(FIXED_NOW_ENV, "not a timestamp");
        let before = wall_now_unix();
        let wall = ask_now_unix();
        let after = wall_now_unix();
        assert!(
            wall >= before && wall <= after,
            "garbage env falls back to wall clock, no panic"
        );
    }

    // ---- list_senders ----

    fn sender_row(
        address: &str,
        display: &str,
        count: u32,
        subject: &str,
        date: i64,
    ) -> senders::rollup::SenderRow {
        senders::rollup::SenderRow {
            address: address.to_string(),
            display: display.to_string(),
            message_count: count,
            latest_subject: subject.to_string(),
            latest_date_unix: date,
            group: 0,
        }
    }

    /// The plain who-emailed-me question answers deterministically:
    /// the rollup's people become person rows matching the SQL ground
    /// truth (uncapped past twenty), automated senders compress into
    /// the fixed sentence, and no model seam fires.
    #[test]
    fn plain_sender_list_answers_from_the_rollup_without_model_calls() {
        let (conn, dir, fix) = synced_store("ask-senders-plain");
        let now = 1_740_086_900i64;
        for i in 0..25i64 {
            conn.execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, sender_name, subject,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES (1, ?1, ?2, ?3, 'note', ?4, ?4, 0, 0, 0)",
                rusqlite::params![
                    20_000 + i,
                    format!("p{i}@humans.example"),
                    format!("Person {i}"),
                    now - 10 - i
                ],
            )
            .unwrap();
        }
        for i in 0..3i64 {
            conn.execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, subject,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES (1, ?1, 'noreply@machines.example', 'digest', ?2, ?2, 0, 0, 0)",
                rusqlite::params![21_000 + i, now - 5 - i],
            )
            .unwrap();
        }

        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "who emailed me?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply("list_senders", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert!(
            !responder.called,
            "the plain path never calls the responder"
        );
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.dropped_rows, 0);
        assert!(form.notes.is_empty());

        // SQL ground truth: every distinct live in-window sender
        // except the own address, exactly the rollup's people.
        let cutoff = now - i64::from(senders::rollup::DEFAULT_WINDOW_DAYS) * 86_400;
        let mut expected: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT m.sender FROM messages m
                       JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
                      WHERE m.deleted = 0
                        AND m.sender IS NOT NULL AND m.sender != ''
                        AND COALESCE(m.date_received, 0) >= ?
                        AND mb.kind != 'sent'",
                )
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params![cutoff], |r| r.get::<_, String>(0))
                .unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        // Ground truth is the raw sender set minus the own address
        // and the address-heuristic-automated senders, which the
        // rollup compresses into the counted labels instead.
        expected.retain(|s| {
            !s.eq_ignore_ascii_case("b@example.test") && !identity::automated_sender(s)
        });
        expected.sort();
        assert!(expected.len() > 20, "the fixture seeds an uncapped set");
        let mut addresses: Vec<String> = form
            .rows
            .iter()
            .map(|row| row.sender_address.clone().unwrap())
            .collect();
        addresses.sort();
        assert_eq!(addresses, expected);

        assert!(form.rows.iter().all(|row| row.kind == RowKind::Person));
        let first = form
            .rows
            .iter()
            .find(|row| row.sender_address.as_deref() == Some("p0@humans.example"))
            .unwrap();
        assert_eq!(first.sender_display.as_deref(), Some("Person 0"));
        assert_eq!(first.subject.as_deref(), Some("note"));
        assert_eq!(first.message_count, Some(1));
        assert_eq!(first.date_unix_s, Some(now - 10));
        // The lead sentence rides plain_text so the GUI's form
        // surface states the people count and window, and the bridge
        // leads with the same count over the window actually used
        // (the 14-day default here).
        let automated_line = "Plus automated mail: noreply@machines.example \u{d7}3.";
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                format!(
                    "{}\n{automated_line}",
                    fixed::people_count_lead(Lang::En, expected.len() as u64, 14)
                )
                .as_str()
            )
        );
        assert_eq!(
            result,
            format!(
                "{}\n{}",
                fixed::people_count_lead(Lang::En, expected.len() as u64, 14),
                fixed::sender_list_bridge(Lang::En, &form.rows, &[], Some(automated_line))
            )
        );
        assert!(result.starts_with(&format!(
            "In the last 14 days, {} people have written to you:",
            expected.len()
        )));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.hit_count, Some(expected.len()));
        assert_eq!(trace.since_days, None);
        assert!(trace.terms.is_empty());
        assert_eq!(trace.picked, None, "the plain path runs no verification");

        // The same store answers in French: the lead and the
        // automated sentence render in the question's language.
        let mut form = None;
        let result = ask_once(
            "qui m'a \u{e9}crit ?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply("list_senders", r#"{"lang":"fr"}"#))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.lang, Lang::Fr);
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                format!(
                    "{}\nPlus de messages automatiques : noreply@machines.example \u{d7}3.",
                    fixed::people_count_lead(Lang::Fr, expected.len() as u64, 14)
                )
                .as_str()
            )
        );
        assert!(result.starts_with(&format!(
            "Ces 14 derniers jours, {} personnes vous ont écrit :",
            expected.len()
        )));
        assert!(
            result.ends_with("Plus de messages automatiques : noreply@machines.example \u{d7}3.")
        );

        // An explicit since_days from the question states its own
        // window in the lead, not the 14-day default.
        let mut form = None;
        let result = ask_once(
            "who emailed me this week?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":7,"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert!(result.starts_with(&format!(
            "In the last 7 days, {} people have written to you:",
            form.rows.len()
        )));

        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An empty window answers the person-shaped no-match: no people,
    /// no automated senders, no invented rows.
    /// A zero-people sender answer during an open import gap carries
    /// the still-reading caveat under the refusal sentence.
    #[test]
    fn zero_people_with_import_gap_appends_the_note() {
        let (conn, dir, fix) = synced_store("ask-senders-empty-gap");
        let now = 1_740_086_900i64;
        let mut form = None;
        let result = ask_once(
            "who emailed me today?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":1,"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            Some((3, 40)),
        )
        .unwrap();
        assert_eq!(
            result,
            "No one has written to you in this window.\nI'm still reading your mail (3 of 40 messages so far) — it may just not have reached me. It's worth asking again later."
        );
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plain_sender_list_over_an_empty_window_answers_no_match() {
        let (conn, dir, fix) = synced_store("ask-senders-empty");
        let now = 1_740_086_900i64;
        // The fixture mail is months old relative to now: a 1-day
        // window sees nothing.
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who emailed me today?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":1,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert!(!responder.called);
        assert_eq!(result, "No one has written to you in this window.");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
        assert_eq!(form.plain_text, None);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Automated mail only: the no-people answer is the no-match
    /// sentence, never a "0 people have written to you:" lead that
    /// promises rows that never come. The automated line still ships.
    #[test]
    fn plain_sender_list_automated_only_answers_the_no_match_sentence() {
        let (conn, dir, fix) = synced_store("ask-senders-automated-only");
        let now = 1_740_086_900i64;
        conn.execute(
            "INSERT INTO messages
               (mailbox_id, message_id, sender, subject, date_sent, date_received,
                read, flagged, deleted)
             VALUES (1, 21_100, 'noreply@machines.example', 'digest', ?1, ?1, 0, 0, 0)",
            [now - 60],
        )
        .unwrap();
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who emailed me today?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":1,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert!(!responder.called);
        assert_eq!(
            result,
            "No one has written to you in this window.\n\
             Plus automated mail: noreply@machines.example \u{d7}1."
        );
        assert!(!result.contains("0 people"), "no zero-count lead");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert!(form.rows.is_empty());
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                "No one has written to you in this window.\n\
                 Plus automated mail: noreply@machines.example \u{d7}1."
            )
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn selection_reply(content: &str) -> Result<CompletionOutcome, String> {
        Ok(reply(content))
    }

    fn judged(content: &'static str) -> Result<CompletionOutcome, String> {
        Ok(reply(content))
    }

    /// The people-vs-messages boundary, search direction: an explicit
    /// email ask dispatches through search_mail even though it
    /// carries topic keywords — the pinned dispatch for the tool
    /// choice the taught router must make for "which email…"
    /// questions.
    #[test]
    fn explicit_email_question_dispatches_to_search_not_the_sender_list() {
        let mut captured_decision = None;
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which email opened the Halcyon rebrand work?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("a@x.test"),
                        1_740_000_000,
                        "Halcyon rebrand kickoff",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["Halcyon","rebrand"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Search);
        assert_eq!(
            decision.terms,
            vec!["Halcyon".to_string(), "rebrand".to_string()]
        );
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert_eq!(form.rows.len(), 1);
        assert_eq!(
            form.rows[0].subject.as_deref(),
            Some("Halcyon rebrand kickoff")
        );
        let trace = trace.unwrap();
        assert_eq!(trace.action, "search");
        assert_eq!(result, "a@x.test — Halcyon rebrand kickoff (2025-02-19)");
    }

    /// The French explicit-message shape ("quel message a ouvert…")
    /// dispatches through search_mail the same way, with the
    /// question's language carried onto the form.
    #[test]
    fn french_explicit_message_question_dispatches_to_search() {
        let mut captured_decision = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "quel message a ouvert le chantier de la refonte Halcyon ?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("a@x.test"),
                        1_740_000_000,
                        "Refonte Halcyon",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["Halcyon","refonte"],"lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(captured_decision.unwrap().action, Action::Search);
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.lang, Lang::Fr);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(result.contains("Refonte Halcyon"));
    }

    /// People direction of the boundary: the narrowing follow-up
    /// keeps the list_senders dispatch — the taught boundary must not
    /// steal genuine who-sent questions from the sender list.
    #[test]
    fn people_narrowing_question_keeps_the_sender_list_dispatch() {
        let mut captured_decision = None;
        let mut selector = FakeSectionSelector::new(vec![selection_reply("1")]);
        let mut oneliner = FakeOneLinerSelector::new(vec![judged(
            r#"{"relevant": true, "line": "writes about the loft"}"#,
        )]);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        2,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut selector,
            &mut oneliner,
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Senders);
        assert_eq!(decision.terms, vec!["loft".to_string()]);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.rows.len(), 1);
        assert_eq!(form.rows[0].kind, RowKind::Person);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(0));
        assert!(
            result.contains("Ann Alpha"),
            "the bridge renders the verified person: {result}"
        );
    }

    /// The narrowed path: the picker picks rows, the one-liner
    /// verifies each, and only verified rows survive with their lines
    /// as notes.
    #[test]
    fn narrowed_sender_list_keeps_verified_rows_with_notes() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 3, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "", 1_740_000_100),
                sender_row("c@x.test", "Cleo Gamma", 2, "Loft storage", 1_740_000_200),
                sender_row("d@x.test", "Dee Delta", 1, "unrelated", 1_740_000_300),
            ],
            automated: Vec::new(),
        };
        let mut responder = unused_responder();
        let mut selector = FakeSectionSelector::new(vec![selection_reply("2, 4")]);
        let mut oneliner = FakeOneLinerSelector::new(vec![
            judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
            judged(r#"{"relevant": true, "line": ""}"#),
        ]);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut selector,
            &mut oneliner,
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.dropped_rows, 0);
        assert_eq!(
            form.rows
                .iter()
                .map(|row| row.sender_address.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec!["b@x.test", "d@x.test"],
            "the picker's rows 2 and 4 are people[1] and people[3]"
        );
        assert_eq!(
            form.notes,
            vec![form::NoteLine {
                row_index: 0,
                text: "writes about the loft".to_string(),
            }]
        );
        assert_eq!(
            result,
            "Bob Beta \u{2014} (no subject) (2025-02-19)\n  writes about the loft\nDee Delta \u{2014} unrelated (2025-02-19)\nPeople who wrote to you in the last 14 days."
        );
        // The picker saw the digest lines under the joined criterion.
        assert!(selector.prompts[0].contains("matches this criterion: loft"));
        assert!(selector.prompts[0].contains(&sender_list::digest_line(&rollup.people[0])));
        // The one-liner verified exactly the picked rows' digests.
        assert_eq!(oneliner.calls, 2);
        assert!(oneliner.digests[0].contains("Criterion: loft"));
        assert!(oneliner.digests[0].contains("Bob Beta <b@x.test>"));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.terms, vec!["loft".to_string()]);
        assert_eq!(
            trace.hit_count,
            Some(4),
            "hit_count is the pre-picking people count"
        );
        assert_eq!(trace.picked, Some(2));
        assert_eq!(trace.verified, Some(2));
        assert_eq!(trace.filtered, Some(0));
    }

    /// Irrelevant verdicts filter rows out of the answer and into the
    /// filtered count: not in rows, not in dropped_rows, but counted
    /// on the trace and stated by the filtered sentence.
    #[test]
    fn narrowed_sender_list_filters_irrelevant_rows_and_counts_them() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which senders mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 2")]),
            &mut FakeOneLinerSelector::new(vec![
                judged(r#"{"relevant": false, "line": ""}"#),
                judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
            ]),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(
            form.rows
                .iter()
                .map(|row| row.sender_address.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec!["b@x.test"]
        );
        assert_eq!(form.dropped_rows, 0, "irrelevant rows are not drop counts");
        assert_eq!(form.notes.len(), 1);
        assert_eq!(form.notes[0].row_index, 0);
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                "People who wrote to you in the last 14 days.\n1 off-topic row was filtered from the picks."
            ),
            "the window and filtered sentences ride the form's plain-text slot"
        );
        assert_eq!(
            result,
            "Bob Beta \u{2014} Loft storage (2025-02-19)\n  writes about the loft\nPeople who wrote to you in the last 14 days.\n1 off-topic row was filtered from the picks."
        );
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(2));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(1));
    }

    /// A digit-bearing line keeps its row but loses the note (the
    /// fence), and invented or duplicate pick numbers count into
    /// dropped_rows with the count-aware note appended to the answer.
    #[test]
    fn narrowed_sender_list_fences_lines_and_counts_dropped_picks() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 45, 1")]),
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "shipped on Sep 18"}"#,
            )]),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.dropped_rows, 2, "one invented number, one duplicate");
        assert!(form.notes.is_empty(), "the digit fence dropped the line");
        assert_eq!(form.rows.len(), 1);
        assert_eq!(
            form.plain_text.as_deref(),
            Some("People who wrote to you in the last 14 days."),
            "the window line rides plain_text even with nothing filtered"
        );
        assert_eq!(
            result,
            "Ann Alpha \u{2014} Loft plans (2025-02-19)\nPeople who wrote to you in the last 14 days.\n2 invalid entries in the model's reply were discarded."
        );
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(0));
    }

    /// A NONE selection answers the honest empty outcome with the
    /// picker's drop count carried on the form and zero verification
    /// counts on the trace.
    #[test]
    fn narrowed_sender_list_with_a_none_selection_answers_no_match() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("NONE")]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "None of the people who wrote to you match that.");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.dropped_rows, 0);
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(0));
        assert_eq!(trace.verified, Some(0));
        assert_eq!(trace.filtered, Some(0));
    }

    /// Every picked row judged irrelevant is still the honest empty
    /// answer, never a fabricated row — with the verdicts counted on
    /// the trace.
    #[test]
    fn narrowed_sender_list_with_all_irrelevant_answers_no_match() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1")]),
            &mut FakeOneLinerSelector::new(vec![judged(r#"{"relevant": false, "line": ""}"#)]),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, "None of the people who wrote to you match that.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(0));
        assert_eq!(trace.filtered, Some(1));
    }

    /// A one-liner transport failure on ANY picked row abandons the
    /// whole run: the Unavailable terminal, fixed sentence, no rows —
    /// verified and unverified rows never mix in one answer.
    #[test]
    fn narrowed_sender_list_one_liner_transport_failure_is_unavailable() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut oneliner = FakeOneLinerSelector::new(vec![
            Err("completion request failed".to_string()),
            judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
        ]);
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 2")]),
            &mut oneliner,
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Unavailable);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
        assert_eq!(
            oneliner.calls, 1,
            "the second picked row is never verified after the failure"
        );
    }

    /// A list_senders decision that carries sender/to/mailbox never
    /// lands them in the trace: the senders arm ignores those
    /// parameters, and the trace must not claim scoping it never
    /// applied.
    #[test]
    fn sender_list_trace_omits_parameters_the_senders_arm_ignores() {
        let mut trace = None;
        let mut form = None;
        let _ = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        1,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"sender":"Bob","to":"Alice","mailbox":"sent","lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1")]),
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "writes about the loft"}"#,
            )]),
            &mut |_| {},
            &mut trace,
            &mut form,
            None,
        )
        .unwrap();
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.sender, None);
        assert_eq!(trace.to, None);
        assert_eq!(trace.mailbox, "any");
        assert_eq!(trace.terms, vec!["loft".to_string()]);
    }

    /// Every term is sanitized before it joins the picker criterion:
    /// a newline-laden term cannot break the selection prompt's line
    /// structure.
    #[test]
    fn narrowed_criterion_sanitizes_each_term() {
        let mut selector = FakeSectionSelector::new(vec![selection_reply("1")]);
        let mut form = None;
        let _ = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        1,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                "{\"terms\":[\"lo\\nft\"],\"lang\":\"en\"}",
            ))]),
            &mut unused_responder(),
            &mut selector,
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "writes about the loft"}"#,
            )]),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert!(
            selector.prompts[0].contains("matches this criterion: lo ft"),
            "the newline folds to a space inside the criterion"
        );
        assert!(!selector.prompts[0].contains("lo\nft"));
    }

    /// The picker's two honest terminals answer with their fixed
    /// sentences: transport failure is unavailability, a reply that
    /// stays unparseable after its retry is the couldn't-decide
    /// wording — never fake rows.
    #[test]
    fn narrowed_sender_list_honest_terminals() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let exec = || {
            Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                people: rollup.people.clone(),
                automated: Vec::new(),
            }))
        };

        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| exec(),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![Err("completion request failed".to_string())]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Unavailable);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());

        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| exec(),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![
                selection_reply("nope"),
                selection_reply("still nope"),
            ]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
            None,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Undecided);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
    }

    /// The emit boundary refuses an invalid typed value on both
    /// consumers: event channel and envelope slot see value None. A
    /// valid value passes untouched.
    #[test]
    fn deliver_form_drops_an_invalid_typed_value() {
        use form::{FormValue, ValueKind};

        let invalid = FormValue {
            kind: ValueKind::Number,
            date: None,
            number: Some(f64::NAN),
            text: None,
        };
        let mut form = bare_form(Outcome::Answered, Lang::En);
        form.value = Some(invalid);
        let mut emitted: Vec<AskEvent> = Vec::new();
        let mut out = None;
        deliver_form(form, &mut |event| emitted.push(event), &mut out);
        for event in &emitted {
            if let AskEvent::Form { form } = event {
                assert_eq!(form.value, None);
            }
        }
        assert_eq!(out.unwrap().value, None);

        let mut form = bare_form(Outcome::Answered, Lang::En);
        form.value = Some(FormValue::date("2026-03-02"));
        let mut emitted: Vec<AskEvent> = Vec::new();
        let mut out = None;
        deliver_form(form, &mut |event| emitted.push(event), &mut out);
        for event in &emitted {
            if let AskEvent::Form { form } = event {
                assert!(form.value.as_ref().is_some_and(FormValue::is_valid));
            }
        }
        assert_eq!(out.unwrap().value, Some(FormValue::date("2026-03-02")));
    }
}
