//! The overlay is the transparent, always-on-top pane that floats above
//! other apps: it presents inbox intelligence without replacing or
//! modifying the app underneath, so it never takes focus and stays
//! visually passive.
//!
//! Visibility is detection-driven, not a manual toggle: the tray
//! checkbox is an enable gate persisted to `overlay.enabled`, and the
//! window shows only while the detect feed reports a mail client
//! frontmost (so a launch with the flag enabled surfaces the overlay on
//! its own — the detect module emits an initial status on watch
//! registration). Shows are instant; hides wait HIDE_DELAY so a brief
//! cmd-tab round-trip never flickers the overlay. A generation counter
//! bumped on every state change cancels stale in-flight delayed hides
//! (same discipline as detect's activation generations).
//!
//! It sits one window level below the tray popover (floating vs status
//! level) so an open popover always layers above the overlay.
//! Click-through is static and whole-window for now; making only chosen
//! regions of the overlay interactive is future work.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use tauri::{Listener, Manager};

use crate::detect;

/// Delayed-hide grace: a detection flip back to true within this window
/// cancels the pending hide, so cmd-tabbing never flickers the overlay.
const HIDE_DELAY: Duration = Duration::from_millis(450);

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
/// unit-testable.
pub(crate) struct OverlayInner {
    /// Enable gate from the flag file; changed only by the menu toggle.
    pub(crate) enabled: bool,
    /// Last value seen on the detect feed.
    pub(crate) detected: bool,
    /// Actual visibility intent. Tracked explicitly instead of derived
    /// from `enabled && detected` because it must stay true through the
    /// delayed-hide window: a disable mid-window has to read as
    /// "shown" and hide immediately, whereas the derivation would
    /// already be false there and strand a visible, disabled overlay
    /// once the gen bump cancelled the pending hide.
    pub(crate) shown: bool,
    /// Bumped on every state change; a delayed hide carries the
    /// generation it was scheduled at and only fires if it still
    /// matches, so in-flight sleeps never act on stale decisions.
    pub(crate) hide_gen: u64,
}

/// What the caller should do after folding an input into `OverlayInner`.
#[derive(Debug, PartialEq)]
pub(crate) enum OverlayAction {
    ShowNow,
    /// Delayed hide; carries the POST-bump generation the woken task
    /// must still see as current when it fires.
    ScheduleHide(u64),
    /// Immediate hide: the user disabled the overlay.
    HideNow,
    None,
}

/// Fold a detect-feed value into the state.
pub(crate) fn apply_detect(inner: &mut OverlayInner, detected: bool) -> OverlayAction {
    if detected == inner.detected {
        // Feed repeat: no state change, no gen bump — a pending delayed
        // hide from an earlier flip must survive redundant events.
        return OverlayAction::None;
    }
    inner.detected = detected;
    inner.hide_gen += 1;
    if detected && inner.enabled && !inner.shown {
        inner.shown = true;
        return OverlayAction::ShowNow;
    }
    if !detected && inner.shown {
        // `shown` deliberately stays true through the delay: the woken
        // task clears it only when it actually hides, and a re-detect
        // within the window cancels the hide by generation while the
        // window (correctly) stays up.
        return OverlayAction::ScheduleHide(inner.hide_gen);
    }
    OverlayAction::None
}

/// Fold a menu enable/disable into the state.
pub(crate) fn apply_enable(inner: &mut OverlayInner, enabled: bool) -> OverlayAction {
    if enabled == inner.enabled {
        // Repeat toggles are no-ops; don't disturb pending hides.
        return OverlayAction::None;
    }
    inner.enabled = enabled;
    // Any state change invalidates in-flight delayed hides: a disable
    // hides now (user intent), an enable re-decides from the current
    // detection.
    inner.hide_gen += 1;
    if !enabled && inner.shown {
        inner.shown = false;
        return OverlayAction::HideNow;
    }
    if enabled && inner.detected && !inner.shown {
        inner.shown = true;
        return OverlayAction::ShowNow;
    }
    OverlayAction::None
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
        OverlayAction::ScheduleHide(gen) => spawn_delayed_hide(app, gen),
        // HideNow only arises from the apply_enable path; repeats need
        // nothing.
        OverlayAction::HideNow | OverlayAction::None => {}
    }
}

