//! One-shot, non-streaming chat completion: the /v1/chat/completions
//! counterpart to the SSE streaming in `mlx_chat`, for router-style calls
//! that want a small full answer in a single blocking request.

use std::time::Duration;

/// Pull `choices[0].message.content` out of a non-streaming completion
/// response; `None` when missing, wrong shape, or null.
pub(crate) fn extract_content(body: &serde_json::Value) -> Option<String> {
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
}

/// Pull `choices[0].finish_reason` out of a non-streaming completion
/// response; callers enforce decoding discipline on it ("length" means
/// truncated, not parseable).
fn extract_finish_reason(body: &serde_json::Value) -> Option<String> {
    body["choices"][0]["finish_reason"]
        .as_str()
        .map(str::to_string)
}

fn extract_outcome(body: &serde_json::Value) -> Option<CompletionOutcome> {
    Some(CompletionOutcome {
        content: extract_content(body)?,
        finish_reason: extract_finish_reason(body),
    })
}

/// The shared HTTP + response-parse plumbing for non-streaming
/// completions. Timeouts come from the injected agent (ureq 2 has no
/// per-request read override). Errors are FIXED STRINGS — never the
/// prompt or response text, both of which carry user-derived content
/// (PII rule: nothing logged, nothing echoed).
fn send_completion(
    agent: &ureq::Agent,
    base_url: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // ureq surfaces non-2xx statuses as `Error::Status`; everything else is
    // transport (refused connection, timeout, ...).
    let resp = agent
        .post(&format!("{base_url}/v1/chat/completions"))
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::Status(_, _) => "completion failed".to_string(),
            _ => "completion request failed".to_string(),
        })?;
    resp.into_json()
        .map_err(|_| "completion parse failed".to_string())
}

/// Blocking POST to `{base_url}/v1/chat/completions` with `stream: false`,
/// returning the assistant message content. Callers own threading (wrap in
/// spawn_blocking).
///
/// Errors are FIXED STRINGS — never the prompt or response text, both of
/// which carry user-derived content (PII rule: nothing logged, nothing
/// echoed).
pub(crate) fn complete(
    base_url: &str,
    model: &str,
    prompt: &str,
    max_tokens: u32,
    read_timeout: Duration,
) -> Result<String, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [ { "role": "user", "content": prompt } ],
        "max_tokens": max_tokens,
        "stream": false,
    });

    // No overall timeout: a slow-but-alive generation must not be cut off
    // mid-body. Connect timeout fails fast on a dead server; the read
    // timeout is the caller's idle watchdog.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(read_timeout)
        .build();

    let parsed = send_completion(&agent, base_url, body)?;
    extract_content(&parsed).ok_or_else(|| "completion parse failed".to_string())
}

/// What a non-streaming completion produced: the assistant content and
/// the finish_reason, so callers can treat "length" as terminal
/// instead of feeding a truncated reply to a parser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletionOutcome {
    pub(crate) content: String,
    pub(crate) finish_reason: Option<String>,
}

/// System+user chat completion carrying the SwiftLM-specific decoding
/// options (`enable_thinking`, `temperature`). `agent` is injected so a
/// worker reuses one connection pool across many messages; the agent's
/// own timeouts apply. Errors are FIXED STRINGS — never the prompt or
/// response text (PII rule: nothing logged, nothing echoed).
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn complete_with_options(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
    temperature: f32,
    enable_thinking: bool,
) -> Result<CompletionOutcome, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
        "max_tokens": max_tokens,
        "temperature": temperature,
        "enable_thinking": enable_thinking,
        "stream": false,
    });
    let parsed = send_completion(agent, base_url, body)?;
    extract_outcome(&parsed).ok_or_else(|| "completion parse failed".to_string())
}

