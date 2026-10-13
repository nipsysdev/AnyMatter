//! Test double for the eval engine: a plain child process exercising
//! the lifecycle surface the GUI drives (exit codes, stderr, process
//! groups) so lifecycle tests never need the real binary or a model.
//! Modes:
//!
//!   emit N        — N stdout lines, exit 0
//!   fail          — human error on stderr, nothing on stdout, exit 1
//!   echo <json>   — prints the payload on stdout, exit 0
//!   tree <path>   — spawns a sleeping child, writes its pid to the
//!                   file at <path>, emits progress forever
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
    // "own-group" prefixes any mode: the fake adopts a fresh process
    // group (the shape spawn_run gives the real engine) before
    // running the requested mode.
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_default();
    let (own_group, mode) = if first == "own-group" {
        (true, args.next().unwrap_or_default())
    } else {
        (false, first)
    };
    let rest: Vec<String> = args.collect();
    if own_group {
        // SAFETY: moves this process into a fresh process group it
        // leads; no other group is touched.
        unsafe { libc::setpgid(0, 0) };
    }
    let arg1 = || rest.first().cloned().unwrap_or_default();
    match mode.as_str() {
        "emit" => {
            let count: usize = arg1().parse().unwrap_or(1);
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
            let payload = arg1();
            emit(&payload);
        }
        "tree" => {
            // The child sits in the same process group (default fork
            // behavior), so only a group kill reaches it. Its pid
            // goes to a file because the GUI no longer reads stdout.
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
            if let Some(path) = rest.first() {
                let _ = std::fs::write(path, child.id().to_string());
            }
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
