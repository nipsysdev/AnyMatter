//! Overlay window driver: a slim 48×240 rail floating beside the
//! detected mail client's window, presenting inbox intelligence
//! without replacing the app underneath.
//!
//! Visibility is level-triggered: the tray checkbox is an enable gate
//! (`overlay.enabled`), and `reconcile_visibility` shows the window
//! exactly while a mail client is frontmost, its window is at rest on
//! the active space, and the rail has room beside it ("no space
//! beside, no rail" — maximized/fullscreen read as expected absence).
//! Show/hide run a ~120ms epoch-canceled alpha fade. The rail sits one
//! level below the tray popover, so an open popover layers above it.
//!
//! The rail is a NONACTIVATING NSPanel: clicks are handled while
//! AnyMatter never activates. A click takes window key status from the
//! mail client — accepted trade for normal focus semantics in the
//! webview. Text input stays out of this window entirely (high levels
//! layer the system IME behind us); text surfaces live in the
//! normal-level reply panel instead.
//!
//! Window ops run on the main thread only, in logical points.
//! Accepted edge: dismissing the popover calls `app.hide()` and hides
//! the rail too; the next detect event re-shows it.

mod grip;
mod placement;
mod visibility;

pub(crate) use grip::{drag_tick, rail_grip_drag, rail_grip_nudge};
pub(crate) use placement::{display_bounds, handle_window_event};
pub(crate) use visibility::{overlay_visible, reconcile_visibility};

// generate_handler resolves each command's generated helper macros
// (`__cmd__*`, `__tauri_command_name_*`) through the same module path
// as the fn — re-export them so the handler entries can keep naming
// ui::overlay::rail_grip_*.
#[doc(hidden)]
pub(crate) use grip::{
    __cmd__rail_grip_drag, __cmd__rail_grip_nudge, __tauri_command_name_rail_grip_drag,
    __tauri_command_name_rail_grip_nudge,
};

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::{Listener, Manager};

use super::drag::RailDrag;
use crate::detect;
use crate::geometry::{Slide, RAIL_HEIGHT, RAIL_WIDTH};
use visibility::DetectFeed;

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

fn save_enabled(dir: &Path, enabled: bool) {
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

// ---- overlay state ----

/// The overlay's only stored state. Detection is read live by
/// `reconcile_visibility`, never snapshotted here.
pub(crate) struct OverlayInner {
    /// Enable gate from the flag file; changed only by the menu toggle.
    pub(crate) enabled: bool,
    /// Last applied canJoinAllSpaces state (change-only dispatch).
    pub(crate) all_spaces: bool,
    /// Docked-out mode: no side room (for the rail alone or the pair),
    /// so the rail is a horizontal mini-rail under the menu bar.
    /// Read by the reply panel for its level choreography.
    pub(crate) docked: bool,
    /// The rail's current on-screen rect (logical x,y,w,h) whenever it
    /// is placed — side OR docked. Feeds the press watcher's exclusion
    /// (clicks/drags on the rail must not arm the mail press-hide; in
    /// docked mode the rail floats over the mail title band, and a
    /// user drag passes the cursor across it).
    pub(crate) rail_frame: Option<(f64, f64, f64, f64)>,
    /// USER-SLID mode: the grip dragged the rail along its axis. The
    /// offset is RELATIVE (along the mail window's side / the docked
    /// bar's display), re-derived from the CURRENT frame on every
    /// reconcile — the rail stays glued to the window through moves
    /// and resizes, re-clamped to the current span. Cleared by a grip
    /// double-click; a side⇄docked mode transition also clears it
    /// (auto re-anchor).
    pub(crate) user_slide: Option<Slide>,
    /// Last grip mousedown (double-click detection in Rust — the
    /// system drag loop swallows click/dblclick DOM events, so React
    /// can't see them).
    pub(crate) last_grip_at: Option<std::time::Instant>,
    /// Active custom grip drag (see RailDrag). None = no drag.
    pub(crate) drag: Option<RailDrag>,
    /// Drag generation — bumped by the double-click reset so an
    /// in-flight drag_tick holding a copied RailDrag cannot write its
    /// stale slide back after the reset (16ms poll race).
    pub(crate) drag_gen: u64,
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
}

/// The detected mail window's live frame, read from the detect
/// server's current snapshot (None while detection is momentarily
/// absent).
pub(super) fn detected_frame(app: &tauri::AppHandle) -> Option<detect::Frame> {
    app.try_state::<detect::DetectServer>()
        .map(|s| detect::detect_status(s))
        .and_then(|st| st.frame)
}

/// The rail's current on-screen rect, polled each tick by the press
/// watcher's rail exclusion through its registered hook — None while
/// unplaced or the state is absent.
pub(crate) fn rail_frame(app: &tauri::AppHandle) -> Option<(f64, f64, f64, f64)> {
    app.try_state::<OverlayState>()
        .and_then(|s| s.inner.lock().ok().and_then(|i| i.rail_frame))
}

// ---- tauri-facing drivers ----

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    // Assert the exact logical rail size at creation: tauri.conf.json
    // carries the same logical 48×240, but an explicit set_size pins it
    // even if a config-derived size could ever land physical on a
    // scaled display.
    if let Err(e) = window.set_size(tauri::LogicalSize::new(RAIL_WIDTH, RAIL_HEIGHT)) {
        eprintln!("[anymatter:overlay] set_size failed: {e:?}");
    }
    #[cfg(target_os = "macos")]
    {
        // Frosted material, same as the tray popover. Active state:
        // the rail is rarely key, and FollowWindow would flatten the
        // blur. CSS can't reproduce this (backdrop-filter in WKWebView
        // can't see other apps' windows) — keep the page transparent
        // outside the effect view's 12pt radius so the window shadow
        // (`shadow: true`) matches the visible corners.
        super::apply_frost(window, "[anymatter:overlay] apply_vibrancy failed");

        configure_nonactivating_panel(window);

        // The whole rail window is interactive (it never overlaps
        // mail content — see rail_anchor).
    }
}

