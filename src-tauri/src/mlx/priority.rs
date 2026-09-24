//! Cross-process ask priority over the front door's ask lock: one
//! exclusive flock marks "an ask's model calls are in flight"; the
//! extraction loops in ingest and the headless drain poll it and skip
//! their ticks until it clears.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use super::runtime::{FrontDoor, ASK_LOCK};

/// RAII hold on the ask lock for one ask's model calls: blocks until
/// exclusively held on construction, releases on drop. A lock file
/// that cannot be created or flocked degrades to a no-op guard — an
/// ask never fails over coordination.
pub(crate) struct AskPriorityGuard {
    file: Option<File>,
}

impl AskPriorityGuard {
    pub(crate) fn acquire(door: &FrontDoor) -> Self {
        let Some(file) = open_ask_lock(door) else {
            return Self { file: None };
        };
        // Blocking is deadlock-free: the kernel releases flocks when
        // the holder dies, so a crashed ask can never wedge the queue.
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0;
        Self {
            file: held.then_some(file),
        }
    }
}

impl Drop for AskPriorityGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// May an extraction tick run its model work? EWOULDBLOCK means an
/// ask is in flight in some process; any other failure proceeds — a
/// broken lock must not stall extraction forever.
pub(crate) fn extraction_may_proceed(door: &FrontDoor) -> bool {
    let Some(file) = open_ask_lock(door) else {
        return true;
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK);
    }
    true
}

fn open_ask_lock(door: &FrontDoor) -> Option<File> {
    // The ask lock must not silently no-op on a missing state dir —
    // that would strand extraction pauses and ask priority forever.
    let _ = std::fs::create_dir_all(&door.state_dir);
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(door.lock_path(ASK_LOCK))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_door(tag: &str) -> (FrontDoor, std::path::PathBuf) {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "anymatter-priority-{tag}-{}-{n}-{}",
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

    #[test]
    fn extraction_may_proceed_when_the_lock_is_free() {
        let (door, dir) = temp_door("free");
        assert!(extraction_may_proceed(&door));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_live_guard_blocks_extraction_until_dropped() {
        let (door, dir) = temp_door("held");
        let guard = AskPriorityGuard::acquire(&door);
        assert!(door.lock_path(ASK_LOCK).exists(), "lock file created");
        assert!(!extraction_may_proceed(&door));
        drop(guard);
        assert!(extraction_may_proceed(&door));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A second acquire BLOCKS (the ask-side contract) and unblocks
    /// exactly when the holder drops.
    #[test]
    fn a_second_acquire_blocks_until_the_holder_drops() {
        let (door, dir) = temp_door("blocking");
        let first = AskPriorityGuard::acquire(&door);
        let blocked = door.clone();
        let (acquired_tx, acquired_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        thread::spawn(move || {
            let _second = AskPriorityGuard::acquire(&blocked);
            acquired_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        assert!(
            acquired_rx
                .recv_timeout(Duration::from_millis(150))
                .is_err(),
            "the second acquire must still be blocked"
        );
        drop(first);
        acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the second acquire unblocks after the holder drops");
        assert!(!extraction_may_proceed(&door), "the second guard now holds");
        release_tx.send(()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_uncreatable_state_dir_degrades_to_a_no_op_guard() {
        let file =
            std::env::temp_dir().join(format!("anymatter-priority-blocker-{}", std::process::id()));
        std::fs::write(&file, b"not a dir").unwrap();
        let door = FrontDoor {
            port: 0,
            state_dir: file.clone(),
        };
        let guard = AskPriorityGuard::acquire(&door);
        assert!(extraction_may_proceed(&door));
        drop(guard);
        std::fs::remove_file(&file).unwrap();
    }
}
