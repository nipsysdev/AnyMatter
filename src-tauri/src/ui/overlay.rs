//! The overlay is the transparent, always-on-top pane that floats above
//! other apps: it presents inbox intelligence without replacing or
//! modifying the app underneath, so it never takes focus and stays
//! visually passive.
//!
//! Visibility is detection-driven, not a manual toggle: the tray
//! checkbox is an enable gate persisted to `overlay.enabled`, and the
//! window shows exactly while the detect feed reports a mail client
//! frontmost (so a launch with the flag enabled surfaces the overlay on
//! its own — the detect module emits an initial status on watch
//! registration). Show and hide are both immediate: the overlay mirrors
//! the frontmost app exactly, with no grace window (a rapid cmd-tab
//! through a mail client briefly blinks it — accepted trade-off).
//!
//! It sits one window level below the tray popover (floating vs status
//! level) so an open popover always layers above the overlay.
//! Click-through is static and whole-window for now; making only chosen
//! regions of the overlay interactive is future work.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use tauri::{Listener, Manager};

use crate::detect;

/// The detect module's status event name (its const is private).
const DETECT_STATUS_EVENT: &str = "detect://status";

/// Enable-gate flag file inside the app data dir.
const ENABLED_FLAG: &str = "overlay.enabled";

// ---- enable flag file (mirrors detect's consent flag) ----

pub(crate) fn load_enabled(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(ENABLED_FLAG))
        .map(|raw| raw.trim() == "1")
        .unwrap_or(false)
}

pub(crate) fn save_enabled(dir: &Path, enabled: bool) {
    // Parent first: a cleaned data dir must not silently swallow a user
    // toggle. 0600 — user-private, same as detect's flag.
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dir.join(ENABLED_FLAG))
        .and_then(|mut f| f.write_all(if enabled { b"1" } else { b"0" }));
}

// ---- pure visibility state machine ----

/// Pure overlay visibility state — no window I/O, so transitions are
/// unit-testable. Visibility itself is derived (enabled && detected),
/// never stored, so the two inputs cannot disagree outside a fold.
pub(crate) struct OverlayInner {
    /// Enable gate from the flag file; changed only by the menu toggle.
    pub(crate) enabled: bool,
    /// Last value seen on the detect feed.
    pub(crate) detected: bool,
}

/// What the caller should do after folding an input into `OverlayInner`.
#[derive(Debug, PartialEq)]
pub(crate) enum OverlayAction {
    ShowNow,
    /// Immediate hide: no mail client frontmost, or the user disabled
    /// the overlay.
    HideNow,
    None,
}

/// Visibility intent, derived from the two inputs.
fn shown(enabled: bool, detected: bool) -> bool {
    enabled && detected
}

/// Map a visibility transition to the action it demands.
fn transition(was: bool, now: bool) -> OverlayAction {
    match (was, now) {
        (false, true) => OverlayAction::ShowNow,
        (true, false) => OverlayAction::HideNow,
        _ => OverlayAction::None,
    }
}

/// Fold a detect-feed value into the state.
pub(crate) fn apply_detect(inner: &mut OverlayInner, detected: bool) -> OverlayAction {
    if detected == inner.detected {
        // Feed repeat: no transition.
        return OverlayAction::None;
    }
    let was = shown(inner.enabled, inner.detected);
    inner.detected = detected;
    transition(was, shown(inner.enabled, inner.detected))
}

/// Fold a menu enable/disable into the state.
pub(crate) fn apply_enable(inner: &mut OverlayInner, enabled: bool) -> OverlayAction {
    if enabled == inner.enabled {
        // Repeat toggles are no-ops.
        return OverlayAction::None;
    }
    let was = shown(inner.enabled, inner.detected);
    inner.enabled = enabled;
    transition(was, shown(inner.enabled, inner.detected))
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
}

// ---- tauri-facing drivers ----

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(ptr) = window.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        }

        if let Err(e) = window.set_ignore_cursor_events(true) {
            eprintln!("[anymatter] set_ignore_cursor_events failed: {e:?}");
        }
    }
}

fn show_overlay(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("overlay") {
        // No set_focus: the overlay must never steal focus from the
        // app it floats over.
        let _ = win.show();
        eprintln!("[anymatter:overlay] shown (mail frontmost)");
    }
}

fn hide_overlay(app: &tauri::AppHandle, why: &str) {
    if let Some(win) = app.get_webview_window("overlay") {
        let _ = win.hide();
        eprintln!("[anymatter:overlay] hidden ({why})");
    }
}

/// Detect-feed input: the status listener calls this for every event.
pub(crate) fn on_detect_event(app: &tauri::AppHandle, detected: bool) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    let action = match state.inner.lock() {
        Ok(mut inner) => apply_detect(&mut inner, detected),
        Err(_) => return,
    };
    match action {
        OverlayAction::ShowNow => show_overlay(app),
        OverlayAction::HideNow => hide_overlay(app, "no mail frontmost"),
        OverlayAction::None => {}
    }
}