/// Message-list completion carrying the SwiftLM-specific decoding
/// options — the shape callers with a structured turn sequence need
/// (few-shot pairs, document last). Same agent/timeout/error contract
/// as [`complete_with_options`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn complete_with_messages(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    messages: &[(&str, &str)],
    max_tokens: u32,
    temperature: f32,
    enable_thinking: bool,
) -> Result<CompletionOutcome, String> {
    let turns: Vec<serde_json::Value> = messages
        .iter()
        .map(|(role, content)| serde_json::json!({ "role": role, "content": content }))
        .collect();
    let body = serde_json::json!({
        "model": model,
        "messages": turns,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "enable_thinking": enable_thinking,
        "stream": false,
    });
    let parsed = send_completion(agent, base_url, body)?;
    extract_outcome(&parsed).ok_or_else(|| "completion parse failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;

    // ---- extract_content / extract_outcome ----

    #[test]
    fn extract_content_returns_message_content() {
        let body = serde_json::json!({
            "choices": [ { "index": 0, "message": { "role": "assistant", "content": "hi" }, "finish_reason": "stop" } ]
        });
        assert_eq!(extract_content(&body), Some("hi".to_string()));
    }

    #[test]
    fn extract_content_missing_choices_is_none() {
        assert_eq!(extract_content(&serde_json::json!({"message": {}})), None);
    }

    #[test]
    fn extract_content_missing_message_is_none() {
        assert_eq!(extract_content(&serde_json::json!({"choices": [{}]})), None);
    }

    #[test]
    fn extract_content_null_content_is_none() {
        let body = serde_json::json!({"choices": [ { "message": { "content": null } } ]});
        assert_eq!(extract_content(&body), None);
    }

    #[test]
    fn extract_content_non_string_content_is_none() {
        let body = serde_json::json!({"choices": [ { "message": { "content": 42 } } ]});
        assert_eq!(extract_content(&body), None);
    }

    #[test]
    fn extract_content_empty_string_content_is_some_empty() {
        let body = serde_json::json!({"choices": [ { "message": { "content": "" } } ]});
        assert_eq!(extract_content(&body), Some(String::new()));
    }

    #[test]
    fn extract_outcome_carries_content_and_finish_reason() {
        let body = serde_json::json!({
            "choices": [ { "message": { "content": "{\"a\":1}" }, "finish_reason": "length" } ]
        });
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "{\"a\":1}");
        assert_eq!(outcome.finish_reason.as_deref(), Some("length"));
    }

    #[test]
    fn extract_outcome_missing_finish_reason_is_none_field() {
        let body = serde_json::json!({"choices": [ { "message": { "content": "hi" } } ]});
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.finish_reason, None);
    }

    #[test]
    fn extract_outcome_missing_content_is_none() {
        let body = serde_json::json!({"choices": [ { "finish_reason": "stop" } ]});
        assert!(extract_outcome(&body).is_none());
    }

    // ---- TCP-level fake server ----

    /// Drain one HTTP request (headers AND body — these are POSTs with
    /// Content-Length) and return the request body text.
    fn read_request(reader: &mut impl BufRead) -> String {
        let mut header_lines = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) if line.trim_end().is_empty() => break,
                Ok(_) => header_lines.push(line.clone()),
                Err(_) => break,
            }
        }
        let req_body_len = header_lines
            .iter()
            .filter_map(|h| h.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut req_body = vec![0u8; req_body_len];
        let _ = reader.read_exact(&mut req_body);
        String::from_utf8_lossy(&req_body).into_owned()
    }

    /// Answer one request with `status_line` + JSON `body`, then close
    /// the connection. Closing never RSTs unread request bytes into the
    /// client because the request was fully drained first.
    fn write_response(stream: &mut TcpStream, status_line: &str, body: &str) {
        let resp = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }

    fn serve(
        listener: TcpListener,
        status_line: &'static str,
        body: &'static str,
        captured: Option<mpsc::Sender<String>>,
    ) {
        thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(sock) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(sock);
                let req_body = read_request(&mut reader);
                if let Some(tx) = &captured {
                    let _ = tx.send(req_body);
                }
                write_response(&mut stream, status_line, body);
            }
        });
    }

    /// Minimal HTTP/1.1 server on an ephemeral loopback port: answers every
    /// request (any method/path) with `status_line` + JSON `body`, then
    /// closes the connection. Serves a few requests, then the detached
    /// thread exits.
    fn spawn_responder(status_line: &'static str, body: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind responder");
        let port = listener.local_addr().expect("local addr").port();
        serve(listener, status_line, body, None);
        port
    }

    /// Same fake server, but every request body is sent to the returned
    /// receiver so tests can assert on what actually went over the wire.
    fn spawn_capturing_responder(
        status_line: &'static str,
        body: &'static str,
    ) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind capturing responder");
        let port = listener.local_addr().expect("local addr").port();
        let (tx, rx) = mpsc::channel();
        serve(listener, status_line, body, Some(tx));
        (port, rx)
    }

    // ---- complete (TCP-level) ----

    #[test]
    fn complete_returns_content_from_server() {
        let port = spawn_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":"router says hi"}}]}"#,
        );
        assert_eq!(
            complete(
                &format!("http://127.0.0.1:{port}"),
                "m",
                "p",
                64,
                Duration::from_secs(5)
            ),
            Ok("router says hi".to_string())
        );
    }

    #[test]
    fn complete_non_200_returns_fixed_error() {
        let port = spawn_responder(
            "HTTP/1.1 500 Internal Server Error",
            r#"{"error":"internal"}"#,
        );
        assert_eq!(
            complete(
                &format!("http://127.0.0.1:{port}"),
                "m",
                "p",
                64,
                Duration::from_secs(5)
            ),
            Err("completion failed".to_string())
        );
    }

    #[test]
    fn complete_unparseable_body_returns_fixed_error() {
        let port = spawn_responder("HTTP/1.1 200 OK", "not json at all");
        assert_eq!(
            complete(
                &format!("http://127.0.0.1:{port}"),
                "m",
                "p",
                64,
                Duration::from_secs(5)
            ),
            Err("completion parse failed".to_string())
        );
    }

    #[test]
    fn complete_connection_refused_returns_fixed_error() {
        // Bind then immediately drop a listener: the port is (all but
        // certainly) still free, so connecting is refused.
        let port = {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            listener.local_addr().expect("local addr").port()
        };
        assert_eq!(
            complete(
                &format!("http://127.0.0.1:{port}"),
                "m",
                "p",
                64,
                Duration::from_secs(5)
            ),
            Err("completion request failed".to_string())
        );
    }

    // ---- complete_with_options (TCP-level) ----

    fn test_agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .build()
    }

    #[test]
    fn complete_with_options_sends_decoding_options_and_system_first() {
        let (port, rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":"{\"language\":\"en\"}"},"finish_reason":"stop"}]}"#,
        );
        let outcome = complete_with_options(
            &test_agent(),
            &format!("http://127.0.0.1:{port}"),
            "test-model",
            "SYS CONTRACT",
            "USER DOC",
            128,
            0.0,
            false,
        )
        .unwrap();
        assert_eq!(outcome.content, "{\"language\":\"en\"}");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));

        let sent: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert_eq!(sent["enable_thinking"], serde_json::json!(false));
        assert_eq!(sent["temperature"].as_f64(), Some(0.0));
        assert_eq!(sent["stream"], serde_json::json!(false));
        assert_eq!(sent["model"], "test-model");
        assert_eq!(sent["max_tokens"], 128);
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["messages"][0]["content"], "SYS CONTRACT");
        assert_eq!(sent["messages"][1]["role"], "user");
        assert_eq!(sent["messages"][1]["content"], "USER DOC");
    }

    #[test]
    fn complete_with_options_relays_length_finish_reason() {
        let (port, _rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":"truncated"},"finish_reason":"length"}]}"#,
        );
        let outcome = complete_with_options(
            &test_agent(),
            &format!("http://127.0.0.1:{port}"),
            "m",
            "s",
            "u",
            8,
            0.0,
            false,
        )
        .unwrap();
        assert_eq!(outcome.content, "truncated");
        assert_eq!(outcome.finish_reason.as_deref(), Some("length"));
    }

    #[test]
    fn complete_with_messages_sends_turn_list_in_order() {
        let (port, rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
        );
        let messages = [
            ("system", "SYS CONTRACT"),
            ("user", "FEWSHOT USER"),
            ("assistant", "FEWSHOT ASSISTANT"),
            ("user", "DOCUMENT"),
            ("user", "RETRY NOTICE"),
        ];
        let outcome = complete_with_messages(
            &test_agent(),
            &format!("http://127.0.0.1:{port}"),
            "test-model",
            &messages,
            512,
            0.0,
            false,
        )
        .unwrap();
        assert_eq!(outcome.content, "ok");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));

        let sent: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert_eq!(sent["enable_thinking"], serde_json::json!(false));
        assert_eq!(sent["temperature"].as_f64(), Some(0.0));
        assert_eq!(sent["stream"], serde_json::json!(false));
        assert_eq!(sent["max_tokens"], 512);
        let turns = sent["messages"].as_array().unwrap();
        let pairs: Vec<(&str, &str)> = turns
            .iter()
            .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
            .collect();
        assert_eq!(pairs, messages.to_vec());
    }

    #[test]
    fn complete_with_options_missing_content_is_fixed_error() {
        let (port, _rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"finish_reason":"stop"}]}"#,
        );
        assert_eq!(
            complete_with_options(
                &test_agent(),
                &format!("http://127.0.0.1:{port}"),
                "m",
                "s",
                "u",
                8,
                0.0,
                false
            ),
            Err("completion parse failed".to_string())
        );
    }
}
