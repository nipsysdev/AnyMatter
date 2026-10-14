//! Integration tests for `scripts/ci/host-gate.sh`: the CI host-busy
//! gate driven as a real subprocess against a seeded temp state dir.
//! A fresh run card or a live engine process parks the gate; stale or
//! future-skewed cards must not.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn gate_script() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../scripts/ci/host-gate.sh"
    ))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn scratch_state_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-host-gate-it-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct StateDirGuard(PathBuf);

impl Drop for StateDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_card(state_dir: &Path, run_id: &str, alive_at_unix_ms: u64) {
    let runs_dir = state_dir.join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let card = serde_json::json!({
        "schema": "anymatter.eval.runcard",
        "v": 1,
        "run_id": run_id,
        "alive_at_unix_ms": alive_at_unix_ms,
    });
    std::fs::write(runs_dir.join(format!("{run_id}.json")), card.to_string()).unwrap();
}

fn gate_command(state_dir: &Path) -> Command {
    let mut cmd = Command::new(gate_script());
    cmd.env("ANYMATTER_MLX_STATE_DIR", state_dir)
        .env("HOST_GATE_ENGINE_PROCESSES", "_host_gate_no_such_proc_")
        .env("HOST_GATE_MIN_FREE_MB", "0");
    cmd
}

/// Hard ceiling for one gate invocation. The park case legitimately
/// sleeps twice at 1s per tick; this catches a pathological hang (e.g.
/// a lost env override falling back to the 60-minute default loop).
const GATE_CAP: Duration = Duration::from_secs(30);

fn run_gate(cmd: &mut Command) -> Output {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn host-gate.sh");
    let deadline = Instant::now() + GATE_CAP;
    loop {
        if child.try_wait().expect("poll host-gate.sh").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "host-gate.sh did not finish within {}s",
            GATE_CAP.as_secs()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    child.wait_with_output().expect("collect host-gate output")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn proceeds_when_host_is_idle() {
    let state_dir = scratch_state_dir("idle");
    let _guard = StateDirGuard(state_dir.clone());
    let mut cmd = gate_command(&state_dir);
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert!(
        output.status.success(),
        "gate should proceed on an idle host\nstdout:\n{stdout}"
    );
}

#[test]
fn rejects_invalid_max_ticks() {
    let state_dir = scratch_state_dir("invalid-max-ticks");
    let _guard = StateDirGuard(state_dir.clone());
    let mut cmd = gate_command(&state_dir);
    cmd.env("HOST_GATE_MAX_TICKS", "abc");
    let output = run_gate(&mut cmd);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(1),
        "gate should reject a non-numeric max tick count\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("must be a positive integer"),
        "rejection should name the invalid setting\nstderr:\n{stderr}"
    );
}

#[test]
fn parks_on_fresh_run_card() {
    let state_dir = scratch_state_dir("fresh-card");
    let _guard = StateDirGuard(state_dir.clone());
    write_card(&state_dir, "gate-test-fresh", now_unix_ms());
    let mut cmd = gate_command(&state_dir);
    cmd.env("HOST_GATE_TICK_SECONDS", "1")
        .env("HOST_GATE_MAX_TICKS", "2");
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "gate should exit red after exhausting its ticks\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("busy"),
        "park output should say the host is busy\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("gate-test-fresh"),
        "park output should name the blocking run card\nstdout:\n{stdout}"
    );
}

#[test]
fn parks_on_engine_process() {
    let _sleeper = ChildGuard(
        Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep"),
    );
    let state_dir = scratch_state_dir("engine-proc");
    let _guard = StateDirGuard(state_dir.clone());
    let mut cmd = gate_command(&state_dir);
    cmd.env("HOST_GATE_ENGINE_PROCESSES", "sleep")
        .env("HOST_GATE_TICK_SECONDS", "1")
        .env("HOST_GATE_MAX_TICKS", "2");
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "gate should exit red on a live engine process\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("engine process"),
        "park output should name the engine-process signal\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("sleep"),
        "park output should name the blocking process\nstdout:\n{stdout}"
    );
}

#[test]
fn parks_on_low_memory() {
    let state_dir = scratch_state_dir("low-mem");
    let _guard = StateDirGuard(state_dir.clone());
    let mut cmd = gate_command(&state_dir);
    cmd.env("HOST_GATE_MIN_FREE_MB", "999999")
        .env("HOST_GATE_TICK_SECONDS", "1")
        .env("HOST_GATE_MAX_TICKS", "2");
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "gate should exit red under the memory floor\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("low disposable memory"),
        "park output should name the memory signal\nstdout:\n{stdout}"
    );
}

#[test]
fn stale_card_proceeds() {
    let state_dir = scratch_state_dir("stale-card");
    let _guard = StateDirGuard(state_dir.clone());
    write_card(&state_dir, "gate-test-stale", now_unix_ms() - 120_000);
    let mut cmd = gate_command(&state_dir);
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert!(
        output.status.success(),
        "a stale run card must not park the gate\nstdout:\n{stdout}"
    );
}

#[test]
fn future_skewed_card_proceeds() {
    let state_dir = scratch_state_dir("future-card");
    let _guard = StateDirGuard(state_dir.clone());
    write_card(&state_dir, "gate-test-future", now_unix_ms() + 120_000);
    let mut cmd = gate_command(&state_dir);
    let output = run_gate(&mut cmd);
    let stdout = stdout_of(&output);
    assert!(
        output.status.success(),
        "a future-skewed run card must not park the gate\nstdout:\n{stdout}"
    );
}
