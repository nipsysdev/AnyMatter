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

use crate::ask::{
    form::AnswerForm, grounded_ask, AskEvent, Responder, RouterTrace, GROUNDED_ASK_FIXED_ERRORS,
    RESPONDER_MAX_TOKENS,
};
use crate::mlx::complete::complete_with_messages;
use crate::mlx::runtime::FrontDoor;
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
    /// Router decision trace: the parsed decision fields (including
    /// unread_only/conversation and the backstop rescue flag), the
    /// provenance (model | retried | unavailable | undecided), a
    /// degraded flag, and the retrieval hit count when a search ran.
    /// None when the ask failed before routing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) router: Option<RouterTrace>,
    /// Typed answer form: outcome, language, the router tool, and
    /// code-rendered rows/counts or direct-answer text. None when no
    /// form was produced for this ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) form: Option<AnswerForm>,
}

pub fn ask_envelope(store: &Store, status: &EndpointStatus, question: &str) -> AskEnvelope {
    let failure = |code: &str| AskEnvelope {
        schema_version: 1,
        answer: None,
        status: code.to_string(),
        model: None,
        extraction_version: EXTRACTION_VERSION,
        router: None,
        form: None,
    };
    let endpoint = match status.ready() {
        Ok(endpoint) => endpoint,
        Err(code) => return failure(code),
    };
    let (base_url, model) = endpoint.config();
    // Only a SPAWNED endpoint shares the front-door sidecar; an
    // External endpoint is someone else's server and must take no
    // cross-process ask lock.
    let ask_door =
        matches!(endpoint.as_ref(), ModelEndpoint::Spawned { .. }).then(FrontDoor::from_env);
    let agent = complete_agent();
    let mut responder = CompleteResponder {
        agent: &agent,
        base_url,
        model,
    };
    let mut emit = |_event: AskEvent| {};
    let mut trace = None;
    let mut form = None;
    // grounded_ask's documented fixed errors pass through; anything
    // else is transport text and collapses to a single code. The
    // embedding model resolves through the env override only — the
    // same contract as the CLI's embeddings drain.
    let outcome = grounded_ask(
        store,
        base_url,
        model,
        question,
        None,
        &mut responder,
        &mut emit,
        &mut trace,
        &mut form,
        ask_door.as_ref(),
        None,
    );
    match outcome {
        Ok(text) => AskEnvelope {
            schema_version: 1,
            answer: Some(text),
            status: "ok".to_string(),
            model: Some(model.to_string()),
            extraction_version: EXTRACTION_VERSION,
            router: trace,
            form,
        },
        Err(e) => {
            let code = if GROUNDED_ASK_FIXED_ERRORS.contains(&e.as_str()) {
                e
            } else {
                "ask failed".to_string()
            };
            AskEnvelope {
                schema_version: 1,
                answer: None,
                status: code,
                model: Some(model.to_string()),
                extraction_version: EXTRACTION_VERSION,
                router: trace,
                form: None,
            }
        }
    }
}

/// One agent per ask call — the house one-agent-per-loop pattern.
fn complete_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .build()
}

