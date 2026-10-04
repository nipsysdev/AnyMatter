//! Terminal-interrupt semantics of the front door. A Ctrl-C SIGINTs
//! the whole foreground process group: the run dies with its spawner,
//! but the group-isolated watchdog must survive the interrupt, reap
//! the sidecar once the idle grace expires, and honor claims that
//! arrive inside that grace window. The real watchdog binary runs
//! against a stand-in sidecar; the livecheck battery covers the same
//! shape against the real sidecar.

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anymatter_door::frontdoor::acquire;
use anymatter_door::runtime::FrontDoor;
use anymatter_door::standin::STANDIN_MODEL;

fn harness_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_door-harness"))
}

fn watchdog_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sidecar-watchdog"))
}

fn watchdog_pattern(state_dir: &Path) -> String {
    format!("sidecar-watchdog.*{}", state_dir.display())
}

/// The stand-in sidecar is a door-harness process serving `--port N`;
/// the spawner's `--door-port N` never matches this pattern.
fn sidecar_pattern(port: u16) -> String {
    format!("door-harness.*--port {port}")
}

fn spawner_pattern(state_dir: &Path) -> String {
    format!("door-harness.*--state-dir {}", state_dir.display())
}

fn matching_processes(pattern: &str) -> usize {
    std::process::Command::new("pgrep")
        .arg("-f")
        .arg(pattern)
        .output()
        .map(|out| {
            if out.status.success() {
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .count()
            } else {
                0
            }
        })
        .unwrap_or(0)
}

fn kill_matching(pattern: &str) {
    let Ok(out) = Command::new("pgrep").arg("-f").arg(pattern).output() else {
        return;
    };
    for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
        if let Ok(pid) = pid.parse::<i32>() {
            if pid != std::process::id() as i32 {
                let _ = Command::new("kill").arg(pid.to_string()).output();
            }
        }
    }
}

struct InterruptCleanup {
    state_dir: PathBuf,
    port: u16,
}

impl Drop for InterruptCleanup {
    fn drop(&mut self) {
        kill_matching(&watchdog_pattern(&self.state_dir));
        kill_matching(&sidecar_pattern(self.port));
        kill_matching(&spawner_pattern(&self.state_dir));
        let _ = std::fs::remove_dir_all(&self.state_dir);
    }
}

fn unused_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn port_serving(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn wait_until_port_frees(port: u16, bound: Duration) -> bool {
    let deadline = Instant::now() + bound;
    loop {
        if !port_serving(port) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The watchdog exits shortly after the sidecar's port frees — its
/// kill ladder (SIGTERM, grace, SIGKILL) finishes first.
fn wait_until_watchdog_exits(state_dir: &Path, bound: Duration) -> bool {
    let pattern = watchdog_pattern(state_dir);
    let deadline = Instant::now() + bound;
    loop {
        if matching_processes(&pattern) == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The harness as a foreground run: its own process group (the way a
/// terminal's foreground job sits in one), a piped stdout that
/// announces READY once the door confirms /health, and stdin held
/// open by this test for the run's lifetime.
fn spawn_foreground_consumer(door: &FrontDoor) -> Child {
    Command::new(harness_bin())
        .arg("--acquire")
        .arg("--door-port")
        .arg(door.port.to_string())
        .arg("--state-dir")
        .arg(&door.state_dir)
        .arg("--sidecar")
        .arg(harness_bin())
        .arg("--watchdog")
        .arg(watchdog_bin())
        .env("ANYMATTER_DOOR_WATCHDOG_IDLE_SECS", "2")
        .env("ANYMATTER_DOOR_WATCHDOG_POLL_SECS", "0.25")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("door-harness spawn")
}

fn wait_ready(child: &mut Child, bound: Duration) {
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    thread::spawn(move || {
        let mut line = String::new();
        let mut reader = BufReader::new(stdout);
        if reader.read_line(&mut line).is_ok() {
            let _ = tx.send(line);
        }
    });
    let line = rx
        .recv_timeout(bound)
        .expect("the door consumer never reached READY");
    assert_eq!(
        line.trim(),
        "READY",
        "unexpected first output from the door consumer"
    );
}

/// The terminal act: SIGINT to the consumer's whole process group,
/// exactly what a Ctrl-C in the owning terminal delivers.
fn terminal_interrupt(child: &mut Child) {
    unsafe { libc::killpg(child.id() as i32, libc::SIGINT) };
    let _ = child.wait();
}

struct Door {
    state_dir: PathBuf,
    port: u16,
}

impl Door {
    fn new(tag: &str) -> (Self, InterruptCleanup) {
        let state_dir = std::env::temp_dir().join(format!(
            "anymatter-frontdoor-interrupt-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&state_dir).unwrap();
        let port = unused_port();
        // A stand-in from an aborted earlier run would hold the port
        // and turn the spawn route into a confusing unhealthy wait.
        kill_matching(&sidecar_pattern(port));
        let cleanup = InterruptCleanup {
            state_dir: state_dir.clone(),
            port,
        };
        (Self { state_dir, port }, cleanup)
    }

    fn front(&self) -> FrontDoor {
        FrontDoor {
            port: self.port,
            state_dir: self.state_dir.clone(),
        }
    }
}

#[test]
fn sigint_to_the_run_reaps_the_sidecar_after_the_idle_grace() {
    let (door, _cleanup) = Door::new("reap");
    let front = door.front();

    let mut consumer = spawn_foreground_consumer(&front);
    wait_ready(&mut consumer, Duration::from_secs(15));
    assert!(port_serving(door.port), "the stand-in sidecar is serving");

    terminal_interrupt(&mut consumer);

    // The sidecar survives the interrupt itself (its own group) — the
    // leak this arrangement must collect — and the surviving watchdog
    // does so once the 2s idle grace expires.
    assert!(
        port_serving(door.port),
        "the sidecar must survive the group SIGINT"
    );
    assert!(
        wait_until_port_frees(door.port, Duration::from_secs(12)),
        "the watchdog never reaped the sidecar after the interrupt"
    );
    assert!(
        wait_until_watchdog_exits(&door.state_dir, Duration::from_secs(5)),
        "the watchdog must exit after collecting the sidecar"
    );
}

#[test]
fn a_claim_inside_the_grace_window_adopts_and_resets_the_reap() {
    let (door, _cleanup) = Door::new("grace");
    let front = door.front();

    let mut consumer = spawn_foreground_consumer(&front);
    wait_ready(&mut consumer, Duration::from_secs(15));

    terminal_interrupt(&mut consumer);

    // A second consumer arrives within the idle grace: adoption holds
    // a claim the surviving watchdog respects, resetting its idle
    // timer so the warm sidecar stays up past the grace it would
    // otherwise have been reaped at...
    let adopted = acquire(&front, &harness_bin(), STANDIN_MODEL, Some(&watchdog_bin()))
        .expect("acquire inside the grace window must adopt the warm instance");
    assert!(!adopted.spawned);
    assert_eq!(adopted.base_url, front.base_url());

    std::thread::sleep(Duration::from_millis(3500));
    assert!(
        port_serving(door.port),
        "a live claim must keep the sidecar warm past the idle grace"
    );

    // ...and once that claim clears, the reap proceeds.
    drop(adopted);
    assert!(
        wait_until_port_frees(door.port, Duration::from_secs(12)),
        "the watchdog never reaped the sidecar after the last claim cleared"
    );
    assert!(
        wait_until_watchdog_exits(&door.state_dir, Duration::from_secs(5)),
        "the watchdog must exit after collecting the sidecar"
    );
}
