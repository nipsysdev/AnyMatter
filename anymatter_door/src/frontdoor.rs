//! Front-door acquisition of the shared sidecar: take a session claim, then
//! adopt the healthy instance already answering on the well-known port, or
//! spawn the sidecar under a watchdog whose stdin lifeline ties teardown to
//! the claims flock.

use std::fs::File;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::health::{probe_healthy, read_model_id};
use super::lifecycle::kill_group;
use super::runtime::{FrontDoor, CLAIMS_LOCK, SPAWN_LOCK};

const CONNECT_PROBE: Duration = Duration::from_secs(1);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(300);
const HEALTH_POLL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontDoorError {
    PortOccupied,
    SpawnFailed,
    Unhealthy,
    ModelMismatchInUse,
}

impl FrontDoorError {
    pub fn as_str(&self) -> &'static str {
        match self {
            FrontDoorError::PortOccupied => "front-door port is occupied by a non-sidecar listener",
            FrontDoorError::SpawnFailed => "front-door sidecar failed to spawn",
            FrontDoorError::Unhealthy => "front-door sidecar never became healthy",
            FrontDoorError::ModelMismatchInUse => "front-door port serves a different model",
        }
    }
}

/// RAII shared hold on the claims lock for one consumer session. The kernel
/// releases it on the holder's death — the guarantee the watchdog's idle
/// reaper trusts. A claim whose file cannot be opened degrades to absent:
/// the watchdog reads an unopenable claims file as Unverifiable, never
/// Free, so a degraded claim cannot cause a wrongful reap.
pub struct ClaimGuard {
    file: Option<File>,
}

impl ClaimGuard {
    pub fn acquire(door: &FrontDoor) -> Self {
        let Some(file) = open_lock(door, CLAIMS_LOCK) else {
            return Self { file: None };
        };
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) } == 0;
        Self {
            file: held.then_some(file),
        }
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// Exclusive hold on the spawn lock around probe → spawn → health-confirm so
/// concurrent cold starts produce exactly one sidecar instance.
struct SpawnGuard {
    file: Option<File>,
}

