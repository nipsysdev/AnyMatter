//! Front-door test harness with two roles:
//! - sidecar stand-in: `--port N [--model M]` serves SwiftLM-shaped
//!   /health replies until killed (the same server the door crate's
//!   door-standin runs).
//! - door consumer: `--acquire --door-port N --state-dir DIR --sidecar
//!   BIN [--watchdog BIN] [--model M]` acquires through the front
//!   door, prints READY on stdout once /health is confirmed, then
//!   parks until stdin closes — standing in for a foreground run a
//!   terminal can interrupt.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anymatter_door::runtime::FrontDoor;
use anymatter_door::standin::{serve_health, STANDIN_MODEL};

fn value_of(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--acquire") {
        return acquire_role(&args);
    }
    let port = value_of(&args, "--port")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let model = value_of(&args, "--model").unwrap_or_else(|| STANDIN_MODEL.to_string());
    serve_health(port, &model);
    ExitCode::SUCCESS
}

fn parse_acquire(args: &[String]) -> Result<(u16, String, String, Option<String>), ExitCode> {
    let flag = |name: &str| {
        value_of(args, name).ok_or_else(|| {
            eprintln!("door-harness: --acquire needs {name}");
            ExitCode::from(2)
        })
    };
    let port = flag("--door-port")?
        .parse::<u16>()
        .map_err(|_| ExitCode::from(2))?;
    let state_dir = flag("--state-dir")?;
    let sidecar = flag("--sidecar")?;
    let watchdog = value_of(args, "--watchdog");
    Ok((port, state_dir, sidecar, watchdog))
}

fn acquire_role(args: &[String]) -> ExitCode {
    let (port, state_dir, sidecar, watchdog) = match parse_acquire(args) {
        Ok(parts) => parts,
        Err(code) => return code,
    };
    let model = value_of(args, "--model").unwrap_or_else(|| STANDIN_MODEL.to_string());
    let door = FrontDoor {
        port,
        state_dir: PathBuf::from(state_dir),
    };
    let watchdog_path = watchdog.map(PathBuf::from);
    let mut endpoint = match anymatter_door::frontdoor::acquire(
        &door,
        Path::new(&sidecar),
        &model,
        watchdog_path.as_deref(),
    ) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            eprintln!("door-harness: acquire failed: {}", err.as_str());
            return ExitCode::from(3);
        }
    };
    println!("READY");
    let _ = std::io::stdout().flush();
    // Park like a foreground run: hold the endpoint until stdin (kept
    // open by the caller) closes or a signal takes the process down.
    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    // Graceful-exit path only (a signal never reaches here). Deliberately
    // immediate: kill without the claims census — this harness is the sole
    // consumer in its tests. Reusing --acquire for a multi-consumer
    // scenario needs a claims wait here first.
    endpoint.release();
    if let Some(mut child) = endpoint.child.take() {
        anymatter_door::lifecycle::kill_group(child.id() as i32);
        let _ = child.wait();
    }
    ExitCode::SUCCESS
}
