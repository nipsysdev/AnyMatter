//! Overlay window driver: a slim 48×240 rail floating beside the
//! detected mail client's window (story #34), presenting inbox
//! intelligence without replacing the app underneath.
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
//! layer the system IME behind us); it gets normal-level panels in a
//! later story.
//!
//! Window ops run on the main thread only, in logical points.
//! Accepted edge: dismissing the popover calls `app.hide()` and hides
//! the rail too; the next detect event re-shows it.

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

/// Hand-edited margin config file (points) inside the app data dir.
/// No UI writes it yet; missing/unparseable means the default.
const MARGIN_FILE: &str = "overlay.margin";

/// Hand-edited title-bar band height (points) — the top strip of the
/// mail window where a left press hides the rail (story #36 item 5).
/// Consumed by detect's press watcher; same rules as the margin file.
const TITLEBAR_FILE: &str = "overlay.titlebar";

/// Rail/panel geometry constants and pure helpers live in
/// ui/geometry.rs — the single source shared with reply.rs and pinned
/// against the frontend CSS by a contract test.
use super::geometry::{
    containing_display, docked_anchor, drag_target, rail_anchor, slide_x, slide_y, DisplayBounds,
    Slide, DOCKED_HEIGHT, DOCKED_WIDTH, RAIL_HEIGHT, RAIL_WIDTH,
};

/// Default gap between the mail window's edge and the rail, in points
/// (2026-08-23 spacing pass; equals the docked rail's menu-bar
/// clearance — DOCK_TOP_GAP − 30).
const DEFAULT_MARGIN: f64 = 10.0;

/// Default press-band height: the macOS title bar. A taller value can
/// cover Safari's tab strip if it proves worth it.
pub(crate) const DEFAULT_TITLE_BAND: f64 = 28.0;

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

/// Load the hand-edited margin config; every failure mode (missing,
/// unparseable, non-finite) falls back to the default. Negatives
/// clamp to 0.
pub(crate) fn load_margin(dir: &Path) -> f64 {
    std::fs::read_to_string(dir.join(MARGIN_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|m| m.is_finite())
        .unwrap_or(DEFAULT_MARGIN)
        .max(0.0)
}

/// Same contract as `load_margin`, for the press band.
pub(crate) fn load_title_band(dir: &Path) -> f64 {
    std::fs::read_to_string(dir.join(TITLEBAR_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|b| b.is_finite())
        .unwrap_or(DEFAULT_TITLE_BAND)
        .max(0.0)
}

// ---- visibility state ----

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
    /// stale slide back after the reset (16ms poll race, review
    /// finding 2026-08-23).
    pub(crate) drag_gen: u64,
}

/// One armed grip drag: AXIS-LOCKED and clamped (2026-08-23 feedback).
/// Vertical rail: moves vertically only, bounded by the mail window's
/// top/bottom. Docked rail: moves horizontally only, bounded by the
/// display edges. Driven by press_watch's cursor poll (16ms), NOT the
/// system drag loop — which cannot be constrained and swallows DOM
/// clicks.
#[derive(Clone, Copy)]
pub(crate) struct RailDrag {
    /// Generation at arm time — invalidated by a reset (see drag_gen).
    pub(crate) gen: u64,
    /// True: moving axis is x (docked/horizontal rail); false: y.
    pub(crate) horizontal: bool,
    /// cursor − window-origin along the moving axis, at grab time.
    grab_offset: f64,
    /// Locked value for the stationary axis.
    fixed: f64,
    /// Inclusive clamp range for the moving axis.
    lo: f64,
    hi: f64,
    /// Rail size at grab (rect bookkeeping while dragging).
    w: f64,
    h: f64,
}

/// Visibility intent, derived from the two live inputs.
fn shown(enabled: bool, detected: bool) -> bool {
    enabled && detected
}

/// Pure visibility gate from live detect status (story #29 motion,
/// story #31 space_hidden): the overlay shows only while a mail client
/// is detected, its window is at rest, and its space is the active one.
fn gate(detected: bool, motion_active: bool, space_hidden: bool) -> bool {
    detected && !motion_active && !space_hidden
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
    /// Gap between the mail window's edge and the rail, in points,
    /// loaded once at setup from `overlay.margin` (hand-edited; disk IO
    /// stays out of the event path).
    pub(crate) margin: f64,
}

// ---- tauri-facing drivers ----

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    // Rail shape (story #34): assert the exact logical size at creation.
    // tauri.conf.json carries the same logical 48×240, but an explicit
    // set_size pins it even if a config-derived size could ever land
    // physical on a scaled display.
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
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
        if let Err(e) = apply_vibrancy(
            window,
            NSVisualEffectMaterial::Popover,
            Some(NSVisualEffectState::Active),
            Some(12.0),
        ) {
            eprintln!("[anymatter:overlay] apply_vibrancy failed: {e:?}");
        }

        use objc2::ClassType;
        if let Ok(ptr) = window.ns_window() {
            // Clicks without activation: swizzle to an NSPanel wearing
            // NonactivatingPanel. A click takes window key status from
            // the mail client (accepted trade — see module doc); the
            // app itself never activates. All panel config runs here,
            // once at creation, before the first orderFront.
            // SAFETY: ptr is the app-owned NSWindow handle; borrowed
            // for this main-thread setup block only.
            let obj: &objc2::runtime::AnyObject =
                unsafe { &*(ptr as *const objc2::runtime::AnyObject) };
            // SAFETY: object_setClass to NSPanel — adds no ivars over
            // NSWindow (same instance layout; tauri-nspanel
            // precedent).
            unsafe { objc2::runtime::AnyObject::set_class(obj, objc2_app_kit::NSPanel::class()) };
            // SAFETY: the isa is NSPanel now; same scope.
            let panel: &objc2_app_kit::NSPanel =
                unsafe { &*(ptr as *const objc2_app_kit::NSPanel) };
            panel.setStyleMask(
                panel.styleMask() | objc2_app_kit::NSWindowStyleMask::NonactivatingPanel,
            );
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

        // The whole rail window is interactive (it never overlaps
        // mail content — see rail_anchor).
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

// ---- faded show/hide (story #29 polish) ----

/// Fade duration target. "Quick": long enough to read as intentional
/// softness, short enough to never lag a re-show after a fast
/// cmd-tab flip (~7 display frames at 60Hz).
const FADE_DURATION_MS: u64 = 120;

/// Step cadence — one alpha write per display frame's worth of time.
const FADE_STEP_MS: u64 = 15;

/// Fade bookkeeping. `epoch` is strictly monotonic: a superseded
/// stepper sees a mismatch and aborts. `active` marks a fade in flight
/// (cleared only by its completing owner) and dedupes same-direction
/// requests; `toward_show` is its direction — an opposite-direction
/// request supersedes and continues from the current alpha.
static FADE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FADE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FADE_TOWARD_SHOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Linear interpolation for one fade step — pure for testability.
fn fade_step(from: f64, to: f64, i: u32, n: u32) -> f64 {
    if n == 0 {
        return to;
    }
    from + (to - from) * f64::from(i) / f64::from(n)
}

/// Current window alpha (1.0 when unreachable). Main thread only,
/// like `set_overlay_alpha`.
#[cfg(target_os = "macos")]
fn overlay_alpha(win: &tauri::WebviewWindow) -> f64 {
    win.ns_window()
        .map(|ptr| {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.alphaValue()
        })
        .unwrap_or(1.0)
}

/// One alpha write on the main thread (NSWindow is main-thread-only).
#[cfg(target_os = "macos")]
fn set_overlay_alpha(app: &tauri::AppHandle, alpha: f64) {
    if let Some(win) = app.get_webview_window("overlay") {
        if let Ok(ptr) = win.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setAlphaValue(alpha);
        }
    }
}

/// Animate alpha toward `to`, then run `done` on the main thread.
/// The stepper aborts once superseded; a superseding fade continues
/// from the current alpha, so rapid flapping converges.
fn fade_overlay(app: &tauri::AppHandle, to: f64, done: Option<Box<dyn FnOnce() + Send>>) {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, to, done);
    }
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        let my_epoch = FADE_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
        FADE_ACTIVE.store(true, Ordering::Release);
        let from = app
            .get_webview_window("overlay")
            .map(|w| overlay_alpha(&w))
            .unwrap_or(1.0);
        let steps = (FADE_DURATION_MS / FADE_STEP_MS).max(1) as u32;
        let app = app.clone();
        std::thread::spawn(move || {
            for i in 1..=steps {
                if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                    // Superseded — the newer fade owns the window AND
                    // the active flag; abort without touching either.
                    return;
                }
                let alpha = fade_step(from, to, i, steps);
                let step_app = app.clone();
                let _ = app.run_on_main_thread(move || set_overlay_alpha(&step_app, alpha));
                std::thread::sleep(std::time::Duration::from_millis(FADE_STEP_MS));
            }
            match done {
                Some(done) => {
                    // Re-check the epoch ON the main thread before
                    // running `done`: a re-show racing the final steps
                    // of this fade-out would otherwise hide() after the
                    // new fade-in seeded alpha 0.
                    let rc_app = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        done();
                        if FADE_EPOCH.load(Ordering::Acquire) == my_epoch {
                            FADE_ACTIVE.store(false, Ordering::Release);
                            // Re-reconcile after completion: reconciles
                            // are edge-triggered, so a lost one must not
                            // strand the overlay (no-op in steady
                            // state).
                            reconcile_visibility(&rc_app);
                        }
                    });
                }
                None => {
                    // Same ownership rules, on the main thread (a
                    // stepper-thread clear could race a new fade's
                    // ACTIVE=true).
                    let rh_app = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        if FADE_EPOCH.load(Ordering::Acquire) != my_epoch {
                            return;
                        }
                        FADE_ACTIVE.store(false, Ordering::Release);
                        reconcile_visibility(&rh_app);
                    });
                }
            }
        });
    }
}

