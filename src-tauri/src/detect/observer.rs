//! Frontmost pipeline: the NSWorkspace did-activate observer (registered on
//! the main thread), the worker-thread evaluation that classifies the
//! activated app, AX-queries its window, and folds the result into the
//! detector state, plus the watchdog poller (in-app tab changes) and the
//! Accessibility trust poller.

use std::ptr::NonNull;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use accessibility_sys::kAXErrorAPIDisabled;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{NSDictionary, NSNotification, NSString};
use tauri::{AppHandle, Emitter, Manager};

use super::ax::{ax_window, is_trusted};
use super::classify::{classify, is_gmail, ClientKind};
use super::window_observer;
use super::{
    apply_evaluation, emit_now, gate_minimize, minimize_fold, set_motion_owned, status_of,
    ApplyOutcome, DetectPhase, DetectServer, Frame, MailKind, MinimizeFold, MotionOwner,
    DETECT_EVENT,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Watchdog cadence: a PURE safety net under the push-based window
/// observer — it only needs to catch what push events miss
/// (a minimized-window app whose lookups persistently fail, a dead pid,
/// a notification the AX server dropped) and to re-assert state, so
/// 750ms bounds worst-case staleness at near-zero cost while the
/// AXObserver notifications carry the sub-frame tracking.
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(750);

// ---- frontmost pipeline ----

/// Emit an Updated snapshot while the state lock is held (see status_of:
/// events must serialize with writes), with the change-only summary log.
/// Shared by the full pipeline and the frame-only follow fast path.
fn emit_updated(g: &super::DetectInner, app: &AppHandle) {
    let snap = status_of(g);
    let frame_str = match &snap.frame {
        Some(f) => format!("{},{} {}×{}", f.x, f.y, f.width, f.height),
        None => "-".into(),
    };
    eprintln!(
        "[anymatter:detect] frontmost bundle={} name={} kind={} detected={} frame={}",
        snap.bundle_id.as_deref().unwrap_or("-"),
        snap.app_name.as_deref().unwrap_or("-"),
        match snap.kind {
            Some(MailKind::AppleMail) => "apple_mail",
            Some(MailKind::Outlook) => "outlook",
            Some(MailKind::MailClient) => "mail_client",
            Some(MailKind::GmailBrowser) => "gmail_browser",
            None => "none",
        },
        snap.detected,
        frame_str
    );
    let _ = app.emit(DETECT_EVENT, snap);
}

/// Outcome of a frame-only follow update — drives the follow loop's
/// control flow (keep polling / stable exit / fall back to a full eval).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum FrameOutcome {
    /// Frame moved ≥0.5pt: state updated and emitted.
    Updated,
    /// Frame unchanged within dedupe tolerance.
    NoChange,
    /// The fast path's guards failed (detection superseded, undetected,
    /// pid mismatch) or the fold went stale: the caller must fall back
    /// to a full `evaluate`.
    Skipped,
}

/// Frame-only fast path for follow mode: apply a freshly polled frame
/// to the CURRENT detection without re-classifying or re-picking the
/// window — one attribute read per tick instead of the full pipeline.
/// Valid only while the detection is still the one the
/// follow loop armed against (same pid, still detected, gen not
/// superseded); the gen guard keeps a follow poll that raced an app
/// switch from resurrecting the old detection (verbatim-gens discipline
/// — never clamp). `emit` is false once motion is armed: the overlay is
/// hidden for the duration, so per-poll emits are pure churn — the
/// arming/clearing `set_motion_owned` transitions carry the two events the UI
/// actually needs.
pub(super) fn evaluate_frame(
    app: &AppHandle,
    pid: i32,
    my_gen: u64,
    frame: Frame,
    emit: bool,
) -> FrameOutcome {
    let Some(state) = app.try_state::<DetectServer>() else {
        return FrameOutcome::Skipped;
    };
    let mut g = state.0.lock().unwrap();
    if g.last_pid != Some(pid) || !g.detected || my_gen < g.gen {
        return FrameOutcome::Skipped;
    }
    // Clone the identity out: apply_evaluation takes &mut g alongside
    // the borrowed identity refs, so they cannot alias g's own fields.
    let bundle_id = g.bundle_id.clone();
    let app_name = g.app_name.clone();
    let kind = g.kind.clone();
    // Frame-only: the stored fullscreen state rides unchanged (the fast
    // path never re-reads the attribute — fullscreen flips land via the
    // stability-exit full evaluation).
    let fullscreen = g.target_fullscreen;
    let outcome = apply_evaluation(
        &mut g,
        pid,
        &bundle_id,
        &app_name,
        kind,
        true,
        Some(frame),
        fullscreen,
        true,
        false,
        my_gen,
    );
    match outcome {
        ApplyOutcome::Updated => {
            if emit {
                emit_updated(&g, app);
            }
            FrameOutcome::Updated
        }
        ApplyOutcome::NoChange => FrameOutcome::NoChange,
        // Stale/trust edges the guards didn't catch: fall back.
        _ => FrameOutcome::Skipped,
    }
}

