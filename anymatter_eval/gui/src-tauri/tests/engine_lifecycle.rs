//! Lifecycle tests against the compiled fake engine: one-shot outcome
//! delivery for owned runs, group kill, SIGKILL escalation, and
//! one-shot command capture. CARGO_BIN_EXE_* only exists for
//! integration targets, which is why these live here and not in the
//! unit modules.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anymatter_eval_gui_lib::engine;
use anymatter_eval_gui_lib::runcards;
use anymatter_eval_gui_lib::runner::{self, RunHandle, RunOutcome};
use anymatter_eval_gui_lib::sweep_orphaned_gui_runs;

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

fn parent_pid(pid: i32) -> Option<i32> {
    let info = libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0).ok()?;
    Some(info.pbi_ppid as i32)
}

/// Wait until the kernel has reparented the pid to launchd — a parent
/// that exits leaves a short window where the child still names it.
fn wait_reparented(pid: i32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while parent_pid(pid) != Some(1) {
        assert!(proc_alive(pid), "the fake engine died before reparenting");
        assert!(std::time::Instant::now() < deadline, "never reparented");
        thread::sleep(Duration::from_millis(20));
    }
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

fn unique_temp(tag: &str, ext: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "anymatter-eval-gui-detached-{tag}-{}-{nanos}.{ext}",
        std::process::id()
    ))
}

/// Spawn the fake engine leading its own process group (the shape a
/// GUI spawn has) and return (pid, reaper thread).
fn spawn_detached_fake(args: &[&str]) -> (i32, thread::JoinHandle<()>) {
    let mut fake = Command::new(fake_engine_bin())
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("fake engine spawns");
    let pid = fake.id() as i32;
    let reaper = thread::spawn(move || {
        let _ = fake.wait();
    });
    (pid, reaper)
}

/// Spawn the fake engine in THIS process's group — the shape of a
/// terminal start, where the engine shares the terminal's group.
fn spawn_adopted_fake(args: &[&str]) -> (i32, thread::JoinHandle<()>) {
    let mut fake = Command::new(fake_engine_bin())
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fake engine spawns");
    let pid = fake.id() as i32;
    let reaper = thread::spawn(move || {
        let _ = fake.wait();
    });
    (pid, reaper)
}

/// A process id that is already dead and reaped.
fn spawn_dead_fake() -> i32 {
    let mut fake = Command::new(fake_engine_bin())
        .args(["emit", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fake engine spawns");
    let pid = fake.id() as i32;
    let _ = fake.wait();
    assert!(!proc_alive(pid), "the fake was reaped");
    pid
}

fn wait_card_gone(dir: &Path, run_id: &str) {
    let card = runcards::card_path(dir, run_id);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while card.exists() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!card.exists(), "the swept run's card is cleared");
}

fn read_child_pid(pid_file: &Path) -> i32 {
    let mut child_pid = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while child_pid.is_none() && std::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(pid_file) {
            child_pid = text.trim().parse::<i32>().ok();
        }
        thread::sleep(Duration::from_millis(20));
    }
    child_pid.expect("fake child pid file written")
}

fn write_owned_card(dir: &Path, run_id: &str, owner: &str, pid: i32) {
    let now = runcards::now_ms();
    let card = serde_json::json!({
        "schema": runcards::CARD_SCHEMA,
        "v": runcards::CARD_VERSION,
        "run_id": run_id,
        "scenario": "northlight-machine",
        "owner": owner,
        "pid": pid,
        "started_at_unix_ms": now - 60_000,
        "alive_at_unix_ms": now - 500,
        "repeats": 1,
        "repeat": 1,
        "phase": "extracting",
        "done": 0,
        "total": 149,
        "rate_per_sec": 0.0,
        "eta_ms": null,
        "elapsed_ms": 0,
        "events": [],
    });
    std::fs::create_dir_all(dir).expect("runs dir");
    std::fs::write(runcards::card_path(dir, run_id), card.to_string()).expect("card written");
}