fn show_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if let Some(win) = app.get_webview_window("overlay") {
        // No set_focus: the overlay must never steal focus from the
        // app it floats over.
        let fading_out =
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire);
        let _ = win.show();
        if FADE_ACTIVE.load(Ordering::Acquire) && FADE_TOWARD_SHOW.load(Ordering::Acquire) {
            return; // an in-flight fade-in owns the animation
        }
        FADE_TOWARD_SHOW.store(true, Ordering::Release);
        eprintln!("[anymatter:overlay] shown ({why})");
        // Seed alpha 0 only for a fresh show (avoids a one-frame flash
        // at full opacity); reversing a fade-out continues from the
        // current alpha.
        if !fading_out {
            #[cfg(target_os = "macos")]
            set_overlay_alpha(app, 0.0);
        }
        fade_overlay(app, 1.0, None);
    }
}

fn hide_overlay(app: &tauri::AppHandle, why: &str) {
    use std::sync::atomic::Ordering;
    if app
        .get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
    {
        let already_fading_out =
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire);
        if already_fading_out {
            return;
        }
        FADE_TOWARD_SHOW.store(false, Ordering::Release);
        eprintln!("[anymatter:overlay] hidden ({why})");
        let hide_app = app.clone();
        fade_overlay(
            app,
            0.0,
            Some(Box::new(move || {
                if let Some(win) = hide_app.get_webview_window("overlay") {
                    let _ = win.hide();
                }
                // Reset so the window is never rediscovered at alpha 0
                // by a plain show() that bypasses this module.
                #[cfg(target_os = "macos")]
                set_overlay_alpha(&hide_app, 1.0);
            })),
        );
    }
}

fn overlay_visible(app: &tauri::AppHandle) -> bool {
    app.get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

// Pure reconcile decision. (true, true) is not always a no-op: a
// window mid-fade-OUT is still is_visible, and letting the fade
// finish would strand it hidden.
#[derive(PartialEq, Eq, Debug)]
enum VisAction {
    Show,
    Hide,
    None,
}

fn vis_action(show_wanted: bool, visible: bool, fade_out_in_flight: bool) -> VisAction {
    match (show_wanted, visible) {
        (true, false) => VisAction::Show,
        (true, true) => {
            if fade_out_in_flight {
                VisAction::Show
            } else {
                VisAction::None
            }
        }
        (false, true) => VisAction::Hide,
        (false, false) => VisAction::None,
    }
}

// pub(crate): reply's open/close re-run it so the rail re-anchors for
// the pair (or back to rail-only) immediately, not on the next detect
// event.
pub(crate) fn reconcile_visibility(app: &tauri::AppHandle) {
    let cb_app = app.clone();
    // Non-blocking enqueue: safe from the detect worker (inside the
    // emit chain) and from the main thread (menu handler).
    let _ = app.run_on_main_thread(move || {
        let enabled_and_margin = cb_app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().map(|i| (i.enabled, s.margin)));
        let Some((enabled, margin)) = enabled_and_margin else {
            return;
        };
        let status = cb_app
            .try_state::<detect::DetectServer>()
            .map(|s| detect::detect_status(s));
        // Pair-aware anchoring: with the reply panel wanted, the side
        // must fit rail+panel as a unit (see rail_anchor).
        let pair_extra = super::reply::pair_extra(&cb_app);
        // Re-anchor on every frame-bearing event, ordered before the
        // show below so the window can't flash at a stale spot. Always
        // places: side anchor or docked-out — `None` (no geometry at
        // all) gates visibility.
        let docked = status
            .as_ref()
            .and_then(|s| s.frame.as_ref())
            .and_then(|frame| position_overlay(&cb_app, frame, margin, pair_extra));
        // Visibility gate (see `gate`): detected, at rest, space
        // active — plus placement existing above.
        let detected = status
            .as_ref()
            .map(|s| gate(s.detected, s.motion_active, s.space_hidden) && docked.is_some())
            .unwrap_or(false);
        // A mid-fade-out window is "dying", not "shown" (see
        // vis_action).
        let fade_out_in_flight = {
            use std::sync::atomic::Ordering;
            FADE_ACTIVE.load(Ordering::Acquire) && !FADE_TOWARD_SHOW.load(Ordering::Acquire)
        };
        match vis_action(
            shown(enabled, detected),
            overlay_visible(&cb_app),
            fade_out_in_flight,
        ) {
            VisAction::Show => show_overlay(&cb_app, "mail frontmost, rail anchored"),
            VisAction::Hide => hide_overlay(&cb_app, "disabled, no mail frontmost, or moving"),
            VisAction::None => {}
        }
        // Attachment sync: the reply panel follows the rail (pair
        // model). Docked mode changes the panel's rules: position below
        // the mini-rail, park on focus loss (never sink behind mail).
        super::reply::sync_with_rail(&cb_app, shown(enabled, detected), docked == Some(true));
    });
}

