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

use super::drag::{
    emit_drag_end, grip_drag_plan, grip_gap_to_action, nudge_seeded_slide, nudge_stored_slide,
    slide_applies, GripAction, RailDrag, SlideUse,
};
use super::fade::{fading_out, hide_overlay, show_overlay};

/// Rail/panel geometry constants and pure helpers live in
/// ui/geometry.rs — the single source shared with reply.rs and pinned
/// against the frontend CSS by a contract test.
use super::geometry::{
    containing_display, docked_anchor, drag_target, rail_anchor, slide_x, slide_y, DisplayBounds,
    Slide, DOCKED_HEIGHT, DOCKED_WIDTH, RAIL_HEIGHT, RAIL_WIDTH,
};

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
    /// stale slide back after the reset (16ms poll race).
    pub(crate) drag_gen: u64,
}

/// Visibility intent, derived from the two live inputs.
fn shown(enabled: bool, detected: bool) -> bool {
    enabled && detected
}

/// Pure visibility gate from live detect status: the overlay shows only
/// while a mail client is detected, its window is at rest, and its
/// space is the active one.
fn gate(detected: bool, motion_active: bool, space_hidden: bool) -> bool {
    detected && !motion_active && !space_hidden
}

/// Pure fold of the live detect snapshot into the gate's `detected`
/// input: the gate must hold AND a placement must exist; a missing
/// detect server reads as not-detected.
fn detected_with_placement(status: Option<&detect::DetectStatus>, placed: bool) -> bool {
    status
        .map(|s| gate(s.detected, s.motion_active, s.space_hidden) && placed)
        .unwrap_or(false)
}

pub(crate) struct OverlayState {
    pub(crate) inner: Mutex<OverlayInner>,
    pub(crate) data_dir: PathBuf,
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

/// The overlay window's current visibility — false when the window
/// is missing or its state errors. Also fade's hide guard.
pub(crate) fn overlay_visible(app: &tauri::AppHandle) -> bool {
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
        let enabled = cb_app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().map(|i| i.enabled));
        let Some(enabled) = enabled else {
            return;
        };
        let margin = super::geometry::MARGIN;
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
        let detected = detected_with_placement(status.as_ref(), docked.is_some());
        // A mid-fade-out window is "dying", not "shown" (see
        // vis_action).
        let fade_out_in_flight = fading_out();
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

/// The rail's window size in the given mode: side 48×240 ⇄ docked
/// 248×52.
fn mode_size(docked: bool) -> (f64, f64) {
    if docked {
        (DOCKED_WIDTH, DOCKED_HEIGHT)
    } else {
        (RAIL_WIDTH, RAIL_HEIGHT)
    }
}

/// Pure placement decision: the auto anchor (side when the rail — or
/// rail+panel pair — fits, else DOCKED-OUT under the menu bar) with
/// the user slide re-derived from the CURRENT frame/display when its
/// axis still applies, so the rail stays glued to the window through
/// moves and resizes. `slide_stale` marks a stored slide whose axis
/// flipped with the mode: the caller drops it (auto re-anchor).
struct RailPlacement {
    docked: bool,
    x: f64,
    y: f64,
    slide_stale: bool,
}

fn rail_placement(
    frame: &detect::Frame,
    display: &DisplayBounds,
    tray_center_x: Option<f64>,
    slid: Option<Slide>,
    margin: f64,
    pair_extra: f64,
) -> RailPlacement {
    let (docked, x, y) =
        match rail_anchor(frame, display, RAIL_WIDTH, RAIL_HEIGHT, margin, pair_extra) {
            Some((sx, sy)) => (false, sx, sy),
            None => {
                let (dx, dy) = docked_anchor(display, tray_center_x);
                (true, dx, dy)
            }
        };
    match slide_applies(slid, docked) {
        SlideUse::KeepSide => RailPlacement {
            docked: false,
            x,
            y: slide_y(
                frame,
                slid.expect("KeepSide implies Some").offset,
                RAIL_HEIGHT,
            ),
            slide_stale: false,
        },
        SlideUse::KeepDocked => RailPlacement {
            docked: true,
            x: slide_x(
                display,
                slid.expect("KeepDocked implies Some").offset,
                DOCKED_WIDTH,
            ),
            y,
            slide_stale: false,
        },
        SlideUse::Drop => RailPlacement {
            docked,
            x,
            y,
            slide_stale: slid.is_some(),
        },
    }
}

/// Tray icon center x (logical) — the docked rail centers under the
/// app's menu-bar mark when the rect is available.
fn tray_center_x(app: &tauri::AppHandle, scale: f64) -> Option<f64> {
    app.tray_by_id("main")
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
        })
}