/// Worker half of the pipeline: classify, AX-query, update state, emit. Runs
/// off the main thread because AX queries are Mach IPC (a few ms each) and a
/// hung target app must never freeze our UI.
///
/// `my_gen` is the activation generation this evaluation was spawned with;
/// writes from older generations are discarded so a slow AX query for a
/// previously-frontmost app can never overwrite newer state (which the
/// watchdog would then keep re-asserting).
///
/// `focus_pick` marks evaluations spawned by the window observer's
/// focused-window-changed push event: they re-attach the push observer
/// even for the same pid, because the app focused a different window
/// element. Watchdog and activation evaluations pass false.
pub(super) fn evaluate(
    app: AppHandle,
    pid: i32,
    bundle_id: Option<String>,
    app_name: Option<String>,
    my_gen: u64,
    focus_pick: bool,
) {
    // Ignore our own activations: opening our main window steals focus
    // and fires didActivate for AnyMatter itself, which would wipe the
    // detection state the user is trying to read. When the window hides,
    // macOS re-activates the app underneath, so the "last non-self
    // frontmost app" shown here stays accurate.
    if pid == std::process::id() as i32 {
        eprintln!("[anymatter:detect] ignoring self activation");
        return;
    }
    // NOTE: never log window titles — tab titles are browsing history and
    // frequently contain email addresses (PII).
    let classified = bundle_id.as_deref().and_then(classify);
    // Only candidates get push observation: a non-candidate's window events
    // are pure waste (nothing to detect there).
    let candidate = classified.is_some();
    let (kind, detected, frame, fullscreen, ax_ok, trust_lost, element, minimized) =
        match classified {
            // Native clients (Apple Mail, Outlook, third-party) all take the
            // same path: direct detection by bundle id, frame query, no title
            // heuristic.
            Some(kind @ (ClientKind::AppleMail | ClientKind::Outlook | ClientKind::MailClient)) => {
                let mail_kind = kind.mail_kind();
                match unsafe { ax_window(pid) } {
                    Ok(w) => {
                        // The owned window element rides along on every Ok path
                        // (minimized included — un-minimize is exactly the push
                        // event we want to catch) for the window observer.
                        let element = w.element;
                        if w.minimized {
                            // Minimized: the app is alive but nothing is
                            // visible — not detected, yet not an AX failure
                            // (ax_ok stays true so the failure streak doesn't
                            // grow; the deminiaturize push event re-detects).
                            (
                                Some(mail_kind),
                                false,
                                None,
                                false,
                                true,
                                false,
                                element,
                                true,
                            )
                        } else {
                            (
                                Some(mail_kind),
                                true,
                                Some(w.frame),
                                w.fullscreen,
                                true,
                                false,
                                element,
                                false,
                            )
                        }
                    }
                    Err(e) if e.code == kAXErrorAPIDisabled => (
                        Some(mail_kind),
                        false,
                        None,
                        false,
                        false,
                        true,
                        None,
                        false,
                    ),
                    Err(e) => {
                        eprintln!("[anymatter:detect] ax error (mail app): {}", e.msg);
                        (
                            Some(mail_kind),
                            false,
                            None,
                            false,
                            false,
                            false,
                            None,
                            false,
                        )
                    }
                }
            }
            Some(ClientKind::Browser) => match unsafe { ax_window(pid) } {
                Ok(w) => {
                    let element = w.element;
                    if !w.minimized && is_gmail(&w.title) {
                        (
                            Some(MailKind::GmailBrowser),
                            true,
                            Some(w.frame),
                            w.fullscreen,
                            true,
                            false,
                            element,
                            false,
                        )
                    } else {
                        (None, false, None, false, true, false, element, w.minimized)
                    }
                }
                Err(e) if e.code == kAXErrorAPIDisabled => {
                    (None, false, None, false, false, true, None, false)
                }
                Err(e) => {
                    eprintln!("[anymatter:detect] ax error (browser): {}", e.msg);
                    (None, false, None, false, false, false, None, false)
                }
            },
            None => (None, false, None, false, true, false, None, false),
        };

    if trust_lost {
        eprintln!("[anymatter:detect] accessibility trust lost");
    }

    let Some(state) = app.try_state::<DetectServer>() else {
        return;
    };
    let (outcome, minimize) = {
        let mut g = state.0.lock().unwrap();
        let (prev_pid, prev_detected) = (g.last_pid, g.detected);
        // Minimize onset/restore from the fold itself (the evaluation
        // sees the window's minimized flag; the guard poller only
        // backstops this). Computed before `apply_evaluation` consumes
        // `kind`; only applied when the fold actually landed. The
        // motion write itself happens after the lock — its writer takes
        // the same lock.
        let minimize = minimize_fold(
            prev_pid,
            prev_detected,
            pid,
            kind.as_ref(),
            ax_ok,
            minimized,
            detected,
        );
        let outcome = apply_evaluation(
            &mut g, pid, &bundle_id, &app_name, kind, detected, frame, fullscreen, ax_ok,
            trust_lost, my_gen,
        );
        let minimize = gate_minimize(outcome, minimize);
        match outcome {
            ApplyOutcome::Stale => eprintln!(
                "[anymatter:detect] discarding stale evaluation (gen {my_gen} < {})",
                g.gen
            ),
            ApplyOutcome::ClearedAfterFailures => {
                eprintln!("[anymatter:detect] giving up on app after repeated AX failures");
                let _ = app.emit(DETECT_EVENT, status_of(&g));
            }
            ApplyOutcome::Updated => {
                // Emit while still holding the lock (see status_of) so the
                // event stream can't interleave out of order with competing
                // writers (log + emit live in emit_updated).
                emit_updated(&g, &app);
            }
            ApplyOutcome::DemotedTrust => {
                // Accessibility trust was revoked while watching: surface it
                // in the UI; the poller re-armed below resumes watching
                // without a relaunch once trust is re-granted.
                let _ = app.emit(DETECT_EVENT, status_of(&g));
            }
            ApplyOutcome::NoChange => {}
        }
        (outcome, minimize)
    };
    match minimize {
        MinimizeFold::Departure => {
            set_motion_owned(
                &app,
                true,
                MotionOwner::Guard,
                false,
                "minimize departure (eval fold)",
            );
        }
        MinimizeFold::Restore => {
            set_motion_owned(
                &app,
                false,
                MotionOwner::Guard,
                false,
                "minimize rest (eval fold)",
            );
        }
        MinimizeFold::None => {}
    }
    if matches!(outcome, ApplyOutcome::DemotedTrust) {
        spawn_trust_poller(app.clone());
    }
    // Push-observer steering: fold this evaluation's outcome
    // into the window-observer attach state — AFTER the state lock, so
    // observer bookkeeping never extends the detector's critical section.
    window_observer::handle_eval_outcome(
        pid,
        my_gen,
        outcome,
        element,
        candidate,
        focus_pick,
        (&bundle_id, &app_name),
    );
}