/// Display layout in logical points (physical px / scale factor —
/// the AX frame's space). MAIN THREAD ONLY: an event-loop query;
/// blocking on it from the detect worker (inside the detect lock)
/// could deadlock against a reconcile holding that lock.
pub(crate) fn display_bounds(app: &tauri::AppHandle) -> Vec<DisplayBounds> {
    app.available_monitors()
        .map(|monitors| {
            monitors
                .iter()
                .map(|m| {
                    let sf = m.scale_factor();
                    DisplayBounds {
                        x: m.position().x as f64 / sf,
                        y: m.position().y as f64 / sf,
                        width: m.size().width as f64 / sf,
                        height: m.size().height as f64 / sf,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Place the rail: side anchor when it fits (pair-aware, see
/// rail_anchor), else DOCKED-OUT — the horizontal mini-rail under the
/// menu bar (no side room for the rail means no side room at all; the
/// HUD stays present instead of hiding). Returns Some(docked) when
/// placed (or already user-pinned), None when no geometry exists (no
/// window/display). Main thread only; logical points. Does not show
/// the window — that's visibility's job.
fn position_overlay(
    app: &tauri::AppHandle,
    frame: &detect::Frame,
    margin: f64,
    pair_extra: f64,
) -> Option<bool> {
    let win = app.get_webview_window("overlay")?;
    // An armed grip drag owns positioning: a reconcile landing mid-drag
    // would fight drag_tick's per-tick set_position with frozen-vs-new
    // geometry (review race finding). Keep the last placement.
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(inner) = state.inner.lock() {
            if inner.drag.is_some() {
                return Some(inner.docked);
            }
        }
    }
    let display = containing_display(frame, &display_bounds(app))?;
    // Tray icon center x (logical) — the docked rail centers under the
    // app's menu-bar mark when the rect is available.
    let scale = win.scale_factor().unwrap_or(1.0);
    let tray_center_x = app
        .tray_by_id("main")
        .and_then(|t| t.rect().ok().flatten())
        .map(|r| {
            // Rect fields are Physical|Logical enums; normalize to
            // logical using the rail's scale factor.
            let px = match r.position {
                tauri::Position::Physical(p) => p.x as f64 / scale,
                tauri::Position::Logical(p) => p.x,
            };
            let w = match r.size {
                tauri::Size::Physical(s) => s.width as f64 / scale,
                tauri::Size::Logical(s) => s.width,
            };
            px + w / 2.0
        });
    let (docked, x, y) =
        match rail_anchor(frame, &display, RAIL_WIDTH, RAIL_HEIGHT, margin, pair_extra) {
            Some((sx, sy)) => (false, sx, sy),
            None => {
                let (dx, dy) = docked_anchor(&display, tray_center_x);
                (true, dx, dy)
            }
        };
    // USER-SLID override (relative, 2026-08-23 fix): re-derive the
    // placement from the CURRENT frame so the rail stays glued to the
    // window/display through moves and resizes. A mode transition
    // (slide axis vs where the rail now belongs) drops the slide and
    // falls through to auto.
    let (docked, x, y) = {
        let slid = app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().and_then(|i| i.user_slide));
        match slide_applies(slid, docked) {
            SlideUse::KeepSide => {
                let s = slid.expect("KeepSide implies Some");
                (false, x, slide_y(frame, s.offset, RAIL_HEIGHT))
            }
            SlideUse::KeepDocked => {
                let s = slid.expect("KeepDocked implies Some");
                (true, slide_x(&display, s.offset, DOCKED_WIDTH), y)
            }
            SlideUse::Drop => {
                if slid.is_some() {
                    if let Some(state) = app.try_state::<OverlayState>() {
                        if let Ok(mut inner) = state.inner.lock() {
                            inner.user_slide = None;
                        }
                    }
                }
                (docked, x, y)
            }
        }
    };
    // Resize only on mode change (per-event set_size would reflow the
    // webview constantly); side 48×240 ⇄ docked 248×52.
    let (want_w, want_h) = if docked {
        (DOCKED_WIDTH, DOCKED_HEIGHT)
    } else {
        (RAIL_WIDTH, RAIL_HEIGHT)
    };
    if let Ok(cur) = win.inner_size() {
        let (cw, ch) = (cur.width as f64 / scale, cur.height as f64 / scale);
        if (cw - want_w).abs() > 0.5 || (ch - want_h).abs() > 0.5 {
            let _ = win.set_size(tauri::LogicalSize::new(want_w, want_h));
        }
    }
    if let Err(e) = win.set_position(tauri::LogicalPosition::new(x, y)) {
        eprintln!("[anymatter:overlay] set_position failed: {e:?}");
    }
    // Change-only docked bookkeeping (this runs per detect event):
    // the reply panel reads the flag for its level choreography, and
    // the transition log stays quiet in steady state. The frame feeds
    // the press watcher's rail-rect exclusion (always, both modes).
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(mut inner) = state.inner.lock() {
            let placed = Some((x, y, want_w, want_h));
            if inner.docked != docked || inner.rail_frame != placed {
                inner.docked = docked;
                inner.rail_frame = placed;
                if docked {
                    eprintln!("[anymatter:overlay] docked out — no side room");
                } else {
                    eprintln!("[anymatter:overlay] docked in — side room returned");
                }
            }
        }
    }
    Some(docked)
}

/// Overlay window events. Moved maintains the rail rect while a user
/// slide is active (press exclusion + panel follow). Arming lives in
/// the grip command — a Moved-based arm (move + button held)
/// false-positives on our own reconcile positioning during held-button
/// scenarios (S6 composes a real button-down with programmatic mail
/// moves).
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() != "overlay" {
        return;
    }
    if let tauri::WindowEvent::Moved(pos) = event {
        let app = window.app_handle();
        let pinned = app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().map(|i| i.user_slide.is_some()))
            .unwrap_or(false);
        if !pinned {
            return;
        }
        let scale = window.scale_factor().unwrap_or(1.0);
        let (x, y) = (pos.x as f64 / scale, pos.y as f64 / scale);
        let (w, h) = window
            .inner_size()
            .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
            .unwrap_or((RAIL_WIDTH, RAIL_HEIGHT));
        if let Some(state) = app.try_state::<OverlayState>() {
            if let Ok(mut inner) = state.inner.lock() {
                inner.rail_frame = Some((x, y, w, h));
            }
        }
        super::reply::on_rail_moved(app);
    }
}

/// Double-click window for the grip reset gesture.
pub(crate) const DBLCLICK_MS: u64 = 400;

/// Pure grip-gesture decision (review extraction): given the time
/// since the last grip press, is this press a new drag arm or the
/// second half of a double-click (reset)?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GripAction {
    Arm,
    Reset,
}

fn grip_gap_to_action(gap: Option<std::time::Duration>) -> GripAction {
    match gap {
        Some(g) if g < std::time::Duration::from_millis(DBLCLICK_MS) => GripAction::Reset,
        _ => GripAction::Arm,
    }
}

/// Pure slide-override decision (review extraction): does a stored
/// user slide apply to the mode the rail is in now?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SlideUse {
    /// Side rail, vertical slide: keep (y re-derived from the frame).
    KeepSide,
    /// Docked rail, horizontal slide: keep (x re-derived from display).
    KeepDocked,
    /// Axis mismatch (side⇄docked transition): drop the slide, auto.
    Drop,
}

