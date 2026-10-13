//! Live owned-run invocations. The app owns the engine process end to
//! end: the child leads its own process group, runs to completion
//! without anyone reading its streams (stdout is a null sink so a
//! verbose engine can never fill a pipe), and one final outcome — exit
//! code, user-stop flag, bounded stderr tail — is delivered through a
//! single callback when the child exits. Kept free of Tauri types so
//! lifecycle tests drive it with a plain channel.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;

/// How much of the engine's human stderr to keep for failure display.
const STDERR_TAIL_LIMIT: usize = 64 * 1024;

/// How long the watcher waits for the stderr drain to finish after
/// the child exits, so a crash reason reaches the tail — but a
/// descendant holding the pipe open (an adopted sidecar inherits it)
/// must not stall the outcome forever.
const STDERR_DRAIN: Duration = Duration::from_secs(2);

/// The end-of-run report for a GUI-spawned engine: exit code (None
/// when the child was signalled), whether a user stop caused it, the
/// bounded tail of the engine's human stderr, and the group the run
/// led (the handle the stop and sweep paths share).
#[derive(Debug, Clone, Serialize)]
pub struct RunOutcome {
    pub exit: Option<i32>,
    pub stopped_by_user: bool,
    pub stderr_tail: String,
    pub pgid: i32,
}

fn kill_group(pgid: i32, sig: i32) {
    // Best effort: ESRCH just means the group is already gone.
    unsafe {
        libc::kill(-pgid, sig);
    }
}

fn group_alive(pgid: i32) -> bool {
    unsafe { libc::kill(-pgid, 0) == 0 }
}

/// Terminate a process group led by `pid` — the caller has verified
/// `getpgid(pid) == pid`, so the group is the target's own and never
/// a terminal's. SIGTERM first, SIGKILL after `grace`; `on_dead` runs
/// once the group is gone, or after a short final bound so the
/// caller's cleanup can never hang.
pub fn stop_group(pid: i32, grace: Duration, on_dead: impl FnOnce() + Send + 'static) {
    kill_group(pid, libc::SIGTERM);
    thread::spawn(move || {
        let term_deadline = std::time::Instant::now() + grace;
        while group_alive(pid) && std::time::Instant::now() < term_deadline {
            thread::sleep(Duration::from_millis(20));
        }
        if group_alive(pid) {
            kill_group(pid, libc::SIGKILL);
            let kill_deadline = std::time::Instant::now() + Duration::from_secs(2);
            while group_alive(pid) && std::time::Instant::now() < kill_deadline {
                thread::sleep(Duration::from_millis(20));
            }
        }
        on_dead();
    });
}

/// A live engine invocation: cheap to clone (all state is shared); it
/// survives until the child is reaped and `is_finished` flips exactly
/// once, after the outcome callback.
#[derive(Clone)]
pub struct RunHandle {
    child: Arc<Mutex<Option<Child>>>,
    pub pgid: i32,
    stopped_by_user: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
}

impl RunHandle {
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Stop the run: the whole process group gets SIGTERM, then
    /// SIGKILL once `grace` elapses without the child exiting.
    pub fn stop(&self, grace: Duration) {
        self.stopped_by_user.store(true, Ordering::SeqCst);
        kill_group(self.pgid, libc::SIGTERM);
        let pgid = self.pgid;
        let finished = Arc::clone(&self.finished);
        thread::spawn(move || {
            thread::sleep(grace);
            if !finished.load(Ordering::SeqCst) {
                kill_group(pgid, libc::SIGKILL);
            }
        });
    }

    /// Synchronous last-resort teardown for app exit: SIGKILL the
    /// group without waiting — the process is about to die anyway.
    pub fn kill_now(&self) {
        self.stopped_by_user.store(true, Ordering::SeqCst);
        kill_group(self.pgid, libc::SIGKILL);
    }
}

#[cfg(test)]
impl RunHandle {
    /// A handle with no child, for state-machine tests: stop() only
    /// signals a nonexistent group and flips the flag.
    pub fn for_tests(pgid: i32) -> Self {
        Self {
            child: Arc::new(Mutex::new(None)),
            pgid,
            stopped_by_user: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            stderr_tail: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn was_stopped_by_user(&self) -> bool {
        self.stopped_by_user.load(Ordering::SeqCst)
    }
}

/// Spawn the engine in its own process group and deliver exactly one
/// `RunOutcome` through `on_finished` when the child exits.
pub fn spawn_run<F>(
    bin: &Path,
    cwd: &Path,
    args: &[&str],
    on_finished: F,
) -> std::io::Result<RunHandle>
where
    F: FnOnce(RunOutcome) + Send + 'static,
{
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let pgid = child.id() as i32;
    let stderr = child.stderr.take().expect("stderr was requested piped");

    let handle = RunHandle {
        child: Arc::new(Mutex::new(Some(child))),
        pgid,
        stopped_by_user: Arc::new(AtomicBool::new(false)),
        finished: Arc::new(AtomicBool::new(false)),
        stderr_tail: Arc::new(Mutex::new(Vec::new())),
    };

    let stderr_tail = Arc::clone(&handle.stderr_tail);
    let stderr_done = Arc::new(AtomicBool::new(false));
    let drain_done = Arc::clone(&stderr_done);
    thread::spawn(move || {
        use std::io::Read;
        let mut reader = std::io::BufReader::new(stderr);
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => extend_tail(&stderr_tail, &chunk[..read]),
            }
        }
        drain_done.store(true, Ordering::SeqCst);
    });

    let child_slot = Arc::clone(&handle.child);
    let stopped_by_user = Arc::clone(&handle.stopped_by_user);
    let finished = Arc::clone(&handle.finished);
    let stderr_tail = Arc::clone(&handle.stderr_tail);
    thread::spawn(move || {
        let exit = child_slot
            .lock()
            .expect("child slot lock")
            .take()
            .and_then(|mut child| child.wait().ok().and_then(|status| status.code()));
        let drain_deadline = std::time::Instant::now() + STDERR_DRAIN;
        while !stderr_done.load(Ordering::SeqCst) && std::time::Instant::now() < drain_deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let tail = {
            let buffer = stderr_tail.lock().expect("stderr tail lock");
            String::from_utf8_lossy(&buffer).into_owned()
        };
        on_finished(RunOutcome {
            exit,
            stopped_by_user: stopped_by_user.load(Ordering::SeqCst),
            stderr_tail: tail,
            pgid,
        });
        finished.store(true, Ordering::SeqCst);
    });

    Ok(handle)
}

/// Keep only the trailing window of stderr so a runaway child cannot
/// grow the buffer without bound.
fn extend_tail(tail: &Mutex<Vec<u8>>, chunk: &[u8]) {
    let mut buffer = tail.lock().expect("stderr tail lock");
    buffer.extend_from_slice(chunk);
    if buffer.len() > STDERR_TAIL_LIMIT {
        let excess = buffer.len() - STDERR_TAIL_LIMIT;
        buffer.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stderr_tail_stays_bounded() {
        let tail = Mutex::new(Vec::new());
        let chunk = vec![b'x'; 1024];
        for _ in 0..(STDERR_TAIL_LIMIT / 1024 + 2) {
            extend_tail(&tail, &chunk);
        }
        let buffer = tail.lock().expect("stderr tail lock");
        assert_eq!(buffer.len(), STDERR_TAIL_LIMIT);
        assert!(buffer.iter().all(|byte| *byte == b'x'));
    }
}
