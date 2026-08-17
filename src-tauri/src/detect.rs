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
use std::ptr::NonNull;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use accessibility_sys::{
    kAXErrorAPIDisabled, kAXErrorCannotComplete, kAXErrorSuccess, kAXFocusedWindowAttribute,
    kAXMainWindowAttribute, kAXTitleAttribute, kAXTrustedCheckOptionPrompt, kAXValueTypeCGRect,
    kAXWindowsAttribute, AXError, AXIsProcessTrusted, AXIsProcessTrustedWithOptions,
    AXUIElementCopyAttributeValue, AXUIElementCreateApplication, AXUIElementRef,
    AXUIElementSetMessagingTimeout, AXValueGetValue, AXValueRef,
};
use block2::RcBlock;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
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

/// Flat, frontend-friendly snapshot of the detector state.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectStatus {
    pub phase: String, // off | needs_permission | watching
    pub detected: bool,
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
    pub kind: Option<String>, // apple_mail | outlook | gmail_browser
    pub frame: Option<Frame>,
}

struct DetectInner {
    started: bool,
    phase: String,
    detected: bool,
    app_name: Option<String>,
    bundle_id: Option<String>,
    kind: Option<String>,
    frame: Option<Frame>,
    /// Last non-self frontmost app — the watchdog poller re-evaluates it.
    last_pid: Option<i32>,
    /// Flag file recording the user's explicit one-time consent to detect.
    flag_path: std::path::PathBuf,
}

pub struct DetectServer(Mutex<DetectInner>);

impl DetectServer {
    pub fn new(flag_path: std::path::PathBuf) -> Self {
        Self(Mutex::new(DetectInner {
            started: false,
            phase: "off".into(),
            detected: false,
            app_name: None,
            bundle_id: None,
            kind: None,
            frame: None,
            last_pid: None,
            flag_path,
        }))
    }

