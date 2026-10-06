//! Hardened fake HTTP responder for lib unit tests — the std-only
//! stand-in pattern proven against suite-load stalls. Serves any
//! number of connections, never answers a request it has not fully
//! read, and never lets one stalled client stop the accept loop.
//! Single-shot JSON responses only (`Connection: close`, fixed
//! `Content-Length`) — a streaming/SSE fake needs its own core.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Per-read patience. Wall-clock budget (SO_RCVTIMEO), so it must
/// survive a test thread starved by the parallel suite: a shorter
/// budget can fire mid-request under load, and answering a request
/// that was never fully read closes with unread bytes that RST the
/// client's response read.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A declared Content-Length above this is garbage, not a real test
/// request; allocating it would abort the test process.
const MAX_DECLARED_BODY: usize = 8 << 20;

/// Spawn a responder on an ephemeral loopback port. Every fully-read
/// request is answered with the `(status_line, body)` pair the closure
/// returns; the closure receives the request body. The connection
/// closes after each reply.
pub(crate) fn spawn_responder<F>(respond: F) -> u16
where
    F: Fn(&str) -> (String, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test responder");
    let port = listener.local_addr().expect("responder addr").port();
    let respond = Arc::new(respond);
    std::thread::spawn(move || loop {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        // One thread per connection: a stalled client parks only its
        // own handler, never the accept loop or other clients. A
        // spawn failure drops that one connection instead of killing
        // the accept loop.
        let respond = Arc::clone(&respond);
        let _ = std::thread::Builder::new()
            .spawn(move || handle_connection(stream, respond, READ_TIMEOUT));
    });
    port
}

fn handle_connection<F>(mut stream: std::net::TcpStream, respond: Arc<F>, read_timeout: Duration)
where
    F: Fn(&str) -> (String, String),
{
    let _ = stream.set_read_timeout(Some(read_timeout));
    let Ok(sock) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(sock);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        // Connect-only probe: nothing was asked, so answer nothing.
        return;
    }
    let mut content_length = 0usize;
    let mut truncated = false;
    loop {
        let mut header = String::new();
        match reader.read_line(&mut header) {
            // A timeout or early EOF before the blank line is a
            // truncated request (scheduler starvation under load,
            // not a protocol event): drop the connection rather than
            // answer a request that never fully arrived.
            Ok(0) => {
                truncated = true;
                break;
            }
            Ok(_) if header.trim_end().is_empty() => break,
            Ok(_) => {
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        match value.trim().parse::<usize>() {
                            Ok(n) if n <= MAX_DECLARED_BODY => content_length = n,
                            // An unparseable or oversized declaration is
                            // garbage, not a real request.
                            _ => truncated = true,
                        }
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
        return;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        // A promised body that stalls is the same starvation class;
        // handing a zero-filled buffer to the caller would be worse
        // than closing.
        return;
    }
    let (status_line, response_body) = respond(&String::from_utf8_lossy(&body));
    // The request was fully drained above, so closing after the
    // reply never RSTs unread bytes into the client's read.
    let response = format!(
        "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
        response_body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANNED: &str = r#"{"choices":[]}"#;

    fn ok_canned(_: &str) -> (String, String) {
        ("HTTP/1.1 200 OK".to_string(), CANNED.to_string())
    }

    fn request(port: u16, body: &str) -> String {
        use std::io::{Read as _, Write as _};
        use std::net::TcpStream;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let req = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn serves_sequential_requests_beyond_any_cap() {
        let port = spawn_responder(ok_canned);
        for _ in 0..5 {
            let response = request(port, r#"{"q":1}"#);
            assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
            assert!(response.ends_with(CANNED), "{response}");
        }
    }

    fn assert_served_promptly(port: u16) {
        let started = Instant::now();
        let response = request(port, r#"{"q":1}"#);
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.ends_with(CANNED), "{response}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a later client is served while the stalled one is parked"
        );
    }

    #[test]
    fn stalled_client_does_not_block_later_clients() {
        use std::io::Write as _;
        let port = spawn_responder(ok_canned);
        let mut staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        staller
            .write_all(b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\n")
            .unwrap();
        assert_served_promptly(port);
        drop(staller);
    }

    #[test]
    fn stalled_body_does_not_block_later_clients() {
        use std::io::Write as _;
        let port = spawn_responder(ok_canned);
        let mut staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        staller
            .write_all(
                b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 64\r\n\r\n{\"partial\":",
            )
            .unwrap();
        assert_served_promptly(port);
        drop(staller);
    }

    #[test]
    fn oversized_declared_body_gets_no_answer_and_serving_continues() {
        use std::io::{Read as _, Write as _};
        let port = spawn_responder(ok_canned);
        let mut staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        staller
            .write_all(
                b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 9000000\r\n\r\n",
            )
            .unwrap();
        assert_served_promptly(port);
        let dropped_at = Instant::now();
        let mut leftover = String::new();
        staller.read_to_string(&mut leftover).unwrap();
        assert!(leftover.is_empty(), "the oversized request gets no answer");
        assert!(
            dropped_at.elapsed() < Duration::from_secs(5),
            "the oversized declaration is dropped without waiting for a body"
        );
        drop(staller);
    }

    #[test]
    fn unparseable_declared_body_gets_no_answer_and_serving_continues() {
        use std::io::{Read as _, Write as _};
        let port = spawn_responder(ok_canned);
        let mut staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        staller
            .write_all(
                b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: garbage\r\n\r\n",
            )
            .unwrap();
        assert_served_promptly(port);
        let dropped_at = Instant::now();
        let mut leftover = String::new();
        staller.read_to_string(&mut leftover).unwrap();
        assert!(leftover.is_empty(), "the garbage request gets no answer");
        assert!(
            dropped_at.elapsed() < Duration::from_secs(5),
            "the garbage declaration is dropped without waiting"
        );
        drop(staller);
    }

    #[test]
    fn connect_only_probe_gets_no_answer_and_serving_continues() {
        let port = spawn_responder(ok_canned);
        {
            let probe = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            drop(probe);
        }
        let response = request(port, r#"{"q":1}"#);
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    }
}

#[cfg(test)]
mod ureq_client {
    use super::*;

    /// The core must satisfy the production client stack: a plain
    /// ureq GET (the /health probe shape) round-trips cleanly.
    #[test]
    fn ureq_get_round_trips() {
        let port = spawn_responder(|_| {
            (
                "HTTP/1.1 200 OK".to_string(),
                r#"{"status":"ok","model":"m1"}"#.to_string(),
            )
        });
        let resp = ureq::get(&format!("http://127.0.0.1:{port}/health"))
            .timeout(Duration::from_secs(2))
            .call()
            .expect("probe call ok");
        assert_eq!(resp.status(), 200);
        let doc: serde_json::Value = resp.into_json().expect("probe json ok");
        assert_eq!(doc.get("status").and_then(|s| s.as_str()), Some("ok"));
    }
}
