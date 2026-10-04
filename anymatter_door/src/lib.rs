//! Portable sidecar front door: the claim / adopt-or-spawn acquisition,
//! one-shot health probes, and process-group teardown every consumer of
//! the SwiftLM sidecar shares — with no dependency on the app runtime.

pub mod frontdoor;
pub mod health;
pub mod lifecycle;
pub mod runtime;
pub mod standin;

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    // SwiftLM wire format: /health reports status "ok" (not
    // "healthy") and the loaded model id.
    pub(crate) const TEST_MODEL: &str = "test-model";
    pub(crate) const HEALTH_OK_TEST_MODEL: &str = r#"{"status":"ok","model":"test-model"}"#;
    pub(crate) const HEALTH_STATUS_HEALTHY: &str = r#"{"status":"healthy","model":"test-model"}"#;

    /// Minimal HTTP/1.1 server on an ephemeral loopback port: answers every
    /// request (any method/path) with 200, `application/json`, and
    /// `health_body`, then closes the connection. Serves up to 16 requests
    /// (more than any single test makes); the detached thread exits once the
    /// cap is hit, and `set_read_timeout` keeps a silent client from hanging it.
    pub(crate) fn spawn_fake_server(health_body: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake server");
        let port = listener.local_addr().expect("local addr").port();
        thread::spawn(move || {
            for _ in 0..16 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(sock) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(sock);
                // Drain the request line + headers (through the blank line) so
                // closing never RSTs unread request bytes into the client.
                let mut req_line = String::new();
                loop {
                    req_line.clear();
                    match reader.read_line(&mut req_line) {
                        Ok(0) => break,
                        Ok(_) if req_line.trim_end().is_empty() => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{health_body}",
                    health_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }
}