fn slide_applies(slid: Option<Slide>, docked: bool) -> SlideUse {
    match slid {
        Some(s) if !s.horizontal && !docked => SlideUse::KeepSide,
        Some(s) if s.horizontal && docked => SlideUse::KeepDocked,
        Some(_) => SlideUse::Drop,
        None => SlideUse::Drop,
    }
}

/// Tell the webview a grip interaction just ended. The non-key panel
/// never sees the mouseup or a failed arm — without this the
/// .dragging fill sticks (review finding 2026-08-23). Idempotent
/// frontend-side.
fn emit_drag_end(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let _ = app.emit_to("overlay", "overlay://drag-end", ());
}

/// Grip mousedown. Two gestures, detected in Rust (a DOM dblclick
/// can't be trusted here — the system drag loop swallowed it; the
/// Rust timing check is the robust path):
/// - second mousedown within DBLCLICK_MS → reset to auto-anchoring;
/// - otherwise → ARM a custom axis-locked drag (see RailDrag). The
///   drag runs in drag_tick from press_watch's cursor poll; a slide is
///   stored only when a move is actually applied — a plain grip click
///   (no move) changes nothing.
#[tauri::command]
pub fn rail_grip_drag(app: tauri::AppHandle) {
    use std::time::Instant;
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    let now = Instant::now();
    let mut reset = false;
    let mut arm = false;
    let mut gen = 0;
    if let Ok(mut inner) = state.inner.lock() {
        let action = grip_gap_to_action(inner.last_grip_at.map(|t| now.duration_since(t)));
        match action {
            GripAction::Reset => {
                inner.last_grip_at = None;
                // Invalidate any drag a poll tick still holds + end the
                // webview's dragging look (this path never arms, so no
                // button-up will emit it later).
                inner.drag_gen = inner.drag_gen.wrapping_add(1);
                let was_armed = inner.drag.is_some();
                inner.drag = None;
                emit_drag_end(&app);
                if was_armed || inner.user_slide.is_some() {
                    inner.user_slide = None;
                    reset = true;
                }
            }
            GripAction::Arm => {
                inner.last_grip_at = Some(now);
                gen = inner.drag_gen;
                arm = true;
            }
        }
    }
    if reset {
        eprintln!("[anymatter:overlay] user-slide cleared — re-anchoring");
        reconcile_visibility(&app);
        return;
    }
    if !arm {
        // Nothing armed: make sure the webview's dragging look ends
        // (it painted the class on mousedown).
        emit_drag_end(&app);
        return;
    }
    // Arm: sample rail geometry, pick the axis by orientation, compute
    // the clamp bounds. Any bail here also ends the dragging look.
    let scale = win.scale_factor().unwrap_or(1.0);
    let (Ok(pos), Ok(sz)) = (win.outer_position(), win.inner_size()) else {
        emit_drag_end(&app);
        return;
    };
    let (x, y) = (pos.x as f64 / scale, pos.y as f64 / scale);
    let (w, h) = (sz.width as f64 / scale, sz.height as f64 / scale);
    let (mx, my) = crate::detect::mouse_position();
    let rail_frame = detect::Frame {
        x,
        y,
        width: w,
        height: h,
    };
    let horizontal = w > h;
    let drag = if horizontal {
        // Docked: slide along the display, edge to edge.
        let Some(d) = containing_display(&rail_frame, &display_bounds(&app)) else {
            emit_drag_end(&app);
            return;
        };
        RailDrag {
            gen,
            horizontal: true,
            grab_offset: mx - x,
            fixed: y,
            lo: d.x,
            hi: d.right() - w,
            w,
            h,
        }
    } else {
        // Side: slide along the mail window, top to bottom. No frame
        // (detection gone) → nothing to slide along; abort the drag.
        let Some(f) = app
            .try_state::<detect::DetectServer>()
            .map(|s| detect::detect_status(s))
            .and_then(|st| st.frame)
        else {
            emit_drag_end(&app);
            return;
        };
        RailDrag {
            gen,
            horizontal: false,
            grab_offset: my - y,
            fixed: x,
            lo: f.y,
            hi: f.y + f.height - h,
            w,
            h,
        }
    };
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(mut inner) = state.inner.lock() {
            inner.drag = Some(drag);
        }
    }
}

/// One tick of an armed grip drag (from press_watch's cursor poll):
/// apply the axis-locked, clamped position while the button is held;
/// button-up ends the drag. Returns true while a drag is active (the
/// caller suppresses press-watch arming — a rail drag crossing the
/// mail title band must not hide the rail mid-drag).
pub(crate) fn drag_tick(app: &tauri::AppHandle, mx: f64, my: f64, button_down: bool) -> bool {
    let Some(state) = app.try_state::<OverlayState>() else {
        return false;
    };
    let Some(win) = app.get_webview_window("overlay") else {
        return false;
    };
    let drag = match state.inner.lock() {
        Ok(mut inner) => {
            if !button_down {
                let was_armed = inner.drag.is_some();
                inner.drag = None;
                if was_armed {
                    // Drag over: tell the webview — it can't see the
                    // mouseup (non-key panel), so the dragging class
                    // would stick without this.
                    emit_drag_end(app);
                }
                return false;
            }
            inner.drag
        }
        Err(_) => return false,
    };
    let Some(drag) = drag else {
        return false;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    // Size divergence (a mid-drag mode flip by the reconcile resizing
    // the window) invalidates the frozen bounds: drop the drag rather
    // than fight per-tick (review finding).
    let size_ok = win.inner_size().is_ok_and(|s| {
        (s.width as f64 / scale - drag.w).abs() <= 0.5
            && (s.height as f64 / scale - drag.h).abs() <= 0.5
    });
    if !size_ok {
        if let Ok(mut inner) = state.inner.lock() {
            inner.drag = None;
        }
        emit_drag_end(app);
        return false;
    }
    let (tx, ty) = drag_target(
        drag.horizontal,
        (mx, my),
        drag.grab_offset,
        drag.fixed,
        drag.lo,
        drag.hi,
    );
    let current = win
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale));
    if current.ok() != Some((tx, ty)) {
        let _ = win.set_position(tauri::LogicalPosition::new(tx, ty));
        if let Ok(mut inner) = state.inner.lock() {
            // Generation check: a double-click reset may have cleared
            // the slide between our read and this write — never
            // resurrect a stale slide (review race finding).
            if inner.drag_gen != drag.gen {
                inner.drag = None;
                return true;
            }
            inner.rail_frame = Some((tx, ty, drag.w, drag.h));
            // Always refresh the stored offset on an applied move — a
            // PREVIOUS drag's slide may already be stored (an is_none
            // guard would keep the stale offset; verified live).
            let slid_before = inner.user_slide.is_some();
            inner.user_slide = Some(Slide {
                horizontal: drag.horizontal,
                offset: if drag.horizontal { tx } else { ty } - drag.lo,
            });
            if !slid_before {
                eprintln!("[anymatter:overlay] user-slid — offset locked to the window");
            }
        }
        super::reply::on_rail_moved(app);
    }
    true
}