/// Spawn the fake engine via a shell that exits immediately: the
/// engine outlives its spawner and reparents to launchd — the true
/// orphan shape a startup sweep exists for. Returns the engine pid.
fn spawn_reparented_fake(args: &[&str], pid_out: &Path) -> i32 {
    let script = format!(
        "\"{}\" \"$@\" & echo $! > \"{}\"",
        fake_engine_bin().display(),
        pid_out.display()
    );
    let mut shell = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .arg("sh")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("shell spawns");
    let _ = shell.wait();
    let mut pid = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while pid.is_none() && std::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(pid_out) {
            pid = text.trim().parse::<i32>().ok();
        }
        thread::sleep(Duration::from_millis(20));
    }
    let pid = pid.expect("the shell wrote the engine pid");
    wait_reparented(pid);
    pid
}

#[test]
fn a_user_stopped_run_loses_its_card() {
    use anymatter_eval_gui_lib::own_outcome_housekeeping;

    let runs_dir = unique_temp("stop-card", "dir");
    let child_pid_file = unique_temp("stop-child-pid", "txt");
    let (handle, receiver) = spawn_fake(&["tree", child_pid_file.to_str().expect("utf8 pid path")]);
    let child_pid = read_child_pid(&child_pid_file);
    write_owned_card(&runs_dir, "stopped-run", "gui", handle.pgid);

    handle.stop(GRACE);
    let outcome = wait_outcome(&receiver);
    assert!(outcome.stopped_by_user);
    assert_eq!(outcome.pgid, handle.pgid, "the outcome names the group");
    wait_until_gone(&[handle.pgid, child_pid]);

    // The engine died signalled — it cannot run its own finish(); the
    // housekeeping takes the card the sweep takes an orphan's.
    own_outcome_housekeeping(&runs_dir, &outcome);
    assert!(
        !runcards::card_path(&runs_dir, "stopped-run").exists(),
        "a user-stopped run's card is deleted"
    );

    let _ = std::fs::remove_file(&child_pid_file);
    let _ = std::fs::remove_dir_all(&runs_dir);
}

#[test]
fn a_startup_sweep_kills_an_orphaned_gui_run_group() {
    let runs_dir = unique_temp("sweep-kills", "dir");
    let child_pid_file = unique_temp("child-pid", "txt");
    let pid_out = unique_temp("engine-pid", "txt");
    let fake_pid = spawn_reparented_fake(
        &[
            "own-group",
            "tree",
            child_pid_file.to_str().expect("utf8 pid path"),
        ],
        &pid_out,
    );
    let child_pid = read_child_pid(&child_pid_file);
    assert_eq!(
        unsafe { libc::getpgid(fake_pid) },
        fake_pid,
        "the own-group fake leads its group, as a GUI spawn does"
    );
    assert!(proc_alive(fake_pid), "fake engine is running");
    assert!(proc_alive(child_pid), "fake child is running");

    write_owned_card(&runs_dir, "orphan-run", "gui", fake_pid);

    sweep_orphaned_gui_runs(&runs_dir, runcards::now_ms());

    wait_until_gone(&[fake_pid, child_pid]);
    assert!(!proc_alive(fake_pid), "the orphaned engine is gone");
    assert!(
        !proc_alive(child_pid),
        "the group kill reached the engine's own child"
    );
    wait_card_gone(&runs_dir, "orphan-run");

    let _ = std::fs::remove_file(&child_pid_file);
    let _ = std::fs::remove_file(&pid_out);
    let _ = std::fs::remove_dir_all(&runs_dir);
}

/// A gui-owned engine whose spawner is STILL ALIVE belongs to another
/// app instance: the sweep must leave it running and keep its card.
#[test]
fn a_startup_sweep_spares_an_engine_whose_parent_is_alive() {
    let runs_dir = unique_temp("sweep-spare-live-parent", "dir");
    let child_pid_file = unique_temp("live-parent-child-pid", "txt");
    // spawn_detached_fake's spawner is THIS test process — alive.
    let (fake_pid, reaper) =
        spawn_detached_fake(&["tree", child_pid_file.to_str().expect("utf8 pid path")]);
    let child_pid = read_child_pid(&child_pid_file);
    assert_eq!(
        parent_pid(fake_pid),
        Some(std::process::id() as i32),
        "the fake's parent is this live test process"
    );
    write_owned_card(&runs_dir, "another-apps-run", "gui", fake_pid);

    sweep_orphaned_gui_runs(&runs_dir, runcards::now_ms());

    thread::sleep(Duration::from_millis(500));
    assert!(
        proc_alive(fake_pid),
        "an engine with a live parent is another app's run, not an orphan"
    );
    assert!(proc_alive(child_pid), "its child is untouched");
    assert!(
        runcards::card_path(&runs_dir, "another-apps-run").exists(),
        "the live run keeps its card"
    );

    unsafe {
        libc::kill(-fake_pid, libc::SIGKILL);
    }
    wait_until_gone(&[fake_pid, child_pid]);
    reaper.join().expect("reaper");
    let _ = std::fs::remove_file(&child_pid_file);
    let _ = std::fs::remove_dir_all(&runs_dir);
}

