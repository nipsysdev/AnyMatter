//! Push-based window tracking: an AXObserver on the detected mail app
//! turns title flips, minimize/unminimize, and focus changes into
//! immediate re-evaluations of the standard pipeline; moves/resizes arm
//! the frame-only follow fast path below. The 750ms watchdog is the
//! safety net.
//!
//! Threading shape:
//! - a runloop thread owns the observer lifecycle and parks in
//!   `CFRunLoop::run_in_mode`, where AX delivers the callbacks;
//! - the callback is lock-free and panic-free (epoch check + one
//!   non-blocking send) — it must never stall the target app's AX
//!   server thread or unwind through FFI;
//! - an eval worker coalesces requests latest-wins at a 16ms floor:
//!   Changes arm follow, FocusPicks run the standard pipeline;
//! - the minimize guard and title-bar press watcher poll CG/HIToolbox
//!   state and share the motion-ownership protocol (MotionOwner).
//!
//! PRIVACY: logs carry the target pid only — never window/tab titles.

mod attach;
mod eval;
mod follow;
mod guard;
mod input;
mod press;

pub(super) use eval::handle_eval_outcome;
pub(crate) use input::mouse_position;
pub(super) use press::register_ui_hooks;
// The press_step seam exists for the detect::motion_sim simulator,
// which is test-only.
#[cfg(test)]
pub(super) use press::{press_step, PressAction, PressTick};

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use accessibility_sys::{
    kAXFocusedWindowChangedNotification, kAXMovedNotification, kAXResizedNotification,
    kAXTitleChangedNotification, kAXUIElementDestroyedNotification,
    kAXWindowDeminiaturizedNotification, kAXWindowMiniaturizedNotification, AXObserverRef,
    AXUIElementRef,
};
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::{CFString, CFStringRef};
use tauri::AppHandle;

/// Minimum spacing between FULL evaluation starts on the push path.
/// 16ms ≈ one frame at 60fps: a window drag fires dozens of AXMoved
/// notifications per second, and the worker coalesces each backlog into
/// at most one re-evaluation per frame instead of hammering AX. Follow
/// mode (below) self-throttles at its own faster cadence and bypasses
/// this floor.
const MIN_EVAL_INTERVAL: Duration = Duration::from_millis(16);

/// Follow-mode poll cadence: 8ms ≈ 125Hz, so a frame read is at most
/// one display-refresh stale on a ProMotion host and half a refresh on
/// 60Hz. Each tick is two attribute copies on an already-attached
/// element — no pick chain, no classification.
const FOLLOW_POLL: Duration = Duration::from_millis(8);

/// Cross-thread hub: the epoch invalidates in-flight callbacks from
/// superseded attaches (each callback compares it against its ctx),
/// `last_attach_pid` feeds the pid-changed input of `eval_decision`,
/// `attached_gen` feeds its gen-ahead input (the gen-refresh trigger —
/// see `eval_decision`), the sender slots connect the callback and
/// eval steering to the workers, `last_identity` carries the attached
/// app's bundle/name from the runloop thread (writer, at retarget) to
/// the eval worker (reader, at dispatch) so the callback ctx stays tiny
/// and lock-free, and `attached_window` hands the follow loop a
/// retained clone of the attached window element (writer: runloop
/// thread at retarget; reader: eval worker at follow arm — a Mutex of a
/// Send wrapper, since CFType itself is neither Send nor Sync).
struct Hub {
    current_epoch: AtomicU64,
    last_attach_pid: AtomicI32,
    attached_gen: AtomicU64,
    /// True while the follow loop runs; the minimize guard and press
    /// watcher both defer to it (see `press_should_reconcile`,
    /// `scavenge_orphan`).
    follow_active: AtomicBool,
    cmd_tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    eval_tx: Mutex<Option<mpsc::Sender<ReEval>>>,
    last_identity: Mutex<(Option<String>, Option<String>)>,
    attached_window: Mutex<Option<SendElement>>,
}