/// Watchdog poller: a pure safety net under the push-based window
/// observer — re-evaluate the frontmost app when it is an email-client
/// candidate (Mail/Outlook/browser) so minimized windows,
/// dead pids, and any push event the AX server dropped still surface
/// within 750ms. Non-candidates idle at zero cost — nothing to detect
/// while e.g. Finder is frontmost. Runs for app lifetime alongside the
/// observer threads.
fn spawn_watchdog(app: AppHandle) {
    thread::spawn(move || loop {
        thread::sleep(WATCH_POLL_INTERVAL);
        let Some(state) = app.try_state::<DetectServer>() else {
            return;
        };
        let eval = {
            let g = state.0.lock().unwrap();
            if g.phase != DetectPhase::Watching {
                continue;
            }
            // Motion standdown: while a drag/resize/minimize animation is
            // in flight the follow loop / minimize guard own updates (and
            // their emits are suppressed) — a watchdog evaluation here
            // would emit settled state mid-motion and flash the hidden
            // overlay back on every 750ms tick.
            if g.motion {
                continue;
            }
            // Only poll candidates: re-querying a non-candidate frontmost app
            // cannot produce a detection and wastes AX round-trips. The
            // current generation makes the resulting write discardable if a
            // real activation supersedes it mid-query.
            match (g.last_pid, g.bundle_id.as_deref().and_then(classify), g.gen) {
                (Some(pid), Some(_), gen) => {
                    Some((pid, g.bundle_id.clone(), g.app_name.clone(), gen))
                }
                _ => None,
            }
        };
        if let Some((pid, bundle_id, app_name, gen)) = eval {
            evaluate(app.clone(), pid, bundle_id, app_name, gen, false);
        }
    });
}

