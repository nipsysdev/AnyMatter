//! Lifecycle tests against the compiled fake engine: stream delivery,
//! group kill, SIGKILL escalation, and one-shot command capture.
//! CARGO_BIN_EXE_* only exists for integration targets, which is why
//! these live here and not in the unit modules.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anymatter_eval_gui_lib::engine;
use anymatter_eval_gui_lib::runner::{self, RunHandle};

const GRACE: Duration = Duration::from_millis(300);

fn spawn_fake(args: &[&str]) -> (RunHandle, mpsc::Receiver<String>) {
    let (sender, receiver) = mpsc::channel::<String>();
    let handle = runner::spawn_run(&fake_engine_bin(), Path::new("."), args, move |line| {
        let _ = sender.send(line.to_string());
    })
    .expect("fake engine spawns");
    (handle, receiver)
}

fn fake_engine_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_engine"))
}

fn collect_until_terminal(receiver: &mpsc::Receiver<String>) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        let line = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("line arrives before timeout");
        let terminal = line.contains("gui_stream_end");
        lines.push(line);
        if terminal {
            return lines;
        }
    }
}

fn proc_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_until_gone(pids: &[i32]) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|pid| proc_alive(*pid)) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn emit_mode_streams_every_event_then_one_terminal_line() {
    let (_handle, receiver) = spawn_fake(&["emit", "3"]);
    let lines = collect_until_terminal(&receiver);
    assert_eq!(lines.len(), 5, "3 progress + run_end + terminal");
    assert!(lines[0].contains("\"event\":\"progress\""));
    assert!(lines[3].contains("\"event\":\"run_end\""));
    let terminal: serde_json::Value = serde_json::from_str(&lines[4]).unwrap();
    assert_eq!(terminal["event"], "gui_stream_end");
    assert_eq!(terminal["exit"], 0);
    assert_eq!(terminal["stopped_by_user"], false);
}

#[test]
fn stop_kills_the_engine_and_its_spawned_child() {
    let (handle, receiver) = spawn_fake(&["tree"]);
    let first = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("first line names the child pid");
    let child_pid: i32 = serde_json::from_str::<serde_json::Value>(&first).unwrap()["child_pid"]
        .as_i64()
        .unwrap()
        .try_into()
        .unwrap();
    assert!(proc_alive(child_pid), "fake child is running");

    handle.stop(GRACE);
    let lines = collect_until_terminal(&receiver);
    let terminal: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(terminal["stopped_by_user"], true);
    assert!(
        terminal["exit"].is_null(),
        "a signalled child has no exit code"
    );

    wait_until_gone(&[handle.pgid, child_pid]);
    assert!(!proc_alive(handle.pgid), "engine process is gone");
    assert!(
        !proc_alive(child_pid),
        "the group kill reached the engine's own child"
    );
    assert!(handle.is_finished());
}

#[test]
fn stop_escalates_to_sigkill_when_sigterm_is_ignored() {
    let (handle, receiver) = spawn_fake(&["ignore_term"]);
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("first line arrives");

    handle.stop(GRACE);
    let lines = collect_until_terminal(&receiver);
    assert!(handle.is_finished(), "SIGKILL ended the stubborn child");
    let terminal: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(terminal["stopped_by_user"], true);
}

#[test]
fn a_nonzero_exit_reaches_the_terminal_line_with_the_stderr_tail() {
    let (_handle, receiver) = spawn_fake(&["fail"]);
    let lines = collect_until_terminal(&receiver);
    assert_eq!(lines.len(), 1, "no stdout events, just the terminal");
    let terminal: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(terminal["exit"], 1);
    assert!(
        terminal["stderr_tail"].as_str().unwrap().contains("boom"),
        "stderr reaches the consumer"
    );
}

#[test]
fn one_shot_commands_capture_stdout_stderr_and_exit() {
    let ok = engine::run_cmd(
        &fake_engine_bin(),
        &["echo".into(), "{\"answer\":42}".to_string()],
    );
    assert_eq!(ok.exit, Some(0));
    assert_eq!(ok.stdout.trim(), "{\"answer\":42}");

    let failed = engine::run_cmd(&fake_engine_bin(), &["fail".into()]);
    assert_eq!(failed.exit, Some(1));
    assert!(failed.stdout.is_empty());
    assert!(failed.stderr.contains("boom"));
}