    fn snapshot(&self) -> DetectStatus {
        let g = self.0.lock().unwrap();
        DetectStatus {
            phase: g.phase.clone(),
            detected: g.detected,
            app_name: g.app_name.clone(),
            bundle_id: g.bundle_id.clone(),
            kind: g.kind.clone(),
            frame: g.frame.clone(),
        }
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

/// Copy one attribute as an owned CFType.
unsafe fn copy_attr(element: AXUIElementRef, name: &str) -> Result<CFType, String> {
    let attr = CFString::new(name);
    let mut value: CFTypeRef = std::ptr::null();
    let err = AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value);
    if err != kAXErrorSuccess {
        return Err(ax_error(err));
    }
    if value.is_null() {
        return Err(format!("attribute {name} is null"));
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
unsafe fn ax_window(pid: i32) -> Result<(Frame, String), String> {
    let app_raw = AXUIElementCreateApplication(pid);
    if app_raw.is_null() {
        return Err("AXUIElementCreateApplication returned null".into());
    }
    let _app = CFType::wrap_under_create_rule(app_raw as CFTypeRef);
    // Bound AX Mach-IPC waits so a hung target app cannot stall the worker.
    let _ = AXUIElementSetMessagingTimeout(app_raw, 1.0);

    // Window pick: focused window, else main window, else first of AXWindows.
    let mut last_err = String::from("no window found");
    let window = match copy_attr(app_raw, kAXFocusedWindowAttribute) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("[anymatter:detect] ax focused-window: {e}");
            last_err = e;
            match copy_attr(app_raw, kAXMainWindowAttribute) {
                Ok(w) => Some(w),
                Err(e) => {
                    eprintln!("[anymatter:detect] ax main-window: {e}");
                    last_err = e;
                    match copy_attr(app_raw, kAXWindowsAttribute) {
                        Ok(v) => v.downcast_into::<CFArray<*const c_void>>().and_then(|arr| {
                            arr.get(0).map(|item| {
                                // Get-rule retain: the element belongs to the
                                // array, so +1 it before the array wrapper drops.
                                CFType::wrap_under_get_rule(*item)
                            })
                        }),
                        Err(e) => {
                            eprintln!("[anymatter:detect] ax windows: {e}");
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
    let win_raw = window.as_CFTypeRef() as AXUIElementRef;

    let frame_value =
        copy_attr(win_raw, K_AX_FRAME_ATTRIBUTE).map_err(|e| format!("frame: {e}"))?;
    let mut rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 0.0, height: 0.0 },
    };
    if !AXValueGetValue(
        frame_value.as_CFTypeRef() as AXValueRef,
        kAXValueTypeCGRect,
        &mut rect as *mut CGRect as *mut c_void,
    ) {
        return Err("AXValueGetValue failed for frame".into());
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

/// Worker half of the pipeline: classify, AX-query, update state, emit. Runs
/// off the main thread because AX queries are Mach IPC (a few ms each) and a
/// hung target app must never freeze our UI.
fn evaluate(app: AppHandle, pid: i32, bundle_id: Option<String>, app_name: Option<String>) {
    // Ignore our own activations: opening the popover steals focus and fires
    // didActivate for AnyMatter itself, which would wipe the detection state
    // the user is trying to read. When the popover closes, macOS re-activates
    // the app underneath, so the "last non-self frontmost app" shown here
    // stays accurate.
    if pid == std::process::id() as i32 {
        eprintln!("[anymatter:detect] ignoring self activation");
        return;
    }
    let (kind, detected, frame) = match bundle_id.as_deref().and_then(classify) {
        Some(ClientKind::AppleMail) => match unsafe { ax_window(pid) } {
            Ok((frame, _)) => (Some("apple_mail".to_string()), true, Some(frame)),
            Err(e) => {
                eprintln!("[anymatter:detect] ax error: {e}");
                (Some("apple_mail".to_string()), false, None)
            }
        },
        Some(ClientKind::Outlook) => match unsafe { ax_window(pid) } {
            Ok((frame, _)) => (Some("outlook".to_string()), true, Some(frame)),
            Err(e) => {
                eprintln!("[anymatter:detect] ax error: {e}");
                (Some("outlook".to_string()), false, None)
            }
        },
        Some(ClientKind::Browser) => match unsafe { ax_window(pid) } {
            Ok((frame, title)) if is_gmail(&title) => {
                (Some("gmail_browser".to_string()), true, Some(frame))
            }
            Ok((_, title)) => {
                eprintln!("[anymatter:detect] browser frontmost, not gmail: {title}");
                (None, false, None)
            }
            Err(e) => {
                eprintln!("[anymatter:detect] ax error: {e}");
                (None, false, None)
            }
        },
        None => (None, false, None),
    };

    let frame_str = match &frame {
        Some(f) => format!("{},{} {}×{}", f.x, f.y, f.width, f.height),
        None => "-".into(),
    };
    eprintln!(
        "[anymatter:detect] frontmost bundle={} name={} kind={} detected={} frame={}",
        bundle_id.as_deref().unwrap_or("-"),
        app_name.as_deref().unwrap_or("-"),
        kind.as_deref().unwrap_or("none"),
        detected,
        frame_str
    );

    if let Some(state) = app.try_state::<DetectServer>() {
        let mut g = state.0.lock().unwrap();
        // Dedupe: the watchdog poller re-evaluates every 500ms; identical
        // results must not emit events or log (change-only signal).
        if g.detected == detected
            && g.kind == kind
            && g.app_name == app_name
            && g.bundle_id == bundle_id
            && frame_eq(g.frame.as_ref(), frame.as_ref())
        {
            return;
        }
        g.detected = detected;
        g.kind = kind;
        g.frame = frame;
        g.app_name = app_name;
        g.bundle_id = bundle_id;
        g.last_pid = Some(pid);
    }
    emit_now(&app);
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
            if g.phase != "watching" {
                continue;
            }
            // Only poll candidates: re-querying a non-candidate frontmost app
            // cannot produce a detection and wastes AX round-trips.
            match (g.last_pid, g.bundle_id.as_deref().and_then(classify)) {
                (Some(pid), Some(_)) => Some((pid, g.bundle_id.clone(), g.app_name.clone())),
                _ => None,
            }
        };
        if let Some((pid, bundle_id, app_name)) = eval {
            evaluate(app.clone(), pid, bundle_id, app_name);
        }
    });
}

/// Copy the running app's pid/bundle/name to owned values (thread-safe
/// reads) and hand off to the worker thread.
fn spawn_eval(app: &AppHandle, run: &NSRunningApplication) {
    let pid = run.processIdentifier();
    let bundle_id = run.bundleIdentifier().map(|s| s.to_string());
    let app_name = run.localizedName().map(|s| s.to_string());
    let app = app.clone();
    thread::spawn(move || evaluate(app, pid, bundle_id, app_name));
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
    // SAFETY: reading the extern static copies the &'static notification name.
    let name = unsafe { NSWorkspaceDidActivateApplicationNotification };
    let block_app = app.clone();
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        handle_activation(&block_app, note);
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
        s.0.lock().unwrap().phase = "watching".into();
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
        s.0.lock().unwrap().phase = "needs_permission".into();
    }
    emit_now(app);

    // Poller: plain thread; app quit (process exit) kills it naturally —
    // fine for the spike. On granted trust, register the observer and
    // transition to watching, then exit.
    let app = app.clone();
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
        let _ = std::fs::write(&g.flag_path, b"1");
    }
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
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn()
        .map(|_| "opened".to_string())
        .map_err(|e| format!("failed to open accessibility settings: {e}"))
}