/// Resize only on mode change (per-event set_size would reflow the
/// webview constantly).
fn sync_window_mode(win: &tauri::WebviewWindow, scale: f64, docked: bool) {
    let (want_w, want_h) = mode_size(docked);
    if let Ok(cur) = win.inner_size() {
        let (cw, ch) = (cur.width as f64 / scale, cur.height as f64 / scale);
        if (cw - want_w).abs() > 0.5 || (ch - want_h).abs() > 0.5 {
            let _ = win.set_size(tauri::LogicalSize::new(want_w, want_h));
        }
    }
}

/// Change-only docked bookkeeping (this runs per detect event): the
/// reply panel reads the flag for its level choreography, and the
/// transition log stays quiet in steady state. The frame feeds the
/// press watcher's rail-rect exclusion (always, both modes).
fn record_placement(app: &tauri::AppHandle, docked: bool, placed: (f64, f64, f64, f64)) {
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(mut inner) = state.inner.lock() {
            if inner.docked != docked || inner.rail_frame != Some(placed) {
                inner.docked = docked;
                inner.rail_frame = Some(placed);
                if docked {
                    eprintln!("[anymatter:overlay] docked out — no side room");
                } else {
                    eprintln!("[anymatter:overlay] docked in — side room returned");
                }
            }
        }
    }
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
    // geometry. Keep the last placement.
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(inner) = state.inner.lock() {
            if inner.drag.is_some() {
                return Some(inner.docked);
            }
        }
    }
    let display = containing_display(frame, &display_bounds(app))?;
    let scale = win.scale_factor().unwrap_or(1.0);
    let tray_cx = tray_center_x(app, scale);
    let slid = app
        .try_state::<OverlayState>()
        .and_then(|s| s.inner.lock().ok().and_then(|i| i.user_slide));
    let placement = rail_placement(frame, &display, tray_cx, slid, margin, pair_extra);
    if placement.slide_stale {
        if let Some(state) = app.try_state::<OverlayState>() {
            if let Ok(mut inner) = state.inner.lock() {
                inner.user_slide = None;
            }
        }
    }
    sync_window_mode(&win, scale, placement.docked);
    if let Err(e) = win.set_position(tauri::LogicalPosition::new(placement.x, placement.y)) {
        eprintln!("[anymatter:overlay] set_position failed: {e:?}");
    }
    let (w, h) = mode_size(placement.docked);
    record_placement(app, placement.docked, (placement.x, placement.y, w, h));
    Some(placement.docked)
}

/// Overlay window events, routed here from the app-wide hook (other
/// labels' events are not ours).
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() != "overlay" {
        return;
    }
    if let tauri::WindowEvent::Moved(pos) = event {
        maintain_moved_rail_rect(window, pos);
    }
}

/// Moved maintains the rail rect while a user slide is active (press
/// exclusion + panel follow). Arming lives in the grip command — a
/// Moved-based arm (move + button held) false-positives on our own
/// reconcile positioning during held-button scenarios (a real
/// button-down composed with programmatic mail moves).
fn maintain_moved_rail_rect(window: &tauri::Window, pos: &tauri::PhysicalPosition<i32>) {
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
    arm_grip_drag(&app, &win, gen);
}

/// Arm a custom axis-locked drag: sample the rail's geometry and the
/// cursor, compute the clamp bounds, and store the plan (see
/// RailDrag). Any bail here also ends the webview's dragging look.
fn arm_grip_drag(app: &tauri::AppHandle, win: &tauri::WebviewWindow, gen: u64) {
    let Some((x, y, w, h)) = rail_logical_rect(win) else {
        emit_drag_end(app);
        return;
    };
    let (mx, my) = crate::detect::mouse_position();
    let rail = detect::Frame {
        x,
        y,
        width: w,
        height: h,
    };
    let horizontal = w > h;
    let (display, mail_frame) = if horizontal {
        (containing_display(&rail, &display_bounds(app)), None)
    } else {
        (None, detected_frame(app))
    };
    let Some(drag) = grip_drag_plan(gen, horizontal, &rail, (mx, my), display, mail_frame) else {
        emit_drag_end(app);
        return;
    };
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(mut inner) = state.inner.lock() {
            inner.drag = Some(drag);
        }
    }
}

/// The rail window's on-screen rect in logical points, read live from
/// the window (None when a geometry query fails).
fn rail_logical_rect(win: &tauri::WebviewWindow) -> Option<(f64, f64, f64, f64)> {
    let scale = win.scale_factor().unwrap_or(1.0);
    let (Ok(pos), Ok(sz)) = (win.outer_position(), win.inner_size()) else {
        return None;
    };
    Some((
        pos.x as f64 / scale,
        pos.y as f64 / scale,
        sz.width as f64 / scale,
        sz.height as f64 / scale,
    ))
}

