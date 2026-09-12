//! The versioned ask envelope for the headless CLI: the same
//! ask_once flow as the app command (router LLM call, Rust execution
//! over the store, responder LLM call) with a non-streaming responder
//! over complete()-style calls — no SSE over MCP v1. Enforces the
//! same loopback-only base_url rule: retrieved mail may only reach a
//! loopback model.
//!
//! PRIVACY: status values are fixed codes; answers travel in the tool
//! result only, never logs.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::ask::router::{router_prompt, RouterDecision};
use crate::ask::{
    ask_once, execute, AskEvent, Responder, Retrieval, MAX_QUESTION_CHARS, RESPONDER_MAX_TOKENS,
    ROUTER_MAX_TOKENS, ROUTER_READ_TIMEOUT,
};
use crate::mlx::complete::{complete, complete_with_messages};
use crate::store::facts::layer1::EXTRACTION_VERSION;
use crate::store::Store;

use super::model::ModelEndpoint;

#[derive(Clone, Debug, Serialize)]
pub struct AskEnvelope {
    pub schema_version: u32,
    pub answer: Option<String>,
    pub status: String,
    pub model: Option<String>,
    pub extraction_version: u64,
}

pub fn ask_envelope(store: &Store, endpoint: &ModelEndpoint, question: &str) -> AskEnvelope {
    let configured = match endpoint {
        ModelEndpoint::External { base_url, model }
        | ModelEndpoint::Spawned {
            base_url, model, ..
        } => Some((base_url, model)),
        ModelEndpoint::None => None,
    };
    let Some((base_url, model)) = configured else {
        return AskEnvelope {
            schema_version: 1,
            answer: None,
            status: "model not configured".to_string(),
            model: None,
            extraction_version: EXTRACTION_VERSION,
        };
    };
    let failure = |status: &str| AskEnvelope {
        schema_version: 1,
        answer: None,
        status: status.to_string(),
        model: Some(model.clone()),
        extraction_version: EXTRACTION_VERSION,
    };
    // Retrieved mail may only reach a loopback model — the same rule
    // as the app's ask command.
    if !base_url.starts_with("http://127.0.0.1") && !base_url.starts_with("http://localhost") {
        return failure("ask requires the local model");
    }
    let question: String = question.chars().take(MAX_QUESTION_CHARS).collect();
    if question.trim().is_empty() {
        return failure("empty question");
    }
    if store.with_conn(|_| ()).is_none() {
        return failure("store inactive");
    }
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();

    let mut router = || {
        complete(
            base_url,
            model,
            &router_prompt(&question),
            ROUTER_MAX_TOKENS,
            ROUTER_READ_TIMEOUT,
            0.0,
        )
    };
    let mut responder = CompleteResponder { base_url, model };
    let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
        store
            .with_conn(|conn| execute(conn, decision, now_unix))
            .ok_or_else(|| "store inactive".to_string())?
            .map_err(|_| "search failed".to_string())
    };
    let mut emit = |_event: AskEvent| {};
    match ask_once(&question, &mut exec, &mut router, &mut responder, &mut emit) {
        Ok(text) => AskEnvelope {
            schema_version: 1,
            answer: Some(text),
            status: "ok".to_string(),
            model: Some(model.clone()),
            extraction_version: EXTRACTION_VERSION,
        },
        Err(e) => failure(match e.as_str() {
            "store inactive" | "search failed" | "empty question" => e.as_str(),
            _ => "ask failed",
        }),
    }
}

/// Non-streaming responder over complete_with_messages; deltas are
/// ignored (no streaming over MCP v1). Temperature 0 for eval
/// determinism.
struct CompleteResponder<'a> {
    base_url: &'a str,
    model: &'a str,
}

impl Responder for CompleteResponder<'_> {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        _on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(120))
            .build();
        complete_with_messages(
            &agent,
            self.base_url,
            self.model,
            &[("system", system), ("user", user)],
            RESPONDER_MAX_TOKENS,
            0.0,
            false,
        )
        .map(|outcome| outcome.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::scratch;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"content":"{\"action\":\"counts\",\"sender\":null}"},"finish_reason":"stop"}]}"#;

    /// One-shot POST responder on an ephemeral port answering every
    /// request with `body`.
    fn spawn_responder(body: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind responder");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(sock) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(sock);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line.trim_end().is_empty() => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    fn opened_store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        (store, dir)
    }

    #[test]
    fn unconfigured_endpoint_is_a_fixed_error() {
        let (store, dir) = opened_store("ask-none");
        let envelope = ask_envelope(&store, &ModelEndpoint::None, "anything?");
        assert_eq!(envelope.status, "model not configured");
        assert_eq!(envelope.answer, None);
        assert_eq!(envelope.model, None);
        assert_eq!(envelope.schema_version, 1);
        assert_eq!(envelope.extraction_version, EXTRACTION_VERSION);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_loopback_endpoint_is_rejected() {
        let (store, dir) = opened_store("ask-loopback");
        let endpoint = ModelEndpoint::External {
            base_url: "http://192.168.1.4:8080".to_string(),
            model: "m".to_string(),
        };
        let envelope = ask_envelope(&store, &endpoint, "anything?");
        assert_eq!(envelope.status, "ask requires the local model");
        assert_eq!(envelope.answer, None);
        assert_eq!(envelope.model.as_deref(), Some("m"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_question_is_rejected_before_any_call() {
        let (store, dir) = opened_store("ask-empty");
        let endpoint = ModelEndpoint::External {
            base_url: "http://127.0.0.1:9".to_string(),
            model: "m".to_string(),
        };
        let envelope = ask_envelope(&store, &endpoint, "   ");
        assert_eq!(envelope.status, "empty question");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_question_answers_ok() {
        let port = spawn_responder(ROUTER_COUNTS);
        let (store, dir) = opened_store("ask-counts");
        let endpoint = ModelEndpoint::External {
            base_url: format!("http://127.0.0.1:{port}"),
            model: "fake-model".to_string(),
        };
        let envelope = ask_envelope(&store, &endpoint, "how many messages do I have?");
        assert_eq!(envelope.status, "ok", "{:?}", envelope.answer);
        let answer = envelope.answer.unwrap();
        assert!(
            answer.contains("in your indexed mail"),
            "counts sentence over the empty store: {answer}"
        );
        assert_eq!(envelope.model.as_deref(), Some("fake-model"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
