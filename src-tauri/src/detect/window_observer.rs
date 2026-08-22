//! Push-based window tracking (story #29): an AXObserver registered on
//! the detected mail app's window and app elements turns title flips,
//! minimize/unminimize, and focus changes into immediate re-evaluations
//! of the EXISTING pipeline (evaluate → apply_evaluation → emit →
//! overlay reposition), while MOVES/RESIZES arm the frame-only follow
//! fast path below (no pick chain, no classification) — together
//! replacing the 200ms poll feel; the watchdog stays as a 750ms safety
//! net.
//!
//! Threading shape (four participants, two channels):
//! - a dedicated runloop thread owns the observer lifecycle: it services
//!   Retarget/Clear commands between timed runloop slices and parks in
//!   `CFRunLoop::run_in_mode`, where AX delivers the notification
//!   callbacks;
//! - the callback itself is lock-free and panic-free (an epoch check plus
//!   one non-blocking unbounded channel send), so it can never stall the
//!   target app's AX server thread or unwind through FFI;
//! - an eval worker coalesces requests latest-wins at a 16ms floor
//!   (≈60fps): Change requests arm the follow fast path, FocusPick
//!   requests run `observer::evaluate` (the standard pipeline);
//! - a minimize guard + a title-bar press watcher poll CG/HIToolbox
//!   state at 8/16ms (see below) and share the motion-flag ownership
//!   protocol with follow (detect/mod.rs MotionOwner).
//!
//! PRIVACY: logs carry the target pid only — never window/tab titles.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use accessibility_sys::{
    kAXErrorSuccess, kAXFocusedWindowChangedNotification, kAXMovedNotification,
    kAXResizedNotification, kAXTitleChangedNotification, kAXUIElementDestroyedNotification,
    kAXWindowDeminiaturizedNotification, kAXWindowMiniaturizedNotification,
    AXObserverAddNotification, AXObserverCreate, AXObserverGetRunLoopSource, AXObserverRef,
    AXUIElementCreateApplication, AXUIElementRef, AXUIElementSetMessagingTimeout,
};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopSource};
use core_foundation::string::{CFString, CFStringRef};
use tauri::{AppHandle, Manager};

use super::ax;
use super::observer::{self, FrameOutcome};
use super::{
    motion_owner, set_motion_owned, set_space_hidden, ApplyOutcome, DetectServer, MotionOwner,
};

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

/// Follow mode disarms after this many consecutive unchanged polls
/// (~160ms): the drag has ended, the stream is idle again, and polling
/// stops (zero idle cost — the loop only runs while armed).
const FOLLOW_STABLE_POLLS: u32 = 20;

/// How long the runloop thread parks in `CFRunLoop::run_in_mode` before
/// re-checking the command channel. Observer callbacks are delivered
/// while parked with sub-millisecond latency; commands (retarget/clear)
/// wait at most one slice — imperceptible next to the 750ms watchdog.
const RUNLOOP_SLICE: Duration = Duration::from_millis(50);

/// Cross-thread hub: the epoch invalidates in-flight callbacks from
/// superseded attaches (each callback compares it against its ctx),
/// `last_attach_pid` feeds the pid-changed input of `eval_decision`,
/// `attached_gen` feeds its gen-ahead input (the gen-refresh trigger —
/// see `eval_decision`), the sender slots make `start` idempotent and
/// connect callback → worker, `last_identity` carries the attached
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
    /// True while the follow loop is armed; the minimize guard AND the
    /// press watcher both defer to it — the guard because drag/resize
    /// handling subsumes any bounds-departure it would react to, the
    /// press watcher because a live follow owns the re-show
    /// (`press_should_reconcile` / `scavenge_orphan` both read it).
    follow_active: AtomicBool,
    cmd_tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    eval_tx: Mutex<Option<mpsc::Sender<ReEval>>>,
    last_identity: Mutex<(Option<String>, Option<String>)>,
    attached_window: Mutex<Option<SendElement>>,
}

static HUB: OnceLock<Hub> = OnceLock::new();

fn hub() -> &'static Hub {
    HUB.get_or_init(|| Hub {
        current_epoch: AtomicU64::new(0),
        last_attach_pid: AtomicI32::new(0),
        attached_gen: AtomicU64::new(0),
        follow_active: AtomicBool::new(false),
        cmd_tx: Mutex::new(None),
        eval_tx: Mutex::new(None),
        last_identity: Mutex::new((None, None)),
        attached_window: Mutex::new(None),
    })
}

/// RAII for `Hub::follow_active`: arms on construction, clears on every
/// exit path of the follow loop — including early returns — so the
/// minimize guard never stays deferred after a crash-adjacent exit.
struct FollowFlag;

impl FollowFlag {
    fn arm() -> Self {
        hub().follow_active.store(true, Ordering::Release);
        FollowFlag
    }
}

