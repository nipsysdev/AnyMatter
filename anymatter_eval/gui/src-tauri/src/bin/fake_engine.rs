//! Test double for the eval engine: speaks the `--json-events` stdout
//! contract (and only it) so lifecycle tests never need the real
//! binary or a model. Modes:
//!
//!   emit N        — N progress lines, a run_end, exit 0
//!   fail          — human error on stderr, nothing on stdout, exit 1
//!   echo <json>   — prints the payload on stdout, exit 0
//!   tree          — spawns a sleeping child, names its pid on the
//!                   first stdout line, emits progress forever
//!   ignore_term   — ignores SIGTERM and emits forever (SIGKILL path)

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

fn emit(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

fn emit_forever() -> ! {
    loop {
        emit(
            "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":0,\"repeats\":3,\
             \"phase\":\"extracting\",\"done\":1,\"total\":149,\"rate_per_sec\":1.0,\
             \"eta_ms\":1000,\"elapsed_ms\":500}",
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    match mode.as_str() {
        "emit" => {
            let count: usize = std::env::args()
                .nth(2)
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            for _ in 0..count {
                emit(
                    "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":0,\"repeats\":3,\
                     \"phase\":\"extracting\",\"done\":1,\"total\":149,\"rate_per_sec\":1.0,\
                     \"eta_ms\":1000,\"elapsed_ms\":500}",
                );
                thread::sleep(Duration::from_millis(10));
            }
            emit(
                "{\"event\":\"run_end\",\"schema_version\":1,\"record_path\":\"/tmp/r.json\",\
                 \"report_path\":\"/tmp/r.report.txt\",\"score\":\"ok\",\"exit\":0}",
            );
        }
        "fail" => {
            eprintln!("error: boom");
            std::process::exit(1);
        }
        "echo" => {
            let payload = std::env::args().nth(2).unwrap_or_default();
            emit(&payload);
        }
        "tree" => {
            // The child sits in the same process group (default fork
            // behavior), so only a group kill reaches it.
            let fake_child = std::env::current_exe()
                .expect("binary path")
                .parent()
                .expect("target dir")
                .join("fake_child");
            let child = Command::new(fake_child)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("fake child spawns");
            emit(&format!("{{\"child_pid\":{}}}", child.id()));
            drop(child);
            emit_forever();
        }
        "ignore_term" => {
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            emit_forever();
        }
        other => {
            eprintln!("error: unknown mode '{other}'");
            std::process::exit(2);
        }
    }
}