impl SpawnGuard {
    fn acquire(door: &FrontDoor) -> Self {
        let Some(file) = open_lock(door, SPAWN_LOCK) else {
            return Self { file: None };
        };
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0;
        Self {
            file: held.then_some(file),
        }
    }
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// Never unlink lock files: a re-created inode hands later openers
/// independent flocks and defeats liveness detection. `OpenOptions`
/// creates files, never directories — without this mkdir a missing
/// state dir degrades every lock to a silent no-op and the idle
/// reaper treats the sidecar as unverifiable (kept alive forever).
fn open_lock(door: &FrontDoor, name: &str) -> Option<File> {
    let _ = std::fs::create_dir_all(&door.state_dir);
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(door.lock_path(name))
        .ok()
}

pub struct AcquiredEndpoint {
    pub base_url: String,
    pub model_id: String,
    pub claim: ClaimGuard,
    /// Write end of the watchdog's stdin pipe. Held for the session; closing
    /// it (drop or crash) is the EOF the watchdog acts on.
    pub lifeline: Option<OwnedFd>,
    pub child: Option<Child>,
    pub spawned: bool,
}

impl AcquiredEndpoint {
    /// Deliberate hand-off: tell the watchdog we are done ('R', then EOF).
    /// Teardown still waits for every other claim to clear.
    pub fn release(&mut self) {
        if let Some(fd) = self.lifeline.take() {
            let mut pipe_end = File::from(fd);
            let _ = pipe_end.write_all(b"R");
        }
    }
}

impl Drop for AcquiredEndpoint {
    fn drop(&mut self) {
        self.lifeline.take(); // close → EOF → the watchdog reclaims the group
    }
}

enum PortState {
    Free,
    Occupied,
    Healthy(String),
}

/// Distinguish "nothing listening" (spawn) from "occupied by something that
/// is not our healthy sidecar" (refuse): a TCP pre-check classifies the port
/// before the /health probe, so a garbage listener is never mistaken for a
/// free port.
fn probe_port(door: &FrontDoor) -> PortState {
    let addr = SocketAddr::from(([127, 0, 0, 1], door.port));
    if TcpStream::connect_timeout(&addr, CONNECT_PROBE).is_err() {
        return PortState::Free;
    }
    let base = door.base_url();
    if probe_healthy(&base, "") {
        PortState::Healthy(read_model_id(&base).unwrap_or_default())
    } else {
        PortState::Occupied
    }
}

pub fn acquire(
    door: &FrontDoor,
    sidecar_bin: &Path,
    model: &str,
    watchdog_bin: Option<&Path>,
) -> Result<AcquiredEndpoint, FrontDoorError> {
    let claim = ClaimGuard::acquire(door);
    let _spawn = SpawnGuard::acquire(door);

    match probe_port(door) {
        PortState::Healthy(observed) if observed == model => Ok(AcquiredEndpoint {
            base_url: door.base_url(),
            model_id: observed,
            claim,
            lifeline: None,
            child: None,
            spawned: false,
        }),
        // Displacing a foreign-model server lands with the resolver wiring.
        PortState::Healthy(_) => Err(FrontDoorError::ModelMismatchInUse),
        PortState::Occupied => Err(FrontDoorError::PortOccupied),
        PortState::Free => spawn_and_arm(door, sidecar_bin, model, claim, watchdog_bin),
    }
}

fn spawn_and_arm(
    door: &FrontDoor,
    sidecar_bin: &Path,
    model: &str,
    claim: ClaimGuard,
    watchdog_bin: Option<&Path>,
) -> Result<AcquiredEndpoint, FrontDoorError> {
    let mut child = match spawn_sidecar(door, sidecar_bin, model) {
        Ok(child) => child,
        Err(_) => return Err(FrontDoorError::SpawnFailed),
    };

    let mut pipe_fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return Err(teardown(&mut child, FrontDoorError::SpawnFailed));
    }
    // FD_CLOEXEC on both ends: the watchdog still receives the read end
    // as fd 0 (Stdio's dup2 ignores the flag on the source fd), but no
    // child — the watchdog included — can inherit the lifeline write end
    // and pin the pipe open past the owner's death.
    for fd in pipe_fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let lifeline = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };
    let read_end = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
    // The microsecond window between sidecar spawn and an armed watchdog is
    // accepted: a healthy leftover on the door port is spared by the sweep
    // and adopted by the next consumer.
    let mut wd = watchdog_command(watchdog_bin);
    wd.arg("--pgid")
        .arg(child.id().to_string())
        .arg("--claims")
        .arg(door.lock_path(CLAIMS_LOCK))
        .stdin(Stdio::from(read_end))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Test seam: shrink the watchdog's idle/poll cadence for interrupt
    // tests; production runs keep the binary's 300s/15s defaults.
    if let Some(secs) = env_secs("ANYMATTER_DOOR_WATCHDOG_IDLE_SECS") {
        wd.arg("--idle-secs").arg(secs.to_string());
    }
    if let Some(secs) = env_secs("ANYMATTER_DOOR_WATCHDOG_POLL_SECS") {
        wd.arg("--poll-secs").arg(secs.to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // The watchdog must never sit in a consumer's process group: a
        // terminal Ctrl-C SIGINTs the whole foreground group and would
        // take the reaper down with the run, leaving the
        // group-isolated sidecar alive with nobody left to collect it.
        // Its own group keeps the reaper alive past the interrupt.
        wd.process_group(0);
    }
    if wd.spawn().is_err() {
        // The failed Command (holding the read end) and the lifeline both
        // drop on return, so the pipe never dangles open.
        return Err(teardown(&mut child, FrontDoorError::SpawnFailed));
    }
    // The watchdog must outlive this endpoint, so its Child handle is
    // dropped un-reaped (a zombie row holds no GPU memory or port).
    let mut lifeline = Some(lifeline);

    let base = door.base_url();
    let deadline = Instant::now() + HEALTH_TIMEOUT;
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            // EOF first so the watchdog wakes and exits once the group dies.
            drop(lifeline.take());
            return Err(teardown(&mut child, FrontDoorError::SpawnFailed));
        }
        if probe_healthy(&base, model) {
            let model_id = read_model_id(&base).unwrap_or_else(|| model.to_string());
            return Ok(AcquiredEndpoint {
                base_url: base,
                model_id,
                claim,
                lifeline,
                child: Some(child),
                spawned: true,
            });
        }
        if Instant::now() >= deadline {
            drop(lifeline.take());
            return Err(teardown(&mut child, FrontDoorError::Unhealthy));
        }
        thread::sleep(HEALTH_POLL);
    }
}