/// Non-streaming responder over complete_with_messages; deltas are
/// ignored (no streaming over MCP v1). Temperature 0 for eval
/// determinism.
struct CompleteResponder<'a> {
    agent: &'a ureq::Agent,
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
        complete_with_messages(
            self.agent,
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
    use crate::ask::fixed;
    use crate::ask::form::{Lang, Outcome};
    use crate::headless::model::ModelEndpoint;
    use crate::store::testutil::scratch;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;
    const ROUTER_PROSE: &str = r#"{"choices":[{"message":{"role":"assistant","content":"I would rather just answer in prose."},"finish_reason":"stop"}]}"#;
    const ROUTER_SEARCH_MISS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"search_mail","arguments":"{\"terms\":[\"zephyr\"],\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;

    fn ready_endpoint(base_url: &str, model: &str) -> EndpointStatus {
        EndpointStatus::Ready {
            endpoint: Arc::new(ModelEndpoint::External {
                base_url: base_url.to_string(),
                model: model.to_string(),
            }),
        }
    }

    /// One-shot POST responder on an ephemeral port answering every
    /// request with `body`. Drains each request's Content-Length body
    /// before responding: closing with unread request bytes sends an
    /// RST that can kill the client's response read mid-stream.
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
                let mut content_length = 0usize;
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line.trim_end().is_empty() => break,
                        Ok(_) => {
                            if let Some((name, value)) = line.split_once(':') {
                                if name.eq_ignore_ascii_case("content-length") {
                                    content_length = value.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let mut request_body = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = reader.read_exact(&mut request_body);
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

    /// No embedding model staged (env unset under the shared lock): the
    /// ask still answers — hybrid search degrades to keyword-only and
    /// the honest no-match stands. The ask never fails because of
    /// hybrid search.
    #[test]
    fn search_ask_without_an_embedding_model_degrades_to_keyword_only() {
        let _guard = crate::embeddings::ENV_LOCK.lock().unwrap();
        std::env::remove_var(crate::embeddings::ENV_MODEL_DIR);
        let port = spawn_responder(ROUTER_SEARCH_MISS);
        let (store, dir) = opened_store("ask-hybrid-degrade");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint(&format!("http://127.0.0.1:{port}"), "fake-model"),
            "anything about zephyr?",
        );
        assert_eq!(envelope.status, "ok", "{:?}", envelope.answer);
        assert_eq!(
            envelope.answer.as_deref(),
            Some(fixed::no_match(Lang::En).as_str())
        );
        let trace = envelope.router.as_ref().unwrap();
        assert_eq!(trace.action, "search");
        assert_eq!(trace.hit_count, Some(0));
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
        let trace = envelope.router.as_ref().unwrap();
        assert_eq!(trace.action, "counts");
        assert_eq!(trace.provenance, "model");
        assert!(!trace.degraded);
        assert_eq!(trace.hit_count, None);
        // The typed form rides the envelope: answered, count-backed,
        // no rows, no model prose.
        let form = envelope.form.clone().unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.lang, Lang::En);
        assert_eq!(form.tool.as_deref(), Some("count_mail"));
        assert!(form.rows.is_empty());
        assert_eq!(form.counts.as_ref().unwrap().total, 0);
        assert_eq!(form.plain_text, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unavailable_terminal_envelope_pins_reply_and_trace() {
        // A loopback port with no listener: the router call fails at
        // transport, so the unrouted unavailable terminal answers.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind reserved port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let (store, dir) = opened_store("ask-term-unavailable");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint(&format!("http://127.0.0.1:{port}"), "m"),
            "how many messages do I have?",
        );
        assert_eq!(envelope.status, "ok");
        assert_eq!(
            envelope.answer.as_deref(),
            Some(fixed::unavailable(Lang::En).as_str()),
            "the user-visible wording is the fixed sentence"
        );
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["router"]["action"], serde_json::json!("unavailable"));
        assert_eq!(
            json["router"]["provenance"],
            serde_json::json!("unavailable")
        );
        assert_eq!(json["router"]["degraded"], serde_json::json!(true));
        assert_eq!(json["router"]["hit_count"], serde_json::Value::Null);
        assert_eq!(json["form"]["outcome"], serde_json::json!("unavailable"));
        assert_eq!(json["form"]["lang"], serde_json::json!("en"));
        let vocabulary = ["model", "retried", "unavailable", "undecided"];
        assert!(vocabulary.contains(&json["router"]["provenance"].as_str().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn undecided_terminal_envelope_pins_reply_and_trace() {
        // Every router reply is prose: first shot plus the one
        // corrective retry both fail, so the undecided terminal
        // answers.
        let port = spawn_responder(ROUTER_PROSE);
        let (store, dir) = opened_store("ask-term-undecided");
        let envelope = ask_envelope(
            &store,
            &ready_endpoint(&format!("http://127.0.0.1:{port}"), "m"),
            "what is in my mail?",
        );
        assert_eq!(envelope.status, "ok");
        assert_eq!(
            envelope.answer.as_deref(),
            Some(fixed::undecided(Lang::En).as_str()),
            "the user-visible wording is the fixed sentence"
        );
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["router"]["action"], serde_json::json!("undecided"));
        assert_eq!(json["router"]["provenance"], serde_json::json!("undecided"));
        assert_eq!(json["router"]["degraded"], serde_json::json!(true));
        assert_eq!(json["router"]["hit_count"], serde_json::Value::Null);
        assert_eq!(json["form"]["outcome"], serde_json::json!("undecided"));
        let vocabulary = ["model", "retried", "unavailable", "undecided"];
        assert!(vocabulary.contains(&json["router"]["provenance"].as_str().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn envelope_serializes_the_router_trace() {
        let envelope = AskEnvelope {
            schema_version: 1,
            answer: Some("I don't have any messages with Jean Perron.".to_string()),
            status: "ok".to_string(),
            model: Some("m".to_string()),
            extraction_version: 1,
            router: Some(RouterTrace {
                action: "search",
                sender: Some("Jean Perron".to_string()),
                to: None,
                mailbox: "any",
                order: None,
                since_days: None,
                terms: Vec::new(),
                unread_only: false,
                conversation: false,
                provenance: "model",
                backstop: true,
                degraded: false,
                hit_count: Some(0),
                picked: None,
                verified: None,
                filtered: None,
            }),
            form: None,
        };
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["schema_version"], serde_json::json!(1));
        assert_eq!(json["router"]["action"], serde_json::json!("search"));
        assert_eq!(json["router"]["sender"], serde_json::json!("Jean Perron"));
        assert_eq!(json["router"]["provenance"], serde_json::json!("model"));
        assert_eq!(json["router"]["unread_only"], serde_json::json!(false));
        assert_eq!(json["router"]["conversation"], serde_json::json!(false));
        assert_eq!(json["router"]["backstop"], serde_json::json!(true));
        assert_eq!(json["router"]["degraded"], serde_json::json!(false));
        assert_eq!(json["router"]["hit_count"], serde_json::json!(0));

        // Pre-trace clients (the eval envelope) decode envelopes with
        // the field absent; failure envelopes omit it entirely.
        let failure = AskEnvelope {
            schema_version: 1,
            answer: None,
            status: "model warming".to_string(),
            model: None,
            extraction_version: 1,
            router: None,
            form: None,
        };
        let json = serde_json::to_string(&failure).unwrap();
        assert!(!json.contains("router"), "{json}");
    }
}
