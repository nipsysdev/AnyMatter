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
        None,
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
        None,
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

const ROUTER_COUNTS_REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{\"lang\":\"en\",\"conversation\":true}"}}]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_FACTS_REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"lookup_facts","arguments":"{\"kind\":\"deadline\",\"subject\":\"Camille Four\",\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_PROSE_REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":"prose only"},"finish_reason":"stop"}]}"#;
const ROUTER_CONVERSATION_REPLY: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"search_mail","arguments":"{\"terms\":[],\"sender\":\"someone@x.test\",\"conversation\":true,\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;

fn router(body: &'static str) -> u16 {
    crate::testhttp::spawn_responder(move |_| ("HTTP/1.1 200 OK".to_string(), body.to_string()))
}

fn traced_ask(
    store: &crate::store::Store,
    port: u16,
    question: &str,
    request_id: u64,
) -> Result<String, String> {
    let mut responder = unused_responder();
    let mut form = None;
    grounded_ask(
        store,
        &format!("http://127.0.0.1:{port}"),
        "test-model",
        question,
        None,
        None,
        &mut responder,
        &mut |_| {},
        &mut None,
        &mut form,
        None,
        None,
        Some(request_id),
    )
}

fn trace_rows(store: &crate::store::Store) -> Vec<(i64, String, String, String, String)> {
    store
        .with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT request_id, tool, outcome, facts_json, empty_lanes_json FROM ask_traces")
                .unwrap();
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        })
        .unwrap()
}

/// A completed GUI-path ask writes exactly one row, keyed on the request id.
#[test]
fn a_completed_ask_writes_one_trace_row_keyed_by_request_id() {
    let port = router(ROUTER_COUNTS_REPLY);
    let store_dir = crate::store::testutil::scratch("ask-trace-row");
    let store = crate::store::Store::new(store_dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    traced_ask(&store, port, "how many messages do I have?", 42).unwrap();
    let rows = trace_rows(&store);
    assert_eq!(rows.len(), 1, "one row per ask");
    let (request_id, tool, outcome, facts_json, empty_lanes_json) = &rows[0];
    assert_eq!(*request_id, 42);
    assert_eq!(tool, "count_mail");
    assert_eq!(outcome, "answered");
    let facts: serde_json::Value = serde_json::from_str(facts_json).unwrap();
    assert_eq!(facts["considered"], serde_json::json!([]));
    assert_eq!(facts["newer_rejected"], serde_json::json!(false));
    let empty_lanes: serde_json::Value = serde_json::from_str(empty_lanes_json).unwrap();
    assert_eq!(empty_lanes["conversation_thread"], serde_json::json!(false));
    drop(store);
    std::fs::remove_dir_all(&store_dir).unwrap();
}

/// The facts path records the winner's fields and the rejected-newer flag.
#[test]
fn a_facts_ask_records_the_winner_and_newer_rejected() {
    let port = router(ROUTER_FACTS_REPLY);
    let store_dir = crate::store::testutil::scratch("ask-trace-facts");
    let store = crate::store::Store::new(store_dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
                 VALUES (1, 'person', 1, 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO persons (entity_id, display_name, display_source)
                 VALUES (1, 'Camille Four', 'user')",
                [],
            )
            .unwrap();
            for (id, status, source, value, date, valid_from) in [
                (1, "auto_accepted", "model", "March 6", "2026-03-06", 500),
                (2, "user_rejected", "user", "March 20", "2026-03-20", 900),
            ] {
                conn.execute(
                    "INSERT INTO facts (id, kind, subject, predicate, value, status, source,
                                        extraction_version, created_at_unix_ms, entity_id,
                                        value_date, valid_from_unix_ms)
                     VALUES (?1, 'deadline', 'Camille Four', 'due', ?2, ?3, ?4, 1, 1, 1, ?5, ?6)",
                    rusqlite::params![id, value, status, source, date, valid_from],
                )
                .unwrap();
            }
        })
        .unwrap();
    traced_ask(&store, port, "when is Camille's deadline?", 7).unwrap();
    let rows = trace_rows(&store);
    assert_eq!(rows.len(), 1);
    let (_, tool, outcome, facts_json, _) = &rows[0];
    assert_eq!(tool, "lookup_facts");
    assert_eq!(outcome, "answered");
    let facts: serde_json::Value = serde_json::from_str(facts_json).unwrap();
    let considered = facts["considered"].as_array().unwrap();
    assert_eq!(
        considered.len(),
        1,
        "the winner is the only considered fact"
    );
    assert_eq!(considered[0]["kind"], serde_json::json!("deadline"));
    assert_eq!(considered[0]["value"], serde_json::json!("March 6"));
    assert_eq!(considered[0]["value_date"], serde_json::json!("2026-03-06"));
    assert_eq!(considered[0]["won"], serde_json::json!(true));
    assert_eq!(facts["newer_rejected"], serde_json::json!(true));
    drop(store);
    std::fs::remove_dir_all(&store_dir).unwrap();
}