/// Clicks without activation: swizzle the overlay's NSWindow to an
/// NSPanel wearing NonactivatingPanel. A click takes window key
/// status from the mail client (accepted trade — see module doc);
/// the app itself never activates. All panel config runs here, once
/// at creation, before the first orderFront.
#[cfg(target_os = "macos")]
fn configure_nonactivating_panel(window: &tauri::WebviewWindow) {
    use objc2::ClassType;
    if let Ok(ptr) = window.ns_window() {
        // SAFETY: ptr is the app-owned NSWindow handle; borrowed
        // for this main-thread setup block only.
        let obj: &objc2::runtime::AnyObject =
            unsafe { &*(ptr as *const objc2::runtime::AnyObject) };
        // SAFETY: object_setClass to NSPanel — adds no ivars over
        // NSWindow (same instance layout; tauri-nspanel
        // precedent).
        unsafe { objc2::runtime::AnyObject::set_class(obj, objc2_app_kit::NSPanel::class()) };
        // SAFETY: the isa is NSPanel now; same scope.
        let panel: &objc2_app_kit::NSPanel = unsafe { &*(ptr as *const objc2_app_kit::NSPanel) };
        panel
            .setStyleMask(panel.styleMask() | objc2_app_kit::NSWindowStyleMask::NonactivatingPanel);
        panel.setBecomesKeyOnlyIfNeeded(true);
        // The NSPanel default would hide the rail whenever another
        // app is active — the only time the rail shows.
        panel.setHidesOnDeactivate(false);
        // Keep app.hide() (popover dismiss) hiding the rail too.
        panel.setCanHide(true);
        panel.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        // FullScreenAuxiliary: inert alone, required with
        // CanJoinAllSpaces to draw above another app's fullscreen
        // space. CanJoinAllSpaces itself is toggled dynamically
        // (see set_all_spaces). Configured while hidden so the
        // first show can't yank macOS out of a fullscreen space.
        let behavior = panel.collectionBehavior()
            | objc2_app_kit::NSWindowCollectionBehavior::FullScreenAuxiliary;
        panel.setCollectionBehavior(behavior);
    }
}

/// Toggle every-space membership while the target is fullscreen (what
/// lets the rail follow it INTO the fullscreen space — and what would
/// pin it over every desktop if left on). Main thread only.
#[cfg(target_os = "macos")]
fn set_all_spaces(app: &tauri::AppHandle, on: bool) {
    use objc2_app_kit::NSWindowCollectionBehavior;
    let join = NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::FullScreenAuxiliary;
    // The popover needs the same membership, or it can't appear over
    // a fullscreen space either.
    for label in ["overlay", "popover", "reply"] {
        let Some(win) = app.get_webview_window(label) else {
            continue;
        };
        let Ok(ptr) = win.ns_window() else {
            continue;
        };
        let nswin: &objc2_app_kit::NSWindow = unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
        let behavior = if on {
            nswin.collectionBehavior() | join
        } else {
            objc2_app_kit::NSWindowCollectionBehavior::from_bits_truncate(
                nswin.collectionBehavior().bits() & !join.bits(),
            )
        };
        nswin.setCollectionBehavior(behavior);
        if label == "overlay" {
            // floating(3) doesn't clear the fullscreen space's
            // auto-hiding menu bar; mainMenu+1 does. Restore floating
            // off-fullscreen so the popover stays above the rail.
            let level = if on {
                objc2_app_kit::NSMainMenuWindowLevel + 1
            } else {
                objc2_app_kit::NSFloatingWindowLevel
            };
            nswin.setLevel(level);
            if on {
                // Space membership applies lazily; a re-order forces
                // it. Non-activating, so no focus steal.
                nswin.orderFrontRegardless();
            }
        }
        eprintln!(
            "[anymatter:overlay] all_spaces={on} window={label} behavior_bits={:#x}",
            behavior.bits()
        );
    }
}