impl Hub {
    fn new() -> Self {
        Hub {
            current_epoch: AtomicU64::new(0),
            last_attach_pid: AtomicI32::new(0),
            attached_gen: AtomicU64::new(0),
            follow_active: AtomicBool::new(false),
            cmd_tx: Mutex::new(None),
            eval_tx: Mutex::new(None),
            last_identity: Mutex::new((None, None)),
            attached_window: Mutex::new(None),
        }
    }
}

/// Composition root: the one process-global, claimed by `start` and
/// handed as `Arc` clones to every worker the observer spawns.
static HUB: OnceLock<Arc<Hub>> = OnceLock::new();

/// The claimed hub for the one caller that cannot be handed the Arc —
/// the eval-steering handoff from `observer::evaluate`. None before
/// `start`, and the caller must stay inert then (the watchdog covers).
fn shared() -> Option<Arc<Hub>> {
    HUB.get().cloned()
}

/// RAII for `Hub::follow_active`: arms on construction, clears on every
/// exit path of the follow loop — including early returns — so the
/// minimize guard never stays deferred after a crash-adjacent exit.
struct FollowFlag {
    hub: Arc<Hub>,
}

impl FollowFlag {
    fn arm(hub: &Arc<Hub>) -> Self {
        hub.follow_active.store(true, Ordering::Release);
        FollowFlag { hub: hub.clone() }
    }
}

impl Drop for FollowFlag {
    fn drop(&mut self) {
        self.hub.follow_active.store(false, Ordering::Release);
    }
}

/// Per-attach callback context — one per successful Retarget, leaked for
/// the process lifetime: the observer may be mid-callback at any moment,
/// so there is no provably-safe point to free the refcon (same
/// deliberate-leak precedent as the NSWorkspace observer token; one small
/// box per app switch is nothing). Immutable after construction, which is
/// what keeps the callback synchronization-free.
struct Ctx {
    epoch: u64,
    gen: u64,
    pid: i32,
    eval_tx: mpsc::Sender<ReEval>,
    hub: Arc<Hub>,
}

/// Commands to the runloop thread.
enum Cmd {
    /// Attach (or re-attach) the observer to a target app: its pid, the
    /// owned window element to watch, and the identity the eval worker
    /// should evaluate with.
    Retarget {
        pid: i32,
        gen: u64,
        window: SendElement,
        bundle_id: Option<String>,
        app_name: Option<String>,
    },
    /// Detach everything (target gone / non-candidate frontmost).
    Clear,
}

/// Coalesced re-evaluation request built by the callback from its ctx.
#[derive(Debug, PartialEq, Eq, Clone)]
enum ReEval {
    /// Window state changed (move/resize/title/destroyed/miniaturized):
    /// re-run the standard evaluation for the current window state.
    Change { pid: i32, gen: u64 },
    /// The app focused a different window: re-run the evaluation AND
    /// force a re-attach even for the same pid (the observer must follow
    /// the newly focused window element).
    FocusPick { pid: i32, gen: u64 },
}

/// The kind half of [ReEval] — what a notification name maps to before
/// the ctx's pid/gen are attached.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ReEvalKind {
    Change,
    FocusPick,
}

/// Map a notification name to its re-evaluation kind. Unknown names
/// (apps emit extras) map to None rather than a catch-all Change: an
/// unmapped notification has unknown semantics, and the watchdog already
/// covers anything not explicitly tracked.
// Matching the upstream camelCase kAX* consts in a pattern position trips
// non_upper_case_globals; the naming belongs to accessibility-sys.
#[allow(non_upper_case_globals)]
fn notification_to_request(name: &str) -> Option<ReEvalKind> {
    match name {
        kAXFocusedWindowChangedNotification => Some(ReEvalKind::FocusPick),
        kAXMovedNotification
        | kAXResizedNotification
        | kAXTitleChangedNotification
        | kAXUIElementDestroyedNotification
        | kAXWindowMiniaturizedNotification
        | kAXWindowDeminiaturizedNotification => Some(ReEvalKind::Change),
        _ => None,
    }
}

/// Epoch gate: only requests from the CURRENT attach pass. A request
/// whose attach was superseded mid-flight (epoch behind) is dropped.
fn dispatch_if_current(ctx_epoch: u64, current_epoch: u64, req: ReEval) -> Option<ReEval> {
    (ctx_epoch == current_epoch).then_some(req)
}

