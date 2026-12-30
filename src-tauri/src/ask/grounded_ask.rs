use crate::ask::answer_shapes::{ask_once, bare_form, deliver_form, execute};
use crate::ask::embedder::AskEmbedder;
use crate::ask::fixed;
use crate::ask::fixed_now::ask_now_unix;
use crate::ask::form::{AnswerForm, Lang, Outcome};
use crate::ask::oneliner;
use crate::ask::picker;
use crate::ask::router::RouterDecision;
use crate::ask::router_call::{Responder, Retrieval, RouterTrace, ToolsRouter};
use crate::ask::{
    ask_cancelled, AskEvent, AskPhase, ERR_ASK_CANCELLED, ERR_EMPTY_QUESTION, ERR_LOCAL_MODEL,
    ERR_SEARCH_FAILED, ERR_STORE_INACTIVE, MAX_QUESTION_CHARS, WAIT_MODEL_FREE_CAP,
};
use crate::mlx::priority::{
    model_call_in_flight, wait_model_free, AskPriorityGuard, ModelFreeWait,
};
use crate::mlx::runtime::FrontDoor;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Shared ask wiring (app command + headless CLI): loopback gate, truncation, store check, router/retrieval,
/// ask_once. resource/cache roots locate the embedding model (env → bundled → app-data cache, read-only — never
/// downloads here). ask_door is Some only for sidecar asks: the cross-process ask lock pauses background
/// extraction for the ask's duration. abort arms cooperative cancellation at phase boundaries (GUI flag;
/// headless None) → ERR_ASK_CANCELLED. Fixed matchable errors: GROUNDED_ASK_FIXED_ERRORS; anything else is
/// transport text.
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
    let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
        // The ONNX embed runs outside the store hold; knn and hydration run inside it (short-hold contract).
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
    )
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
mod tests {
    use super::*;
    use crate::ask::test_support::unused_responder;
    use std::sync::{Arc, Mutex};

    /// A one-reply router fake: every POST gets the count_mail tool-call response; records
    /// whether extraction may proceed at each request.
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

    /// With a door threaded in, grounded_ask holds the front-door ask lock across its model
    /// calls and releases it when the ask returns.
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

    /// With a busy claim held when the ask starts, grounded_ask emits the waiting status, waits
    /// out the claim, and answers normally once the slot frees.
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
        // A degraded busy probe reports not-busy, so the ask may have skipped the wait
        // legitimately — strict wait evidence only when no degrade happened.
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
        // Join before probing: the releaser drops the claim here, so the lock is provably free
        // and the probe reads false whether clean or degraded.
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
        // A degraded busy probe reports not-busy, so the ask may have dialed the dead port
        // instead — the cancellation is then unobservable.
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

    /// Past the cap the ask returns the busy advisory with a delivered form — the same surface
    /// as every other fixed sentence.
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
}