#[test]
fn a_startup_sweep_never_touches_terminal_or_foreign_groups() {
    let runs_dir = unique_temp("sweep-spare", "dir");

    // A terminal-owned card whose engine leads its own group: the
    // owner gate alone must spare it.
    let terminal_pid_file = unique_temp("terminal-child-pid", "txt");
    let (terminal_pid, terminal_reaper) =
        spawn_detached_fake(&["tree", terminal_pid_file.to_str().expect("utf8 pid path")]);
    let terminal_child = read_child_pid(&terminal_pid_file);
    write_owned_card(&runs_dir, "terminal-run", "terminal", terminal_pid);

    // A gui-owned card whose pid shares this process's group instead
    // of leading its own: the group-leader gate must spare it, and a
    // group kill here would take down the test runner itself.
    let adopted_pid_file = unique_temp("adopted-child-pid", "txt");
    let (adopted_pid, adopted_reaper) =
        spawn_adopted_fake(&["tree", adopted_pid_file.to_str().expect("utf8 pid path")]);
    let adopted_child = read_child_pid(&adopted_pid_file);
    assert_ne!(
        unsafe { libc::getpgid(adopted_pid) },
        adopted_pid,
        "the adopted fake shares a foreign group"
    );
    write_owned_card(&runs_dir, "shared-group-run", "gui", adopted_pid);

    sweep_orphaned_gui_runs(&runs_dir, runcards::now_ms());

    thread::sleep(Duration::from_millis(500));
    assert!(proc_alive(terminal_pid), "the terminal run is untouched");
    assert!(proc_alive(terminal_child), "its child is untouched");
    assert!(proc_alive(adopted_pid), "the shared-group run is untouched");
    assert!(proc_alive(adopted_child), "its child is untouched");
    assert!(
        runcards::card_path(&runs_dir, "terminal-run").exists(),
        "the terminal-owned card is left to the staleness rules"
    );
    assert!(
        runcards::card_path(&runs_dir, "shared-group-run").exists(),
        "the shared-group card is left to the staleness rules"
    );

    // Cleanup: tear down the untouched trees ourselves.
    unsafe {
        libc::kill(-terminal_pid, libc::SIGKILL);
    }
    unsafe {
        libc::kill(adopted_pid, libc::SIGKILL);
        libc::kill(adopted_child, libc::SIGKILL);
    }
    wait_until_gone(&[terminal_pid, terminal_child, adopted_pid, adopted_child]);
    terminal_reaper.join().expect("terminal reaper");
    adopted_reaper.join().expect("adopted reaper");
    let _ = std::fs::remove_file(&terminal_pid_file);
    let _ = std::fs::remove_file(&adopted_pid_file);
    let _ = std::fs::remove_dir_all(&runs_dir);
}

#[test]
fn a_startup_sweep_leaves_a_card_whose_process_group_is_gone() {
    let runs_dir = unique_temp("sweep-dead", "dir");
    let dead_pid = spawn_dead_fake();
    write_owned_card(&runs_dir, "dead-run", "gui", dead_pid);

    sweep_orphaned_gui_runs(&runs_dir, runcards::now_ms());

    assert!(
        runcards::card_path(&runs_dir, "dead-run").exists(),
        "a dead run's card is a staleness-rule matter, not a kill"
    );
    let _ = std::fs::remove_dir_all(&runs_dir);
}