impl Drop for FollowFlag {
    fn drop(&mut self) {
        hub().follow_active.store(false, Ordering::Release);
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
// -threads situation (runloop keep-alive + follow-loop poller) is safe
// because the runloop thread only holds its clone for lifetime (never
// queries it); the ONLY queryer is the follow loop's single thread.
// Retarget/clear drop the runloop copy while follow may be mid-poll —
// the follow clone's own +1 keeps the element alive until its RAII
// drop, and a dead target then fails the query cleanly (never UAF:
// the port, not memory, backs the element).
unsafe impl Send for SendElement {}

// ---- eval steering: pure decision + impure dispatch ----

/// What the push observer should do after one evaluation folded into the
/// detector state.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Keep the current attach (or the absence of one).
    None,
    /// (Re-)attach to the freshly evaluated app/window.
    Retarget,
    /// Detach — the attached app is no longer worth watching.
    Clear,
}

/// Pure steering table. Inputs: the `apply_evaluation` outcome, whether
/// the evaluation produced an owned window element, whether the evaluated
/// pid differs from the attached one, whether the evaluation was spawned
/// by a focus pick, whether the evaluation's gen is ahead of the attached
/// ctx's gen (the state advanced past the attach — e.g. a same-app
/// re-activation bumped the generation without changing the pid), and
/// whether the app is an email-client candidate.
fn eval_decision(
    outcome: ApplyOutcome,
    has_element: bool,
    pid_changed: bool,
    focus_pick: bool,
    gen_ahead: bool,
    candidate: bool,
) -> Decision {
    match outcome {
        // The target quit/crashed (dead pid): stop its event stream.
        ApplyOutcome::ClearedAfterFailures => Decision::Clear,
        // Superseded or trust-demoted: the next successful evaluation
        // steers; acting here would race the writer that won.
        ApplyOutcome::Stale | ApplyOutcome::DemotedTrust => Decision::None,
        // Frontmost moved to a non-candidate: the old app's events are
        // pure waste from here on. Takes precedence over retargeting.
        ApplyOutcome::Updated if !candidate => Decision::Clear,
        // A usable window element plus a new target app, a focus-picked
        // new window within it, or a generation refresh (the attach's ctx
        // gen fell behind the state gen — re-attach with the fresh gen so
        // push evaluations stop being discarded as stale).
        ApplyOutcome::Updated | ApplyOutcome::NoChange
            if has_element && (pid_changed || focus_pick || gen_ahead) =>
        {
            Decision::Retarget
        }
        // Steady state (NoChange, same pid, same window, current gen):
        // re-attaching per event would churn the runloop for nothing.
        _ => Decision::None,
    }
}

/// Called from `observer::evaluate` AFTER the state lock: folds one
/// evaluation's outcome into the push-observer attach state. `identity`
/// is (bundle_id, app_name) of the evaluated app, carried into the
/// Retarget command so push re-evaluations classify correctly. Never
/// touches detector state and never blocks (two channel sends at most),
/// so it cannot deadlock or extend the detector's critical section.
pub(super) fn handle_eval_outcome(
    pid: i32,
    gen: u64,
    outcome: ApplyOutcome,
    element: Option<CFType>,
    candidate: bool,
    focus_pick: bool,
    identity: (&Option<String>, &Option<String>),
) {
    let attached = hub().last_attach_pid.load(Ordering::Acquire);
    let gen_ahead = gen > hub().attached_gen.load(Ordering::Acquire);
    let decision = eval_decision(
        outcome,
        element.is_some(),
        pid != attached,
        focus_pick,
        gen_ahead,
        candidate,
    );
    if matches!(decision, Decision::None) {
        return;
    }
    let Some(cmd_tx) = hub().cmd_tx.lock().unwrap().clone() else {
        return; // observer never started (or is shutting down) — watchdog covers
    };
    match decision {
        Decision::Retarget => {
            if let Some(element) = element {
                let _ = cmd_tx.send(Cmd::Retarget {
                    pid,
                    gen,
                    window: SendElement(element),
                    bundle_id: identity.0.clone(),
                    app_name: identity.1.clone(),
                });
            }
        }
        Decision::Clear => {
            let _ = cmd_tx.send(Cmd::Clear);
        }
        Decision::None => {}
    }
}

/// Spawn the runloop and eval-worker threads (idempotent: the second and
/// later calls are no-ops). Called from `observer::watch` once detection
/// starts; both threads run for the process lifetime.
pub(super) fn start(app: &AppHandle) {
    let mut cmd_slot = hub().cmd_tx.lock().unwrap();
    if cmd_slot.is_some() {
        return;
    }
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (eval_tx, eval_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let guard_app = app.clone();
    thread::spawn(move || runloop_thread(cmd_rx, ready_tx));
    // Startup handshake: wait for the runloop thread to have entered its
    // loop before wiring the senders, so a startup failure leaves the
    // observer inert (watchdog covers) instead of queueing commands
    // behind a thread that never parked. Sent BEFORE any run call.
    if ready_rx.recv().is_err() {
        eprintln!("[anymatter:detect] window observer runloop thread failed to start");
        return;
    }
    let worker_app = app.clone();
    thread::spawn(move || eval_worker(worker_app, eval_rx));
    thread::spawn(move || minimize_guard(guard_app));
    let press_app = app.clone();
    thread::spawn(move || press_watch(press_app));
    *hub().eval_tx.lock().unwrap() = Some(eval_tx);
    *cmd_slot = Some(cmd_tx);
    eprintln!("[anymatter:detect] window observer started");
}

// ---- runloop thread ----

/// Everything the runloop thread keeps alive for one attach. `detach`
/// removes the source from the runloop FIRST and only then drops the
/// RAII handles, so no callback can be delivered for a torn-down
/// observer (the epoch bump in retarget/clear additionally fences any
/// callback already in flight).
struct AttachState {
    observer: Option<CFType>,
    source: Option<CFRunLoopSource>,
    window: Option<SendElement>,
    app_element: Option<CFType>,
}

fn runloop_thread(cmd_rx: mpsc::Receiver<Cmd>, ready: mpsc::Sender<()>) {
    let rl = CFRunLoop::get_current();
    let mut st = AttachState {
        observer: None,
        source: None,
        window: None,
        app_element: None,
    };
    let _ = ready.send(());
    // Process-lifetime loop — never stopped, nothing torn down at
    // runtime: the thread and its CF objects are reclaimed by process
    // exit (the same deliberate-lifetime precedent as the leaked
    // NSWorkspace observer token). The park is a TIMED runloop slice
    // rather than a bare CFRunLoopRun woken by cross-thread CFRunLoopStop:
    // a stop landing before the run call starts is silently dropped by
    // CFRunLoop, so stop-based waking has an unfixable lost-wakeup race.
    // Timed slices bound command latency by construction while still
    // delivering observer callbacks with sub-millisecond latency while
    // parked.
    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                Cmd::Retarget {
                    pid,
                    gen,
                    window,
                    bundle_id,
                    app_name,
                } => retarget(&rl, &mut st, pid, gen, window, bundle_id, app_name),
                Cmd::Clear => clear(&rl, &mut st),
            }
        }
        let _ = CFRunLoop::run_in_mode(
            // SAFETY: reading the extern static copies the &'static mode name.
            unsafe { kCFRunLoopDefaultMode },
            RUNLOOP_SLICE,
            false,
        );
    }
}

/// Tear down the current attach: remove the source from the runloop, then
/// drop the RAII handles (observer, window element, app element) so each
/// CFRelease runs on this thread after the source is gone.
fn detach(rl: &CFRunLoop, st: &mut AttachState) {
    if let Some(source) = st.source.take() {
        // SAFETY: extern-static mode name (see runloop_thread).
        rl.remove_source(&source, unsafe { kCFRunLoopDefaultMode });
    }
    st.observer = None;
    st.window = None;
    st.app_element = None;
}

