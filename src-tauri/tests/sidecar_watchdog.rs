use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_target() -> (KillOnDrop, u32) {
    let child = Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pgid = child.id();
    (KillOnDrop(child), pgid)
}

fn spawn_watchdog(pgid: u32, extra_args: &[&str], stdin: Stdio) -> KillOnDrop {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sidecar-watchdog"));
    cmd.arg("--pgid")
        .arg(pgid.to_string())
        .args(extra_args)
        .stdin(stdin)
        .stdout(Stdio::null());
    KillOnDrop(cmd.spawn().unwrap())
}

fn pipe_ends() -> (File, File) {
    let mut fds = [0 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // CLOEXEC: children (watchdog, sleep) must not inherit either end —
    // an inherited write end would pin the pipe open past the test's drop.
    for fd in fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

fn finish_within(dog: &mut Child, target: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + bound;
    loop {
        let _ = target.try_wait();
        if let Ok(Some(status)) = dog.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        sleep(Duration::from_millis(25));
    }
}

fn claims_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "sidecar-watchdog-test-{}-{tag}.claims",
        std::process::id()
    ))
}

// Holding the returned File keeps the shared flock; dropping it releases the claim.
fn acquire_claim(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) }, 0);
    file
}

#[test]
fn stdin_eof_without_claims_kills_group_and_exits_zero() {
    let (mut target, pgid) = spawn_target();
    let (read, write) = pipe_ends();
    let mut dog = spawn_watchdog(
        pgid,
        &["--poll-secs", "1", "--grace-secs", "2"],
        Stdio::from(read),
    );

    drop(write);

    let started = Instant::now();
    let status = finish_within(&mut dog.0, &mut target.0, Duration::from_secs(6))
        .expect("watchdog exits within grace+slack");
    assert_eq!(status.code(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(!target.0.wait().unwrap().success());
}

#[test]
fn reclaim_byte_then_eof_kills_group_and_exits_zero() {
    let (mut target, pgid) = spawn_target();
    let (read, mut write) = pipe_ends();
    let mut dog = spawn_watchdog(
        pgid,
        &["--poll-secs", "1", "--grace-secs", "2"],
        Stdio::from(read),
    );

    write.write_all(b"R").unwrap();
    drop(write);

    let started = Instant::now();
    let status = finish_within(&mut dog.0, &mut target.0, Duration::from_secs(6))
        .expect("watchdog exits within grace+slack");
    assert_eq!(status.code(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(!target.0.wait().unwrap().success());
}

#[test]
fn held_flock_keeps_target_alive_until_release() {
    let claims = claims_path("held-flock");
    let (mut target, pgid) = spawn_target();
    let claim = acquire_claim(&claims);
    let (read, write) = pipe_ends();
    let mut dog = spawn_watchdog(
        pgid,
        &[
            "--claims",
            claims.to_str().unwrap(),
            "--idle-secs",
            "1",
            "--poll-secs",
            "1",
            "--grace-secs",
            "2",
        ],
        Stdio::from(read),
    );

    drop(write);

    sleep(Duration::from_secs(3));
    assert!(
        dog.0.try_wait().unwrap().is_none(),
        "watchdog must not exit while a claim is alive"
    );
    assert!(
        target.0.try_wait().unwrap().is_none(),
        "target must stay alive while a claim is alive"
    );

    drop(claim);

    let status = finish_within(&mut dog.0, &mut target.0, Duration::from_secs(6))
        .expect("watchdog kills within idle+poll+grace+slack");
    assert_eq!(status.code(), Some(0));
    assert!(!target.0.wait().unwrap().success());
    let _ = std::fs::remove_file(&claims);
}

#[test]
fn target_death_lets_watchdog_exit_zero() {
    let (mut target, pgid) = spawn_target();
    let (read, write) = pipe_ends();
    let mut dog = spawn_watchdog(
        pgid,
        &["--poll-secs", "1", "--grace-secs", "2"],
        Stdio::from(read),
    );
    let _spawner_open = write;

    let _ = target.0.kill();
    let _ = target.0.wait();

    let started = Instant::now();
    let status = finish_within(&mut dog.0, &mut target.0, Duration::from_secs(4))
        .expect("watchdog exits promptly once the group is gone");
    assert_eq!(status.code(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn seconds_flags_outside_the_safe_range_die_with_usage() {
    let (target, pgid) = spawn_target();
    let out = Command::new(env!("CARGO_BIN_EXE_sidecar-watchdog"))
        .arg("--pgid")
        .arg(pgid.to_string())
        .arg("--idle-secs")
        .arg("90000")
        .output()
        .expect("watchdog spawn");
    drop(target);
    assert_eq!(out.status.code(), Some(2), "usage exit, never a run");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("86400"),
        "the usage line states the accepted range"
    );
}
