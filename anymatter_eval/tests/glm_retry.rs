use anymatter_eval::glm::{GlmClient, GlmError, Sleeper, Transport, ZaiClient};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Script = VecDeque<Result<String, GlmError>>;

struct ScriptedTransport {
    script: Arc<Mutex<Script>>,
}

impl Transport for ScriptedTransport {
    fn request(&self, _body: &serde_json::Value) -> Result<String, GlmError> {
        let mut script = self.script.lock().unwrap();
        script
            .pop_front()
            .expect("complete_json made more calls than the script provided")
    }
}

struct RecordingSleeper {
    delays: Arc<Mutex<Vec<Duration>>>,
}

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) {
        self.delays.lock().unwrap().push(duration);
    }
}

fn ok_body(content: &str) -> String {
    serde_json::json!({
        "choices": [{"finish_reason": "stop", "message": {"content": content}}],
        "usage": {"completion_tokens": 7}
    })
    .to_string()
}

fn truncated_body() -> String {
    serde_json::json!({
        "choices": [{"finish_reason": "length", "message": {"content": "partial"}}],
        "usage": {"completion_tokens": 32768}
    })
    .to_string()
}

fn no_content_body() -> String {
    serde_json::json!({
        "choices": [{"finish_reason": "stop", "message": {}}],
        "usage": {"completion_tokens": 0}
    })
    .to_string()
}

struct Harness {
    client: ZaiClient,
    delays: Arc<Mutex<Vec<Duration>>>,
    script: Arc<Mutex<Script>>,
}

fn harness(script: Script) -> Harness {
    let script = Arc::new(Mutex::new(script));
    let delays = Arc::new(Mutex::new(Vec::new()));
    let client = ZaiClient::with_transport(
        Box::new(ScriptedTransport {
            script: Arc::clone(&script),
        }),
        Box::new(RecordingSleeper {
            delays: Arc::clone(&delays),
        }),
    );
    Harness {
        client,
        delays,
        script,
    }
}

fn call(client: &ZaiClient) -> Result<String, GlmError> {
    client.complete_json("system prompt", "user prompt", 0.4, false)
}

fn assert_drained(script: &Arc<Mutex<Script>>) {
    assert!(
        script.lock().unwrap().is_empty(),
        "script must be fully consumed"
    );
}

#[test]
fn transient_status_codes_each_retry_then_succeed() {
    for status in [429u16, 500, 502, 503, 504] {
        let h = harness(Script::from(vec![
            Err(GlmError::Http {
                status,
                body: "transient gateway error".into(),
            }),
            Ok(ok_body("{\"a\": 1}")),
        ]));
        let result = call(&h.client);
        assert_eq!(result.unwrap(), "{\"a\": 1}", "status {status}");
        assert_eq!(
            *h.delays.lock().unwrap(),
            vec![Duration::from_secs(15)],
            "status {status}"
        );
        assert_drained(&h.script);
    }
}

#[test]
fn non_retryable_401_fails_fast() {
    let h = harness(Script::from(vec![Err(GlmError::Http {
        status: 401,
        body: "invalid api key".into(),
    })]));
    let result = call(&h.client);
    assert!(matches!(result, Err(GlmError::Http { status: 401, .. })));
    assert!(
        h.delays.lock().unwrap().is_empty(),
        "401 must not sleep before failing"
    );
    assert_drained(&h.script);
}

#[test]
fn truncation_is_not_retried_as_transport() {
    let h = harness(Script::from(vec![Ok(truncated_body())]));
    let result = call(&h.client);
    assert!(matches!(result, Err(GlmError::Truncated)));
    assert!(
        h.delays.lock().unwrap().is_empty(),
        "truncation must fail fast"
    );
    assert_drained(&h.script);
}

#[test]
fn empty_content_is_typed_and_not_retried() {
    for (name, body) in [("missing", no_content_body()), ("empty", ok_body(""))] {
        let h = harness(Script::from(vec![Ok(body)]));
        let result = call(&h.client);
        assert!(matches!(result, Err(GlmError::EmptyContent)), "{name}");
        assert!(
            h.delays.lock().unwrap().is_empty(),
            "{name} content must fail fast"
        );
        assert_drained(&h.script);
    }
}

#[test]
fn backoff_doubles_between_attempts() {
    let h = harness(Script::from(vec![
        Err(GlmError::Http {
            status: 429,
            body: "slow down".into(),
        }),
        Err(GlmError::Transport("connection reset".into())),
        Ok(ok_body("{\"ok\": true}")),
    ]));
    let result = call(&h.client);
    assert_eq!(result.unwrap(), "{\"ok\": true}");
    assert_eq!(
        *h.delays.lock().unwrap(),
        vec![Duration::from_secs(15), Duration::from_secs(30)]
    );
    assert_drained(&h.script);
}

#[test]
fn retries_exhausted_return_last_error_without_final_sleep() {
    let h = harness(Script::from(vec![
        Err(GlmError::Http {
            status: 503,
            body: "down".into(),
        }),
        Err(GlmError::Http {
            status: 503,
            body: "down again".into(),
        }),
        Err(GlmError::Http {
            status: 503,
            body: "still down".into(),
        }),
    ]));
    let result = call(&h.client);
    assert!(matches!(result, Err(GlmError::Http { status: 503, .. })));
    assert_eq!(
        *h.delays.lock().unwrap(),
        vec![Duration::from_secs(15), Duration::from_secs(30)],
        "no sleep after the final attempt"
    );
    assert_drained(&h.script);
}