fn spawn_sidecar(door: &FrontDoor, sidecar_bin: &Path, model: &str) -> std::io::Result<Child> {
    // Log-open failure degrades to /dev/null: spawn must not fail over logging.
    let (out, err) = match File::create(door.state_dir.join("sidecar.log")) {
        Ok(f) => {
            let e = f
                .try_clone()
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null());
            (Stdio::from(f), e)
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let mut cmd = Command::new(sidecar_bin);
    cmd.arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(door.port.to_string())
        .arg("--model")
        .arg(model)
        .arg("--ctx-size")
        .arg("8192")
        .arg("--mem-limit")
        .arg("6144")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    // SwiftLM locates mlx.metallib via CWD; the metallib ships beside the binary.
    if let Some(dir) = sidecar_bin.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // pgid == child pid is both the watchdog's and kill_group's contract.
        cmd.process_group(0);
    }
    cmd.spawn()
}

/// Positive finite seconds from an env var, bounded to a range the
/// watchdog's Duration conversion can always hold; anything else
/// (unset, empty, non-numeric, out of range) means "keep the default".
/// Test-only by construction: release builds ignore the seam entirely.
#[cfg(debug_assertions)]
fn env_secs(name: &str) -> Option<f64> {
    std::env::var(name).ok().and_then(|value| {
        let secs: f64 = value.trim().parse().ok()?;
        (0.01..=86_400.0).contains(&secs).then_some(secs)
    })
}

#[cfg(not(debug_assertions))]
fn env_secs(_name: &str) -> Option<f64> {
    None
}

/// The watchdog binary ships beside the running executable (cargo target
/// dir in dev, app bundle in prod); fall back to a PATH lookup. An explicit
/// `watchdog_bin` overrides both.
fn watchdog_command(watchdog_bin: Option<&Path>) -> Command {
    if let Some(bin) = watchdog_bin {
        return Command::new(bin);
    }
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("sidecar-watchdog")));
    match sibling {
        Some(path) if path.exists() => Command::new(path),
        _ => Command::new("sidecar-watchdog"),
    }
}

/// Kill the just-spawned group and reap it; the error names the original
/// failure, not the cleanup.
fn teardown(child: &mut Child, error: FrontDoorError) -> FrontDoorError {
    kill_group(child.id() as i32);
    let _ = child.wait();
    error
}

