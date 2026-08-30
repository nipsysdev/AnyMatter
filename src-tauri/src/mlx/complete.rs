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

    // ureq surfaces non-2xx statuses as `Error::Status`; everything else is
    // transport (refused connection, timeout, ...).
    let resp = agent
        .post(&format!("{base_url}/v1/chat/completions"))
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::Status(_, _) => "completion failed".to_string(),
            _ => "completion request failed".to_string(),
        })?;
    let parsed: serde_json::Value = resp
        .into_json()
        .map_err(|_| "completion parse failed".to_string())?;
    extract_content(&parsed).ok_or_else(|| "completion parse failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    // ---- extract_content ----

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

    // ---- complete (TCP-level) ----

    /// Minimal HTTP/1.1 server on an ephemeral loopback port: answers every
    /// request (any method/path) with `status_line` + JSON `body`, then
    /// closes the connection. Serves a few requests, then the detached
    /// thread exits. Drains the full request (headers AND body — these are
    /// POSTs with Content-Length) so closing never RSTs unread request
    /// bytes into the client.
    fn spawn_responder(status_line: &'static str, body: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind responder");
        let port = listener.local_addr().expect("local addr").port();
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
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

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
}
