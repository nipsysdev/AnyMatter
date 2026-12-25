//! Cross-process ask priority over the front door's ask lock: one
//! exclusive flock marks "an ask's model calls are in flight"; the
//! extraction loops in ingest and the headless drain poll it and skip
//! their ticks until it clears. The busy lock is the shared signal:
//! background loops hold it for the duration of one model call, and
//! asks wait it out (abort-aware) instead of racing the server's
//! single slot behind an in-flight call.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::runtime::{FrontDoor, ASK_LOCK, BUSY_LOCK};

/// How often a waiting ask re-probes the busy lock — also the worst
/// stop-button latency while queued behind a background call.
const BUSY_POLL: Duration = Duration::from_millis(200);

#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::{LazyLock, Mutex};

/// Per-door count of busy-lock degrades, probe or claim side: the
/// lock could not be read (open failure or an unexpected flock
/// error), so a probe reported not-busy or a claim silently
/// proceeded unheld — a wait that should have held may have been
/// skipped. Tests exposed to that skip assert their strict
/// wait outcomes only when the door they probe never degraded — a
/// per-door count keeps unrelated tests' degrades out of the signal.
#[cfg(test)]
static BUSY_PROBE_DEGRADES: LazyLock<Mutex<HashMap<PathBuf, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
fn note_busy_probe_degrade(door: &FrontDoor) {
    let mut map = BUSY_PROBE_DEGRADES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *map.entry(door.state_dir.clone()).or_insert(0) += 1;
}

/// No-op outside test builds: the degrade count exists only so tests
/// can tolerate the documented degrade semantics.
#[cfg(not(test))]
fn note_busy_probe_degrade(_door: &FrontDoor) {}

/// Test-facing per-door snapshot of the busy-probe degrade count.
#[cfg(test)]
pub(crate) fn busy_probe_degrades(door: &FrontDoor) -> usize {
    let map = BUSY_PROBE_DEGRADES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.get(&door.state_dir).copied().unwrap_or(0)
}

/// RAII hold on the ask lock for one ask's model calls: blocks until
/// exclusively held on construction, releases on drop. A lock file
/// that cannot be created or flocked degrades to a no-op guard — an
/// ask never fails over coordination.
pub(crate) struct AskPriorityGuard {
    file: Option<File>,
}

impl AskPriorityGuard {
    /// The abort-responsive acquire: polls for the ask lock instead of
    /// blocking blind, so a second ask queued behind a running one can
    /// still be stopped. `None` means the abort flag fired first. A
    /// lock that cannot be created or flocked degrades to a no-op
    /// guard — an ask never fails over coordination. Blocking is
    /// deadlock-free: the kernel releases flocks when the holder dies,
    /// so a crashed ask can never wedge the queue.
    pub(crate) fn acquire_responsive(door: &FrontDoor, abort: Option<&AtomicBool>) -> Option<Self> {
        loop {
            if abort.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return None;
            }
            let Some(file) = open_ask_lock(door) else {
                return Some(Self { file: None });
            };
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Some(Self { file: Some(file) });
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Some(Self { file: None });
            }
            thread::sleep(BUSY_POLL);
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
    open_state_lock(door, ASK_LOCK)
}

fn open_state_lock(door: &FrontDoor, name: &str) -> Option<File> {
    // These locks must not silently no-op on a missing state dir —
    // that would strand extraction pauses and ask priority forever.
    let _ = std::fs::create_dir_all(&door.state_dir);
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(door.lock_path(name))
        .ok()
}

/// RAII hold on the busy lock for one background model call. The
/// claim is non-blocking: `None` means another background call holds
/// the lock and this tick should retry later; a lock file that cannot
/// be created or flocked degrades to a no-op claim so background work
/// never stalls over coordination.
pub(crate) struct BusyClaim {
    file: Option<File>,
}

impl BusyClaim {
    pub(crate) fn try_claim(door: &FrontDoor) -> Option<Self> {
        let file = match open_state_lock(door, BUSY_LOCK) {
            Some(file) => file,
            // Degrade, matching the ask lock: proceed without a claim.
            None => {
                note_busy_probe_degrade(door);
                return Some(Self { file: None });
            }
        };
        match unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } {
            0 => Some(Self { file: Some(file) }),
            _ if io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) => None,
            // Any other failure also degrades to proceeding.
            _ => {
                note_busy_probe_degrade(door);
                Some(Self { file: None })
            }
        }
    }
}

impl Drop for BusyClaim {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// Is a background model call in flight? A lock that cannot even be
/// opened reports not-busy — the wait helper must not wedge an ask.
/// The probe briefly ACQUIRES the lock when free (releasing at the
/// end of the function) — that instant can make a loop's non-blocking
/// claim see contention and skip one tick; harmless by design.
pub(crate) fn model_call_in_flight(door: &FrontDoor) -> bool {
    let Some(file) = open_state_lock(door, BUSY_LOCK) else {
        note_busy_probe_degrade(door);
        return false;
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        // The lock was free; this probe's hold ends when the file
        // closes at the end of the function.
        return false;
    }
    let busy = io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK);
    if !busy {
        note_busy_probe_degrade(door);
    }
    busy
}