/// Pure activation-gen policy: a real activation advances the
/// generation — its evaluation will fold state, and older in-flight
/// evaluations must not overwrite it. A self activation carries the
/// current gen unchanged: its evaluation returns at the self check
/// without writing, and bumping anyway would stale-discard every push
/// evaluation of the still-attached app (their ctx gen is frozen at
/// attach time) until some gen-current evaluation lands — with our
/// main window holding focus, none does.
fn activation_gen(current: u64, is_self: bool) -> u64 {
    if is_self {
        current
    } else {
        current + 1
    }
}

/// Copy the running app's pid/bundle/name to owned values (thread-safe
/// reads) and hand off to the worker thread.
fn spawn_eval(app: &AppHandle, run: &NSRunningApplication) {
    let pid = run.processIdentifier();
    let bundle_id = run.bundleIdentifier().map(|s| s.to_string());
    let app_name = run.localizedName().map(|s| s.to_string());
    let is_self = pid as u32 == std::process::id();
    let gen = app
        .try_state::<DetectServer>()
        .map(|s| {
            let mut g = s.0.lock().unwrap();
            g.gen = activation_gen(g.gen, is_self);
            g.gen
        })
        .unwrap_or(0);
    let app = app.clone();
    thread::spawn(move || evaluate(app, pid, bundle_id, app_name, gen, false));
}

// UI hook injected once by the composition root before the
// activation observer can fire — detect never imports ui. A missing
// hook is the callee's own absent-state no-op.
static ON_APP_ACTIVATION: OnceLock<fn(&AppHandle, bool)> = OnceLock::new();

/// One-shot registration from the composition root (lib.rs setup).
/// Benign by construction: called once before the observer registers,
/// and a second `set` is ignored (first registration wins).
pub(super) fn register_ui_hooks(on_app_activation: fn(&AppHandle, bool)) {
    let _ = ON_APP_ACTIVATION.set(on_app_activation);
}