/// Sleep HIDE_DELAY, then hide only if nothing superseded the decision:
/// the generation must still match, which already implies detected and
/// enabled are what they were at scheduling (every change bumps), and
/// `shown` must still be set. Plain thread + sleep (not async): no
/// direct tokio dependency for a timer, and this matches detect's
/// poller pattern.
fn spawn_delayed_hide(app: &tauri::AppHandle, gen: u64) {
    let app = app.clone();
    thread::spawn(move || {
        thread::sleep(HIDE_DELAY);
        let Some(state) = app.try_state::<OverlayState>() else {
            return;
        };
        // Decide AND hide under the lock: acting after releasing it would
        // let a concurrent re-detect fold a ShowNow into the gap, then
        // this already-committed hide would strand a "shown" state on a
        // hidden window. Nothing in hide_overlay re-enters this lock, so
        // the hold is deadlock-free and lasts microseconds. (The guard is
        // bound to a local so it drops BEFORE `state` — an if-let/match
        // scrutinee temporary would outlive it.)
        let guard = state.inner.lock();
        if let Ok(mut inner) = guard {
            if inner.hide_gen == gen && inner.shown {
                inner.shown = false;
                hide_overlay(&app, "no mail frontmost");
            }
        }
    });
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

    // Mirror-sync and fold happen under ONE guard: the sync itself must
    // never be observable with a stale generation (a pending delayed
    // hide could otherwise fire between the two).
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
        OverlayAction::ScheduleHide(_) | OverlayAction::None => {}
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
        OverlayInner {
            enabled,
            detected,
            shown: false,
            hide_gen: 0,
        }
    }

    // ---- apply_detect ----

    #[test]
    fn detect_shows_when_enabled_and_newly_detected() {
        let mut i = inner(true, false);
        assert_eq!(apply_detect(&mut i, true), OverlayAction::ShowNow);
        assert!(i.shown);
        assert!(i.detected);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn detect_repeat_true_while_shown_is_noop() {
        let mut i = inner(true, true);
        i.shown = true;
        i.hide_gen = 7;
        assert_eq!(apply_detect(&mut i, true), OverlayAction::None);
        // No state change: the pending-hide generation must survive.
        assert_eq!(i.hide_gen, 7);
    }

    #[test]
    fn detect_repeat_false_is_noop() {
        let mut i = inner(true, false);
        i.hide_gen = 3;
        assert_eq!(apply_detect(&mut i, false), OverlayAction::None);
        assert_eq!(i.hide_gen, 3);
    }

    #[test]
    fn detect_true_while_disabled_never_shows() {
        let mut i = inner(false, false);
        assert_eq!(apply_detect(&mut i, true), OverlayAction::None);
        // The mirror still updates so a later enable can decide.
        assert!(i.detected);
        assert!(!i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn detect_false_while_shown_schedules_hide_with_post_bump_gen() {
        let mut i = inner(true, true);
        i.shown = true;
        let action = apply_detect(&mut i, false);
        assert_eq!(action, OverlayAction::ScheduleHide(1));
        assert!(!i.detected);
        // Still shown through the delay window.
        assert!(i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn detect_false_while_not_shown_is_noop() {
        let mut i = inner(false, true);
        assert_eq!(apply_detect(&mut i, false), OverlayAction::None);
        assert!(!i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn redetect_within_hide_window_cancels_pending_hide() {
        let mut i = inner(true, true);
        i.shown = true;
        let OverlayAction::ScheduleHide(sched_gen) = apply_detect(&mut i, false) else {
            panic!("expected ScheduleHide");
        };
        // Flip back before the delay elapses: the gen bump supersedes
        // the scheduled hide (the woken task compares generations), the
        // window never hid, so no re-show is needed.
        assert_eq!(apply_detect(&mut i, true), OverlayAction::None);
        assert!(i.shown);
        assert_ne!(i.hide_gen, sched_gen);
    }

    // ---- apply_enable ----

    #[test]
    fn enable_while_detected_shows_immediately() {
        let mut i = inner(false, true);
        assert_eq!(apply_enable(&mut i, true), OverlayAction::ShowNow);
        assert!(i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn enable_while_undetected_is_none() {
        let mut i = inner(false, false);
        assert_eq!(apply_enable(&mut i, true), OverlayAction::None);
        assert!(i.enabled);
        assert!(!i.shown);
        // Still a state change: gen bumped so in-flight hides die.
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn disable_while_shown_hides_now() {
        let mut i = inner(true, true);
        i.shown = true;
        assert_eq!(apply_enable(&mut i, false), OverlayAction::HideNow);
        assert!(!i.enabled);
        assert!(!i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn disable_while_not_shown_is_none() {
        let mut i = inner(true, false);
        assert_eq!(apply_enable(&mut i, false), OverlayAction::None);
        assert!(!i.shown);
        assert_eq!(i.hide_gen, 1);
    }

    #[test]
    fn enable_repeat_is_noop_without_gen_bump() {
        let mut i = inner(true, false);
        i.hide_gen = 9;
        assert_eq!(apply_enable(&mut i, true), OverlayAction::None);
        assert_eq!(i.hide_gen, 9);
    }

    #[test]
    fn disable_during_hide_window_hides_immediately() {
        // The case that motivates tracking `shown` explicitly: a pure
        // `enabled && detected` derivation would read false here, return
        // None, and leave the window stranded visible once the gen bump
        // cancelled the pending hide.
        let mut i = inner(true, true);
        i.shown = true;
        let OverlayAction::ScheduleHide(sched_gen) = apply_detect(&mut i, false) else {
            panic!("expected ScheduleHide");
        };
        assert!(i.shown);
        assert_eq!(apply_enable(&mut i, false), OverlayAction::HideNow);
        assert!(!i.shown);
        assert_ne!(i.hide_gen, sched_gen);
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
