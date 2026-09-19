//! One-shot, non-streaming chat completion: the /v1/chat/completions
//! counterpart to the SSE streaming path (mlx/stream_completion), for router-style calls
//! that want a small full answer in a single blocking request.

use std::time::Duration;

/// Pull `choices[0].message.content` out of a non-streaming completion
/// response; `None` when missing, wrong shape, or null.
pub(crate) fn extract_content(body: &serde_json::Value) -> Option<String> {
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
}

/// One function call the model requested: the tool name and the RAW
/// arguments string ( callers own parsing it — no runtime enforces a
/// grammar on tool arguments).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCall {
    pub(crate) name: String,
    pub(crate) arguments: String,
}

/// One entry of the tools menu sent with a completion request.
#[derive(Clone, Debug)]
pub(crate) struct ToolSpec {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    /// JSON-Schema object for the tool's parameters.
    pub(crate) parameters: serde_json::Value,
}

impl ToolSpec {
    fn wire(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// Pull `choices[0].message.tool_calls[0].function` out of a
/// non-streaming completion response; `None` when absent or the wrong
/// shape. Only the first call is read — the router menu forces
/// exactly one call per reply. Arguments normally arrive as a string;
/// a missing or null field is the empty string (a named tool with no
/// parameters), and any other JSON value — object, number, boolean,
/// or array, spec drift some runtimes emit — is re-serialized into
/// the string shape so callers' parsing is unchanged.
fn extract_tool_call(body: &serde_json::Value) -> Option<ToolCall> {
    let function = &body["choices"][0]["message"]["tool_calls"][0]["function"];
    let name = function["name"].as_str()?.to_string();
    let arguments = match function.get("arguments") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(raw)) => raw.clone(),
        Some(value) => serde_json::to_string(value).ok()?,
    };
    Some(ToolCall { name, arguments })
}

/// Pull `choices[0].finish_reason` out of a non-streaming completion
/// response; callers enforce decoding discipline on it ("length" means
/// truncated, not parseable; "tool_calls" is an expected terminal
/// value on the router seam).
fn extract_finish_reason(body: &serde_json::Value) -> Option<String> {
    body["choices"][0]["finish_reason"]
        .as_str()
        .map(str::to_string)
}

fn extract_outcome(body: &serde_json::Value) -> Option<CompletionOutcome> {
    let content = extract_content(body);
    let tool_calls = extract_tool_call(body);
    // A tool-call reply legitimately carries no content; either
    // channel makes the outcome, neither makes it unparseable.
    if content.is_none() && tool_calls.is_none() {
        // No usable channel. An assistant message object that carries
        // nothing usable (content null/empty, tool_calls missing,
        // empty, or full of blank entries) is still a reply — the
        // caller's responded-but-useless path, not a parse failure.
        // Two shapes stay unparseable: no message object at all (no
        // evidence a reply happened), and a tool_calls entry with
        // recognizable fields that still yielded no call (half-formed
        // wire data, not model behavior).
        let message = &body["choices"][0]["message"];
        let half_formed_call = message["tool_calls"][0]
            .as_object()
            .is_some_and(|entry| !entry.is_empty());
        if !message.is_object() || half_formed_call {
            return None;
        }
    }
    Some(CompletionOutcome {
        content: content.unwrap_or_default(),
        finish_reason: extract_finish_reason(body),
        tool_calls,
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

/// What a non-streaming completion produced: the assistant content,
/// the finish_reason (callers treat "length" as terminal, and
/// "tool_calls" as an expected terminal value on the router seam),
/// and the requested tool call when the reply is a function call —
/// content is then typically empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletionOutcome {
    pub(crate) content: String,
    pub(crate) finish_reason: Option<String>,
    pub(crate) tool_calls: Option<ToolCall>,
}

/// Tools-menu completion for the ask router: a pre-built message
/// array (the corrective retry carries the failed assistant turn
/// back), the function-calling tools menu, and SwiftLM's
/// `enable_thinking: false` — tool calls must not hide inside think
/// spans. `tool_choice` is deliberately NOT sent: no local runtime
/// honors it, so forcing stays structural (one-shot menu + retry).
/// Errors are FIXED STRINGS — never the prompt or response text, both of
/// which carry user-derived content (PII rule: nothing logged, nothing
/// echoed).
/// (PII rule: nothing logged, nothing echoed).
pub(crate) fn complete_outcome_with_tools(
    base_url: &str,
    model: &str,
    messages: serde_json::Value,
    max_tokens: u32,
    read_timeout: Duration,
    temperature: f64,
    tools: &[ToolSpec],
) -> Result<CompletionOutcome, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "enable_thinking": false,
        "tools": tools.iter().map(ToolSpec::wire).collect::<Vec<_>>(),
        "stream": false,
    });
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(read_timeout)
        .build();
    let parsed = send_completion(&agent, base_url, body)?;
    extract_outcome(&parsed).ok_or_else(|| "completion parse failed".to_string())
}