/// Detect-feed input, called on the emitting (detect worker) thread
/// under the DetectServer lock: only non-blocking dispatches here.
/// Visibility and positioning are derived live in the main-thread
/// reconcile.
fn on_detect_event(app: &tauri::AppHandle, feed: &DetectFeed) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    // Space-membership toggle, change-only: on exactly while the
    // target is fullscreen. Dispatched before the reconcile lands on
    // the main queue (FIFO), so behavior is configured before any
    // show drains.
    {
        let Ok(mut inner) = state.inner.lock() else {
            return;
        };
        if inner.all_spaces != feed.target_fullscreen {
            inner.all_spaces = feed.target_fullscreen;
            #[cfg(target_os = "macos")]
            {
                let on = inner.all_spaces;
                let sp_app = app.clone();
                let _ = app.run_on_main_thread(move || set_all_spaces(&sp_app, on));
            }
        }
    }
    // The rail geometry needs `available_monitors` (an event-loop
    // query) — hence the main-thread reconcile rather than doing it
    // here, under the detect lock.
    reconcile_visibility(app);
}

/// Tray checkbox input: flips the persisted enable gate; visibility
/// itself is reconciled from live state (enable while a mail client is
/// frontmost shows immediately; disable always hides immediately —
/// user intent).
pub(crate) fn toggle_enabled(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    // Flip only the enable gate — detection is read live by the
    // reconcile.
    let enabled = match state.inner.lock() {
        Ok(mut inner) => {
            inner.enabled = !inner.enabled;
            inner.enabled
        }
        Err(_) => return,
    };

    // Persist outside the state lock — disk IO must not hold it.
    save_enabled(&state.data_dir, enabled);

    reconcile_visibility(app);

    // Keep the tray check item in sync.
    match app.try_state::<tauri::menu::CheckMenuItem<tauri::Wry>>() {
        Some(item) => {
            if let Err(e) = item.set_checked(enabled) {
                eprintln!("[anymatter] set_checked failed: {e:?}");
            }
        }
        None => eprintln!("[anymatter] overlay check menu item unavailable"),
    }
}

/// Startup-pull budget: ~5s of 100ms polls. Placement normally lands
/// on the first poll; the bound only matters when no mail window ever
/// appears (hidden is then the correct state — later events own
/// visibility from there).
const STARTUP_PULL_POLLS: u32 = 50;
const STARTUP_PULL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

fn startup_pull_continues(placed: bool, polls: u32) -> bool {
    !placed && polls < STARTUP_PULL_POLLS
}

/// Level-triggered visibility fed by edge-triggered change-only
/// events needs one pull-until-consistent pass at startup: a detect
/// emit landing before the listener registers is lost forever (later
/// emits fire only on change), so poll the live detect state until a
/// placement records a rail frame. From then on events own
/// everything; `reconcile_visibility` is idempotent, so a poll racing
/// a real event is harmless.
fn spawn_startup_pull(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let mut polls = 0u32;
        while startup_pull_continues(rail_frame(&app).is_some(), polls) {
            reconcile_visibility(&app);
            std::thread::sleep(STARTUP_PULL_INTERVAL);
            polls += 1;
        }
    });
}

/// Register the `detect://status` listener at setup. Detect emits an
/// initial status on watch registration, so a launch with the flag
/// enabled shows the overlay with no user interaction.
pub(crate) fn spawn_detect_listener(app: &tauri::AppHandle) {
    let app = app.clone();
    let handler_app = app.clone();
    // The id is deliberately dropped: the listener lives for the
    // app's lifetime.
    let _ = app.listen(
        DETECT_STATUS_EVENT,
        move |event| match serde_json::from_str::<DetectFeed>(event.payload()) {
            Ok(feed) => on_detect_event(&handler_app, &feed),
            Err(e) => eprintln!("[anymatter:overlay] unparseable detect payload: {e}"),
        },
    );
    eprintln!("[anymatter:overlay] listener ready");
    spawn_startup_pull(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static DIR_SEQ: AtomicU32 = AtomicU32::new(0);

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

    // ---- startup pull loop decision ----

    #[test]
    fn startup_pull_continues_until_placed_or_budget_spent() {
        assert!(startup_pull_continues(false, 0));
        assert!(startup_pull_continues(false, STARTUP_PULL_POLLS - 1));
        assert!(!startup_pull_continues(false, STARTUP_PULL_POLLS));
    }

    #[test]
    fn startup_pull_stops_once_placed() {
        assert!(!startup_pull_continues(true, 0));
        assert!(!startup_pull_continues(true, STARTUP_PULL_POLLS - 1));
    }
}