/// Tray checkbox input: flips the persisted enable gate and acts on the
/// CURRENT detection (enable while a mail client is frontmost shows
/// immediately; disable always hides immediately — user intent).
pub(crate) fn toggle_enabled(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    // Authoritative detected value, read the same way the detect_status
    // command does; absent detect state counts as not detected.
    let detected = app
        .try_state::<detect::DetectServer>()
        .map(|s| detect::detect_status(s).detected)
        .unwrap_or(false);

    // inner.detected mirrors the detect feed; refresh it and fold under
    // one guard so the decision uses the authoritative detection. Actions
    // authoritative detection. Actions run after the fold: menu and
    // detect events are both delivered on the main thread, so folds
    // cannot interleave.
    let (action, enabled) = match state.inner.lock() {
        Ok(mut inner) => {
            inner.detected = detected;
            let next = !inner.enabled;
            let action = apply_enable(&mut inner, next);
            (action, next)
        }
        Err(_) => return,
    };

    // Persist outside the state lock (disk IO must not block folds).
    save_enabled(&state.data_dir, enabled);

    match action {
        OverlayAction::ShowNow => show_overlay(app),
        OverlayAction::HideNow => hide_overlay(app, "disabled"),
        OverlayAction::None => {}
    }

    // Keep the tray check item in sync with the enable gate; the item
    // is managed during setup so it stays reachable here.
    match app.try_state::<tauri::menu::CheckMenuItem<tauri::Wry>>() {
        Some(item) => {
            if let Err(e) = item.set_checked(enabled) {
                eprintln!("[anymatter] set_checked failed: {e:?}");
            }
        }
        None => eprintln!("[anymatter] overlay check menu item unavailable"),
    }
}

/// Minimal slice of the detect status payload: `DetectStatus` itself is
/// Serialize-only (frontend-facing), so the listener deserializes just
/// the field it needs; unknown fields are ignored.
#[derive(Deserialize)]
struct DetectFeed {
    detected: bool,
}

/// Register the `detect://status` listener at setup. Detect emits an
/// initial status on watch registration, so a launch with the flag
/// enabled shows the overlay with no user interaction.
pub(crate) fn spawn_detect_listener(app: &tauri::AppHandle) {
    let app = app.clone();
    let handler_app = app.clone();
    // The id is deliberately dropped without unlistening: tauri's ids
    // are not RAII guards and the listener must live for the app's
    // lifetime (same intent as detect's deliberately leaked observer
    // token).
    let _ = app.listen(
        DETECT_STATUS_EVENT,
        move |event| match serde_json::from_str::<DetectFeed>(event.payload()) {
            Ok(feed) => on_detect_event(&handler_app, feed.detected),
            Err(e) => eprintln!("[anymatter:overlay] unparseable detect payload: {e}"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static DIR_SEQ: AtomicU32 = AtomicU32::new(0);

    fn inner(enabled: bool, detected: bool) -> OverlayInner {
        OverlayInner { enabled, detected }
    }

    // ---- apply_detect ----

    #[test]
    fn detect_shows_when_enabled_and_newly_detected() {
        let mut i = inner(true, false);
        assert_eq!(apply_detect(&mut i, true), OverlayAction::ShowNow);
        assert!(i.detected);
    }

    #[test]
    fn detect_repeat_true_is_noop() {
        let mut i = inner(true, true);
        assert_eq!(apply_detect(&mut i, true), OverlayAction::None);
    }

    #[test]
    fn detect_repeat_false_is_noop() {
        let mut i = inner(true, false);
        assert_eq!(apply_detect(&mut i, false), OverlayAction::None);
    }

    #[test]
    fn detect_true_while_disabled_never_shows() {
        let mut i = inner(false, false);
        assert_eq!(apply_detect(&mut i, true), OverlayAction::None);
        // inner.detected still updates so a later enable can decide.
        assert!(i.detected);
    }

    #[test]
    fn detect_false_while_shown_hides_now() {
        let mut i = inner(true, true);
        assert_eq!(apply_detect(&mut i, false), OverlayAction::HideNow);
        assert!(!i.detected);
    }

    #[test]
    fn detect_false_while_not_shown_is_noop() {
        let mut i = inner(false, true);
        assert_eq!(apply_detect(&mut i, false), OverlayAction::None);
    }

    // ---- apply_enable ----

    #[test]
    fn enable_while_detected_shows_immediately() {
        let mut i = inner(false, true);
        assert_eq!(apply_enable(&mut i, true), OverlayAction::ShowNow);
        assert!(i.enabled);
    }

    #[test]
    fn enable_while_undetected_is_none() {
        let mut i = inner(false, false);
        assert_eq!(apply_enable(&mut i, true), OverlayAction::None);
        assert!(i.enabled);
    }

    #[test]
    fn disable_while_shown_hides_now() {
        let mut i = inner(true, true);
        assert_eq!(apply_enable(&mut i, false), OverlayAction::HideNow);
        assert!(!i.enabled);
    }

    #[test]
    fn disable_while_not_shown_is_none() {
        let mut i = inner(true, false);
        assert_eq!(apply_enable(&mut i, false), OverlayAction::None);
        assert!(!i.enabled);
    }

    #[test]
    fn enable_repeat_is_noop() {
        let mut i = inner(true, false);
        assert_eq!(apply_enable(&mut i, true), OverlayAction::None);
    }

    // ---- enable flag file ----

    fn temp_data_dir() -> PathBuf {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("anymatter-overlay-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn enabled_flag_round_trips() {
        let dir = temp_data_dir();
        // The dir itself doesn't exist yet: save must create it.
        save_enabled(&dir, true);
        assert!(dir.join(ENABLED_FLAG).exists());
        assert!(load_enabled(&dir));
        save_enabled(&dir, false);
        assert!(!load_enabled(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabled_flag_missing_means_disabled() {
        let dir = temp_data_dir();
        assert!(!load_enabled(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