/// Keyboard grip nudge (a11y — the drag is pointer-only otherwise):
/// move the slide by `delta` along the CURRENT axis (vertical rail:
/// arrows up/down; docked: left/right — the off-axis value is ignored
/// by the caller). Applies immediately via the reconcile's clamps.
#[tauri::command]
pub fn rail_grip_nudge(app: tauri::AppHandle, dx: f64, dy: f64) {
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    let docked = win.inner_size().is_ok_and(|s| s.width > s.height);
    let horizontal = docked;
    let delta = if horizontal { dx } else { dy };
    let (Ok(pos), Ok(sz)) = (win.outer_position(), win.inner_size()) else {
        return;
    };
    let (x, y) = (pos.x as f64 / scale, pos.y as f64 / scale);
    let (w, h) = (sz.width as f64 / scale, sz.height as f64 / scale);
    if let Ok(mut inner) = state.inner.lock() {
        let offset = match inner.user_slide {
            Some(s) if s.horizontal == horizontal => s.offset + delta,
            // Axis changed since the slide (or none yet): seed from the
            // CURRENT position so the nudge is relative to what's on
            // screen.
            _ => {
                let origin = if horizontal {
                    let rf = detect::Frame {
                        x,
                        y,
                        width: w,
                        height: h,
                    };
                    containing_display(&rf, &display_bounds(&app))
                        .map(|d| x - d.x)
                        .unwrap_or(0.0)
                } else {
                    app.try_state::<detect::DetectServer>()
                        .map(|s| detect::detect_status(s))
                        .and_then(|st| st.frame)
                        .map(|f| y - f.y)
                        .unwrap_or(0.0)
                };
                origin + delta
            }
        };
        inner.user_slide = Some(Slide { horizontal, offset });
    }
    eprintln!("[anymatter:overlay] keyboard nudge — slide adjusted");
    reconcile_visibility(&app);
}

