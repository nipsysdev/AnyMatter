//! Live `run --json-events` invocations. The app owns the engine
//! process end to end: the child leads its own process group, stdout
//! JSON lines stream to the consumer one per line, and stop tears the
//! whole group down (SIGTERM, then SIGKILL after a grace period) so
//! engine-spawned helpers never outlive the run. Kept free of Tauri
//! types so lifecycle tests drive it with a plain channel.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;

/// How much of the engine's human stderr to keep for failure display.
const STDERR_TAIL_LIMIT: usize = 64 * 1024;

/// The terminal line appended after the engine exits: a `gui_`-prefixed
/// tag so it can never collide with the engine's event vocabulary.
fn terminal_line(exit: Option<i32>, stopped_by_user: bool, stderr_tail: &str) -> String {
    json!({
        "event": "gui_stream_end",
        "exit": exit,
        "stopped_by_user": stopped_by_user,
        "stderr_tail": stderr_tail,
    })
    .to_string()
}

fn kill_group(pgid: i32, sig: i32) {
    // Best effort: ESRCH just means the group is already gone.
    unsafe {
        libc::kill(-pgid, sig);
    }
}

/// A live engine invocation: cheap to clone (all state is shared); it
/// survives until the child is reaped and `is_finished` flips exactly
/// once, after the terminal line.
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

/// Spawn the engine in its own process group and stream every stdout
/// line to `on_line` as it arrives. When stdout closes the child is
/// reaped and one final terminal line is delivered, so a consumer that
/// reads until `gui_stream_end` sees the complete story.
pub fn spawn_run<F>(bin: &Path, cwd: &Path, args: &[&str], on_line: F) -> std::io::Result<RunHandle>
where
    F: Fn(&str) + Send + 'static,
{
    let mut child = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let pgid = child.id() as i32;
    let stdout = child.stdout.take().expect("stdout was requested piped");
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
        let mut reader = BufReader::new(stderr);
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
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => on_line(&line),
                Err(_) => break,
            }
        }
        let exit = child_slot
            .lock()
            .expect("child slot lock")
            .take()
            .and_then(|mut child| child.wait().ok().and_then(|status| status.code()));
        // Give the stderr drain a moment so the crash reason reaches
        // the tail — but a descendant holding the pipe open (an
        // adopted sidecar inherits it) must not stall the terminal
        // line forever.
        let drain_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !stderr_done.load(Ordering::SeqCst) && std::time::Instant::now() < drain_deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let tail = {
            let buffer = stderr_tail.lock().expect("stderr tail lock");
            String::from_utf8_lossy(&buffer).into_owned()
        };
        on_line(&terminal_line(
            exit,
            stopped_by_user.load(Ordering::SeqCst),
            &tail,
        ));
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
