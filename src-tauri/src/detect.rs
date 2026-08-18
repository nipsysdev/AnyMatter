//! Email-client detection (spike story #6).
//!
//! Detects when a mail client becomes frontmost and reads its window frame:
//! an NSWorkspace did-activate observer (registered on the main thread) feeds
//! a worker-thread pipeline — classify by bundle id, for browsers apply a
//! Gmail window-title heuristic, then an AX query for the frontmost window's
//! frame. Because app-level activation events miss in-app changes (e.g.
//! switching browser tabs away from Gmail), a 500ms watchdog poller
//! re-evaluates the frontmost candidate app continuously — detection state
//! is a self-updating source of truth, never driven by UI events (the
//! overlay must appear/hide without any interaction). Permission-gated: the
//! Accessibility prompt is only shown when the user explicitly starts
//! detection; later launches auto-start quietly from the persisted flag.

use std::ffi::c_void;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use accessibility_sys::{
    kAXErrorAPIDisabled, kAXErrorCannotComplete, kAXErrorNoValue, kAXErrorSuccess,
    kAXFocusedWindowAttribute, kAXMainWindowAttribute, kAXTitleAttribute,
    kAXTrustedCheckOptionPrompt, kAXValueTypeCGRect, kAXWindowsAttribute, AXError,
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, AXUIElementCopyAttributeValue,
    AXUIElementCreateApplication, AXUIElementGetTypeID, AXUIElementRef,
    AXUIElementSetMessagingTimeout, AXValueGetTypeID, AXValueGetValue, AXValueRef,
};
use block2::RcBlock;
use core_foundation::array::CFArray;
use core_foundation::base::{CFGetTypeID, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{NSDictionary, NSNotification, NSString};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const DETECT_EVENT: &str = "detect://status";
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Watchdog cadence: re-evaluate the frontmost candidate app this often so
/// in-app changes (tab switches) surface without any app-level event. Bounds
/// overlay staleness; AX queries are a few ms so the cost is negligible.
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Consecutive AX failures before the watchdog gives up on the last app
/// (quit/crashed target → dead pid): stop polling it and clear the detection.
const AX_FAIL_LIMIT: u32 = 3;
// kAXFrameAttribute is missing from the published accessibility-sys 0.2.0
// (added upstream after release); its value is the plain attribute name.
const K_AX_FRAME_ATTRIBUTE: &str = "AXFrame";

/// Window frame in points with a top-left origin — the same coordinate space
/// as Tauri logical coordinates, so the overlay can use it without a Y flip.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Detector phase — serialized snake_case on the wire, matching the frontend
/// `DetectPhase` union in src/modules/detect/store.ts.
#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum DetectPhase {
    Off,
    NeedsPermission,
    Watching,
}

/// Detected mail client kind — serialized snake_case on the wire, matching
/// the frontend `kind` union in src/modules/detect/store.ts.
#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MailKind {
    AppleMail,
    Outlook,
    GmailBrowser,
}

/// Flat, frontend-friendly snapshot of the detector state.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectStatus {
    pub phase: DetectPhase,
    pub detected: bool,
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
    pub kind: Option<MailKind>,
    pub frame: Option<Frame>,
}

struct DetectInner {
    started: bool,
    phase: DetectPhase,
    detected: bool,
    app_name: Option<String>,
    bundle_id: Option<String>,
    kind: Option<MailKind>,
    frame: Option<Frame>,
    /// Last non-self frontmost app — the watchdog poller re-evaluates it.
    last_pid: Option<i32>,
    /// Monotonic activation generation. Bumped on every observer event;
    /// evaluations carry the generation they were spawned with and stale
    /// ones (older than the current state) are discarded — a slow AX query
    /// for a previously-frontmost app must never overwrite newer state.
    gen: u64,
    /// Consecutive AX failures for `last_pid` (see AX_FAIL_LIMIT).
    fail_streak: u32,
    /// Flag file recording the user's explicit one-time consent to detect.
    flag_path: std::path::PathBuf,
}

pub struct DetectServer(Mutex<DetectInner>);

