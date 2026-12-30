//! Grounded Q&A over the local mail store: a router LLM call turns the question into a lookup decision via
//! native function calling, and Rust executes it against the store. Search, counts, and plain sender-list
//! answers are deterministic typed forms rendered by code; only tool-less questions (chit-chat) get model
//! prose; a terms-narrowed sender list adds the verified picking seams. Router failures are honest: a transport
//! failure answers with an unavailability message; no usable tool call gets one corrective retry, then a
//! couldn't-decide message; a missing language tag gets the same single retry, and its failure falls back to
//! the first decision in English. PII rule: the question, prompts, and retrieved content stay in process and
//! reach only the local model, never logs, error strings, or events.

pub(crate) mod answer_shapes;
pub(crate) mod context;
pub(crate) mod embedder;
#[cfg(test)]
mod emission_rate;
pub(crate) mod executor;
pub(crate) mod facts;
pub(crate) mod fixed;
pub(crate) mod fixed_now;
pub(crate) mod form;
pub(crate) mod greeting;
pub(crate) mod grounded_ask;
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
pub(crate) mod router_call;
pub(crate) mod search;
pub(crate) mod sender_list;
pub(crate) mod senders;
#[cfg(test)]
pub(crate) mod test_support;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::Manager;

use crate::ask::answer_shapes::outcome_label;
use crate::ask::form::AnswerForm;
#[cfg(test)]
pub(crate) use crate::ask::router::router_prompt;
use crate::ask::router_call::StreamResponder;
#[cfg(test)]
pub(crate) use crate::mlx::complete::CompletionOutcome;
use crate::mlx::runtime::{runtime_config, FrontDoor, Runtime};
#[cfg(test)]
pub(crate) use answer_shapes::{ask_once, bare_form, execute};
#[cfg(test)]
pub(crate) use fixed_now::{ask_now_unix, FixedNowGuard, FIXED_NOW_ENV};
#[cfg(test)]
pub(crate) use fixed_now::{date_to_days, parse_rfc3339_unix};
pub(crate) use grounded_ask::grounded_ask;
#[cfg(test)]
pub(crate) use grounded_ask::is_loopback_base_url;
#[cfg(test)]
pub(crate) use router_call::{
    decide, route_question, Retrieval, RouteOutcome, Router, ToolsRouter, ROUTE_RETRIED,
};
pub(crate) use router_call::{Responder, RouterTrace};
#[cfg(test)]
pub(crate) use test_support::{tool_reply, FakeRouter};

/// How many hits ground an answer — the form's row cap.
const HIT_LIMIT: u32 = 8;

/// Listing questions are sender-diverse: the cap counts senders, not messages — a window can
/// hold dozens of distinct automated senders.
const LISTING_HIT_LIMIT: u32 = 16;
/// Sized for the tool-call envelope (name + arguments JSON), not bare
/// JSON; a 96-token budget clipped envelopes.
pub(crate) const ROUTER_MAX_TOKENS: u32 = 192;
/// Router decode is ~192 tokens plus prefill; anything beyond this is a wedged sidecar, not a slow one.
pub(crate) const ROUTER_READ_TIMEOUT: Duration = Duration::from_secs(12);
pub(crate) const RESPONDER_MAX_TOKENS: u32 = 512;
pub(crate) const MAX_QUESTION_CHARS: usize = 1000;
const ERR_LOCAL_MODEL: &str = "ask requires the local model";
const ERR_EMPTY_QUESTION: &str = "empty question";
const ERR_STORE_INACTIVE: &str = "store inactive";
const ERR_SEARCH_FAILED: &str = "search failed";

/// The fixed error strings grounded_ask may return, byte-pinned by tests and matched on by callers.
pub(crate) const GROUNDED_ASK_FIXED_ERRORS: [&str; 4] = [
    ERR_LOCAL_MODEL,
    ERR_EMPTY_QUESTION,
    ERR_STORE_INACTIVE,
    ERR_SEARCH_FAILED,
];

/// Only the GUI ask command passes an abort flag — the headless CLI passes none and can never see this string.
pub(crate) const ERR_ASK_CANCELLED: &str = "ask cancelled";

/// Safety net for waiting out one in-flight background model call: a healthy tick can
/// legitimately hold the busy claim for ~240s (120s read bound, two ladder attempts), so the cap
/// sits above that and only a genuinely stuck call trips it. The abort flag stays the user's
/// exit.
const WAIT_MODEL_FREE_CAP: std::time::Duration = std::time::Duration::from_secs(300);

/// Cooperative cancellation for in-flight asks: the panel registers one flag per request id, `ask_cancel` arms
/// it, and the ask path honors it at phase boundaries and between stream lines — the model work stops, not just
/// the rendering. A cancel arriving before the ask registers plants an armed flag so the race closes; a flag
/// retires when its ask settles. Cancels for ids that never register leave an armed entry behind — unbounded
/// in principle, one tiny flag per stray click in practice.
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

/// Unknown or already-settled ids are no-ops — the ask that owns the id observes the flag or
/// never sees it at all.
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

// The Form variant carries the whole typed form inline on purpose: events are short-lived
// in-process, and boxing would ripple through every emit site.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AskEvent {
    /// `text` is the phase sentence rendered from `fixed.rs`: English before routing, the routed
    /// question language afterward.
    Status {
        phase: AskPhase,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Delta {
        text: String,
    },
    /// The typed answer form, emitted once finalized, before `Done`,
    /// whose text is the legacy bridge rendering of the same form.
    Form {
        form: AnswerForm,
    },
    Done {
        text: String,
    },
    /// The ask was stopped: no answer exists, the model work was aborted. Terminal — nothing
    /// follows it on the channel.
    Cancelled,
}

/// Router failures answer honestly (unavailability / couldn't-decide messages), never error;
/// only readiness and store state fail hard.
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
        // A failed spawn and a slow warmup are different truths; the panel's error copy for each says so.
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
    // The ask stage's embedding model resolves env override → bundled resource → the app-data
    // cache (`fetch` never runs here: an incomplete cache means keyword-only, never a download).
    // Resolved here, constructed inside grounded_ask — nothing model-shaped crosses threads.
    let resource_root = app
        .path()
        .resolve("resources", tauri::path::BaseDirectory::Resource)
        .ok();
    let cache_root: Option<PathBuf> = Some(crate::embeddings::models_home(
        &crate::paths::data_dir(&app),
    ));
    let abort = aborts.flag_for(request_id);

    tauri::async_runtime::spawn_blocking(move || {
        let server = app.try_state::<crate::mlx::MlxServer>();
        let _user_ask = server.as_ref().map(|s| s.yield_guard());
        // External-mode asks point at someone else's server and must take no cross-process ask lock.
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
            // PII rule: shape fields only, never the question, terms, or contact names; absence
            // must not log as a zero.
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::form::{Lang, Outcome};

    /// Flag lifecycle: register arms nothing, cancel arms, retire forgets — a cancel racing
    /// ahead of registration plants an armed flag the later registration inherits.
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
}
