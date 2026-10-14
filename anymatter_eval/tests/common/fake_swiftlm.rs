//! The proven fake SwiftLM HTTP server: request-discriminating,
//! std-only (the pattern from src-tauri/crates/anymatter-cli/tests/cli_mcp.rs). Shared by
//! the integration tests that drive a real run.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

const HEALTH_OK: &str = r#"{"status":"ok","model":"fake-model"}"#;
const TYPED_REPLY: &str = "[]";
const EXTRACTION_REPLY: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
/// The filing drain answers every assign-or-create call with a
/// fixed create decision (a file decision would need a live
/// candidate id; create is always valid).
const FILING_REPLY: &str = r#"{"action":"create","title":"Filed matter","observations":[]}"#;
const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
const PLAIN_ANSWER: &str = "Two messages, both about the root note.";
/// Canned replies for the sender-list seams: the sectioned picker
/// wants a row-number list, the one-liner a {relevant, line} JSON
/// object (digit-free line, so the fence keeps it).
const SELECTION_REPLY: &str = "1";
const ONELINER_REPLY: &str = r#"{"relevant": true, "line": "writes about the loft"}"#;

/// How completion requests are served, layered over the instant
/// canned replies. The drain's progress is one completion at a time,
/// so these knobs shape the (phase, done) stream the eval client's
/// stall detector watches.
#[derive(Clone, Copy)]
enum Behavior {
    /// Every completion answered immediately.
    Instant,
    /// The first `slow_calls` completions answered after `delay`,
    /// the rest instantly: progress advances, just slowly.
    SlowStart { slow_calls: usize, delay: Duration },
    /// The first `serve` completions answered normally, then every
    /// completion connection is accepted and held open with no
    /// response: done freezes while the pipeline stays running.
    FreezeAfter { serve: usize },
}

/// Minimal SwiftLM stand-in on an ephemeral port: GET /health answers
/// the ready probe (status must be exactly "ok"); POST
/// /v1/chat/completions is classified by the prompt discriminator
/// (layer-1 extraction vs ask router vs ask responder) and answered
/// with canned assistant content. An unrecognized request panics — the
/// fake no longer models the real prompt set, and answering garbage
/// would be worse than dying loudly.
pub fn spawn_fake_swiftlm() -> u16 {
    spawn_fake_swiftlm_with_read_timeout(Duration::from_secs(30))
}

/// Same server with an explicit per-read timeout, so a test can
/// exercise the stalled-client path without sleeping past the
/// production timeout.
pub fn spawn_fake_swiftlm_with_read_timeout(read_timeout: Duration) -> u16 {
    spawn_with_behavior(read_timeout, Behavior::Instant)
}

/// The first `slow_calls` completion requests answer after `delay`
/// (done advances on that cadence), the rest instantly.
pub fn spawn_fake_swiftlm_slow_start(slow_calls: usize, delay: Duration) -> u16 {
    spawn_with_behavior(
        Duration::from_secs(30),
        Behavior::SlowStart { slow_calls, delay },
    )
}

/// The first `serve` completion requests answer normally; every
/// completion connection after that is accepted and parked forever
/// with no response — the pipeline wedges mid-phase with done frozen.
pub fn spawn_fake_swiftlm_freezing_after(serve: usize) -> u16 {
    spawn_with_behavior(Duration::from_secs(30), Behavior::FreezeAfter { serve })
}

fn spawn_with_behavior(read_timeout: Duration, behavior: Behavior) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    let completions = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        // Streams parked by the freeze mode: held (never answered,
        // never dropped) so the wedged model call stays wedged until
        // the test process ends.
        let mut parked: Vec<std::net::TcpStream> = Vec::new();
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(read_timeout));
            let Ok(sock) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(sock);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let is_health = request_line.starts_with("GET /health");
            let mut content_length = 0usize;
            let mut truncated = false;
            loop {
                let mut header = String::new();
                match reader.read_line(&mut header) {
                    // Headers must end on the blank line. Anything else —
                    // a read timeout (client stalled mid-request under
                    // load) or an early EOF — is a truncated request:
                    // close the connection and keep serving rather than
                    // feeding the discriminator an empty body it would
                    // rightly reject.
                    Ok(0) => {
                        truncated = true;
                        break;
                    }
                    Ok(_) if header.trim_end().is_empty() => break,
                    Ok(_) => {
                        if let Some((name, value)) = header.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                content_length = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    Err(_) => {
                        truncated = true;
                        break;
                    }
                }
            }
            if truncated {
                continue;
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                // A read that errors here means the client promised a
                // body and stalled (scheduler starvation under load, not
                // a protocol mismatch). Close the connection and keep
                // serving: handing the zero-filled buffer to the
                // discriminator would panic the accept thread and take
                // the whole fake endpoint down for the rest of the test.
                if reader.read_exact(&mut body).is_err() {
                    continue;
                }
            }
            let response = if is_health {
                HEALTH_OK.to_string()
            } else {
                let nth = completions.fetch_add(1, Ordering::SeqCst);
                match behavior {
                    Behavior::FreezeAfter { serve } if nth >= serve => {
                        parked.push(stream);
                        continue;
                    }
                    Behavior::SlowStart { slow_calls, delay } if nth < slow_calls => {
                        std::thread::sleep(delay)
                    }
                    _ => {}
                }
                let body = String::from_utf8_lossy(&body);
                if body.contains("You convert a question") {
                    // Wire contract of the tools seam: the router request
                    // must carry the menu and disabled thinking, and the
                    // reply must put the tool call in the top-level
                    // tool_calls channel — decide() reads only that
                    // channel, so a content-wrapped canned reply routes
                    // to the undecided terminal.
                    assert!(
                        body.contains("\"tools\"") && body.contains("search_mail"),
                        "router request missing the tools menu"
                    );
                    assert_eq!(
                        serde_json::from_str::<Value>(&body).unwrap()["enable_thinking"],
                        Value::Bool(false),
                        "router request must disable thinking"
                    );
                    ROUTER_COUNTS.to_string()
                } else {
                    let content = if body.contains("You extract typed facts from one email message")
                    {
                        TYPED_REPLY
                    } else if body.contains("You extract structured facts") {
                        EXTRACTION_REPLY
                    } else if body.contains("You file one email conversation") {
                        FILING_REPLY
                    } else if body.contains("You are AnyMatter") {
                        PLAIN_ANSWER
                    } else if body.contains("You are selecting rows from a numbered list.") {
                        SELECTION_REPLY
                    } else if body.contains("You verify one row against a criterion.") {
                        ONELINER_REPLY
                    } else {
                        panic!(
                            "fake swiftlm: completion request matched no discriminator (len={}): \
                              tried 'You extract typed facts from one email message', 'You extract structured facts', 'You convert a question', \
                              'You file one email conversation', 'You are AnyMatter', \
                              'You are selecting rows from a numbered list.', \
                              'You verify one row against a criterion.'",
                            body.len()
                        );
                    };
                    json!({
                        "choices": [{
                            "message": {"role": "assistant", "content": content},
                            "finish_reason": "stop"
                        }]
                    })
                    .to_string()
                }
            };
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            );
            let _ = stream.write_all(http.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}