impl DetectServer {
    pub fn new(flag_path: std::path::PathBuf) -> Self {
        Self(Mutex::new(DetectInner {
            started: false,
            phase: DetectPhase::Off,
            detected: false,
            app_name: None,
            bundle_id: None,
            kind: None,
            frame: None,
            last_pid: None,
            gen: 0,
            fail_streak: 0,
            flag_path,
        }))
    }

    fn snapshot(&self) -> DetectStatus {
        let g = self.0.lock().unwrap();
        status_of(&g)
    }
}

/// Build the frontend snapshot from a held lock — lets callers emit while
/// still holding the lock so events serialize with writes (otherwise two
/// racing evaluations could emit out of order and leave the frontend
/// rendering older state).
fn status_of(g: &DetectInner) -> DetectStatus {
    DetectStatus {
        phase: g.phase.clone(),
        detected: g.detected,
        app_name: g.app_name.clone(),
        bundle_id: g.bundle_id.clone(),
        kind: g.kind.clone(),
        frame: g.frame.clone(),
    }
}

/// Frames compare equal within half a point — repeated AX queries of an
/// unmoved window should be identical, but float noise must not spam events.
fn frame_eq(a: Option<&Frame>, b: Option<&Frame>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            (a.x - b.x).abs() < 0.5
                && (a.y - b.y).abs() < 0.5
                && (a.width - b.width).abs() < 0.5
                && (a.height - b.height).abs() < 0.5
        }
        _ => false,
    }
}

// ---- classification ----

#[derive(Debug, PartialEq, Eq)]
enum ClientKind {
    AppleMail,
    Outlook,
    Browser,
}

/// macOS browsers whose window title reflects the active tab's page title
/// (Chromium family inherits this; Firefox/Safari verified, DDG/Orion
/// WebKit-assumed). All are candidates for the Gmail title heuristic.
const BROWSER_BUNDLE_IDS: &[&str] = &[
    "com.apple.Safari",
    "com.google.Chrome",
    "org.chromium.Chromium",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "company.thebrowser.Browser", // Arc
    "org.mozilla.firefox",
    "com.operasoftware.Opera",
    "com.operasoftware.OperaGX",
    "com.vivaldi.Vivaldi",
    "com.duckduckgo.macos.browser",
    "com.kagi.kagimacOS", // Orion
];

/// Bundle-id classification. Browsers need a second (AX title) check to tell
/// whether the frontmost window is actually Gmail.
fn classify(bundle_id: &str) -> Option<ClientKind> {
    match bundle_id {
        "com.apple.mail" => Some(ClientKind::AppleMail),
        "com.microsoft.Outlook" => Some(ClientKind::Outlook),
        id if BROWSER_BUNDLE_IDS.contains(&id) => Some(ClientKind::Browser),
        _ => None,
    }
}

fn is_gmail(title: &str) -> bool {
    title.contains("Gmail") || (title.contains("Inbox") && title.contains('@'))
}

// ---- AX query ----

/// Map an AXError to a short reason; only the two interesting codes get
/// names, everything else keeps its raw code for greppability.
fn ax_error(err: AXError) -> String {
    if err == kAXErrorAPIDisabled {
        "accessibility permission missing".into()
    } else if err == kAXErrorCannotComplete {
        "app not responding".into()
    } else {
        format!("ax error {err}")
    }
}

/// AX failure carrying its raw code so callers can branch on specifics
/// (e.g. kAXErrorAPIDisabled → permission demotion).
struct AxErr {
    code: AXError,
    msg: String,
}

/// Copy one attribute as an owned CFType.
unsafe fn copy_attr(element: AXUIElementRef, name: &str) -> Result<CFType, AxErr> {
    let attr = CFString::new(name);
    let mut value: CFTypeRef = std::ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value);
    if err != kAXErrorSuccess {
        return Err(AxErr {
            code: err,
            msg: ax_error(err),
        });
    }
    if value.is_null() {
        return Err(AxErr {
            code: kAXErrorNoValue,
            msg: format!("attribute {name} is null"),
        });
    }
    Ok(CFType::wrap_under_create_rule(value))
}