/// Invalidate the old attach and build a fresh one for `pid` around the
/// owned `window` element. Change-only logging: exactly one line per
/// successful retarget (pid only — titles are PII).
fn retarget(
    rl: &CFRunLoop,
    st: &mut AttachState,
    pid: i32,
    gen: u64,
    window: SendElement,
    bundle_id: Option<String>,
    app_name: Option<String>,
) {
    let Some(eval_tx) = hub().eval_tx.lock().unwrap().clone() else {
        return; // worker gone (shutdown) — nothing to attach for
    };
    // Invalidate old callbacks FIRST: anything already in flight from the
    // superseded attach fails the epoch check and no-ops.
    let epoch = hub().current_epoch.fetch_add(1, Ordering::AcqRel) + 1;
    detach(rl, st);
    // Per-attach refcon, leaked for the process lifetime (see Ctx).
    let ctx: &Ctx = Box::leak(Box::new(Ctx {
        epoch,
        gen,
        pid,
        eval_tx,
    }));
    let refcon: *mut c_void = ctx as *const Ctx as *mut c_void;

    let mut observer: AXObserverRef = std::ptr::null_mut();
    // SAFETY: out-param initialized by the call; result checked below.
    let err = unsafe { AXObserverCreate(pid, ax_notification_callback, &mut observer) };
    if err != kAXErrorSuccess || observer.is_null() {
        // Leave the no-observer state: the watchdog still covers the app,
        // and the next focus pick or app switch retries the attach.
        eprintln!("[anymatter:detect] window observer create failed (pid {pid}, ax error {err})");
        hub().last_attach_pid.store(0, Ordering::Release);
        hub().attached_gen.store(0, Ordering::Release);
        *hub().attached_window.lock().unwrap() = None;
        return;
    }
    // +1 from Create → RAII owns the observer from here.
    let observer_wrap = unsafe { CFType::wrap_under_create_rule(observer as CFTypeRef) };

    // Window-element notifications: the move/resize/title/minimize
    // signals that make overlay tracking instant. Best effort — apps vary
    // in what they support; a miss just falls back to watchdog coverage.
    let win_raw = window.0.as_CFTypeRef() as AXUIElementRef;
    for name in [
        kAXMovedNotification,
        kAXResizedNotification,
        kAXTitleChangedNotification,
        kAXUIElementDestroyedNotification,
        kAXWindowMiniaturizedNotification,
        kAXWindowDeminiaturizedNotification,
    ] {
        let n = CFString::new(name);
        // SAFETY: observer and element are live; refcon is the leaked ctx.
        let _ = unsafe {
            AXObserverAddNotification(observer, win_raw, n.as_concrete_TypeRef(), refcon)
        };
    }
    // App-element notification: intra-app focus changes (new tab, new
    // window) pick a different window — the re-evaluation re-picks it and
    // the focus_pick steering re-attaches to the new element.
    let app_raw = unsafe { AXUIElementCreateApplication(pid) };
    if app_raw.is_null() {
        eprintln!("[anymatter:detect] window observer: app element create failed (pid {pid})");
        hub().last_attach_pid.store(0, Ordering::Release);
        hub().attached_gen.store(0, Ordering::Release);
        *hub().attached_window.lock().unwrap() = None;
        return;
    }
    let app_wrap = unsafe { CFType::wrap_under_create_rule(app_raw as CFTypeRef) };
    // Bound AX Mach-IPC waits on the app element too (mirrors ax_window).
    let _ = unsafe { AXUIElementSetMessagingTimeout(app_raw, 1.0) };
    let n = CFString::new(kAXFocusedWindowChangedNotification);
    // SAFETY: observer and app element are live; refcon is the leaked ctx.
    let _ =
        unsafe { AXObserverAddNotification(observer, app_raw, n.as_concrete_TypeRef(), refcon) };

    // The source is what actually delivers callbacks: park it in this
    // thread's runloop (get-rule wrapper; the observer owns the source).
    let source_raw = unsafe { AXObserverGetRunLoopSource(observer) };
    let source = unsafe { CFRunLoopSource::wrap_under_get_rule(source_raw) };
    // SAFETY: extern-static mode name (see runloop_thread).
    rl.add_source(&source, unsafe { kCFRunLoopDefaultMode });

    // Commit: keep-alives into the attach state, hub slots LAST so the
    // failure paths above never leave a phantom attach. attached_gen
    // records the gen this ctx carries — a later evaluation with a newer
    // gen (same app re-activated) triggers the gen-refresh retarget that
    // keeps push evaluations from going permanently stale. The window
    // slot gets a RETAINED CLONE for the follow loop (the attach state
    // keeps the original; both releases are RAII).
    st.observer = Some(observer_wrap);
    st.source = Some(source);
    st.window = Some(window.clone());
    st.app_element = Some(app_wrap);
    hub().last_attach_pid.store(pid, Ordering::Release);
    hub().attached_gen.store(gen, Ordering::Release);
    *hub().attached_window.lock().unwrap() = Some(window);
    *hub().last_identity.lock().unwrap() = (bundle_id, app_name);
    eprintln!("[anymatter:detect] window observer attached (pid {pid})");
}

/// Drop the attach entirely (target gone / non-candidate frontmost).
fn clear(rl: &CFRunLoop, st: &mut AttachState) {
    // Invalidate in-flight callbacks from the dying attach.
    let _ = hub().current_epoch.fetch_add(1, Ordering::AcqRel);
    detach(rl, st);
    hub().last_attach_pid.store(0, Ordering::Release);
    hub().attached_gen.store(0, Ordering::Release);
    *hub().attached_window.lock().unwrap() = None;
}

// ---- eval worker ----

/// Consumes coalesced re-evaluation requests. Full evaluations (focus
/// picks, minimize/destroy semantics, watchdog path) keep the 16ms
/// start-to-start floor; Change requests (move/resize) ARM follow mode
/// instead — the drag fast path below. Runs for the process lifetime.
fn eval_worker(app: AppHandle, eval_rx: mpsc::Receiver<ReEval>) {
    let mut last_start: Option<Instant> = None;
    while let Ok(req) = eval_rx.recv() {
        // Latest-wins drain: a notification storm (window drag) collapses
        // to its newest request — only the final state matters. A
        // FocusPick anywhere in the batch beats the newest Change: it
        // carries window-identity semantics (new window focused) that a
        // frame poll cannot recover — arming follow on the OLD attached
        // element while discarding the pick would silently degrade the
        // new window's tracking to the watchdog.
        let mut req = req;
        while let Ok(next) = eval_rx.try_recv() {
            if !matches!(req, ReEval::FocusPick { .. }) {
                req = next;
            }
        }
        let focus_pick = matches!(req, ReEval::FocusPick { .. });
        let (pid, gen) = match req {
            ReEval::Change { pid, gen } | ReEval::FocusPick { pid, gen } => (pid, gen),
        };
        // Identity of the ATTACHED app, written at retarget: push events
        // carry no bundle/name of their own. Note this read can pair an
        // old request's pid with a NEW attach's identity (retarget raced
        // the dispatch) — benign ONLY because the verbatim gen then
        // stale-discards the request inside apply_evaluation; the gen
        // gate is the correctness backstop for this pairing, by design.
        let (bundle_id, app_name) = hub().last_identity.lock().unwrap().clone();
        if !focus_pick {
            // Move/resize: enter follow mode rather than one full eval —
            // one full pipeline run answers ONE notification, and the AX
            // server coalesces AXMoved to ~10-15Hz (measured locally on
            // Safari/Chromium/Mail 2026-08-19; macOS documents no rate —
            // Apple docs and community sources attest throttling only
            // qualitatively, and 2013-era macOS didn't fire AXMoved
            // during drags at all, so treat the number as app- and
            // version-variable), which reads as visible lag at drag
            // speed.
            follow(&app, &eval_rx, pid, gen, bundle_id, app_name);
            last_start = None;
            continue;
        }
        if let Some(t0) = last_start {
            let wait = floor_wait(t0);
            if !wait.is_zero() {
                thread::sleep(wait);
            }
        }
        last_start = Some(Instant::now());
        // The request's gen rides VERBATIM — no clamping to the live
        // detector gen. The write-time guard inside apply_evaluation is
        // the single serialization point: clamping here (read-then-write,
        // not atomic) would let a request queued before an app switch
        // pass the guard with the NEW gen and resurrect the OLD app's
        // detection under the wrong frontmost app. The cost of verbatim
        // gens — a same-app re-activation (popover close re-fires
        // didActivate) bumping the gen without changing the pid — is
        // paid in stale-discarded push evals for at most one evaluation:
        // the re-activation's own evaluation sees gen-ahead and the
        // gen-refresh retarget re-attaches with the fresh gen (see
        // eval_decision).
        observer::evaluate(app.clone(), pid, bundle_id, app_name, gen, focus_pick);
    }
}

