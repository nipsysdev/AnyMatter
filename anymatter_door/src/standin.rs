//! SwiftLM-shaped stand-in health server shared by test harnesses:
//! binds the loopback port the front door probes, answers every
//! request with the stand-in model's health JSON, and self-exits
//! after five minutes as a leak guard for a caller that died before
//! its cleanup.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

pub const STANDIN_MODEL: &str = "standin-model";

/// Serve until the five-minute leak guard fires or the listener dies.
/// A bind failure exits the process the way a failed sidecar spawn
/// would, so the door's health-confirm loop sees an unhealthy child.
pub fn serve_health(port: u16, model: &str) {
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => listener,
        Err(_) => std::process::exit(1),
    };
    let started = Instant::now();
    for stream in listener.incoming() {
        if started.elapsed() > Duration::from_secs(300) {
            return;
        }
        let Ok(mut stream) = stream else { continue };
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
        let body = format!("{{\"status\":\"ok\",\"model\":\"{model}\"}}");
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.flush();
    }
}