/// Query the pid's frontmost window for (frame, title). Frame is in points
/// with a top-left origin — identical to Tauri logical coordinates.
///
/// CF ownership discipline: every Create/Copy below returns a +1 reference
/// that is immediately wrapped in a core-foundation RAII wrapper (create
/// rule, or get rule when borrowing an array element) so Drop CFReleases
/// exactly once — no manual CFRelease, no leaks, no double-frees; raw
/// pointers are used only while their wrapper is in scope.
unsafe fn ax_window(pid: i32) -> Result<(Frame, String), AxErr> {
    let app_raw = AXUIElementCreateApplication(pid);
    if app_raw.is_null() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "AXUIElementCreateApplication returned null".into(),
        });
    }
    let _app = CFType::wrap_under_create_rule(app_raw as CFTypeRef);
    // Bound AX Mach-IPC waits so a hung target app cannot stall the worker.
    let _ = AXUIElementSetMessagingTimeout(app_raw, 1.0);

    // Window pick: focused window, else main window, else first of AXWindows.
    let mut last_err = AxErr {
        code: kAXErrorCannotComplete,
        msg: "no window found".into(),
    };
    let window = match copy_attr(app_raw, kAXFocusedWindowAttribute) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("[anymatter:detect] ax focused-window: {}", e.msg);
            last_err = e;
            match copy_attr(app_raw, kAXMainWindowAttribute) {
                Ok(w) => Some(w),
                Err(e) => {
                    eprintln!("[anymatter:detect] ax main-window: {}", e.msg);
                    last_err = e;
                    match copy_attr(app_raw, kAXWindowsAttribute) {
                        Ok(v) => v
                            .downcast_into::<CFArray<*const c_void>>()
                            .and_then(|arr| arr.get(0).map(|item| *item))
                            // A hostile/buggy AX server could hand us a null
                            // array element — CFRetain(NULL) is UB.
                            .filter(|p| !p.is_null())
                            .map(|p| CFType::wrap_under_get_rule(p)),
                        Err(e) => {
                            eprintln!("[anymatter:detect] ax windows: {}", e.msg);
                            last_err = e;
                            None
                        }
                    }
                }
            }
        }
    };
    let Some(window) = window else {
        return Err(last_err);
    };
    // Validate the runtime type before the raw-pointer cast: a lying AX
    // server returning e.g. a CFString here would be type confusion in the
    // C framework (UB risk), not a clean error.
    if CFGetTypeID(window.as_CFTypeRef()) != AXUIElementGetTypeID() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "window attribute is not an AXUIElement".into(),
        });
    }
    let win_raw = window.as_CFTypeRef() as AXUIElementRef;
    // The messaging timeout is per-element: bound the window element's
    // queries too, or a hung app stalls each at the system default (~6s).
    let _ = AXUIElementSetMessagingTimeout(win_raw, 1.0);

    let frame_value = copy_attr(win_raw, K_AX_FRAME_ATTRIBUTE).map_err(|e| AxErr {
        code: e.code,
        msg: format!("frame: {}", e.msg),
    })?;
    if CFGetTypeID(frame_value.as_CFTypeRef()) != AXValueGetTypeID() {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "frame attribute is not an AXValue".into(),
        });
    }
    let mut rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 0.0, height: 0.0 },
    };
    if !AXValueGetValue(
        frame_value.as_CFTypeRef() as AXValueRef,
        kAXValueTypeCGRect,
        &mut rect as *mut CGRect as *mut c_void,
    ) {
        return Err(AxErr {
            code: kAXErrorCannotComplete,
            msg: "AXValueGetValue failed for frame".into(),
        });
    }

    let title = copy_attr(win_raw, kAXTitleAttribute)
        .ok()
        .and_then(|v| v.downcast_into::<CFString>())
        .map(|s| s.to_string())
        .unwrap_or_default();

    Ok((
        Frame {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        },
        title,
    ))
}

// ---- frontmost pipeline ----

/// Result of folding one evaluation into the detector state — drives the
/// caller's logging/emission so the state mutation itself stays pure and
/// unit-testable.
#[derive(Debug, PartialEq, Eq)]
enum ApplyOutcome {
    /// Older than the current generation: discarded without mutation.
    Stale,
    /// Accessibility trust revoked while watching: phase demoted to
    /// needs_permission.
    DemotedTrust,
    /// Repeated AX failures hit the limit: detection state cleared.
    ClearedAfterFailures,
    /// Identical to current state: nothing emitted (pid still refreshed).
    NoChange,
    /// State updated with the evaluated result.
    Updated,
}