/// Pure stability counter for the follow loop: `Some(next_count)` keeps
/// polling, `None` means the unchanged-streak reached the exit limit.
/// The caller resets to 0 on every Updated (one frame of motion
/// restarts the exit timer); Skipped leaves the count alone (the caller
/// exits to a full evaluation anyway).
fn stable_next(outcome: FrameOutcome, stable: u32) -> Option<u32> {
    match outcome {
        FrameOutcome::Updated => Some(0),
        FrameOutcome::NoChange => {
            let next = stable + 1;
            (next < FOLLOW_STABLE_POLLS).then_some(next)
        }
        FrameOutcome::Skipped => Some(stable),
    }
}

/// kCGEventSourceStateCombinedSessionState (CGEventTypes.h:
/// CF_ENUM(int32_t) — runtime-pinned 2026-08-20 via Swift
/// CGEventSourceStateID.combinedSessionState.rawValue).
const KCG_STATE_COMBINED_SESSION: i32 = 0;
/// kCGMouseButtonLeft (CGEventTypes.h: CF_ENUM(uint32_t)).
const KCG_MOUSE_BUTTON_LEFT: u32 = 0;

/// True while the physical left mouse button is held, via the combined
/// session+HID event-source state (public CoreGraphics; no TCC
/// permission, thread-safe per its header).
fn left_mouse_down() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    }
    // SAFETY: plain CoreGraphics query with header-verified constants.
    unsafe { CGEventSourceButtonState(KCG_STATE_COMBINED_SESSION, KCG_MOUSE_BUTTON_LEFT) }
}

/// kHICoordSpace72DPIGlobal (HIGeometry.h): the global POINTS space —
/// same as AX frames and Tauri logical points even on scaled displays
/// (the pixel space is kHICoordSpaceScreenPixel = 2).
const KHI_COORD_SPACE_72DPI_GLOBAL: u32 = 1;

/// CGPoint for FFI (avoids a core-graphics-types dependency).
#[repr(C)]
#[derive(Clone, Copy)]
struct CGPointFfi {
    x: f64,
    y: f64,
}

/// Current mouse position in the 72-DPI global points space (top-left
/// origin) — the SAME space as AX frames, no flipping. Modern
/// signature (10.5+): HIGetMousePosition(space, object, out); object
/// must be NULL for global spaces. kHICoordSpace72DPIGlobal = 1
/// (HIGeometry.h). Thread-safety note: the header marks the whole
/// HIEventSystem family "not thread safe", but with a GLOBAL space and
/// NULL object this reads only the session's global mouse position
/// (event-system state, like the CG queries beside it — NOT per-window
/// HIObject/runloop state); worst case off-main is a torn x/y read,
/// bounded to one wrong 16ms poll of a hide heuristic that the next
/// poll corrects. Live-verified from the poller thread 2026-08-21.
fn mouse_position() -> (f64, f64) {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn HIGetMousePosition(
            space: u32,
            obj: *mut std::ffi::c_void,
            out: *mut CGPointFfi,
        ) -> *mut CGPointFfi;
    }
    // SAFETY: plain HIToolbox query; NULL object is required for
    // global spaces, out is our stack slot, and the constant is
    // header-verified (HIGeometry.h kHICoordSpace72DPIGlobal = 1).
    let mut p = CGPointFfi { x: 0.0, y: 0.0 };
    unsafe {
        HIGetMousePosition(KHI_COORD_SPACE_72DPI_GLOBAL, std::ptr::null_mut(), &mut p);
    }
    (p.x, p.y)
}

/// Height of the standard macOS title bar (points). The press watcher's
/// grab band: any left-press in the window's top strip is treated as a
/// probable drag start. Constant for the spike; a config knob
/// (overlay.titlebar, like overlay.margin) can follow if Safari's
/// taller tab-strip grab region proves worth covering.
const TITLE_BAR_BAND: f64 = 28.0;

/// Pure title-bar hit test for the press watcher: a left press counts
/// when the cursor sits inside the window's top band. Half-open ranges
/// (`>= x`, `< x+w`, `< y+band`) so adjacent pixels never double-hit.
/// Frame is in AX/CG global display coordinates (top-left origin), same
/// space as `mouse_position()`.
fn title_bar_pressed(frame: &super::Frame, cursor: (f64, f64), button_down: bool) -> bool {
    button_down
        && cursor.0 >= frame.x
        && cursor.0 < frame.x + frame.width
        && cursor.1 >= frame.y
        && cursor.1 < frame.y + TITLE_BAR_BAND
}

/// Press-watch poll cadence: 16ms ≈ one display frame. Every tick
/// takes one mutex-guarded state read (snapshot clone); CoreGraphics is
/// touched only on the un-held path — two queries while the gate is
/// open (button + cursor), one while an episode is merely being waited
/// out. Gate closed (rail hidden, mail not frontmost) ⇒ no CG calls.
const PRESS_POLL: Duration = Duration::from_millis(16);

/// Phantom-button failsafe cap for a press episode (2026-08-22 review):
/// a stuck `CGEventSourceButtonState` (event taps, remote-control
/// tools, broken HID) would otherwise hold an owner=Press episode —
/// which no other component heals — forever. At the cap the episode is
/// force-cleared loudly; if the button really is still down, the hunt
/// re-arms and the cycle repeats every 30s (acceptable for a failsafe).
const PRESS_MAX_HOLD: Duration = Duration::from_secs(30);

/// Pure ownership decision for press_watch's held branch: reconcile
/// (clear motion) only once follow is NOT active AND the button is up.
/// Ownership is NEVER dropped on a follow blip alone — waiting for BOTH
/// conditions makes press_watch the safety net for any follow exit that
/// strands motion armed (the live-found stuck rail, 2026-08-21, came
/// from permanently dropping ownership the moment follow_active
/// flickered true, leaving motion=true with no owner and the hunt gate
/// wedged shut).
fn press_should_reconcile(follow_active: bool, button_down: bool) -> bool {
    !follow_active && !button_down
}