/// Detect-feed input, called on the emitting (detect worker) thread
/// under the DetectServer lock: only non-blocking dispatches here.
/// Visibility and positioning are derived live in the main-thread
/// reconcile.
pub(crate) fn on_detect_event(app: &tauri::AppHandle, feed: &DetectFeed) {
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

    // Persist outside the state lock (disk IO must not block folds).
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

/// Minimal detect-status payload: only the field the listener must
/// forward. Everything else (frame, motion, detection) is re-read live
/// in the reconcile, so forwarding it would invite staleness.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DetectFeed {
    /// Drives the dynamic canJoinAllSpaces toggle. Defaulted: a
    /// payload without it reads as "not fullscreen" (safe no-op).
    #[serde(default)]
    target_fullscreen: bool,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::geometry::DOCK_TOP_GAP;
    use std::sync::atomic::{AtomicU32, Ordering};

    static DIR_SEQ: AtomicU32 = AtomicU32::new(0);

    // ---- fade_step (alpha lerp) ----

    #[test]
    fn fade_step_endpoints_and_midpoints() {
        // Fade in 0→1 over 4 steps: endpoints exact, interior linear.
        assert_eq!(fade_step(0.0, 1.0, 0, 4), 0.0);
        assert!((fade_step(0.0, 1.0, 1, 4) - 0.25).abs() < 1e-9);
        assert!((fade_step(0.0, 1.0, 2, 4) - 0.5).abs() < 1e-9);
        assert_eq!(fade_step(0.0, 1.0, 4, 4), 1.0);
        // Fade out 1→0 mirrors it.
        assert_eq!(fade_step(1.0, 0.0, 4, 4), 0.0);
        assert!((fade_step(1.0, 0.0, 1, 4) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn fade_step_zero_steps_lands_on_target() {
        // Degenerate n=0 must not divide by zero and must land at the
        // target — a caller asking for an instant transition gets one.
        assert_eq!(fade_step(0.3, 0.9, 0, 0), 0.9);
        assert_eq!(fade_step(0.9, 0.3, 7, 0), 0.3);
    }

    #[test]
    fn fade_step_sweep_monotone_and_lands_exact() {
        // Deterministic sweep (story #36 item 3; randomized seeds join
        // the Tier-2 proptest batch): every step stays monotone between
        // the endpoints, i=0 is exactly `from`, i=n lands on `to` (f64
        // lerp accumulates, so landing gets a tight tolerance), and
        // degenerate n=0 always yields the target.
        for from in [-0.2, 0.0, 0.3, 1.0, 1.7] {
            for to in [-0.2, 0.0, 0.3, 1.0, 1.7] {
                for n in [0u32, 1, 8] {
                    for i in 0..=n {
                        let v = fade_step(from, to, i, n);
                        if n == 0 {
                            assert_eq!(v, to);
                            continue;
                        }
                        if i == 0 {
                            assert_eq!(v, from);
                        }
                        if i == n {
                            assert!((v - to).abs() < 1e-12);
                        }
                        if i > 0 {
                            let prev = fade_step(from, to, i - 1, n);
                            if to > from {
                                assert!(v >= prev);
                            } else if to < from {
                                assert!(v <= prev);
                            } else {
                                assert_eq!(v, prev);
                            }
                        }
                    }
                }
            }
        }
    }

    // ---- visibility gate (story #29 motion, story #31 space_hidden) ----

    // ---- vis_action (reconcile decision incl. mid-hide reversal) ----

    #[test]
    fn vis_action_shows_hidden_window_when_gate_open() {
        assert_eq!(vis_action(true, false, false), VisAction::Show);
        // Fade state irrelevant when the window is outright hidden.
        assert_eq!(vis_action(true, false, true), VisAction::Show);
    }

    #[test]
    fn vis_action_hides_visible_window_when_gate_closed() {
        assert_eq!(vis_action(false, true, false), VisAction::Hide);
    }

    #[test]
    fn vis_action_noops_on_stable_states() {
        // Stably shown: gate open, visible, nothing fading out.
        assert_eq!(vis_action(true, true, false), VisAction::None);
        // Stably hidden: gate closed, window hidden.
        assert_eq!(vis_action(false, false, true), VisAction::None);
    }

    #[test]
    fn vis_action_reverses_a_mid_hide_fade() {
        // THE MENU-DISMISS STRAND (live 2026-08-22): gate re-opened by
        // a fast release while the 120ms fade-out still had the window
        // is_visible — (true, true) must SHOW (reverse), not no-op.
        assert_eq!(vis_action(true, true, true), VisAction::Show);
    }

    #[test]
    fn gate_requires_detected_at_rest_on_active_space() {
        assert!(gate(true, false, false));
    }

    #[test]
    fn gate_blocks_on_motion_or_space_hidden_or_undetected() {
        assert!(!gate(false, false, false));
        assert!(!gate(true, true, false));
        assert!(!gate(true, false, true));
        assert!(!gate(true, true, true));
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

    // ---- margin file ----

    #[test]
    fn margin_missing_or_garbage_falls_back_to_default() {
        let dir = temp_data_dir();
        assert_eq!(load_margin(&dir), DEFAULT_MARGIN);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "not-a-number").unwrap();
        assert_eq!(load_margin(&dir), DEFAULT_MARGIN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_round_trips_through_file() {
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "35").unwrap();
        assert_eq!(load_margin(&dir), 35.0);
        std::fs::write(dir.join(MARGIN_FILE), "  12.5\n").unwrap();
        assert_eq!(load_margin(&dir), 12.5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_negative_clamps_to_zero() {
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MARGIN_FILE), "-5").unwrap();
        assert_eq!(load_margin(&dir), 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn margin_nonfinite_falls_back_to_default() {
        // f64::from_str accepts these — they are parse "successes" that
        // must still be treated as garbage (inf would pin the overlay
        // top-left via the clamp).
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        for raw in ["inf", "-inf", "infinity", "NaN", "nan", "1e999"] {
            std::fs::write(dir.join(MARGIN_FILE), raw).unwrap();
            assert_eq!(load_margin(&dir), DEFAULT_MARGIN, "raw = {raw}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- titlebar band file (story #36 item 5) ----

    #[test]
    fn title_band_missing_or_garbage_falls_back_to_default() {
        let dir = temp_data_dir();
        assert_eq!(load_title_band(&dir), DEFAULT_TITLE_BAND);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TITLEBAR_FILE), "nope").unwrap();
        assert_eq!(load_title_band(&dir), DEFAULT_TITLE_BAND);
        for raw in ["inf", "NaN", "1e999"] {
            std::fs::write(dir.join(TITLEBAR_FILE), raw).unwrap();
            assert_eq!(load_title_band(&dir), DEFAULT_TITLE_BAND, "raw = {raw}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn title_band_round_trips_and_clamps() {
        let dir = temp_data_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TITLEBAR_FILE), "44").unwrap();
        assert_eq!(load_title_band(&dir), 44.0);
        std::fs::write(dir.join(TITLEBAR_FILE), "  36.5\n").unwrap();
        assert_eq!(load_title_band(&dir), 36.5);
        // 0 is legal (disables the press hide); negatives clamp to it.
        std::fs::write(dir.join(TITLEBAR_FILE), "-5").unwrap();
        assert_eq!(load_title_band(&dir), 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- rail geometry (story #34) ----

    fn frame(x: f64, y: f64, width: f64, height: f64) -> detect::Frame {
        detect::Frame {
            x,
            y,
            width,
            height,
        }
    }

    fn display(x: f64, y: f64, width: f64, height: f64) -> DisplayBounds {
        DisplayBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn rail_anchors_right_when_room_fits() {
        // Mail window at (100,50) 1200×800 on a 1920×1080 display,
        // margin 12: right room 620 ≥ 60 → RIGHT; near edge 12 from the
        // window's right edge; centered on the window's center (450) →
        // y = 450 − 120. Literals pin the formula against constant and
        // mutation swaps.
        let (x, y) = rail_anchor(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("right room fits");
        assert_eq!((x, y), (1312.0, 330.0));
    }

    #[test]
    fn rail_prefers_right_when_both_sides_fit() {
        let (x, _) = rail_anchor(
            &frame(560.0, 50.0, 800.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("both sides fit");
        assert_eq!(x, 560.0 + 800.0 + 12.0);
    }

    #[test]
    fn rail_flips_left_when_right_is_blocked() {
        // Window pinned to the display's right edge (20pt room < 60):
        // the rail mirrors to the left side, its near edge 12 from the
        // window's left edge.
        let (x, y) = rail_anchor(
            &frame(1860.0, 50.0, 40.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("left room fits");
        assert_eq!(x, 1860.0 - 12.0 - 48.0);
        assert_eq!(y, 330.0);
    }

    #[test]
    fn rail_hidden_when_neither_side_fits() {
        // Maximized window: fills the display → no room anywhere.
        // Fullscreen is the same rule, not a special case.
        assert!(rail_anchor(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .is_none());
        // Near-maximized: slivers on both sides, each < rail+margin.
        assert!(rail_anchor(
            &frame(30.0, 0.0, 1860.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .is_none());
    }

    #[test]
    fn rail_pair_flips_together_when_near_side_cannot_fit_both() {
        // Panel open (pair_extra 348 = 8 gap + 340 panel): window at
        // (1250,50) 630×800 → right room 40 < 48+12+348, left room
        // 1250 ≥ 408 → the PAIR flips left; the rail (not the panel
        // alone) mirrors to the window's left edge.
        let (x, _) = rail_anchor(
            &frame(1250.0, 50.0, 630.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            348.0,
        )
        .expect("left fits the pair");
        assert_eq!(x, 1250.0 - 12.0 - 48.0);
        // Same window, rail-only: right room 100 ≥ 60 → RIGHT stays.
        let (x, _) = rail_anchor(
            &frame(1190.0, 50.0, 630.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("rail-only right fits");
        assert_eq!(x, 1190.0 + 630.0 + 12.0);
        // With the pair: right room 100 < 408 → the pair flips LEFT
        // (the pair is what forces the flip, not the geometry alone).
        let (x, _) = rail_anchor(
            &frame(1190.0, 50.0, 630.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            348.0,
        )
        .expect("left fits the pair");
        assert_eq!(x, 1190.0 - 12.0 - 48.0);
    }

    #[test]
    fn rail_pair_hides_together_when_neither_side_fits_both() {
        // Window centered with ~300 each side: rail-only fits either
        // side, but 300 < 48+12+348 → with the panel open NEITHER side
        // fits → None (both hide together — no room for the panel
        // means no room for the rail).
        let f = frame(300.0, 50.0, 1320.0, 800.0);
        let d = display(0.0, 0.0, 1920.0, 1080.0);
        assert!(rail_anchor(&f, &d, 48.0, 240.0, 12.0, 0.0).is_some());
        assert!(rail_anchor(&f, &d, 48.0, 240.0, 12.0, 348.0).is_none());
    }

    #[test]
    fn grip_gap_to_action_windows_correctly() {
        use super::grip_gap_to_action;
        use super::GripAction::{Arm, Reset};
        use std::time::Duration;
        // No previous press (first ever, or long-stale None state).
        assert_eq!(grip_gap_to_action(None), Arm);
        // Just inside the window: double-click reset.
        assert_eq!(
            grip_gap_to_action(Some(Duration::from_millis(DBLCLICK_MS - 1))),
            Reset
        );
        // Exactly at the window: a NEW press (window is exclusive).
        assert_eq!(
            grip_gap_to_action(Some(Duration::from_millis(DBLCLICK_MS))),
            Arm
        );
        assert_eq!(grip_gap_to_action(Some(Duration::from_secs(5))), Arm);
    }

    #[test]
    fn slide_applies_matches_axis_to_mode() {
        use super::slide_applies;
        use super::SlideUse::{Drop, KeepDocked, KeepSide};
        let v = Some(Slide {
            horizontal: false,
            offset: 100.0,
        });
        let h = Some(Slide {
            horizontal: true,
            offset: 100.0,
        });
        assert_eq!(slide_applies(v, false), KeepSide);
        assert_eq!(slide_applies(h, true), KeepDocked);
        // Axis/mode mismatches drop (auto re-anchor).
        assert_eq!(slide_applies(v, true), Drop);
        assert_eq!(slide_applies(h, false), Drop);
        assert_eq!(slide_applies(None, false), Drop);
        assert_eq!(slide_applies(None, true), Drop);
    }

    #[test]
    fn drag_target_locks_axis_and_clamps() {
        // Vertical rail (horizontal=false): x stays fixed, y follows
        // the cursor clamped to the mail window's span (y 120..820 for
        // a 700pt window under a 240pt rail).
        assert_eq!(
            drag_target(false, (1444.0, 300.0), 60.0, 1420.0, 120.0, 820.0),
            (1420.0, 240.0)
        );
        assert_eq!(
            drag_target(false, (1444.0, 500.0), 60.0, 1420.0, 120.0, 820.0),
            (1420.0, 440.0)
        );
        // Above the window top: clamped to the top bound.
        assert_eq!(
            drag_target(false, (1444.0, 0.0), 60.0, 1420.0, 120.0, 820.0),
            (1420.0, 120.0)
        );
        // Below the window bottom: clamped to bottom − rail height.
        assert_eq!(
            drag_target(false, (1444.0, 2000.0), 60.0, 1420.0, 120.0, 820.0),
            (1420.0, 820.0)
        );
        // Horizontal rail (docked): y stays fixed, x follows clamped
        // to the display span.
        assert_eq!(
            drag_target(true, (1000.0, 60.0), 40.0, 30.0, 0.0, 1692.0),
            (960.0, 30.0)
        );
        assert_eq!(
            drag_target(true, (5.0, 60.0), 40.0, 30.0, 0.0, 1692.0),
            (0.0, 30.0)
        );
        assert_eq!(
            drag_target(true, (3000.0, 60.0), 40.0, 30.0, 0.0, 1692.0),
            (1692.0, 30.0)
        );
    }

    #[test]
    fn drag_target_degenerate_range_pins_to_lo() {
        // Rail taller than the mail window: the range inverts — pin to
        // the window top rather than producing an inverted clamp.
        assert_eq!(
            drag_target(false, (1444.0, 999.0), 60.0, 1420.0, 500.0, 300.0),
            (1420.0, 500.0)
        );
    }

    #[test]
    fn slide_y_tracks_the_window_and_clamps_to_current_span() {
        // Slid 300pt down the window: y = window top + offset.
        let f = frame(100.0, 120.0, 1000.0, 869.0);
        assert_eq!(slide_y(&f, 300.0, 240.0), 420.0);
        // Window RESIZED shorter (span 120..280): the same offset
        // re-clamps into the new span — never left floating outside
        // (the 2026-08-23 staleness bug).
        let short = frame(100.0, 120.0, 1000.0, 400.0);
        assert_eq!(slide_y(&short, 300.0, 240.0), 280.0);
        // Window MOVED: the slid position follows the new top.
        let moved = frame(700.0, 300.0, 1000.0, 869.0);
        assert_eq!(slide_y(&moved, 300.0, 240.0), 600.0);
        // Negative offset (above the top): clamps to the top.
        assert_eq!(slide_y(&f, -50.0, 240.0), 120.0);
        // Degenerate window shorter than the rail: pins to the top.
        let tiny = frame(100.0, 120.0, 1000.0, 100.0);
        assert_eq!(slide_y(&tiny, 10.0, 240.0), 120.0);
    }

    #[test]
    fn slide_x_tracks_the_display_and_clamps() {
        let d = display(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(slide_x(&d, 500.0, 228.0), 500.0);
        assert_eq!(slide_x(&d, 5000.0, 228.0), 1920.0 - 228.0);
        assert_eq!(slide_x(&d, -5.0, 228.0), 0.0);
        // Offset display: relative to its own origin.
        let d2 = display(100.0, 50.0, 1280.0, 800.0);
        assert_eq!(slide_x(&d2, 500.0, 228.0), 600.0);
    }

    #[test]
    fn docked_anchor_sits_top_right_below_the_menu_bar() {
        // Fallback (no tray rect): right-aligned with the side gap.
        let (x, y) = docked_anchor(&display(0.0, 0.0, 1920.0, 1080.0), None);
        assert_eq!((x, y), (1920.0 - DOCKED_WIDTH - 12.0, DOCK_TOP_GAP));
        let (x, y) = docked_anchor(&display(100.0, 50.0, 1280.0, 800.0), None);
        assert_eq!(
            (x, y),
            (100.0 + 1280.0 - DOCKED_WIDTH - 12.0, 50.0 + DOCK_TOP_GAP)
        );
    }

    #[test]
    fn docked_anchor_centers_under_the_tray_icon() {
        // Tray mark at display x ~1549 (center): the rail centers on
        // it, clamped to the display.
        let (x, y) = docked_anchor(&display(0.0, 0.0, 1920.0, 1080.0), Some(1549.0));
        assert_eq!(x, 1549.0 - DOCKED_WIDTH / 2.0);
        assert_eq!(y, DOCK_TOP_GAP);
        // Tray near the left edge: clamps to the display's left.
        let (x, _) = docked_anchor(&display(0.0, 0.0, 1920.0, 1080.0), Some(50.0));
        assert_eq!(x, 0.0);
        // Tray near the right edge: clamps inside the display.
        let (x, _) = docked_anchor(&display(0.0, 0.0, 1920.0, 1080.0), Some(1910.0));
        assert_eq!(x, 1920.0 - DOCKED_WIDTH);
    }

    #[test]
    fn rail_boundary_room_is_inclusive() {
        // Exactly rail_width + margin on the right: fits, flush to the
        // display edge (window right edge 1860, +margin 12, +width 48
        // = 1920).
        let (x, _) = rail_anchor(
            &frame(0.0, 50.0, 1860.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("exact fit must fit");
        assert_eq!(x, 1872.0);
        // One point short on BOTH sides (59/59): hidden.
        assert!(rail_anchor(
            &frame(59.0, 50.0, 1802.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .is_none());
        // Exactly 60 on the left (right has 58): LEFT, flush to the
        // display's left edge.
        let (x, _) = rail_anchor(
            &frame(60.0, 50.0, 1802.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("exact left fit must fit");
        assert_eq!(x, 0.0);
    }

    #[test]
    fn rail_vertical_clamp_at_display_top() {
        // Window mostly above a display offset down the screen: the
        // centered position would start above the display → clamped.
        let (_, y) = rail_anchor(
            &frame(100.0, 0.0, 800.0, 100.0),
            &display(0.0, 200.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(y, 200.0);
    }

    #[test]
    fn rail_vertical_clamp_at_display_bottom() {
        // Window centered near the display's bottom: y would overflow
        // (1040 − 120 = 920 > 1080 − 240) → clamped to 840.
        let (_, y) = rail_anchor(
            &frame(100.0, 640.0, 800.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(y, 840.0);
    }

    #[test]
    fn rail_display_shorter_than_rail_pins_to_top() {
        // Degenerate display (100pt tall < 240pt rail): the clamp range
        // stays valid — pin to the display top, never a panic.
        let (_, y) = rail_anchor(
            &frame(50.0, 0.0, 400.0, 100.0),
            &display(0.0, 0.0, 800.0, 100.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(y, 0.0);
    }

    #[test]
    fn rail_zero_margin_sits_flush_against_window() {
        let (x, _) = rail_anchor(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            0.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(x, 1300.0);
        // Mirrored: pinned to the display's right edge with 0 room
        // there → LEFT flush against the window's left edge.
        let (x, _) = rail_anchor(
            &frame(1872.0, 50.0, 48.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            0.0,
            0.0,
        )
        .expect("left room fits");
        assert_eq!(x, 1872.0 - 48.0);
    }

    #[test]
    fn rail_zero_size_frame_anchors_on_center_point() {
        // Degenerate zero-area frame: center is the point itself; the
        // side test reads it as a zero-width window edge. No panic.
        let (x, y) = rail_anchor(
            &frame(500.0, 300.0, 0.0, 0.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            48.0,
            240.0,
            12.0,
            0.0,
        )
        .expect("room fits");
        assert_eq!(x, 512.0);
        assert_eq!(y, 300.0 - 120.0);
    }

    #[test]
    fn rail_never_overlaps_window_and_stays_within_display() {
        // Invariant form of the acceptance criteria: whenever a rail is
        // placed, it sits fully beside the window (≥ margin gap on one
        // side) AND fully inside the containing display — across both
        // displays of a two-screen layout, including negative origins.
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(-1000.0, 0.0, 1000.0, 1080.0),
        ];
        let frames = [
            (100.0, 50.0, 1200.0, 800.0),
            (1860.0, 50.0, 40.0, 800.0),   // right-blocked → left
            (-950.0, 100.0, 600.0, 600.0), // second display
            (0.0, 25.0, 1400.0, 1000.0),
            (500.0, 300.0, 1.0, 1.0), // tiny but non-degenerate
        ];
        for (fx, fy, fw, fh) in frames {
            let f = frame(fx, fy, fw, fh);
            let d = containing_display(&f, &displays).expect("one display intersects");
            let (x, y) = rail_anchor(&f, &d, 48.0, 240.0, 12.0, 0.0).expect("room on some side");
            let gap_right = x - (fx + fw);
            let gap_left = fx - (x + 48.0);
            assert!(
                gap_right >= 12.0 || gap_left >= 12.0,
                "rail overlaps window: x={x} frame=({fx},{fw})"
            );
            assert!(x >= d.x && x + 48.0 <= d.x + d.width, "x outside display");
            assert!(y >= d.y && y + 240.0 <= d.y + d.height, "y outside display");
        }
    }

    #[test]
    fn rail_uses_containing_display_not_primary() {
        // Window wholly on the left display, hugging its right edge (the
        // primary display is immediately right of it): the side test
        // must use the CONTAINING display's bounds — right room 20 and
        // left room 40 both < 60 → hidden, even though the union of
        // screens has plenty of space next to the window.
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(-1000.0, 0.0, 1000.0, 1080.0),
        ];
        let f = frame(-960.0, 100.0, 940.0, 800.0); // spans -960..-20
        let d = containing_display(&f, &displays).expect("display 2 dominates");
        assert_eq!(d, displays[1]);
        assert!(rail_anchor(&f, &d, 48.0, 240.0, 12.0, 0.0).is_none());
    }

    #[test]
    fn containing_display_picks_largest_intersection() {
        let displays = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(1920.0, 0.0, 1920.0, 1080.0),
        ];
        // Straddling the boundary: 700 on display 1, 300 on display 2.
        assert_eq!(
            containing_display(&frame(1220.0, 100.0, 1000.0, 800.0), &displays),
            Some(displays[0])
        );
        // Slid right: 300 vs 700 → display 2 owns it.
        assert_eq!(
            containing_display(&frame(1620.0, 100.0, 1000.0, 800.0), &displays),
            Some(displays[1])
        );
    }

    #[test]
    fn containing_display_fails_closed() {
        // Frame disjoint from every display (dragged off-screen edge
        // case) or no displays at all: no anchor → no rail.
        let displays = [display(0.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(
            containing_display(&frame(5000.0, 5000.0, 100.0, 100.0), &displays),
            None
        );
        assert_eq!(
            containing_display(&frame(100.0, 100.0, 100.0, 100.0), &[]),
            None
        );
    }

    // ---- DetectFeed DTO (slimmed in story #34) ----

    #[test]
    fn feed_parses_target_fullscreen_and_ignores_the_rest() {
        // The payload is the full DetectStatus; the listener needs only
        // the space-membership driver, and every other field must be
        // ignored (frame included — anchoring re-reads it live on the
        // main thread).
        let feed: DetectFeed = serde_json::from_str(
            r#"{"phase":"watching","detected":true,"motionActive":false,"targetFullscreen":true,"frame":{"x":10,"y":20,"width":30,"height":40}}"#,
        )
        .expect("full payload must parse");
        assert!(feed.target_fullscreen);
    }

    #[test]
    fn feed_defaults_target_fullscreen_false_when_absent() {
        let feed: DetectFeed = serde_json::from_str(r#"{"detected":false,"phase":"watching"}"#)
            .expect("payload without targetFullscreen must parse");
        assert!(!feed.target_fullscreen);
    }
}