/// The detected mail window's live frame, read from the detect
/// server's current snapshot (None while detection is momentarily
/// absent).
pub(crate) fn detected_frame(app: &tauri::AppHandle) -> Option<detect::Frame> {
    app.try_state::<detect::DetectServer>()
        .map(|s| detect::detect_status(s))
        .and_then(|st| st.frame)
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
    // than fight per-tick.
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
    let (tx, ty) = drag_move_target(&drag, mx, my);
    let current = win
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale));
    if current.ok() != Some((tx, ty)) {
        apply_drag_move(app, &win, &state, &drag, tx, ty);
    }
    true
}

/// Pure: where an armed drag places the rail for the current cursor.
fn drag_move_target(drag: &RailDrag, mx: f64, my: f64) -> (f64, f64) {
    drag_target(
        drag.horizontal,
        (mx, my),
        drag.grab_offset,
        drag.fixed,
        drag.lo,
        drag.hi,
    )
}

/// Pure: the slide implied by an applied drag move — the offset along
/// the drag's axis from its clamp origin.
fn drag_slide(drag: &RailDrag, tx: f64, ty: f64) -> Slide {
    Slide {
        horizontal: drag.horizontal,
        offset: if drag.horizontal { tx } else { ty } - drag.lo,
    }
}

/// Apply one armed-drag move: place the rail, persist the placement,
/// then wake the reply panel (pair follow). A drag invalidated by a
/// double-click reset mid-move skips the panel wake — the reset path
/// owns what happens next.
fn apply_drag_move(
    app: &tauri::AppHandle,
    win: &tauri::WebviewWindow,
    state: &OverlayState,
    drag: &RailDrag,
    tx: f64,
    ty: f64,
) {
    let _ = win.set_position(tauri::LogicalPosition::new(tx, ty));
    if persist_drag_move(state, drag, tx, ty) {
        super::reply::on_rail_moved(app);
    }
}

/// Fold an applied move into overlay state: refresh the stored rail
/// rect and ALWAYS the slide offset — a previous drag's slide may
/// already be stored, and an is_none guard would keep its stale
/// offset. Returns false after dropping the drag when its generation
/// went stale (a double-click reset cleared the slide between the
/// caller's read and this write — never resurrect it).
fn persist_drag_move(state: &OverlayState, drag: &RailDrag, tx: f64, ty: f64) -> bool {
    if let Ok(mut inner) = state.inner.lock() {
        if inner.drag_gen != drag.gen {
            inner.drag = None;
            return false;
        }
        inner.rail_frame = Some((tx, ty, drag.w, drag.h));
        let slid_before = inner.user_slide.is_some();
        inner.user_slide = Some(drag_slide(drag, tx, ty));
        if !slid_before {
            eprintln!("[anymatter:overlay] user-slid — offset locked to the window");
        }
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
    let horizontal = win.inner_size().is_ok_and(|s| s.width > s.height);
    let delta = if horizontal { dx } else { dy };
    let Some((x, y, w, h)) = rail_logical_rect(&win) else {
        return;
    };
    if let Ok(mut inner) = state.inner.lock() {
        let nudged = match nudge_stored_slide(inner.user_slide, horizontal, delta) {
            Some(s) => s,
            None => nudge_seeded_slide(
                horizontal,
                delta,
                axis_relative_position(&app, horizontal, x, y, w, h),
            ),
        };
        inner.user_slide = Some(nudged);
    }
    eprintln!("[anymatter:overlay] keyboard nudge — slide adjusted");
    reconcile_visibility(&app);
}

/// The rail's position along its slide axis relative to that axis's
/// origin: docked → the containing display's left edge, side → the
/// detected mail window's top. 0.0 when the origin is unavailable.
fn axis_relative_position(
    app: &tauri::AppHandle,
    horizontal: bool,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> f64 {
    if horizontal {
        let rail = detect::Frame {
            x,
            y,
            width: w,
            height: h,
        };
        containing_display(&rail, &display_bounds(app)).map_or(0.0, |d| x - d.x)
    } else {
        detected_frame(app).map_or(0.0, |f| y - f.y)
    }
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

    // ---- visibility gate ----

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
        // Gate re-opened by a fast release while the 120ms fade-out
        // still had the window is_visible — (true, true) must SHOW
        // (reverse), not no-op.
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

    // ---- rail geometry ----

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
    fn slide_y_tracks_the_window_and_clamps_to_current_span() {
        // Slid 300pt down the window: y = window top + offset.
        let f = frame(100.0, 120.0, 1000.0, 869.0);
        assert_eq!(slide_y(&f, 300.0, 240.0), 420.0);
        // Window RESIZED shorter (span 120..280): the same offset
        // re-clamps into the new span — never left floating outside.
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
        // Invariant: whenever a rail is placed, it sits fully beside the
        // window (≥ margin gap on one side) AND fully inside the
        // containing display — across both displays of a two-screen
        // layout, including negative origins.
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

    // ---- DetectFeed DTO ----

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