/// Message-list completion carrying the SwiftLM-specific decoding
/// options — the shape callers with a structured turn sequence need
/// (few-shot pairs, document last). Same agent/timeout/error contract
/// as [`complete`]: injected agent, FIXED-STRING errors (PII rule:
/// nothing logged, nothing echoed).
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

    #[test]
    fn extract_tool_call_reads_name_and_raw_arguments() {
        let body = serde_json::json!({
            "choices": [ {
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [ {
                        "id": "c0", "type": "function",
                        "function": { "name": "search_mail", "arguments": "{\"terms\":[\"invoice\"]}" }
                    } ]
                },
                "finish_reason": "tool_calls"
            } ]
        });
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "");
        assert_eq!(outcome.finish_reason.as_deref(), Some("tool_calls"));
        let call = outcome.tool_calls.unwrap();
        assert_eq!(call.name, "search_mail");
        assert_eq!(call.arguments, r#"{"terms":["invoice"]}"#);
    }

    #[test]
    fn extract_tool_call_missing_function_fields_is_none() {
        let body = serde_json::json!({"choices": [ {
            "message": { "tool_calls": [ { "id": "c0", "type": "function" } ] }
        } ]});
        assert!(extract_outcome(&body).is_none());
    }

    #[test]
    fn empty_tool_calls_with_null_content_is_a_responded_reply() {
        // A recognizable assistant message with NO usable channel is
        // responded-but-useless: Some(empty outcome) so the caller
        // fires the corrective retry instead of reporting the model
        // unavailable.
        let body = serde_json::json!({"choices": [ {
            "message": { "role": "assistant", "content": null, "tool_calls": [] },
            "finish_reason": "tool_calls"
        } ]});
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "");
        assert_eq!(outcome.finish_reason.as_deref(), Some("tool_calls"));
        assert!(outcome.tool_calls.is_none());
    }

    #[test]
    fn blank_tool_call_entry_with_null_content_is_a_responded_reply() {
        let body = serde_json::json!({"choices": [ {
            "message": { "role": "assistant", "content": null, "tool_calls": [ {} ] },
            "finish_reason": "tool_calls"
        } ]});
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "");
        assert!(outcome.tool_calls.is_none());
    }

    #[test]
    fn bare_assistant_message_is_a_responded_reply() {
        let body = serde_json::json!({"choices": [ { "message": { "role": "assistant" } } ]});
        // A bare message object is still evidence of a reply: the
        // outcome exists with no channels, so the retry path — not
        // the unavailability terminal — handles it.
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "");
        assert!(outcome.tool_calls.is_none());
        assert_eq!(outcome.finish_reason, None);
    }

    #[test]
    fn tool_call_without_name_keeps_content_channel() {
        // A malformed tool_calls entry beside real content: the reply
        // still parses as a content outcome (the router treats it as
        // no usable tool call, i.e. the corrective-retry path).
        let body = serde_json::json!({"choices": [ {
            "message": { "content": "prose", "tool_calls": [ {} ] },
            "finish_reason": "stop"
        } ]});
        let outcome = extract_outcome(&body).unwrap();
        assert_eq!(outcome.content, "prose");
        assert!(outcome.tool_calls.is_none());
    }

    #[test]
    fn number_bool_and_array_arguments_reserialize_into_the_parse_ladder() {
        // Spec drift: non-string, non-object argument values flow into
        // the ladder as their serialized string form. None of them is
        // object-shaped, so the ladder refuses the decision — the
        // corrective-retry path, never the unavailability terminal.
        for (raw, expected) in [
            (serde_json::json!(42), "42"),
            (serde_json::json!(true), "true"),
            (serde_json::json!(["x"]), "[\"x\"]"),
        ] {
            let body = serde_json::json!({"choices": [ {
                "message": { "tool_calls": [ { "id": "c0", "type": "function",
                    "function": { "name": "count_mail", "arguments": raw } } ] },
                "finish_reason": "tool_calls"
            } ]});
            let call = extract_outcome(&body).unwrap().tool_calls.unwrap();
            assert_eq!(call.name, "count_mail");
            assert_eq!(call.arguments, expected);
            assert!(crate::ask::router::parse_tool_arguments(
                crate::ask::router::Action::Counts,
                &call.arguments
            )
            .is_none());
        }
    }

    #[test]
    fn missing_arguments_become_empty_and_decide_without_retry() {
        // A reply that names a tool but omits arguments is a decided
        // zero-parameter call, not unparseable output: without the
        // empty-string mapping this lands as Unavailable and the
        // corrective retry never fires.
        let body = serde_json::json!({"choices": [ {
            "message": { "tool_calls": [ { "id": "c0", "type": "function",
                "function": { "name": "answer_directly" } } ] },
            "finish_reason": "tool_calls"
        } ]});
        let outcome = extract_outcome(&body).unwrap();
        let call = outcome.tool_calls.unwrap();
        assert_eq!(call.name, "answer_directly");
        assert_eq!(call.arguments, "");
        let action = crate::ask::router::tool_action(&call.name).unwrap();
        assert!(crate::ask::router::parse_tool_arguments(action, &call.arguments).is_some());
    }

    #[test]
    fn null_arguments_become_the_empty_string() {
        let body = serde_json::json!({"choices": [ {
            "message": { "tool_calls": [ { "id": "c0", "type": "function",
                "function": { "name": "answer_directly", "arguments": null } } ] },
            "finish_reason": "tool_calls"
        } ]});
        let call = extract_outcome(&body).unwrap().tool_calls.unwrap();
        assert_eq!(call.name, "answer_directly");
        assert_eq!(call.arguments, "");
    }

    #[test]
    fn object_arguments_reserialize_into_the_parse_ladder() {
        // Spec drift: the arguments arrive as a nested JSON object
        // instead of a string. Re-serialized into the string shape,
        // the existing ladder handles it unchanged. Key order is not
        // part of the contract — compare parsed values.
        let body = serde_json::json!({"choices": [ {
            "message": { "tool_calls": [ { "id": "c0", "type": "function",
                "function": { "name": "search_mail",
                    "arguments": { "terms": ["invoice"], "sender": "billing@acme.com" } } } ] },
            "finish_reason": "tool_calls"
        } ]});
        let call = extract_outcome(&body).unwrap().tool_calls.unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&call.arguments).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({ "terms": ["invoice"], "sender": "billing@acme.com" })
        );
        let decision = crate::ask::router::parse_tool_arguments(
            crate::ask::router::Action::Search,
            &call.arguments,
        )
        .unwrap();
        assert_eq!(decision.terms, vec!["invoice".to_string()]);
        assert_eq!(decision.sender.as_deref(), Some("billing@acme.com"));
    }

    #[test]
    fn multiple_tool_calls_first_wins_rest_dropped() {
        // The router menu forces exactly one call per reply; when a
        // model emits several anyway, the first is the decision and
        // the rest are ignored. Pinned as-is.
        let body = serde_json::json!({"choices": [ {
            "message": { "tool_calls": [
                { "id": "c0", "type": "function",
                    "function": { "name": "search_mail",
                        "arguments": "{\"terms\":[\"invoice\"]}" } },
                { "id": "c1", "type": "function",
                    "function": { "name": "count_mail", "arguments": "{}" } }
            ] },
            "finish_reason": "tool_calls"
        } ]});
        let call = extract_outcome(&body).unwrap().tool_calls.unwrap();
        assert_eq!(call.name, "search_mail");
        assert_eq!(call.arguments, r#"{"terms":["invoice"]}"#);
    }

    fn spec(name: &'static str) -> ToolSpec {
        ToolSpec {
            name,
            description: "test tool",
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    #[test]
    fn complete_outcome_with_tools_sends_menu_and_no_thinking() {
        let (port, rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"answer_directly","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        );
        let outcome = complete_outcome_with_tools(
            &format!("http://127.0.0.1:{port}"),
            "m",
            serde_json::json!([{ "role": "user", "content": "route this" }]),
            192,
            Duration::from_secs(5),
            0.0,
            &[
                spec("search_mail"),
                spec("count_mail"),
                spec("answer_directly"),
            ],
        )
        .unwrap();
        assert_eq!(outcome.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(outcome.tool_calls.as_ref().unwrap().name, "answer_directly");
        assert_eq!(outcome.content, "");

        let sent: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert_eq!(sent["enable_thinking"], serde_json::json!(false));
        // tool_choice must never ship: no local runtime honors it.
        assert!(sent.get("tool_choice").is_none());
        let tools = sent["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["search_mail", "count_mail", "answer_directly"]);
        assert!(tools
            .iter()
            .all(|t| t["type"] == "function" && t["function"]["parameters"].is_object()));
        assert_eq!(sent["messages"][0]["content"], "route this");
        assert_eq!(sent["max_tokens"], 192);
        assert_eq!(sent["stream"], serde_json::json!(false));
    }

    #[test]
    fn complete_outcome_with_tools_relays_multi_turn_history() {
        // The corrective retry sends the failed assistant turn back
        // before the correction; the wire must preserve the order and
        // the assistant turn verbatim.
        let (port, rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"count_mail","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        );
        let messages = serde_json::json!([
            { "role": "user", "content": "ROUTE PROMPT" },
            { "role": "assistant", "content": "I would rather chat." },
            { "role": "user", "content": "CORRECTION" },
        ]);
        complete_outcome_with_tools(
            &format!("http://127.0.0.1:{port}"),
            "m",
            messages.clone(),
            192,
            Duration::from_secs(5),
            0.0,
            &[spec("search_mail")],
        )
        .unwrap();
        let sent: serde_json::Value =
            serde_json::from_str(&rx.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
        assert_eq!(sent["messages"], messages);
    }

    #[test]
    fn complete_outcome_with_tools_error_paths_are_fixed_strings() {
        let port = spawn_responder("HTTP/1.1 500 Internal Server Error", r#"{"error":"x"}"#);
        assert_eq!(
            complete_outcome_with_tools(
                &format!("http://127.0.0.1:{port}"),
                "m",
                serde_json::json!([{ "role": "user", "content": "p" }]),
                64,
                Duration::from_secs(5),
                0.0,
                &[spec("search_mail")],
            ),
            Err("completion failed".to_string())
        );
        let port = spawn_responder("HTTP/1.1 200 OK", "garbage");
        assert_eq!(
            complete_outcome_with_tools(
                &format!("http://127.0.0.1:{port}"),
                "m",
                serde_json::json!([{ "role": "user", "content": "p" }]),
                64,
                Duration::from_secs(5),
                0.0,
                &[spec("search_mail")],
            ),
            Err("completion parse failed".to_string())
        );
    }

    #[test]
    fn complete_outcome_with_tools_connection_refused_is_transport_error() {
        // Bind-and-drop reserves a loopback port with no listener, so
        // the connect fails (refused), never times out.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind reserved port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        assert_eq!(
            complete_outcome_with_tools(
                &format!("http://127.0.0.1:{port}"),
                "m",
                serde_json::json!([{ "role": "user", "content": "p" }]),
                64,
                Duration::from_secs(5),
                0.0,
                &[spec("search_mail")],
            ),
            Err("completion request failed".to_string())
        );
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

    // ---- complete_with_messages (TCP-level) ----

    fn test_agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .build()
    }

    #[test]
    fn complete_with_messages_relays_length_finish_reason() {
        let (port, _rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":"truncated"},"finish_reason":"length"}]}"#,
        );
        let outcome = complete_with_messages(
            &test_agent(),
            &format!("http://127.0.0.1:{port}"),
            "m",
            &[("system", "s"), ("user", "u")],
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
    fn complete_with_messages_missing_content_is_fixed_error() {
        let (port, _rx) = spawn_capturing_responder(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"finish_reason":"stop"}]}"#,
        );
        assert_eq!(
            complete_with_messages(
                &test_agent(),
                &format!("http://127.0.0.1:{port}"),
                "m",
                &[("system", "s"), ("user", "u")],
                8,
                0.0,
                false
            ),
            Err("completion parse failed".to_string())
        );
    }
}