/// 16ms floor between push-path evaluation starts: the remainder of the
/// interval since `last_start`, or zero once it has fully elapsed.
fn floor_wait(last_start: Instant) -> Duration {
    MIN_EVAL_INTERVAL.saturating_sub(last_start.elapsed())
}

// ---- owned window element across threads ----

/// Owned AXUIElement reference. Produced by the eval thread (an owned
/// +1 from the focused/main-window attribute copy in `ax_window` —
/// never the borrowed AXWindows[0] path), handed through the Cmd
/// channel to the runloop thread, and cloned (CFRetain) into the hub
/// slot the follow loop reads — so TWO threads (runloop keep-alive +
/// eval worker poller) hold clones simultaneously; that is sound
/// because the value is an AXUIElement, not a general CF object (see
/// the SAFETY note below).
#[derive(Clone)]
pub(super) struct SendElement(CFType);

// SAFETY: CFType is not Send because CF objects are not generally
// thread-safe, but AXUIElement is the exception this wrapper exists
// for: a Mach-port-backed remote handle to the target app's AX server
// whose CFRetain/CFRelease are thread-safe (CF refcounting is atomic)
// and whose query IPC is explicitly cross-thread. The clone-held-by-two
// -threads situation (runloop keep-alive + queryers) is safe because
// the runloop thread only holds its clone for lifetime (never queries
// it); queryers are the follow loop's thread and the minimize guard's
// fresh-confirm read — each holds its own +1 clone for the duration of
// a query. Retarget/clear drop the runloop copy while a queryer may be
// mid-poll — the queryer clone's own +1 keeps the element alive until
// its RAII drop, and a dead target then fails the query cleanly (never UAF:
// the port, not memory, backs the element).
unsafe impl Send for SendElement {}

