//! Lifecycle tests against the compiled fake engine: one-shot outcome
//! delivery for owned runs, group kill, SIGKILL escalation, and
//! one-shot command capture. CARGO_BIN_EXE_* only exists for
//! integration targets, which is why these live here and not in the
//! unit modules.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anymatter_eval_gui_lib::engine;
use anymatter_eval_gui_lib::runner::{self, RunHandle, RunOutcome};

const GRACE: Duration = Duration::from_millis(300);
const SETTLE: Duration = Duration::from_millis(300);

fn fake_engine_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_engine"))
}

fn spawn_fake(args: &[&str]) -> (RunHandle, mpsc::Receiver<RunOutcome>) {
    let (sender, receiver) = mpsc::channel();
    let handle = runner::spawn_run(&fake_engine_bin(), Path::new("."), args, move |outcome| {
        let _ = sender.send(outcome);
    })
    .expect("fake engine spawns");
    (handle, receiver)
}

fn wait_outcome(receiver: &mpsc::Receiver<RunOutcome>) -> RunOutcome {
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("run outcome arrives before timeout")
}

/// The finished flag is stored just after the outcome is delivered;
/// give the watcher a beat rather than asserting on a race.
fn wait_finished(handle: &RunHandle) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !handle.is_finished() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(handle.is_finished());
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
fn a_clean_owned_run_delivers_exactly_one_zero_exit_outcome() {
    let (handle, receiver) = spawn_fake(&["emit", "3"]);
    let outcome = wait_outcome(&receiver);
    assert_eq!(outcome.exit, Some(0));
    assert!(!outcome.stopped_by_user);
    assert!(outcome.stderr_tail.is_empty());
    assert!(
        receiver.recv_timeout(Duration::from_millis(200)).is_err(),
        "exactly one outcome, no per-line stream"
    );
    wait_finished(&handle);
}

#[test]
fn stop_kills_the_engine_and_its_spawned_child() {
    let pid_file = std::env::temp_dir().join(format!(
        "anymatter-eval-gui-child-pid-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let (handle, receiver) = spawn_fake(&["tree", pid_file.to_str().expect("utf8 pid path")]);

    // The fake writes its child's pid once spawned; poll briefly.
    let mut child_pid = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while child_pid.is_none() && std::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            child_pid = text.trim().parse::<i32>().ok();
        }
        thread::sleep(Duration::from_millis(20));
    }
    let child_pid = child_pid.expect("fake child pid file written");
    assert!(proc_alive(child_pid), "fake child is running");

    handle.stop(GRACE);
    let outcome = wait_outcome(&receiver);
    assert!(outcome.stopped_by_user);
    assert!(outcome.exit.is_none(), "a signalled child has no exit code");

    wait_until_gone(&[handle.pgid, child_pid]);
    assert!(!proc_alive(handle.pgid), "engine process is gone");
    assert!(
        !proc_alive(child_pid),
        "the group kill reached the engine's own child"
    );
    wait_finished(&handle);
    let _ = std::fs::remove_file(&pid_file);
}

#[test]
fn stop_escalates_to_sigkill_when_sigterm_is_ignored() {
    let (handle, receiver) = spawn_fake(&["ignore_term"]);
    thread::sleep(SETTLE);

    handle.stop(GRACE);
    let outcome = wait_outcome(&receiver);
    assert!(outcome.stopped_by_user);
    wait_finished(&handle);
}

#[test]
fn a_nonzero_exit_reaches_the_outcome_with_the_stderr_tail() {
    let (_handle, receiver) = spawn_fake(&["fail"]);
    let outcome = wait_outcome(&receiver);
    assert_eq!(outcome.exit, Some(1));
    assert!(!outcome.stopped_by_user);
    assert!(
        outcome.stderr_tail.contains("boom"),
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