/// Main-thread callback for each app activation.
fn handle_activation(app: &AppHandle, note: NonNull<NSNotification>) {
    // SAFETY: the notification object is alive for the duration of the callback.
    let Some(user_info) = unsafe { note.as_ref() }.userInfo() else {
        return;
    };
    // userInfo() types the dict as <AnyObject, AnyObject>; re-type the KEY
    // generic to NSString. NSDictionary's type parameters are Rust-side
    // phantoms (zero-sized), so this cast changes nothing at runtime.
    let dict: Retained<NSDictionary<NSString, AnyObject>> =
        unsafe { Retained::cast_unchecked(user_info) };
    let Some(app_obj) = dict.objectForKey(unsafe { NSWorkspaceApplicationKey }) else {
        return;
    };
    let Some(run) = app_obj.downcast_ref::<NSRunningApplication>() else {
        return;
    };
    // Level choreography for the over-mail reply panel (see the
    // registered on_app_activation hook): self-activation drops it to
    // normal (active app, IME-safe); any other app activating floats
    // it back (visible above mail). Activation-only — the watchdog
    // poll never runs this.
    let is_self = run.processIdentifier() as u32 == std::process::id();
    if let Some(on_app_activation) = ON_APP_ACTIVATION.get() {
        on_app_activation(app, is_self);
    }
    spawn_eval(app, run);
}

/// Register the did-activate observer and evaluate the current frontmost
/// app. Must run on the main thread (see start_watching).
fn watch(app: AppHandle) {
    // Single-call invariant: a second registration would duplicate every
    // event and spawn a second watchdog.
    if let Some(s) = app.try_state::<DetectServer>() {
        if s.0.lock().unwrap().phase == DetectPhase::Watching {
            return;
        }
    }
    // SAFETY: reading the extern static copies the &'static notification name.
    let name = unsafe { NSWorkspaceDidActivateApplicationNotification };
    let block_app = app.clone();
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        // A panic must not unwind through the ObjC block trampoline — that is
        // UB in unwind builds (release aborts anyway). Contain it here.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_activation(&block_app, note);
        }))
        .is_err()
        {
            eprintln!("[anymatter:detect] observer callback panicked");
        }
    });
    // SAFETY: the notification center copies the block, so it stays invokable
    // after this function returns. The returned token keeps the observation
    // registered for as long as it is alive; it is deliberately leaked —
    // observation lasts for the app's lifetime and process exit reclaims it.
    let token = unsafe {
        NSWorkspace::sharedWorkspace()
            .notificationCenter()
            .addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    std::mem::forget(token);

    if let Some(s) = app.try_state::<DetectServer>() {
        s.0.lock().unwrap().phase = DetectPhase::Watching;
    }
    emit_now(&app);
    eprintln!("[anymatter:detect] observer registered");

    spawn_watchdog(app.clone());

    // Push tracking: AXObserver notifications on the detected app's
    // window feed the same evaluation pipeline; the watchdog spawned
    // above becomes its safety net. Idempotent.
    window_observer::start(&app);

    if let Some(run) = NSWorkspace::sharedWorkspace().frontmostApplication() {
        spawn_eval(&app, &run);
    }
}

/// Hop to the main thread to register the observer: Tauri commands may run on
/// any thread, but NSWorkspace notifications are observed on (and delivered
/// by) the main thread's workspace notification center.
pub(super) fn start_watching(app: &AppHandle) {
    let main_app = app.clone();
    let watch_app = app.clone();
    let _ = main_app.run_on_main_thread(move || watch(watch_app));
}

/// Poll until Accessibility trust is granted, then start watching. Threads
/// die with the process — no explicit shutdown is needed.
pub(super) fn spawn_trust_poller(app: AppHandle) {
    thread::spawn(move || loop {
        thread::sleep(POLL_INTERVAL);
        if is_trusted() {
            eprintln!("[anymatter:detect] poller: trust granted");
            start_watching(&app);
            return;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- activation_gen (self-activation gen policy) ----

    #[test]
    fn activation_gen_advances_for_real_activations() {
        assert_eq!(activation_gen(0, false), 1);
        assert_eq!(activation_gen(1, false), 2);
    }

    #[test]
    fn activation_gen_self_carries_the_current_gen() {
        // The self evaluation never writes state; bumping would strand
        // every push evaluation of the attached app as permanently
        // stale (their ctx gen is frozen at attach time).
        assert_eq!(activation_gen(1, true), 1);
        assert_eq!(activation_gen(7, true), 7);
    }
}
