//! Compiled stand-in for the sidecar and its watchdog in tests,
//! parsing the same flags the front door passes. With `--pgid` it is
//! the watchdog: drain the lifeline pipe, then kill the watched
//! process group — the real teardown contract. Otherwise it is the
//! sidecar: serve SwiftLM-shaped /health replies until killed,
//! self-exiting after five minutes as a leak guard for a test that
//! died before its cleanup.

use anymatter_door::standin::{serve_health, STANDIN_MODEL};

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
    let model = value_of(&args, "--model").unwrap_or_else(|| STANDIN_MODEL.to_string());
    serve_health(port, &model);
}