/// Pure orphan-scavenge decision (2026-08-22): motion armed by FOLLOW
/// whose thread is gone (follow_active false) while no button is held
/// is a dead episode — every follow exit is supposed to clear its own
/// motion, and follow_active is RAII-true for the whole follow span,
/// so owner=Follow + not active can only mean an exit path failed to
/// clear (a live-found regression: a debugging surgery dropped the
/// rest-exit clear and every drag-then-rest wedged the rail hidden).
/// Press/Guard owners are NOT scavenged: press clears itself on
/// release, and the guard's episodes are sub-second with their own
/// rest-clear.
fn scavenge_orphan(
    motion: bool,
    owner: MotionOwner,
    follow_active: bool,
    button_down: bool,
) -> bool {
    motion && owner == MotionOwner::Follow && !follow_active && !button_down
}

/// Title-bar press watcher (2026-08-21): hides the rail the INSTANT a
/// left press lands on the mail window's title bar, instead of waiting
/// for the follow loop's first confirmed frame change — by which point
/// a slow drag-start has already painted the rail over a moving window
/// for several frames. Ownership protocol with the follow loop:
///
/// - Press edge in the band (gate open, motion clear) → arm here
///   (owner=Press); the overlay's gate hides the rail. Arming is
///   first-writer-wins: if Guard/Follow already owns an episode, our
///   arm no-ops and `held` merely tracks the press until release.
/// - If a real drag follows and NO press owns the episode, follow arms
///   (owner=Follow) and owns the release-gated re-show
///   (`show_at_rest`). For a PRESS-INITIATED drag (the common title-bar
///   case) the press watcher keeps ownership: follow's arm AND its
///   rest-exit clear are both owner-declined, and the re-show clear is
///   the press watcher's — the first poll after follow deactivates
///   with the button up. There is no hand-off; the first owner clears.
/// - A plain click (button releases, follow never armed or already
///   gone) → we clear motion → the rail fades back in. Quick clicks
///   read as a brief hide-flash — the accepted cost of press-time
///   hiding.
/// - Scavenger: motion armed by FOLLOW whose loop is gone
///   (follow_active false, no button held) is a dead episode →
///   force-heal it (the only sanctioned force use). Press/Guard owners
///   are NOT scavenged — press clears on release (with the 30s
///   phantom-button failsafe below), the guard clears at bounds-rest.
///
/// Runs beside the minimize guard for the process lifetime once
/// detection starts.
fn press_watch(app: AppHandle) {
    let mut held = false;
    let mut held_since = Instant::now();
    loop {
        thread::sleep(PRESS_POLL);
        let follow = hub()
            .follow_active
            .load(std::sync::atomic::Ordering::Acquire);
        let Some(state) = app.try_state::<DetectServer>() else {
            continue;
        };
        let (detected, motion, space_hidden, frame) = {
            let g = state.0.lock().unwrap();
            (g.detected, g.motion, g.space_hidden, g.frame.clone())
        };
        if held {
            // Wait out any follow episode (it owns the re-show), then
            // clear OUR OWN motion on release — the ownership check
            // makes clears by the wrong writer impossible, so the
            // press episode survives until its release edge.
            if press_should_reconcile(follow, left_mouse_down()) {
                held = false;
                set_motion_owned(&app, false, MotionOwner::Press, false, "press release");
                continue;
            }
            // Phantom-button failsafe (see PRESS_MAX_HOLD): a stuck
            // button state would wedge owner=Press forever.
            if held_since.elapsed() > PRESS_MAX_HOLD {
                eprintln!(
                    "[anymatter:detect] press episode exceeded 30s — phantom button? force-clearing"
                );
                held = false;
                set_motion_owned(&app, false, MotionOwner::Press, true, "press hold failsafe");
            }
            continue;
        }
        if motion {
            // Orphaned follow episode (thread gone, never cleared)?
            // Force-heal so the hunt gate can never wedge shut. The
            // ownership force path is reserved for exactly this.
            if scavenge_orphan(motion, motion_owner(&app), follow, left_mouse_down()) {
                set_motion_owned(
                    &app,
                    false,
                    MotionOwner::Press,
                    true,
                    "scavenge: dead follow episode",
                );
            }
            continue;
        }
        if !(detected && !space_hidden) {
            continue;
        }
        let Some(frame) = frame else {
            continue;
        };
        if title_bar_pressed(&frame, mouse_position(), left_mouse_down()) {
            held = true;
            held_since = Instant::now();
            set_motion_owned(&app, true, MotionOwner::Press, false, "title-bar press");
        }
    }
}

/// Pure rest-exit gate for the follow loop (2026-08-20): the rail
/// re-shows only when stillness is confirmed AND the drag button has
/// been released. A mid-drag pause (still frame, button still held)
/// must STAY hidden — otherwise the rail pops in under a window that
/// immediately moves again and flickers. Programmatic window moves
/// (AppleScript, no button) are unaffected: button_up at rest shows.
fn show_at_rest(stable_reached: bool, drag_button_down: bool) -> bool {
    stable_reached && !drag_button_down
}

