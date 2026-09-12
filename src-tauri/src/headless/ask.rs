//! The versioned ask envelope for the headless CLI: the shared
//! grounded_ask wiring (router LLM call, Rust execution over the
//! store, responder LLM call) with a non-streaming responder over
//! complete()-style calls — no SSE over MCP v1. Enforces the same
//! loopback-only base_url rule: retrieved mail may only reach a
//! loopback model.
//!
//! PRIVACY: status values are fixed codes; answers travel in the tool
//! result only, never logs.

use std::time::Duration;

use serde::Serialize;

use crate::ask::{grounded_ask, AskEvent, Responder, RESPONDER_MAX_TOKENS};
use crate::mlx::complete::complete_with_messages;
use crate::store::facts::layer1::EXTRACTION_VERSION;
use crate::store::Store;

use super::model::{EndpointStatus, ModelEndpoint};

#[derive(Clone, Debug, Serialize)]
pub struct AskEnvelope {
    pub schema_version: u32,
    pub answer: Option<String>,
    pub status: String,
    pub model: Option<String>,
    pub extraction_version: u64,
}

pub fn ask_envelope(store: &Store, status: &EndpointStatus, question: &str) -> AskEnvelope {
    let failure = |status: &str| AskEnvelope {
        schema_version: 1,
        answer: None,
        status: status.to_string(),
        model: None,
        extraction_version: EXTRACTION_VERSION,
    };
    let EndpointStatus::Ready { endpoint } = status else {
        return failure(match status {
            EndpointStatus::Warming | EndpointStatus::Confirming { .. } => "model warming",
            EndpointStatus::Unavailable(code) => code,
            EndpointStatus::Ready { .. } => unreachable!(),
        });
    };
    let configured = match endpoint.as_ref() {
        ModelEndpoint::External { base_url, model }
        | ModelEndpoint::Spawned {
            base_url, model, ..
        } => Some((base_url, model)),
        ModelEndpoint::None => None,
    };
    let Some((base_url, model)) = configured else {
        return failure("model not configured");
    };
    let mut responder = CompleteResponder { base_url, model };
    let mut emit = |_event: AskEvent| {};
    // grounded_ask's documented fixed errors pass through; anything
    // else is transport text and collapses to a single code.
    let outcome = grounded_ask(store, base_url, model, question, &mut responder, &mut emit);
    match outcome {
        Ok(text) => AskEnvelope {
            schema_version: 1,
            answer: Some(text),
            status: "ok".to_string(),
            model: Some(model.to_string()),
            extraction_version: EXTRACTION_VERSION,
        },
        Err(e) => {
            let status = match e.as_str() {
                "store inactive"
                | "search failed"
                | "empty question"
                | "ask requires the local model" => e,
                _ => "ask failed".to_string(),
            };
            AskEnvelope {
                schema_version: 1,
                answer: None,
                status: status.to_string(),
                model: Some(model.to_string()),
                extraction_version: EXTRACTION_VERSION,
            }
        }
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
    use std::sync::Arc;

    const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"content":"{\"action\":\"counts\",\"sender\":null}"},"finish_reason":"stop"}]}"#;

    fn ready_endpoint(base_url: &str, model: &str) -> EndpointStatus {
        EndpointStatus::Ready {
            endpoint: Arc::new(ModelEndpoint::External {
                base_url: base_url.to_string(),
                model: model.to_string(),
            }),
        }
    }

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
        let envelope = ask_envelope(
            &store,
            &EndpointStatus::Unavailable("model not configured"),
            "anything?",
        );
        assert_eq!(envelope.status, "model not configured");
        assert_eq!(envelope.answer, None);
        assert_eq!(envelope.model, None);
        assert_eq!(envelope.schema_version, 1);
        assert_eq!(envelope.extraction_version, EXTRACTION_VERSION);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn warming_and_confirming_report_model_warming() {
        let (store, dir) = opened_store("ask-warming");
        let envelope = ask_envelope(&store, &EndpointStatus::Warming, "anything?");
        assert_eq!(envelope.status, "model warming");
        assert_eq!(envelope.answer, None);
        let confirming = EndpointStatus::Confirming {
            endpoint: Arc::new(ModelEndpoint::External {
                base_url: "http://127.0.0.1:9".to_string(),
                model: "m".to_string(),
            }),
        };
        assert_eq!(
            ask_envelope(&store, &confirming, "anything?").status,
            "model warming"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unavailable_codes_pass_through() {
        let (store, dir) = opened_store("ask-unavailable");
        let envelope = ask_envelope(
            &store,
            &EndpointStatus::Unavailable("model unhealthy"),
            "anything?",
        );
        assert_eq!(envelope.status, "model unhealthy");
        assert_eq!(envelope.answer, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_loopback_endpoint_is_rejected() {
        let (store, dir) = opened_store("ask-loopback");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint("http://192.168.1.4:8080", "m"),
            "anything?",
        );
        assert_eq!(envelope.status, "ask requires the local model");
        assert_eq!(envelope.answer, None);
        assert_eq!(envelope.model.as_deref(), Some("m"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn loopback_lookalike_suffix_is_rejected() {
        let (store, dir) = opened_store("ask-loopback-lookalike");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint("http://127.0.0.1.evil.com:8080", "m"),
            "anything?",
        );
        assert_eq!(envelope.status, "ask requires the local model");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_question_is_rejected_before_any_call() {
        let (store, dir) = opened_store("ask-empty");
        let envelope = ask_envelope(&store, &ready_endpoint("http://127.0.0.1:9", "m"), "   ");
        assert_eq!(envelope.status, "empty question");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_question_answers_ok() {
        let port = spawn_responder(ROUTER_COUNTS);
        let (store, dir) = opened_store("ask-counts");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint(&format!("http://127.0.0.1:{port}"), "fake-model"),
            "how many messages do I have?",
        );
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