/// Pure post-query decision: fold one evaluation (classification + AX query
/// result, tagged with its activation generation) into the detector state.
/// Performs NO IO — the caller applies logging/emission from the returned
/// outcome while still holding the state lock.
fn apply_evaluation(
    g: &mut DetectInner,
    pid: i32,
    bundle_id: &Option<String>,
    app_name: &Option<String>,
    kind: Option<MailKind>,
    detected: bool,
    frame: Option<Frame>,
    ax_ok: bool,
    trust_lost: bool,
    my_gen: u64,
) -> ApplyOutcome {
    if trust_lost {
        // Accessibility trust was revoked while watching: demote the phase so
        // the UI surfaces it. Nothing else may change on this path.
        if g.phase == DetectPhase::Watching {
            g.phase = DetectPhase::NeedsPermission;
            return ApplyOutcome::DemotedTrust;
        }
        return ApplyOutcome::NoChange;
    }
    // Discard stale evaluations: a newer activation already superseded this
    // one (its generation is higher).
    if my_gen < g.gen {
        return ApplyOutcome::Stale;
    }
    g.gen = my_gen;
    // The pid is ALWAYS refreshed, even when the result dedupes below: a
    // relaunched app gets a new pid with otherwise identical state, and the
    // watchdog must not keep polling the dead one.
    g.last_pid = Some(pid);
    // Repeated AX failures mean the target quit or its AX server died:
    // after a few strikes, stop polling it and clear the stale detection.
    if !ax_ok {
        g.fail_streak += 1;
        if g.fail_streak >= AX_FAIL_LIMIT {
            g.last_pid = None;
            g.detected = false;
            g.kind = None;
            g.frame = None;
            return ApplyOutcome::ClearedAfterFailures;
        }
    } else {
        g.fail_streak = 0;
    }
    // Dedupe: identical results must not emit events or log (change-only).
    if g.detected == detected
        && g.kind == kind
        && g.app_name == *app_name
        && g.bundle_id == *bundle_id
        && frame_eq(g.frame.as_ref(), frame.as_ref())
    {
        return ApplyOutcome::NoChange;
    }
    g.detected = detected;
    g.kind = kind;
    g.frame = frame;
    g.app_name = app_name.clone();
    g.bundle_id = bundle_id.clone();
    ApplyOutcome::Updated
}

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
    let (kind, detected, frame, ax_ok, trust_lost) = match bundle_id
        .as_deref()
        .and_then(classify)
    {
        Some(ClientKind::AppleMail) => match unsafe { ax_window(pid) } {
            Ok((frame, _)) => (Some(MailKind::AppleMail), true, Some(frame), true, false),
            Err(e) if e.code == kAXErrorAPIDisabled => {
                (Some(MailKind::AppleMail), false, None, false, true)
            }
            Err(e) => {
                eprintln!("[anymatter:detect] ax error (mail): {}", e.msg);
                (Some(MailKind::AppleMail), false, None, false, false)
            }
        },
        Some(ClientKind::Outlook) => match unsafe { ax_window(pid) } {
            Ok((frame, _)) => (Some(MailKind::Outlook), true, Some(frame), true, false),
            Err(e) if e.code == kAXErrorAPIDisabled => {
                (Some(MailKind::Outlook), false, None, false, true)
            }
            Err(e) => {
                eprintln!("[anymatter:detect] ax error (outlook): {}", e.msg);
                (Some(MailKind::Outlook), false, None, false, false)
            }
        },
        Some(ClientKind::Browser) => match unsafe { ax_window(pid) } {
            Ok((frame, title)) if is_gmail(&title) => {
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
            &mut g,
            pid,
            &bundle_id,
            &app_name,
            kind,
            detected,
            frame,
            ax_ok,
            trust_lost,
            my_gen,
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
/// app lifetime alongside the observer; story #9's AXObserver will provide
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
            match (
                g.last_pid,
                g.bundle_id.as_deref().and_then(classify),
                g.gen,
            ) {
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
    // registered for as long as it is alive; removal on shutdown is not
    // needed for the spike, so deliberately leak it (process exit reclaims
    // it).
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
fn start_watching(app: &AppHandle) {
    let main_app = app.clone();
    let watch_app = app.clone();
    let _ = main_app.run_on_main_thread(move || watch(watch_app));
}

/// One-shot: let macOS show the Accessibility trust prompt for this app.
unsafe fn show_trust_prompt() {
    // Get-rule wrapper retains the extern CFStringRef for the dict's lifetime.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    // Return value is current trust state (false here); the prompt is the side effect.
    let _ = unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
}

fn emit_now(app: &AppHandle) {
    if let Some(s) = app.try_state::<DetectServer>() {
        let _ = app.emit(DETECT_EVENT, s.snapshot());
    }
}

// ---- Tauri commands ----

#[tauri::command]
pub fn detect_status(state: tauri::State<'_, DetectServer>) -> DetectStatus {
    state.snapshot()
}

/// Shared start path. `allow_prompt` is false on auto-start: the gate
/// principle still holds — only an explicit user action may trigger the
/// system permission dialog.
fn start_internal(app: &AppHandle, allow_prompt: bool) {
    eprintln!("[anymatter:detect] start requested");

    if unsafe { AXIsProcessTrusted() } {
        start_watching(app);
        return;
    }

    if allow_prompt {
        eprintln!("[anymatter:detect] trust=false, showing accessibility prompt");
        unsafe { show_trust_prompt() };
    } else {
        eprintln!("[anymatter:detect] trust=false (auto-start, no prompt)");
    }
    if let Some(s) = app.try_state::<DetectServer>() {
        s.0.lock().unwrap().phase = DetectPhase::NeedsPermission;
    }
    emit_now(app);

    spawn_trust_poller(app.clone());
}

/// Poll until Accessibility trust is granted, then start watching. Threads
/// die with the process (spike scope).
fn spawn_trust_poller(app: AppHandle) {
    thread::spawn(move || loop {
        thread::sleep(POLL_INTERVAL);
        if unsafe { AXIsProcessTrusted() } {
            eprintln!("[anymatter:detect] poller: trust granted");
            start_watching(&app);
            return;
        }
    });
}

/// The gate: start detection (idempotent) and persist the user's consent.
#[tauri::command]
pub fn detect_start(app: AppHandle, state: tauri::State<'_, DetectServer>) {
    {
        let mut g = state.0.lock().unwrap();
        if g.started {
            return;
        }
        g.started = true;
    }
    // Persist consent OUTSIDE the state lock (disk IO must not block
    // evaluates) and user-private (0600).
    let flag = state.0.lock().unwrap().flag_path.clone();
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&flag)
        .and_then(|mut f| f.write_all(b"1"));
    start_internal(&app, true);
}

/// Launch-time auto-start when the persisted consent flag exists. Never
/// prompts — if trust was revoked, the popover shows the needs-permission
/// state with its manual Open Settings path.
pub fn autostart(app: AppHandle) {
    {
        let Some(state) = app.try_state::<DetectServer>() else {
            return;
        };
        let mut g = state.0.lock().unwrap();
        if g.started || !g.flag_path.exists() {
            return;
        }
        g.started = true;
    }
    start_internal(&app, false);
}

#[tauri::command]
pub fn open_accessibility_settings() -> Result<String, String> {
    // Absolute path: never resolve `open` through a manipulable PATH.
    std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn()
        .map(|_| "opened".to_string())
        .map_err(|e| format!("failed to open accessibility settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: f64, y: f64, width: f64, height: f64) -> Frame {
        Frame { x, y, width, height }
    }

    fn server() -> DetectServer {
        DetectServer::new(std::path::PathBuf::from("/tmp/test-flag"))
    }

    // ---- classify ----

    #[test]
    fn classify_recognizes_every_browser_bundle_id() {
        for id in BROWSER_BUNDLE_IDS {
            assert_eq!(classify(id), Some(ClientKind::Browser), "{id}");
        }
    }

    #[test]
    fn classify_recognizes_native_mail_clients() {
        assert_eq!(classify("com.apple.mail"), Some(ClientKind::AppleMail));
        assert_eq!(classify("com.microsoft.Outlook"), Some(ClientKind::Outlook));
    }

    #[test]
    fn classify_rejects_unknown_bundle_ids() {
        assert_eq!(classify("com.apple.finder"), None);
        // Bundle-id matching is exact, not prefix-based: Nightly's distinct
        // id is not the release browser's id.
        assert_eq!(classify("org.mozilla.firefox.nightly"), None);
    }

    // ---- is_gmail ----

    #[test]
    fn gmail_title_heuristic() {
        let positive = [
            "Inbox (5) - user@gmail.com - Gmail",
            "Gmail - user@gmail.com",
            "(3) Gmail",
            "Promotions (2) - user@gmail.com - Gmail",
            // Logged-out landing page contains "Gmail" — accepted spike
            // behavior (known false positive).
            "Gmail - Email from Google",
            // Second disjunct: Inbox + local-part without the word Gmail.
            "Inbox (3) - user@corp.example.com",
        ];
        for title in positive {
            assert!(is_gmail(title), "expected positive: {title}");
        }
        let negative = ["Start Page", "New Tab - Chromium"];
        for title in negative {
            assert!(!is_gmail(title), "expected negative: {title}");
        }
    }

    // ---- frame_eq ----

    #[test]
    fn frame_eq_within_half_point_on_each_axis() {
        let a = frame(0.0, 0.0, 100.0, 100.0);
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.0))));
        // Just under the 0.5pt threshold, one axis at a time.
        assert!(frame_eq(Some(&a), Some(&frame(0.49, 0.0, 100.0, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.49, 100.0, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.49, 100.0))));
        assert!(frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.49))));
    }

    #[test]
    fn frame_eq_rejects_delta_above_threshold() {
        let a = frame(0.0, 0.0, 100.0, 100.0);
        assert!(!frame_eq(Some(&a), Some(&frame(0.51, 0.0, 100.0, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.51, 100.0, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.51, 100.0))));
        assert!(!frame_eq(Some(&a), Some(&frame(0.0, 0.0, 100.0, 100.51))));
    }

    #[test]
    fn frame_eq_none_semantics() {
        let f = frame(1.0, 2.0, 3.0, 4.0);
        assert!(frame_eq(None, None));
        assert!(!frame_eq(Some(&f), None));
        assert!(!frame_eq(None, Some(&f)));
    }

    // ---- ax_error ----

    #[test]
    fn ax_error_names_the_two_interesting_codes() {
        assert_eq!(ax_error(kAXErrorAPIDisabled), "accessibility permission missing");
        assert_eq!(ax_error(kAXErrorCannotComplete), "app not responding");
    }

    #[test]
    fn ax_error_keeps_raw_code_for_other_errors() {
        let msg = ax_error(-25212);
        assert!(msg.contains("-25212"), "{msg}");
    }

    // ---- apply_evaluation ----

    #[test]
    fn apply_discards_stale_generation_without_mutation() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 6;
        g.detected = true;
        let out = apply_evaluation(
            &mut g, 111, &Some("com.apple.mail".into()), &Some("Mail".into()),
            Some(MailKind::AppleMail), true, Some(frame(1.0, 2.0, 3.0, 4.0)), true, false, 5,
        );
        assert_eq!(out, ApplyOutcome::Stale);
        // Nothing was written.
        assert_eq!(g.gen, 6);
        assert_eq!(g.last_pid, None);
        assert!(g.detected);
        assert_eq!(g.fail_streak, 0);
    }

    #[test]
    fn apply_accepts_same_generation() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 3;
        let out = apply_evaluation(
            &mut g, 111, &Some("com.apple.mail".into()), &Some("Mail".into()),
            Some(MailKind::AppleMail), true, Some(frame(1.0, 2.0, 3.0, 4.0)), true, false, 3,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert_eq!(g.gen, 3);
    }

    #[test]
    fn apply_advances_generation_to_evaluation_gen() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 2;
        let out = apply_evaluation(&mut g, 111, &None, &None, None, false, None, true, false, 7);
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.gen, 7);
    }

    #[test]
    fn apply_refreshes_last_pid_even_on_dedupe_no_change() {
        // Relaunch: same detection values, new pid — the watchdog must not
        // keep polling the dead pid.
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 4;
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(0.0, 0.0, 100.0, 100.0));
        g.last_pid = Some(111);
        let out = apply_evaluation(
            &mut g, 222, &Some("com.apple.mail".into()), &Some("Mail".into()),
            Some(MailKind::AppleMail), true, Some(frame(0.0, 0.0, 100.0, 100.0)), true, false, 4,
        );
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.last_pid, Some(222));
    }

    #[test]
    fn apply_fail_streak_accumulates_then_clears_at_limit() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 1;
        g.last_pid = Some(111);
        g.detected = true;
        g.kind = Some(MailKind::AppleMail);
        g.app_name = Some("Mail".into());
        g.bundle_id = Some("com.apple.mail".into());
        g.frame = Some(frame(1.0, 2.0, 3.0, 4.0));
        let eval = |g: &mut DetectInner, ax_ok: bool| {
            apply_evaluation(
                g, 111,
                &Some("com.apple.mail".into()), &Some("Mail".into()),
                Some(MailKind::AppleMail), true, Some(frame(1.0, 2.0, 3.0, 4.0)),
                ax_ok, false, 1,
            )
        };
        // Identical values but failing AX: below the limit the streak grows
        // and the (deduped) detection survives.
        assert_eq!(eval(&mut g, false), ApplyOutcome::NoChange);
        assert_eq!(g.fail_streak, 1);
        assert_eq!(eval(&mut g, false), ApplyOutcome::NoChange);
        assert_eq!(g.fail_streak, 2);
        assert_eq!(g.last_pid, Some(111));
        // Third strike: give up and clear the stale detection.
        assert_eq!(eval(&mut g, false), ApplyOutcome::ClearedAfterFailures);
        assert_eq!(g.fail_streak, AX_FAIL_LIMIT);
        assert_eq!(g.last_pid, None);
        assert!(!g.detected);
        assert_eq!(g.kind, None);
        assert!(g.frame.is_none());
    }

    #[test]
    fn apply_fail_streak_resets_on_success() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 1;
        g.fail_streak = 2;
        let out = apply_evaluation(
            &mut g, 111, &Some("com.apple.mail".into()), &Some("Mail".into()),
            Some(MailKind::AppleMail), true, Some(frame(1.0, 2.0, 3.0, 4.0)), true, false, 1,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert_eq!(g.fail_streak, 0);
    }

    #[test]
    fn apply_updated_writes_all_fields() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.gen = 2;
        let out = apply_evaluation(
            &mut g, 333,
            &Some("org.mozilla.firefox".into()), &Some("Firefox".into()),
            Some(MailKind::GmailBrowser), true, Some(frame(10.0, 20.0, 30.0, 40.0)),
            true, false, 2,
        );
        assert_eq!(out, ApplyOutcome::Updated);
        assert!(g.detected);
        assert_eq!(g.kind, Some(MailKind::GmailBrowser));
        assert_eq!(g.app_name.as_deref(), Some("Firefox"));
        assert_eq!(g.bundle_id.as_deref(), Some("org.mozilla.firefox"));
        let f = g.frame.as_ref().expect("frame written");
        assert_eq!((f.x, f.y, f.width, f.height), (10.0, 20.0, 30.0, 40.0));
        assert_eq!(g.last_pid, Some(333));
        assert_eq!(g.gen, 2);
    }

    #[test]
    fn apply_trust_lost_demotes_watching_phase() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.phase = DetectPhase::Watching;
        g.gen = 9;
        let out = apply_evaluation(&mut g, 111, &None, &None, None, false, None, false, true, 9);
        assert_eq!(out, ApplyOutcome::DemotedTrust);
        assert_eq!(g.phase, DetectPhase::NeedsPermission);
        // Trust path touches nothing else — no gen update, no pid refresh.
        assert_eq!(g.gen, 9);
        assert_eq!(g.last_pid, None);
    }

    #[test]
    fn apply_trust_lost_when_not_watching_is_no_change() {
        let s = server();
        let mut g = s.0.lock().unwrap();
        g.phase = DetectPhase::Off;
        let out = apply_evaluation(&mut g, 111, &None, &None, None, false, None, false, true, 5);
        assert_eq!(out, ApplyOutcome::NoChange);
        assert_eq!(g.phase, DetectPhase::Off);
        assert_eq!(g.gen, 0);
    }
}
