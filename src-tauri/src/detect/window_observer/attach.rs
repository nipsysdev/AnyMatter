use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use accessibility_sys::{
    kAXErrorSuccess, kAXFocusedWindowChangedNotification, kAXMovedNotification,
    kAXResizedNotification, kAXTitleChangedNotification, kAXUIElementDestroyedNotification,
    kAXWindowDeminiaturizedNotification, kAXWindowMiniaturizedNotification,
    AXObserverAddNotification, AXObserverCreate, AXObserverGetRunLoopSource, AXObserverRef,
    AXUIElementCreateApplication, AXUIElementRef, AXUIElementSetMessagingTimeout,
};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopSource};
use core_foundation::string::CFString;

use super::{ax_notification_callback, Cmd, Ctx, Hub, SendElement};

// ---- runloop thread ----

/// How long the runloop thread parks in `CFRunLoop::run_in_mode` before
/// re-checking the command channel. Observer callbacks are delivered
/// while parked with sub-millisecond latency; commands (retarget/clear)
/// wait at most one slice — imperceptible next to the 750ms watchdog.
const RUNLOOP_SLICE: Duration = Duration::from_millis(50);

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

pub(super) fn runloop_thread(hub: Arc<Hub>, cmd_rx: mpsc::Receiver<Cmd>, ready: mpsc::Sender<()>) {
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
                } => retarget(&hub, &rl, &mut st, pid, gen, window, bundle_id, app_name),
                Cmd::Clear => clear(&hub, &rl, &mut st),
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

/// Zero the hub's attach bookkeeping (pid, gen, follow window): the
/// shared tail of `clear` and of `retarget`'s failure paths, both of
/// which must leave the no-attach state behind them.
fn reset_attach_slots(hub: &Hub) {
    hub.last_attach_pid.store(0, Ordering::Release);
    hub.attached_gen.store(0, Ordering::Release);
    *hub.attached_window.lock().unwrap() = None;
}

/// Invalidate the old attach and build a fresh one for `pid` around the
/// owned `window` element. Change-only logging: exactly one line per
/// successful retarget (pid only — titles are PII).
// One flat parameter per input keeps the Retarget arm greppable (same
// rationale as apply_evaluation).
#[allow(clippy::too_many_arguments)]
fn retarget(
    hub: &Arc<Hub>,
    rl: &CFRunLoop,
    st: &mut AttachState,
    pid: i32,
    gen: u64,
    window: SendElement,
    bundle_id: Option<String>,
    app_name: Option<String>,
) {
    let Some(eval_tx) = hub.eval_tx.lock().unwrap().clone() else {
        return; // worker gone (shutdown) — nothing to attach for
    };
    // Invalidate old callbacks FIRST: anything already in flight from the
    // superseded attach fails the epoch check and no-ops.
    let epoch = hub.current_epoch.fetch_add(1, Ordering::AcqRel) + 1;
    detach(rl, st);
    // Per-attach refcon, leaked for the process lifetime (see Ctx).
    let ctx: &Ctx = Box::leak(Box::new(Ctx {
        epoch,
        gen,
        pid,
        eval_tx,
        hub: hub.clone(),
    }));
    let refcon: *mut c_void = ctx as *const Ctx as *mut c_void;

    let mut observer: AXObserverRef = std::ptr::null_mut();
    // SAFETY: out-param initialized by the call; result checked below.
    let err = unsafe { AXObserverCreate(pid, ax_notification_callback, &mut observer) };
    if err != kAXErrorSuccess || observer.is_null() {
        // Leave the no-observer state: the watchdog still covers the app,
        // and the next focus pick or app switch retries the attach.
        eprintln!("[anymatter:detect] window observer create failed (pid {pid}, ax error {err})");
        reset_attach_slots(hub);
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
        reset_attach_slots(hub);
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
    hub.last_attach_pid.store(pid, Ordering::Release);
    hub.attached_gen.store(gen, Ordering::Release);
    *hub.attached_window.lock().unwrap() = Some(window);
    *hub.last_identity.lock().unwrap() = (bundle_id, app_name);
    eprintln!("[anymatter:detect] window observer attached (pid {pid})");
}

/// Drop the attach entirely (target gone / non-candidate frontmost).
fn clear(hub: &Hub, rl: &CFRunLoop, st: &mut AttachState) {
    // Invalidate in-flight callbacks from the dying attach.
    let _ = hub.current_epoch.fetch_add(1, Ordering::AcqRel);
    detach(rl, st);
    reset_attach_slots(hub);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_attach_slots_zeroes_pid_gen_and_window() {
        let hub = Arc::new(Hub::new());
        hub.last_attach_pid.store(4242, Ordering::Release);
        hub.attached_gen.store(7, Ordering::Release);
        // Any retained CF object stands in for an attached element.
        *hub.attached_window.lock().unwrap() = Some(SendElement(CFString::new("x").as_CFType()));
        reset_attach_slots(&hub);
        assert_eq!(hub.last_attach_pid.load(Ordering::Acquire), 0);
        assert_eq!(hub.attached_gen.load(Ordering::Acquire), 0);
        assert!(hub.attached_window.lock().unwrap().is_none());
    }
}