/// An unrouted ask still records its row, carrying the degraded terminal.
#[test]
fn an_unrouted_ask_records_a_degraded_row() {
    let port = router(ROUTER_PROSE_REPLY);
    let store_dir = crate::store::testutil::scratch("ask-trace-unrouted");
    let store = crate::store::Store::new(store_dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    traced_ask(&store, port, "anything?", 11).unwrap();
    let rows = trace_rows(&store);
    assert_eq!(rows.len(), 1);
    let (_, tool, outcome, _, _) = &rows[0];
    assert_eq!(tool, "");
    assert_eq!(outcome, "undecided");
    let router_json: String = store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT router_json FROM ask_traces WHERE request_id = 11",
                [],
                |row| row.get(0),
            )
        })
        .unwrap()
        .unwrap();
    let router: serde_json::Value = serde_json::from_str(&router_json).unwrap();
    assert_eq!(router["action"], serde_json::json!("undecided"));
    assert_eq!(router["degraded"], serde_json::json!(true));
    drop(store);
    std::fs::remove_dir_all(&store_dir).unwrap();
}

/// A trace-write failure logs and moves on: the answer is byte-identical to a healthy ask.
#[test]
fn a_trace_write_failure_leaves_the_answer_unchanged() {
    let port = router(ROUTER_COUNTS_REPLY);
    let store_dir = crate::store::testutil::scratch("ask-trace-fail");
    let store = crate::store::Store::new(store_dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    store
        .with_conn(|conn| conn.execute("DROP TABLE ask_traces", []))
        .unwrap()
        .unwrap();
    let answer = traced_ask(&store, port, "how many messages do I have?", 42).unwrap();
    assert!(
        answer.contains("in your indexed mail"),
        "the counts answer stands: {answer}"
    );
    drop(store);
    std::fs::remove_dir_all(&store_dir).unwrap();
}

/// The thread retrieval ran no search arms.
#[test]
fn a_conversation_ask_records_the_conversation_thread_flag() {
    let port = router(ROUTER_CONVERSATION_REPLY);
    let store_dir = crate::store::testutil::scratch("ask-trace-conversation");
    let store = crate::store::Store::new(store_dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
                 VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox', 'import')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, subject,
                                       body_text, body_state, body_version, conversation_id)
                 VALUES (1, 1, 10, 'someone@x.test', 'Thread update', 'Latest news.', 'ready', 1, 7),
                        (2, 1, 11, 'someone@x.test', 'Thread update', 'Latest news.', 'ready', 1, 7)",
                [],
            )
            .unwrap();
        })
        .unwrap();
    traced_ask(&store, port, "what is the latest in that thread?", 21).unwrap();
    let empty_lanes_json: String = store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT empty_lanes_json FROM ask_traces WHERE request_id = 21",
                [],
                |row| row.get(0),
            )
        })
        .unwrap()
        .unwrap();
    let empty_lanes: serde_json::Value = serde_json::from_str(&empty_lanes_json).unwrap();
    assert_eq!(
        empty_lanes,
        serde_json::json!({
            "fts_empty": true, "knn_empty": true,
            "vector_degraded": false, "conversation_thread": true
        })
    );
    drop(store);
    std::fs::remove_dir_all(&store_dir).unwrap();
}