/// Follow mode — the drag fast path (story #29). Armed by the first
/// move/resize notification, it polls the attached window element's
/// frame at 125Hz (two attribute copies per tick, no pick chain, no
/// classification) and applies frame-only fast-path updates until the
/// frame goes stable for ~160ms AND the drag button is released (a
/// mid-drag pause stays hidden — see `show_at_rest`). UX: the FIRST
/// confirmed motion arms `set_motion_owned(true, Follow)` — the overlay hides;
/// end-to-end latency (AX read
/// → emit → set_position → the next compositor frame) is a few display
/// frames, which trails visibly when painted over a window the user is
/// dragging, so hidden-while-moving reads as intentional instead — and
/// every exit path clears it, so the overlay re-anchors on the last
/// settled frame and reappears at rest. While armed, per-poll emits are
/// suppressed (nothing visible needs them). A FocusPick carries window
/// semantics the frame cannot show; a minimized read (attribute flips
/// at genie-animation END on macOS — live-verified; the minimize guard
/// below covers onset) and query errors also exit to a full evaluation.
/// Idle cost is zero: polling runs only while armed.
fn follow(
    app: &AppHandle,
    eval_rx: &mpsc::Receiver<ReEval>,
    pid: i32,
    gen: u64,
    bundle_id: Option<String>,
    app_name: Option<String>,
) {
    let Some(element) = hub().attached_window.lock().unwrap().clone() else {
        // No usable attach (e.g. the AXWindows[0] borrowed path): one
        // full evaluation is the best a notification can buy.
        observer::evaluate(app.clone(), pid, bundle_id, app_name, gen, false);
        return;
    };
    let raw = element.0.as_CFTypeRef() as AXUIElementRef;
    let full_eval = |app: &AppHandle| {
        observer::evaluate(
            app.clone(),
            pid,
            bundle_id.clone(),
            app_name.clone(),
            gen,
            false,
        )
    };
    // RAII: keeps the minimize guard deferred for the whole armed span,
    // cleared on every exit path below (including early returns).
    let _flag = FollowFlag::arm();
    let mut armed = false;
    let mut stable: u32 = 0;
    // Wedge failsafe (2026-08-21): cap the episode duration. If the
    // frame stream never settles (pathological flapping keeps resetting
    // the stability counter) or the rest-hold loop never sees the
    // button release (phantom-held state), follow would own motion
    // forever and the rail stays hidden. A human drag/hold is seconds;
    // 30s means something is genuinely wedged — force the rest exit
    // loudly (the log line is diagnostic gold if it ever fires).
    let episode_start = std::time::Instant::now();
    const FOLLOW_MAX_EPISODE: Duration = Duration::from_secs(30);
    loop {
        if let Ok(next) = eval_rx.try_recv() {
            if matches!(next, ReEval::FocusPick { .. }) {
                set_motion_owned(
                    app,
                    false,
                    MotionOwner::Follow,
                    false,
                    "follow focuspick exit",
                );
                // focus_pick=true is the point of this exit: the eval
                // re-picks the focused window and handle_eval_outcome
                // re-attaches the observer to the NEW element even for
                // the same pid (full_eval's `false` would skip the
                // retarget and leave the observer on the old window).
                observer::evaluate(
                    app.clone(),
                    pid,
                    bundle_id.clone(),
                    app_name.clone(),
                    gen,
                    true,
                );
                return;
            }
            // Change while armed: the poll loop below is already the
            // authority on the freshest frame — fall through.
        }
        let (frame, minimized) = match unsafe { ax::ax_frame_of_element(raw) } {
            Ok(v) => v,
            // Element lost (window torn down, app quitting): re-sync via
            // the full pipeline — its fail-strike logic handles death.
            Err(_) => {
                set_motion_owned(
                    app,
                    false,
                    MotionOwner::Follow,
                    false,
                    "follow frame-err exit",
                );
                full_eval(app);
                return;
            }
        };
        if minimized {
            // Minimize landed (macOS flips the attribute at animation
            // end): full eval folds the not-detected transition.
            set_motion_owned(
                app,
                false,
                MotionOwner::Follow,
                false,
                "follow minimized exit",
            );
            full_eval(app);
            return;
        }
        let outcome = observer::evaluate_frame(app, pid, gen, frame, !armed);
        // Not gated on `armed` (2026-08-22 review): a follow entered on
        // a Change whose frame never moves (e.g. a title-flip while the
        // user click-holds the message list) never arms yet parks at
        // the button-held rest-hold below forever, deferring the
        // minimize guard and freezing space_hidden the whole time.
        // Force ONLY what follow owns: force=armed keeps an unarmed
        // episode's clear owner-checked, so a concurrent owner=Press
        // episode is not wiped mid-hold.
        if episode_start.elapsed() > FOLLOW_MAX_EPISODE {
            eprintln!(
                "[anymatter:detect] follow episode exceeded 30s — forcing rest exit (wedged frame stream or held button?)"
            );
            set_motion_owned(
                app,
                false,
                MotionOwner::Follow,
                armed,
                "follow 30s failsafe",
            );
            full_eval(app);
            return;
        }
        if outcome == FrameOutcome::Skipped {
            // pid/detected/gen guards tripped (an app switch superseded
            // the attach mid-drag) or a stale/trust fold edge: the full
            // pipeline re-syncs state; the gen guard there discards
            // anything old.
            set_motion_owned(
                app,
                false,
                MotionOwner::Follow,
                false,
                "follow skipped exit",
            );
            full_eval(app);
            return;
        }
        match stable_next(outcome, stable) {
            None => {
                // Mid-drag pause gate (2026-08-20): stillness threshold
                // reached, but if the drag button is still HELD the user
                // has only paused — showing now pops the rail under a
                // window that immediately moves again. Stay hidden and
                // keep polling (frame reads above stay live, so resumed
                // motion just resets the stability counter); the loop
                // exits to re-anchor + re-show on release. The
                // `show_at_rest` split keeps the decision unit-tested.
                if !show_at_rest(true, left_mouse_down()) {
                    thread::sleep(FOLLOW_POLL);
                    continue;
                }
                // Stable at rest, button released: clear OUR motion —
                // the emit re-anchors
                // the overlay on this last settled frame and reshows it
                // — then ONE full evaluation: follow polls frames only,
                // so a title change that landed mid-drag (Gmail tab
                // switch: same frame, different page) was swallowed; the
                // full pipeline re-reads the title and re-classifies,
                // keeping tab switches instant instead of
                // watchdog-paced. (This clear was MISSING 2026-08-21→22
                // — a debugging surgery dropped it, and every
                // drag-then-rest orphaned motion with owner=Follow,
                // wedging the rail hidden until process restart.)
                set_motion_owned(app, false, MotionOwner::Follow, false, "follow rest exit");
                full_eval(app);
                return;
            }
            Some(next_stable) => {
                stable = next_stable;
                if outcome == FrameOutcome::Updated && !armed {
                    // First confirmed motion: hide the overlay.
                    armed = true;
                    set_motion_owned(app, true, MotionOwner::Follow, false, "follow arm");
                }
            }
        }
        thread::sleep(FOLLOW_POLL);
    }
}

// ---- minimize guard ----

/// Bounds-departure threshold (points, any axis): CG window bounds vs
/// the AX frame. Genie-onset motion moves tens of points within the
/// first two 16ms polls; float jitter and a live resize the AX frame
/// has not caught up with for a poll or two stay far below it.
const GUARD_DEPART_PT: f64 = 48.0;

/// Pure onset heuristic: have the WindowServer-reported bounds visibly
/// departed from the (static during minimize) AX frame?
fn bounds_depart(ax: &super::Frame, cg: (f64, f64, f64, f64)) -> bool {
    (ax.x - cg.0).abs() > GUARD_DEPART_PT
        || (ax.y - cg.1).abs() > GUARD_DEPART_PT
        || (ax.width - cg.2).abs() > GUARD_DEPART_PT
        || (ax.height - cg.3).abs() > GUARD_DEPART_PT
}

/// Pure space-hidden step (story #31): while the target is FULLSCREEN,
/// its CG window leaving the on-screen list means the user switched to
/// another space (the fullscreen window exists only on its own space) —
/// the overlay must hide or canJoinAllSpaces would pin it over every
/// unrelated space. Returns (next_confirm, hidden_now). Not-fullscreen
/// or bounds-present → never hidden; two-poll confirm both ways to
/// avoid single-poll flicker at swipe edges.
fn space_step(target_fs: bool, cg_present: bool, confirm: u32) -> (u32, bool) {
    if !target_fs {
        return (0, false);
    }
    if cg_present {
        (0, false)
    } else {
        let next = confirm.saturating_add(1);
        (next, next >= 2)
    }
}