/// Spawn the runloop and eval-worker threads (idempotent: the second and
/// later calls are no-ops). Called from `observer::watch` once detection
/// starts; both threads run for the process lifetime.
pub(super) fn start(app: &AppHandle) {
    let hub = Arc::new(Hub::new());
    // The OnceLock claim is the start-once gate: only the first caller
    // proceeds to spawn.
    if HUB.set(hub.clone()).is_err() {
        return;
    }
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (eval_tx, eval_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let guard_app = app.clone();
    let runloop_hub = hub.clone();
    thread::spawn(move || attach::runloop_thread(runloop_hub, cmd_rx, ready_tx));
    // Startup handshake: wait for the runloop thread to have entered its
    // loop before wiring the senders, so a startup failure leaves the
    // observer inert (watchdog covers) instead of queueing commands
    // behind a thread that never parked. Sent BEFORE any run call.
    if ready_rx.recv().is_err() {
        eprintln!("[anymatter:detect] window observer runloop thread failed to start");
        return;
    }
    let worker_app = app.clone();
    let worker_hub = hub.clone();
    thread::spawn(move || eval::eval_worker(worker_hub, worker_app, eval_rx));
    let guard_hub = hub.clone();
    thread::spawn(move || guard::minimize_guard(guard_hub, guard_app));
    let press_app = app.clone();
    let band = crate::geometry::TITLE_BAND;
    let press_hub = hub.clone();
    thread::spawn(move || press::press_watch(press_hub, press_app, band));
    *hub.eval_tx.lock().unwrap() = Some(eval_tx);
    *hub.cmd_tx.lock().unwrap() = Some(cmd_tx);
    eprintln!("[anymatter:detect] window observer started");
}

// ---- the AX callback ----

/// The AXObserver callback: lock-free and panic-free by construction —
/// one atomic load, a CFString→String copy, and a single send on an
/// unbounded channel (non-blocking; Err only at shutdown). No
/// catch_unwind here, unlike the NSWorkspace block: this is a plain
/// extern "C" fn with no foreign trampoline to unwind through, and the
/// body simply contains no panicking operation (no indexing, no unwrap,
/// no allocation beyond CFString's own conversion); release panic=abort
/// contains any hypothetical panic regardless.
unsafe extern "C" fn ax_notification_callback(
    _observer: AXObserverRef,
    _element: AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
) {
    // SAFETY: refcon is the leaked, never-freed Ctx pointer stashed at
    // AXObserverAddNotification time; the Box is never dropped, so the
    // reference outlives every callback invocation.
    let ctx: &Ctx = unsafe { &*(refcon as *const Ctx) };
    // SAFETY: the notification string is owned by the AX framework for
    // the duration of the callback (borrow — get rule).
    let name = unsafe { CFString::wrap_under_get_rule(notification) }.to_string();
    let Some(kind) = notification_to_request(&name) else {
        return;
    };
    let req = match kind {
        ReEvalKind::Change => ReEval::Change {
            pid: ctx.pid,
            gen: ctx.gen,
        },
        ReEvalKind::FocusPick => ReEval::FocusPick {
            pid: ctx.pid,
            gen: ctx.gen,
        },
    };
    if let Some(req) = dispatch_if_current(
        ctx.epoch,
        ctx.hub.current_epoch.load(Ordering::Acquire),
        req,
    ) {
        let _ = ctx.eval_tx.send(req);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- notification_to_request ----

    #[test]
    fn notification_to_request_maps_the_six_window_signals_to_change() {
        for name in [
            kAXMovedNotification,
            kAXResizedNotification,
            kAXTitleChangedNotification,
            kAXUIElementDestroyedNotification,
            kAXWindowMiniaturizedNotification,
            kAXWindowDeminiaturizedNotification,
        ] {
            assert_eq!(
                notification_to_request(name),
                Some(ReEvalKind::Change),
                "name = {name}"
            );
        }
    }

    #[test]
    fn notification_to_request_maps_focus_change_to_focus_pick() {
        assert_eq!(
            notification_to_request(kAXFocusedWindowChangedNotification),
            Some(ReEvalKind::FocusPick)
        );
    }

    #[test]
    fn notification_to_request_ignores_unknown_names() {
        assert_eq!(notification_to_request("AXTotallyMadeUp"), None);
        assert_eq!(notification_to_request(""), None);
    }

    // ---- 16ms floor ----

    #[test]
    fn floor_wait_returns_remainder_of_the_interval() {
        let start = Instant::now();
        let wait = floor_wait(start);
        // If the runner stalled a full interval between the two calls the
        // remainder is legitimately zero; otherwise it is still owed.
        if start.elapsed() < MIN_EVAL_INTERVAL {
            assert!(!wait.is_zero());
        }
        assert!(wait <= MIN_EVAL_INTERVAL);
    }

    #[test]
    fn floor_wait_is_zero_once_the_interval_passed() {
        let last = Instant::now() - Duration::from_secs(1);
        assert!(floor_wait(last).is_zero());
    }

    // ---- epoch gate ----

    #[test]
    fn dispatch_if_current_drops_stale_epochs() {
        let req = ReEval::Change { pid: 7, gen: 3 };
        assert_eq!(dispatch_if_current(1, 2, req), None);
    }

    #[test]
    fn dispatch_if_current_passes_current_epochs() {
        let req = ReEval::FocusPick { pid: 7, gen: 3 };
        assert_eq!(dispatch_if_current(5, 5, req.clone()), Some(req));
    }

    // ---- FollowFlag RAII ----

    #[test]
    fn follow_flag_arms_and_clears_at_scope_exit() {
        let hub = Arc::new(Hub::new());
        {
            let _flag = FollowFlag::arm(&hub);
            assert!(hub.follow_active.load(Ordering::Acquire));
        }
        assert!(!hub.follow_active.load(Ordering::Acquire));
    }

    #[test]
    fn follow_flag_clears_on_early_return_too() {
        fn armed_scope(hub: &Arc<Hub>, bail: bool) {
            let _flag = FollowFlag::arm(hub);
            if bail {
                return;
            }
            assert!(hub.follow_active.load(Ordering::Acquire));
        }
        let hub = Arc::new(Hub::new());
        armed_scope(&hub, true);
        assert!(!hub.follow_active.load(Ordering::Acquire));
        armed_scope(&hub, false);
        assert!(!hub.follow_active.load(Ordering::Acquire));
    }
}