// The live spawn→watchdog→healthy path needs a real executable (exec is
// machine-blocked today); the wiring tests cover it once runnable.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{spawn_fake_server, HEALTH_OK_TEST_MODEL, TEST_MODEL};
    use std::io::Read;
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_door(tag: &str) -> (FrontDoor, PathBuf) {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "anymatter-frontdoor-{tag}-{}-{n}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            FrontDoor {
                port: 0,
                state_dir: dir.clone(),
            },
            dir,
        )
    }

    /// True when an exclusive, non-blocking flock on `path` can be taken —
    /// the outside-world view of "is the lock held".
    fn try_exclusive(path: &Path) -> bool {
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
        else {
            return true;
        };
        let ok = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if ok {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
        ok
    }

    #[test]
    fn claim_guard_blocks_exclusive_while_held() {
        let (door, dir) = temp_door("claim-hold");
        let claims = door.lock_path(CLAIMS_LOCK);
        let guard = ClaimGuard::acquire(&door);
        assert!(claims.exists(), "claim file created");
        assert!(
            !try_exclusive(&claims),
            "a live claim blocks an exclusive take"
        );
        drop(guard);
        assert!(
            try_exclusive(&claims),
            "claims are free after the guard drops"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claim_guards_are_shared_across_consumers() {
        let (door, dir) = temp_door("claim-shared");
        let claims = door.lock_path(CLAIMS_LOCK);
        let first = ClaimGuard::acquire(&door);
        let second = ClaimGuard::acquire(&door);
        assert!(
            !try_exclusive(&claims),
            "two shared claims still block exclusive"
        );
        drop(first);
        assert!(
            !try_exclusive(&claims),
            "one live claim still blocks exclusive"
        );
        drop(second);
        assert!(try_exclusive(&claims));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn spawn_guard_blocks_a_second_cold_start_until_released() {
        let (door, dir) = temp_door("spawn-block");
        let first = SpawnGuard::acquire(&door);
        let blocked = door.clone();
        let (acquired_tx, acquired_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        thread::spawn(move || {
            let _second = SpawnGuard::acquire(&blocked);
            acquired_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        assert!(
            acquired_rx
                .recv_timeout(Duration::from_millis(150))
                .is_err(),
            "the second spawn guard must still be blocked"
        );
        drop(first);
        acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the second spawn guard unblocks after release");
        release_tx.send(()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn adopt_returns_spawned_false_and_holds_claim() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let (_, dir) = temp_door("adopt");
        let door = FrontDoor {
            port,
            state_dir: dir.clone(),
        };
        let ep = acquire(&door, Path::new("/nonexistent-sidecar"), TEST_MODEL, None)
            .expect("a healthy matching server is adopted");
        assert!(!ep.spawned);
        assert!(ep.child.is_none());
        assert!(ep.lifeline.is_none());
        assert_eq!(ep.base_url, format!("http://127.0.0.1:{port}"));
        assert_eq!(ep.model_id, TEST_MODEL);
        let claims = door.lock_path(CLAIMS_LOCK);
        assert!(
            !try_exclusive(&claims),
            "the adopted endpoint holds its claim while alive"
        );
        drop(ep);
        assert!(try_exclusive(&claims), "claim released with the endpoint");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn healthy_server_with_a_different_model_is_refused() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let (_, dir) = temp_door("mismatch");
        let door = FrontDoor {
            port,
            state_dir: dir.clone(),
        };
        let result = acquire(
            &door,
            Path::new("/nonexistent-sidecar"),
            "other-model",
            None,
        );
        assert!(matches!(result, Err(FrontDoorError::ModelMismatchInUse)));
        assert!(
            try_exclusive(&door.lock_path(CLAIMS_LOCK)),
            "no claim leaks after a refusal"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn occupied_port_with_garbage_health_yields_port_occupied() {
        // Accepts connections but never answers: occupied-but-unusable.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let mut held = Vec::new();
            for conn in listener.incoming() {
                match conn {
                    Ok(stream) => held.push(stream),
                    Err(_) => return,
                }
            }
        });
        let (_, dir) = temp_door("occupied");
        let door = FrontDoor {
            port,
            state_dir: dir.clone(),
        };
        let result = acquire(&door, Path::new("/nonexistent-sidecar"), TEST_MODEL, None);
        assert!(matches!(result, Err(FrontDoorError::PortOccupied)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn free_port_routes_to_the_spawn_side_and_reports_spawn_failure() {
        // Nothing listening (a just-closed ephemeral port) and a sidecar
        // binary that does not exist: the door must route to spawn and
        // surface the failure — no real exec required.
        let free_port = {
            let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            p
        };
        let (_, dir) = temp_door("spawn-route");
        let door = FrontDoor {
            port: free_port,
            state_dir: dir.clone(),
        };
        let result = acquire(&door, &dir.join("no-such-sidecar"), TEST_MODEL, None);
        assert!(matches!(result, Err(FrontDoorError::SpawnFailed)));
        assert!(
            try_exclusive(&door.lock_path(CLAIMS_LOCK)),
            "no claim leaks after a failed spawn"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn pipe() -> (File, OwnedFd) {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        (File::from(read), write)
    }

    fn bare_endpoint(lifeline: OwnedFd) -> AcquiredEndpoint {
        AcquiredEndpoint {
            base_url: String::new(),
            model_id: String::new(),
            claim: ClaimGuard { file: None },
            lifeline: Some(lifeline),
            child: None,
            spawned: false,
        }
    }

    #[test]
    fn release_signals_r_then_eof_on_the_lifeline() {
        let (mut read_end, write_end) = pipe();
        let mut ep = bare_endpoint(write_end);
        ep.release();
        let mut buf = [0u8; 1];
        assert_eq!(
            read_end.read(&mut buf).unwrap(),
            1,
            "release writes one byte"
        );
        assert_eq!(buf[0], b'R');
        assert_eq!(read_end.read(&mut buf).unwrap(), 0, "EOF follows the R");
        drop(ep); // lifeline already gone: drop is a no-op
    }

    #[test]
    fn drop_closes_the_lifeline_without_the_release_byte() {
        let (mut read_end, write_end) = pipe();
        let ep = bare_endpoint(write_end);
        drop(ep);
        let mut buf = [0u8; 1];
        assert_eq!(
            read_end.read(&mut buf).unwrap(),
            0,
            "plain drop is an immediate EOF for the watchdog"
        );
    }
}