/// Minimize-onset guard (story #29, live-verified 2026-08-19): the AX
/// tree reports minimize only at genie-animation END (`AXMinimized`
/// flips ~594ms after the trigger; the AX frame never moves during the
/// animation), but the WindowServer's CG window bounds animate from
/// the genie's FIRST frame. Polling `CGWindowListCopyWindowInfo`
/// (public API, ~0.3ms/tick, gated to run only while detected) and
/// comparing the target's on-screen bounds against the AX frame
/// detects onset within ~2-3 polls — the overlay hides as the window
/// starts shrinking instead of floating through the whole animation.
/// The end-of-animation AX notifications drive the not-detected
/// transition and the re-show on restore, so this guard only ever
/// fires the HIDE. It defers while the follow loop is armed
/// (drag/resize subsume it — their onset also departs bounds until the
/// AX frame catches up) and clears the flag itself when bounds return
/// to rest, so a false positive can't wedge the overlay hidden
/// (accepted residual risk, 2026-08-22 review: a PERSISTENTLY
/// departing wrong-CG-pick while detected would defer the rest-clear
/// indefinitely — bounded in practice by detection folding on app
/// switch/minimize, and no live occurrence to date). Also
/// owns the space-hidden flag (story #31) — same CG poll, see
/// `space_step`. Runs for the process lifetime.
fn minimize_guard(app: AppHandle) {
    let mut confirm: u32 = 0;
    let mut space_confirm: u32 = 0;
    loop {
        thread::sleep(FOLLOW_POLL);
        if hub().follow_active.load(Ordering::Acquire) {
            confirm = 0;
            space_confirm = 0;
            continue;
        }
        let Some(state) = app.try_state::<DetectServer>() else {
            continue;
        };
        let (pid, ax_frame, detected, motion, target_fs, space_hidden) = {
            let g = state.0.lock().unwrap();
            (
                g.last_pid,
                g.frame.clone(),
                g.detected,
                g.motion,
                g.target_fullscreen,
                g.space_hidden,
            )
        };
        let Some(pid) = pid.filter(|_| detected) else {
            confirm = 0;
            space_confirm = 0;
            continue;
        };
        // Closest-to-AX-frame CG pick (see cg_front_bounds): a persistent
        // wrong window would hold the departure signal and wedge motion.
        let cg = ax_frame
            .as_ref()
            .and_then(|ax| unsafe { ax::cg_front_bounds(pid, ax) });
        // Space-hidden first (it also consumes cg): with the target
        // fullscreen and off-screen there is nothing for the departure
        // heuristic to compare against anyway.
        let (next_space_confirm, hidden_now) = space_step(target_fs, cg.is_some(), space_confirm);
        space_confirm = next_space_confirm;
        if hidden_now != space_hidden {
            set_space_hidden(&app, hidden_now);
        }
        let departing = match (ax_frame.as_ref(), cg) {
            (Some(ax), Some(cg)) => bounds_depart(ax, cg),
            _ => false,
        };
        // Two-poll confirmation both ways: enter/leave the hidden state
        // only on sustained departure / sustained rest.
        if departing {
            confirm = confirm.saturating_add(1);
            if confirm >= 2 && !motion {
                set_motion_owned(&app, true, MotionOwner::Guard, false, "minimize departure");
            }
        } else {
            confirm = 0;
            if motion {
                // Bounds back at rest (false positive, or the animation
                // ended without the AX notifications landing): reshow.
                set_motion_owned(&app, false, MotionOwner::Guard, false, "minimize rest");
            }
        }
    }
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
    if let Some(req) =
        dispatch_if_current(ctx.epoch, hub().current_epoch.load(Ordering::Acquire), req)
    {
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

    // ---- latest-wins drain ----

    #[test]
    fn drain_keeps_only_the_latest_request() {
        let (tx, rx) = mpsc::channel();
        for pid in 1..=5 {
            tx.send(ReEval::Change { pid, gen: 0 }).unwrap();
        }
        // Same shape as the eval worker: one blocking recv, then a
        // try_recv drain keeping the last.
        let mut req = rx.recv().unwrap();
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        assert_eq!(req, ReEval::Change { pid: 5, gen: 0 });
    }

    #[test]
    fn drain_collapses_mixed_kinds_to_the_latest() {
        let (tx, rx) = mpsc::channel();
        tx.send(ReEval::Change { pid: 9, gen: 1 }).unwrap();
        tx.send(ReEval::FocusPick { pid: 9, gen: 2 }).unwrap();
        let mut req = rx.recv().unwrap();
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        assert_eq!(req, ReEval::FocusPick { pid: 9, gen: 2 });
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

    // ---- eval_decision table ----

    #[test]
    fn decision_cleared_after_failures_clears() {
        assert_eq!(
            eval_decision(
                ApplyOutcome::ClearedAfterFailures,
                true,
                false,
                false,
                false,
                true
            ),
            Decision::Clear
        );
    }

    #[test]
    fn decision_stale_and_demoted_trust_are_ignored() {
        // Maximal other-inputs: stale/trust outcomes win regardless.
        assert_eq!(
            eval_decision(ApplyOutcome::Stale, true, true, true, true, true),
            Decision::None
        );
        assert_eq!(
            eval_decision(ApplyOutcome::DemotedTrust, true, true, true, true, true),
            Decision::None
        );
    }

    #[test]
    fn decision_updated_non_candidate_clears() {
        // Switched to Finder while a mail observer is attached: the old
        // app's event stream is pure waste — even when a gen refresh
        // would otherwise retarget.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, true, false, true, false),
            Decision::Clear
        );
    }

    #[test]
    fn decision_updated_with_element_and_new_pid_retargets() {
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, true, false, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_focus_pick_retargets_even_for_same_pid() {
        // A focus pick selected a new window in the SAME app: the
        // observer must follow the new window element.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, false, true, false, true),
            Decision::Retarget
        );
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, true, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_gen_ahead_retargets_for_same_pid() {
        // The gen-refresh trigger: a same-app re-activation (e.g. popover
        // close) bumped the state gen past the attached ctx's gen —
        // without this, every push evaluation would be discarded as
        // stale forever. Re-attach with the fresh gen.
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, false, true, true),
            Decision::Retarget
        );
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, false, false, true, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_steady_state_same_pid_does_not_retarget() {
        // THE no-churn invariant: NoChange + same pid + not a focus pick
        // + current gen must not re-attach, no matter what else is true.
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, false, false, true),
            Decision::None
        );
    }

    #[test]
    fn decision_nochange_with_element_and_new_pid_retargets() {
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, true, false, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_without_element_never_retargets() {
        // e.g. the AXWindows[0] borrowed path: nothing safe to attach to.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, false, true, true, true, true),
            Decision::None
        );
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, false, false, false, false, true),
            Decision::None
        );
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

    // ---- stable_next (follow stability counter) ----

    #[test]
    fn stable_next_updated_resets_the_counter() {
        assert_eq!(stable_next(FrameOutcome::Updated, 0), Some(0));
        assert_eq!(
            stable_next(FrameOutcome::Updated, FOLLOW_STABLE_POLLS - 1),
            Some(0)
        );
    }

    #[test]
    fn stable_next_nochange_counts_up_to_the_limit_then_exits() {
        assert_eq!(stable_next(FrameOutcome::NoChange, 0), Some(1));
        assert_eq!(
            stable_next(FrameOutcome::NoChange, FOLLOW_STABLE_POLLS - 2),
            Some(FOLLOW_STABLE_POLLS - 1)
        );
        // The poll that reaches the limit returns None: exit.
        assert_eq!(
            stable_next(FrameOutcome::NoChange, FOLLOW_STABLE_POLLS - 1),
            None
        );
    }

    #[test]
    fn stable_next_skipped_leaves_the_counter_alone() {
        // Caller exits to a full evaluation on Skipped regardless.
        assert_eq!(stable_next(FrameOutcome::Skipped, 5), Some(5));
    }

    // ---- show_at_rest (follow rest-exit gate) ----

    #[test]
    fn show_at_rest_requires_both_stillness_and_release() {
        // Still + button up → re-show (programmatic moves: no button
        // ever held, behaves exactly like the pre-gate code).
        assert!(show_at_rest(true, false));
        // Mid-drag pause: still frame but button held → stay hidden.
        assert!(!show_at_rest(true, true));
        // Still moving, button irrelevant → hidden.
        assert!(!show_at_rest(false, false));
        assert!(!show_at_rest(false, true));
    }

    // ---- title_bar_pressed (press watcher hit test) ----

    fn win_frame() -> super::super::Frame {
        frame_at(100.0, 200.0, 800.0, 600.0)
    }

    #[test]
    fn title_bar_press_inside_band_hits() {
        let f = win_frame();
        // Top-left corner of the window and mid-title-bar both count.
        assert!(title_bar_pressed(&f, (100.0, 200.0), true));
        assert!(title_bar_pressed(&f, (500.0, 214.0), true));
        // The last pixel of the band is in; the first pixel below it is
        // page content (half-open range).
        assert!(title_bar_pressed(&f, (500.0, 227.99), true));
        assert!(!title_bar_pressed(&f, (500.0, 228.0), true));
    }

    #[test]
    fn title_bar_press_outside_window_misses() {
        let f = win_frame();
        // Page body well below the band, above/left/right of the frame.
        assert!(!title_bar_pressed(&f, (500.0, 400.0), true));
        assert!(!title_bar_pressed(&f, (500.0, 150.0), true));
        assert!(!title_bar_pressed(&f, (50.0, 210.0), true));
        assert!(!title_bar_pressed(&f, (950.0, 210.0), true));
    }

    #[test]
    fn title_bar_press_requires_button_down() {
        let f = win_frame();
        // Cursor hovering the title bar with no button: no hide.
        assert!(!title_bar_pressed(&f, (500.0, 210.0), false));
    }

    // ---- scavenge_orphan (dead-follow heal) ----

    #[test]
    fn scavenge_heals_only_dead_follow_episodes() {
        use super::MotionOwner as M;
        // The live-found wedge: follow armed, follow thread gone, button
        // up → heal.
        assert!(scavenge_orphan(true, M::Follow, false, false));
        // Live follow still running → it owns the clear.
        assert!(!scavenge_orphan(true, M::Follow, true, false));
        // Button still held → wait for release.
        assert!(!scavenge_orphan(true, M::Follow, false, true));
        // Other owners' episodes are not ours to heal.
        assert!(!scavenge_orphan(true, M::Press, false, false));
        assert!(!scavenge_orphan(true, M::Guard, false, false));
        // Nothing armed → nothing to do.
        assert!(!scavenge_orphan(false, M::Follow, false, false));
    }

    // ---- press_should_reconcile (press-watch ownership) ----

    #[test]
    fn press_reconcile_waits_for_follow_gone_and_button_up() {
        // Plain click release: no follow, button up → reconcile.
        assert!(press_should_reconcile(false, false));
        // Follow episode running (drag): it owns the re-show → wait,
        // even after the button is up (its rest exit clears first).
        assert!(!press_should_reconcile(true, false));
        // Still holding (mid-drag or mid-press) → hidden either way.
        assert!(!press_should_reconcile(false, true));
        assert!(!press_should_reconcile(true, true));
    }

    // ---- bounds_depart (minimize-onset heuristic) ----

    fn frame_at(x: f64, y: f64, w: f64, h: f64) -> super::super::Frame {
        super::super::Frame {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn bounds_depart_quiet_while_bounds_match_the_ax_frame() {
        let ax = frame_at(281.0, 30.0, 1324.0, 940.0);
        // Rest state: CG == AX exactly, and small drift (float noise, or
        // a resize the AX frame catches on the next poll).
        assert!(!bounds_depart(&ax, (281.0, 30.0, 1324.0, 940.0)));
        assert!(!bounds_depart(&ax, (283.0, 32.0, 1322.0, 940.0)));
    }

    #[test]
    fn bounds_depart_fires_on_genie_onset_shrink() {
        let ax = frame_at(281.0, 30.0, 1324.0, 940.0);
        // ~80ms into the genie (measured live): the bounds have left the
        // AX frame far behind on multiple axes.
        assert!(bounds_depart(&ax, (293.0, 92.0, 1312.0, 941.0)));
        assert!(bounds_depart(&ax, (664.0, 395.0, 926.0, 656.0)));
    }

    #[test]
    fn bounds_depart_axis_thresholds() {
        let ax = frame_at(0.0, 0.0, 1000.0, 800.0);
        // Just under on one axis: quiet. Over on any single axis: fires.
        assert!(!bounds_depart(&ax, (48.0, 0.0, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (48.1, 0.0, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 48.1, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 0.0, 1048.1, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 0.0, 1000.0, 848.1)));
    }

    // ---- space_step (fullscreen space-hidden, story #31) ----

    #[test]
    fn space_step_never_hides_when_target_not_fullscreen() {
        // Normal spaces: the CG window off-screen just means minimized or
        // quit — the detect pipeline owns those transitions.
        assert_eq!(space_step(false, false, 5), (0, false));
        assert_eq!(space_step(false, true, 2), (0, false));
    }

    #[test]
    fn space_step_fullscreen_bounds_present_shows() {
        assert_eq!(space_step(true, true, 3), (0, false));
    }

    #[test]
    fn space_step_fullscreen_bounds_gone_needs_two_polls() {
        // First absent poll: counting. Second: hidden.
        assert_eq!(space_step(true, false, 0), (1, false));
        assert_eq!(space_step(true, false, 1), (2, true));
        assert_eq!(space_step(true, false, 2), (3, true));
    }
}
