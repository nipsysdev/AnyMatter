//! SwiftLM child-process lifecycle: process-group kill.

use std::thread;
use std::time::{Duration, Instant};

pub(super) const KILL_GRACE: Duration = Duration::from_secs(2);

/// Kill an entire process group (pgid == pid, the spawn contract): SIGTERM,
/// grace window, then SIGKILL. `killpg(pid, 0)` is the existence probe
/// (signal 0 = no delivery) — ESRCH means every member is gone. Reaping is
/// the caller's concern: a spawned child goes through `Child::wait`; a pid
/// that is not our child was reparented to launchd, which reaps it.
#[cfg(unix)]
pub(crate) fn kill_group(pid: i32) {
    let gone = || unsafe { libc::killpg(pid, 0) != 0 };
    unsafe {
        libc::killpg(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline && !gone() {
        thread::sleep(Duration::from_millis(50));
    }
    if !gone() {
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline && !gone() {
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_group(_pid: i32) {}
