//! Compiled stand-in for the sidecar and its watchdog in tests,
//! parsing the same flags the front door passes. With `--pgid` it is
//! the watchdog: drain the lifeline pipe, then kill the watched
//! process group — the real teardown contract. Otherwise it is the
//! sidecar: serve SwiftLM-shaped /health replies until killed,
//! self-exiting after five minutes as a leak guard for a test that
//! died before its cleanup.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

fn value_of(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pgid) = value_of(&args, "--pgid") {
        let pgid: i32 = match pgid.parse() {
            Ok(pgid) => pgid,
            Err(_) => {
                eprintln!("door-standin: --pgid needs a number, got {pgid:?}");
                std::process::exit(2);
            }
        };
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        anymatter_door::lifecycle::kill_group(pgid);
        return;
    }
    let port: u16 = value_of(&args, "--port")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let model = value_of(&args, "--model").unwrap_or_else(|| "standin-model".to_string());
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
