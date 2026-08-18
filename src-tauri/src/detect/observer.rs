//! Frontmost pipeline: the NSWorkspace did-activate observer (registered on
//! the main thread), the worker-thread evaluation that classifies the
//! activated app, AX-queries its window, and folds the result into the
//! detector state, plus the watchdog poller (in-app tab changes) and the
//! Accessibility trust poller.

use std::ptr::NonNull;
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
use super::{
    apply_evaluation, emit_now, status_of, ApplyOutcome, DetectPhase, DetectServer, MailKind,
    DETECT_EVENT,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Watchdog cadence: re-evaluate the frontmost candidate app this often so
/// in-app changes (tab switches, minimize) surface without any app-level
/// event. Bounds overlay staleness; AX queries are a few ms so the cost is
/// negligible. Polling stands in for AXObserver push events (see
/// spawn_watchdog for that plan).
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(200);

// ---- frontmost pipeline ----

/// Worker half of the pipeline: classify, AX-query, update state, emit. Runs
/// off the main thread because AX queries are Mach IPC (a few ms each) and a
/// hung target app must never freeze our UI.
///
/// `my_gen` is the activation generation this evaluation was spawned with;
/// writes from older generations are discarded so a slow AX query for a
/// previously-frontmost app can never overwrite newer state (which the
/// watchdog would then keep re-asserting).
fn evaluate(
    app: AppHandle,
    pid: i32,
    bundle_id: Option<String>,
    app_name: Option<String>,
    my_gen: u64,
) {
    // Ignore our own activations: opening the popover steals focus and fires
    // didActivate for AnyMatter itself, which would wipe the detection state
    // the user is trying to read. When the popover closes, macOS re-activates
    // the app underneath, so the "last non-self frontmost app" shown here
    // stays accurate.
    if pid == std::process::id() as i32 {
        eprintln!("[anymatter:detect] ignoring self activation");
        return;
    }
    // NOTE: never log window titles — tab titles are browsing history and
    // frequently contain email addresses (PII).
    let (kind, detected, frame, ax_ok, trust_lost) = match bundle_id.as_deref().and_then(classify) {
        // Native clients (Apple Mail, Outlook, third-party) all take the
        // same path: direct detection by bundle id, frame query, no title
        // heuristic.
        Some(kind @ (ClientKind::AppleMail | ClientKind::Outlook | ClientKind::MailClient)) => {
            let mail_kind = kind.mail_kind();
            match unsafe { ax_window(pid) } {
                Ok((frame, _, false)) => (Some(mail_kind), true, Some(frame), true, false),
                // Minimized: the app is alive but nothing is visible — not
                // detected, yet not an AX failure (ax_ok stays true so the
                // failure streak doesn't grow; the next watchdog tick after
                // unminimize re-detects).
                Ok(_) => (Some(mail_kind), false, None, true, false),
                Err(e) if e.code == kAXErrorAPIDisabled => {
                    (Some(mail_kind), false, None, false, true)
                }
                Err(e) => {
                    eprintln!("[anymatter:detect] ax error (mail app): {}", e.msg);
                    (Some(mail_kind), false, None, false, false)
                }
            }
        }
        Some(ClientKind::Browser) => match unsafe { ax_window(pid) } {
            Ok((frame, title, false)) if is_gmail(&title) => {
                (Some(MailKind::GmailBrowser), true, Some(frame), true, false)
            }
            Ok(_) => (None, false, None, true, false),
            Err(e) if e.code == kAXErrorAPIDisabled => (None, false, None, false, true),
            Err(e) => {
                eprintln!("[anymatter:detect] ax error (browser): {}", e.msg);
                (None, false, None, false, false)
            }
        },
        None => (None, false, None, true, false),
    };

    if trust_lost {
        eprintln!("[anymatter:detect] accessibility trust lost");
    }

    let Some(state) = app.try_state::<DetectServer>() else {
        return;
    };
    let outcome = {
        let mut g = state.0.lock().unwrap();
        let outcome = apply_evaluation(
            &mut g, pid, &bundle_id, &app_name, kind, detected, frame, ax_ok, trust_lost, my_gen,
        );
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
                // writers. Log first — emit consumes the snapshot.
                let snap = status_of(&g);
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
            ApplyOutcome::DemotedTrust => {
                // Accessibility trust was revoked while watching: surface it
                // in the UI; the poller re-armed below resumes watching
                // without a relaunch once trust is re-granted.
                let _ = app.emit(DETECT_EVENT, status_of(&g));
            }
            ApplyOutcome::NoChange => {}
        }
        outcome
    };
    if matches!(outcome, ApplyOutcome::DemotedTrust) {
        spawn_trust_poller(app.clone());
    }
}

/// Watchdog poller: app-level activation events miss in-app changes (tab
/// switches), so continuously re-evaluate the frontmost app when it is an
/// email-client candidate (Mail/Outlook/browser). Non-candidates idle at
/// zero cost — nothing to detect while e.g. Finder is frontmost. Runs for
/// app lifetime alongside the observer; a future AXObserver will provide
/// push-based move/title events for the overlay, with this poller kept as a
/// safety net.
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
            evaluate(app.clone(), pid, bundle_id, app_name, gen);
        }
    });
}

/// Copy the running app's pid/bundle/name to owned values (thread-safe
/// reads) and hand off to the worker thread.
fn spawn_eval(app: &AppHandle, run: &NSRunningApplication) {
    let pid = run.processIdentifier();
    let bundle_id = run.bundleIdentifier().map(|s| s.to_string());
    let app_name = run.localizedName().map(|s| s.to_string());
    // Bump the activation generation: in-flight evaluations for previously
    // frontmost apps become stale and are discarded at write time.
    let gen = app
        .try_state::<DetectServer>()
        .map(|s| {
            let mut g = s.0.lock().unwrap();
            g.gen += 1;
            g.gen
        })
        .unwrap_or(0);
    let app = app.clone();
    thread::spawn(move || evaluate(app, pid, bundle_id, app_name, gen));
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