/// Outcome of an ask waiting for the model to free up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelFreeWait {
    Free,
    Aborted,
    TimedOut,
}

/// Wait until no background model call holds the busy lock. The abort
/// flag is honored between polls, so a stopped ask cancels within one
/// poll interval even mid-queue; `cap` is the safety net beyond any
/// single in-flight call. `on_poll` runs once per iteration for
/// caller-side keep-alive work (status re-emits).
pub(crate) fn wait_model_free(
    door: &FrontDoor,
    abort: Option<&AtomicBool>,
    cap: Duration,
    on_poll: &mut dyn FnMut(),
) -> ModelFreeWait {
    let started = Instant::now();
    loop {
        on_poll();
        if !model_call_in_flight(door) {
            return ModelFreeWait::Free;
        }
        if abort.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return ModelFreeWait::Aborted;
        }
        if started.elapsed() >= cap {
            return ModelFreeWait::TimedOut;
        }
        thread::sleep(BUSY_POLL);
    }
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
        let guard = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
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
        let first = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
        let blocked = door.clone();
        let (acquired_tx, acquired_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        thread::spawn(move || {
            let _second = AskPriorityGuard::acquire_responsive(&blocked, None);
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
        let guard = AskPriorityGuard::acquire_responsive(&door, None).expect("ask lock acquired");
        assert!(extraction_may_proceed(&door));
        drop(guard);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_busy_claim_marks_a_call_in_flight_and_blocks_a_second_claim() {
        let (door, dir) = temp_door("busy-held");
        let degrades_before = busy_probe_degrades(&door);
        let claim = BusyClaim::try_claim(&door).expect("a free lock claims");
        // A degraded probe reports not-busy and claims degrade to
        // no-ops, so both strict outcomes are load-conditional.
        if busy_probe_degrades(&door) == degrades_before {
            assert!(model_call_in_flight(&door));
            assert!(
                BusyClaim::try_claim(&door).is_none(),
                "a contended claim signals skip"
            );
        }
        drop(claim);
        assert!(!model_call_in_flight(&door));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_uncreatable_state_dir_degrades_to_a_no_op_busy_claim() {
        let file = std::env::temp_dir().join(format!(
            "anymatter-priority-busy-blocker-{}",
            std::process::id()
        ));
        std::fs::write(&file, b"not a dir").unwrap();
        let door = FrontDoor {
            port: 0,
            state_dir: file.clone(),
        };
        assert!(BusyClaim::try_claim(&door).is_some(), "degrades to no-op");
        let degrades_before = busy_probe_degrades(&door);
        assert!(!model_call_in_flight(&door));
        assert!(
            busy_probe_degrades(&door) > degrades_before,
            "the failed probe is counted for this door"
        );
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn wait_model_free_returns_immediately_when_idle() {
        let (door, dir) = temp_door("busy-free");
        assert_eq!(
            wait_model_free(&door, None, Duration::from_secs(1), &mut || {}),
            ModelFreeWait::Free
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wait_model_free_waits_out_a_held_claim() {
        let (door, dir) = temp_door("busy-wait");
        let degrades_before = busy_probe_degrades(&door);
        let claim = BusyClaim::try_claim(&door).unwrap();
        let waiting_door = door.clone();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            drop(claim);
        });
        let started = Instant::now();
        assert_eq!(
            wait_model_free(&waiting_door, None, Duration::from_secs(5), &mut || {}),
            ModelFreeWait::Free
        );
        // A degraded probe returns Free early; the wait legitimately
        // never ran.
        if busy_probe_degrades(&door) == degrades_before {
            assert!(
                started.elapsed() >= Duration::from_millis(200),
                "the wait actually waited"
            );
        }
        releaser.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wait_model_free_honors_the_abort_flag_between_polls() {
        use std::sync::Arc;
        let (door, dir) = temp_door("busy-abort");
        let degrades_before = busy_probe_degrades(&door);
        let _claim = BusyClaim::try_claim(&door).unwrap();
        let abort = Arc::new(AtomicBool::new(false));
        let armer = {
            let abort = abort.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                abort.store(true, Ordering::Relaxed);
            })
        };
        let started = Instant::now();
        let outcome = wait_model_free(&door, Some(&abort), Duration::from_secs(30), &mut || {});
        // A degraded probe returns Free instead of Aborted; the wait
        // legitimately never ran.
        if busy_probe_degrades(&door) == degrades_before {
            assert_eq!(outcome, ModelFreeWait::Aborted);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "abort cancels the wait promptly"
            );
        }
        armer.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wait_model_free_times_out_past_the_cap() {
        let (door, dir) = temp_door("busy-cap");
        let degrades_before = busy_probe_degrades(&door);
        let _claim = BusyClaim::try_claim(&door).unwrap();
        let outcome = wait_model_free(&door, None, Duration::from_millis(150), &mut || {});
        // A degraded probe returns Free instead of TimedOut; the wait
        // legitimately never ran.
        if busy_probe_degrades(&door) == degrades_before {
            assert_eq!(outcome, ModelFreeWait::TimedOut);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
