use crate::ask::answer_shapes::{ask_once, bare_form, deliver_form, execute};
use crate::ask::embedder::AskEmbedder;
use crate::ask::executor;
use crate::ask::facts::FactsLookup;
use crate::ask::fixed;
use crate::ask::fixed_now::ask_now_unix;
use crate::ask::form::{AnswerForm, Lang, Outcome};
use crate::ask::oneliner;
use crate::ask::picker;
use crate::ask::router::RouterDecision;
use crate::ask::router_call::{Responder, Retrieval, RouterTrace, ToolsRouter};
use crate::ask::trace_record::{AskTraceRecord, LaneDiagnostics};
use crate::ask::{
    ask_cancelled, AskEvent, AskPhase, ERR_ASK_CANCELLED, ERR_EMPTY_QUESTION, ERR_LOCAL_MODEL,
    ERR_SEARCH_FAILED, ERR_STORE_INACTIVE, MAX_QUESTION_CHARS, WAIT_MODEL_FREE_CAP,
};
use crate::mlx::priority::{
    model_call_in_flight, wait_model_free, AskPriorityGuard, ModelFreeWait,
};
use crate::mlx::runtime::FrontDoor;
use crate::store::trace::insert_ask_trace;
use crate::store::Store;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The one fixed line every trace-write failure logs; no question text, terms, or contact names.
const TRACE_WRITE_FAILURE_LOG: &str = "[anymatter:ask] trace write failed (code=ask-trace)";

/// Shared ask wiring (app command + headless CLI): loopback gate, truncation, store check, router/retrieval,
/// ask_once. resource/cache roots locate the embedding model (env → bundled → app-data cache, read-only — never
/// downloads here). ask_door is Some only for sidecar asks: the cross-process ask lock pauses background
/// extraction for the ask's duration. abort arms cooperative cancellation at phase boundaries (GUI flag;
/// headless None) → ERR_ASK_CANCELLED. Fixed matchable errors: GROUNDED_ASK_FIXED_ERRORS; anything else is
/// transport text.
#[allow(clippy::too_many_arguments)]
pub(crate) fn grounded_ask(
    store: &Store,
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
    request_id: Option<u64>,
) -> Result<String, String> {
    if ask_cancelled(abort) {
        return Err(ERR_ASK_CANCELLED.to_string());
    }
    if !is_loopback_base_url(base_url) {
        // Retrieved mail may only reach a loopback model — an external base URL must never
        // receive a grounding card.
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

    let mut router = ToolsRouter { base_url, model };
    let mut selector = picker::MlxSectionSelector::new(base_url, model);
    let mut oneliner = oneliner::MlxOneLinerSelector::new(base_url, model);
    let mut ask_embedder = AskEmbedder::new(resource_root, cache_root);
    let lanes = std::cell::RefCell::new(None);
    let facts = std::cell::RefCell::new(None);
    let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
        // The ONNX embed runs outside the store hold; knn and hydration run inside it (short-hold contract).
        let query_vector = ask_embedder.query_vector(decision);
        let retrieved = store
            .with_conn(|conn| execute(conn, decision, now_unix, query_vector.as_deref()))
            .ok_or_else(|| ERR_STORE_INACTIVE.to_string())?
            .map_err(|_| ERR_SEARCH_FAILED.to_string());
        *lanes.borrow_mut() = Some(LaneDiagnostics {
            conversation_thread: decision.conversation,
            ..executor::take_search_lanes()
        });
        if let Ok(Retrieval::Facts(lookup)) = &retrieved {
            *facts.borrow_mut() = Some(lookup.clone());
        }
        retrieved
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
    let outcome = ask_once(
        &question,
        &mut exec,
        &mut router,
        responder,
        &mut selector,
        &mut oneliner,
        emit,
        trace,
        form,
    );
    write_ask_trace(store, request_id, &question, trace, &lanes, &facts, form);
    outcome
}

/// Write the ask's trace row; an instrument must never fail the ask, so any failure is one
/// fixed log line and the ask's result, events, and form stand untouched. Cancelled and busy
/// paths never reach here: nothing ran, nothing to explain.
fn write_ask_trace(
    store: &Store,
    request_id: Option<u64>,
    question: &str,
    trace: &Option<RouterTrace>,
    lanes: &std::cell::RefCell<Option<LaneDiagnostics>>,
    facts: &std::cell::RefCell<Option<FactsLookup>>,
    form: &Option<AnswerForm>,
) {
    let (Some(request_id), Some(router)) = (request_id, trace.as_ref()) else {
        return;
    };
    let created_at_unix_ms = match i64::try_from(crate::store::now_unix_ms()) {
        Ok(created_at_unix_ms) => created_at_unix_ms,
        Err(_) => {
            eprintln!("{TRACE_WRITE_FAILURE_LOG}");
            return;
        }
    };
    let lanes = lanes.borrow_mut().take().unwrap_or_default();
    let record = AskTraceRecord::new(
        request_id,
        created_at_unix_ms,
        question,
        router.clone(),
        lanes,
        facts.borrow().as_ref(),
        form.as_ref(),
    );
    let row = match record.to_row() {
        Ok(row) => row,
        Err(_) => {
            eprintln!("{TRACE_WRITE_FAILURE_LOG}");
            return;
        }
    };
    if store.with_conn(|conn| insert_ask_trace(conn, &row)) != Some(Ok(())) {
        eprintln!("{TRACE_WRITE_FAILURE_LOG}");
    }
}

/// The ask-side busy wait: the ask lock stops background loops from STARTING new calls, but the single-slot
/// server may still be computing one that started earlier — wait it out instead of racing the slot and dying on
/// the router call's read timeout. Emits the waiting status periodically; honors the abort flag on the wait's
/// own poll cadence; past the safety-net cap delivers the busy advisory. `None` means the slot was free.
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
    // Re-emit the waiting status every ~10s (50 poll intervals) so a long wait stays visibly alive.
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

/// Loopback-only base URLs: http scheme, host exactly `127.0.0.1`, `localhost`, or `::1`, any
/// port. A suffix or subdomain lookalike is a different host and rejected; https is rejected.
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
        // An unbracketed IPv6 literal (two or more colons) falls through as the whole host,
        // since real host:port IPv6 is always bracketed.
        Some((named, port)) if !named.is_empty() && !port.is_empty() && !named.contains(':') => {
            matches!(named, "127.0.0.1" | "localhost")
        }
        _ => matches!(host, "127.0.0.1" | "localhost" | "::1"),
    }
}
#[cfg(test)]
#[path = "grounded_loop_tests.rs"]
mod tests;
