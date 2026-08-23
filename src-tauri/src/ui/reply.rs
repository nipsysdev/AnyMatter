//! Reply panel (story #37): the text-bearing surface opened from a
//! rail slot toggle. Text NEVER lives in the rail window — the system
//! IME/candidate window layers behind high-level windows — so this
//! panel is a normal-level (0), focus-taking window.
//!
//! PAIR MODEL (2026-08-23 feedback, final): rail + panel place as ONE
//! unit. The RAIL's anchor owns the side decision (overlay.rs
//! rail_anchor takes `pair_extra` = GAP+PANEL_W while the panel is
//! wanted): the chosen side must fit the pair, so when the near side
//! runs out both FLIP to the other side of the mail window together
//! (rail adjacent to the window, panel beyond it), and when neither
//! side fits the pair they hide TOGETHER (no room for the panel means
//! no room for the rail). The panel never computes its own side — it
//! sits beside wherever the rail landed, same slot-centered height.
//!
//! Dismissal is TOGGLES-ONLY (2026-08-23): no ESC, no close button, no
//! click-away blur — an unfocused panel swallows the first
//! click/keystroke (WKWebView), which made both unreliable. The rail
//! slot re-click is the close path; close() still funnels everything
//! through the wanted-flag + reply://state emit so the rail toggle and
//! the panel can never disagree.

use std::sync::Mutex;
use tauri::{Emitter, Manager};

use super::geometry::{
    containing_display, DisplayBounds, DOCKED_HEIGHT, DOCKED_WIDTH, GAP, PANEL_H, PANEL_W,
    RAIL_HEIGHT, RAIL_WIDTH, SLOT_Y,
};
use super::overlay::display_bounds;
use crate::detect::Frame;

/// The slot whose toggle owns the reply panel (mirrors the frontend's
/// REPLY_SLOT) — single Rust source for the routing check.
pub(crate) const REPLY_SLOT: u8 = 3;

pub(crate) struct ReplyInner {
    /// User intent: the slot toggle is on. The panel is visible iff
    /// wanted && rail visible (rail parity; see sync_with_rail).
    wanted: bool,
    /// The slot whose panel is open (drives re-anchoring height).
    slot: u8,
    /// Last-seen docked mode (transition detection for the defensive
    /// activation when a visible panel suddenly sits over mail).
    docked_prev: bool,
}

pub(crate) struct ReplyState(pub(crate) Mutex<ReplyInner>);

impl ReplyState {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(ReplyInner {
            wanted: false,
            slot: 3,
            docked_prev: false,
        }))
    }
}

/// Extra strip the rail's side must fit while the panel is wanted —
/// overlay.rs adds this to its rail-only need so the pair anchors (and
/// docks out) as one unit.
pub(crate) fn pair_extra(app: &tauri::AppHandle) -> f64 {
    let open = app
        .try_state::<ReplyState>()
        .map(|s| s.0.lock().map(|g| g.wanted).unwrap_or(false))
        .unwrap_or(false);
    if open {
        super::geometry::PAIR_W
    } else {
        0.0
    }
}

/// Event to the rail window: the panel's open state changed
/// (slot toggle must follow). Payload: { open, slot }.
fn emit_state(app: &tauri::AppHandle, open: bool, slot: u8) {
    #[derive(Clone, serde::Serialize)]
    struct Payload {
        open: bool,
        slot: u8,
    }
    let _ = app.emit_to("overlay", "reply://state", Payload { open, slot });
}

/// Pure docked-out panel placement: right-aligned under the mini-rail
/// (launcher dropdown). The panel is over the mail window here — legal
/// ONLY while our app is active (z-order law); see open_from_rail.
pub(crate) fn docked_panel_anchor(
    rail_x: f64,
    rail_y: f64,
    rail_w: f64,
    panel_w: f64,
    panel_h: f64,
    display: &DisplayBounds,
) -> (f64, f64) {
    let x = (rail_x + rail_w - panel_w).max(display.x);
    let y_max = display.y + (display.height - panel_h).max(0.0);
    let y = (rail_y + DOCKED_HEIGHT + GAP).clamp(display.y, y_max);
    (x, y)
}

/// Is the rail docked out (no side room)? Read from the overlay state
/// written by its reconcile.
fn is_docked(app: &tauri::AppHandle) -> bool {
    app.try_state::<super::overlay::OverlayState>()
        .and_then(|s| s.inner.lock().ok().map(|i| i.docked))
        .unwrap_or(false)
}

/// Make AnyMatter the ACTIVE app. The docked panel sits over the mail
/// window, and a layer-0 window of an inactive app composites BELOW
/// the active app's windows — activation is the only way the panel
/// renders above Mail there (the popover's launcher pattern). Main
/// thread only; deprecated API, still the reliable pre-Scene-phase way.
fn activate_app(app: &tauri::AppHandle) {
    let _ = app.run_on_main_thread(|| {
        #[cfg(target_os = "macos")]
        {
            #[allow(deprecated)]
            if let Some(mtm) = objc2::MainThreadMarker::new() {
                objc2_app_kit::NSApplication::sharedApplication(mtm)
                    .activateIgnoringOtherApps(true);
            }
        }
    });
}

/// Position the panel for docked mode (below the mini-rail). No
/// show/focus — callers decide.
fn position_docked(app: &tauri::AppHandle) {
    let Some(rail) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let Ok(pos) = rail.outer_position() else {
        return;
    };
    let scale = rail.scale_factor().unwrap_or(1.0);
    let (rx, ry) = (pos.x as f64 / scale, pos.y as f64 / scale);
    let rail_frame = Frame {
        x: rx,
        y: ry,
        width: DOCKED_WIDTH,
        height: DOCKED_HEIGHT,
    };
    let Some(display) = containing_display(&rail_frame, &display_bounds(app)) else {
        return;
    };
    let (x, y) = docked_panel_anchor(rx, ry, DOCKED_WIDTH, PANEL_W, PANEL_H, &display);
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
}

/// Pure placement of the panel BESIDE the rail — the rail's pair-aware
/// anchor (overlay.rs) already chose and fitted the side; the panel
/// just extends away from the mail window at the open slot's height,
/// y clamped to the display. `rail_right_of_window` says which side of
/// the mail window the rail sits on.
pub(crate) fn pair_anchor(
    rail_x: f64,
    rail_y: f64,
    slot_local_y: f64,
    panel_w: f64,
    panel_h: f64,
    display: &DisplayBounds,
    rail_right_of_window: bool,
) -> (f64, f64) {
    let x = if rail_right_of_window {
        rail_x + RAIL_WIDTH + GAP
    } else {
        rail_x - GAP - panel_w
    };
    let y_max = display.y + (display.height - panel_h).max(0.0);
    let y = (rail_y + slot_local_y - panel_h / 2.0).clamp(display.y, y_max);
    (x, y)
}

/// Position the panel beside the rail's CURRENT position for `slot`.
/// No show/focus — callers decide visibility. False only as a
/// defensive bail (no rail/panel/slot/display) — the pair fit is the
/// rail anchor's job.
fn reposition(app: &tauri::AppHandle, slot: u8) -> bool {
    let Some(rail) = app.get_webview_window("overlay") else {
        return false;
    };
    let Some(panel) = app.get_webview_window("reply") else {
        return false;
    };
    let Some(slot_y) = SLOT_Y.get(slot.saturating_sub(1) as usize).copied() else {
        return false;
    };
    let Ok(pos) = rail.outer_position() else {
        return false;
    };
    let scale = rail.scale_factor().unwrap_or(1.0);
    let (rx, ry) = (pos.x as f64 / scale, pos.y as f64 / scale);
    let rail_frame = Frame {
        x: rx,
        y: ry,
        width: RAIL_WIDTH,
        height: RAIL_HEIGHT,
    };
    let Some(display) = containing_display(&rail_frame, &display_bounds(app)) else {
        return false;
    };
    // Which side of the mail window the rail sits on — from the detect
    // frame (rail at/beyond the window's right edge = right-anchored).
    // Absent (no detection while the rail is somehow up), assume the
    // common right-anchored layout.
    let rail_right_of_window = app
        .try_state::<crate::detect::DetectServer>()
        .map(|s| crate::detect::detect_status(s))
        .and_then(|st| st.frame.map(|f| rx >= f.x + f.width - 0.5))
        .unwrap_or(true);
    let (x, y) = pair_anchor(
        rx,
        ry,
        slot_y,
        PANEL_W,
        PANEL_H,
        &display,
        rail_right_of_window,
    );
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
    true
}

/// The one close path: hide, clear intent, tell the rail toggle, and
/// re-run the overlay reconcile so the rail re-anchors under its
/// rail-only rule (pair no longer constrains the side).
pub(crate) fn close(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<ReplyState>() {
        let (was_wanted, slot) = {
            let mut g = state.0.lock().unwrap();
            let was = g.wanted;
            g.wanted = false;
            (was, g.slot)
        };
        if was_wanted {
            emit_state(app, false, slot);
        }
    }
    if let Some(panel) = app.get_webview_window("reply") {
        let _ = panel.hide();
    }
    super::overlay::reconcile_visibility(app);
}

/// Rail slot toggle: open (anchored + focused) or close.
pub(crate) fn open_from_rail(app: &tauri::AppHandle, slot: u8) {
    let Some(state) = app.try_state::<ReplyState>() else {
        return;
    };
    let wanted = {
        let g = state.0.lock().unwrap();
        g.wanted
    };
    if wanted {
        close(app);
        return;
    }
    {
        let mut g = state.0.lock().unwrap();
        g.wanted = true;
        g.slot = slot;
    }
    emit_state(app, true, slot);
    let docked = is_docked(app);
    if docked {
        // Launcher pattern: show FLOATING (visible over mail even
        // before activation lands), then activate — the observer's
        // self-activation drops the level to normal (active app,
        // IME-safe), and focus lands in the textarea.
        position_docked(app);
        set_panel_level(app, true);
        if let Some(panel) = app.get_webview_window("reply") {
            let _ = panel.show();
            activate_app(app);
            focus_closure(app, &panel);
        }
        return;
    }
    // Side mode: the reconcile owns pair placement (side fits both or
    // docks out), sync_with_rail shows the panel, then focus lands via
    // a queued closure — only if the panel actually came up visible.
    super::overlay::reconcile_visibility(app);
    if let Some(panel) = app.get_webview_window("reply") {
        focus_closure(app, &panel);
    }
}

/// Queued focus + level-evidence log (after any activate/reconcile
/// closures already enqueued — main-thread FIFO is the ordering).
fn focus_closure(app: &tauri::AppHandle, panel: &tauri::WebviewWindow) {
    let focus_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        if !focus_panel.is_visible().unwrap_or(false) {
            return;
        }
        let _ = focus_panel.set_focus();
        // Level evidence for the IME-safety claim: normal level is 0.
        #[cfg(target_os = "macos")]
        if let Ok(ptr) = focus_panel.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            eprintln!("[anymatter:reply] shown (level={})", nswin.level());
        }
    });
}

/// Pure panel-sync decision (story #37 review extraction): what to do
/// with the panel given live inputs. The caller applies window ops.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PanelSync {
    /// Side mode, rail up: reposition beside the rail (level reset to
    /// normal — never overlaps mail there).
    ShowSide,
    /// Docked, not visible: position + show FLOATING (level from live
    /// frontmost is refined by the caller).
    ShowDocked,
    /// Docked and already visible: follow the rail, no level change.
    PositionDocked,
    /// Rail hidden: hide, keep intent (returns with the rail).
    HideKeepIntent,
    /// Toggle off: hide.
    HideClosed,
}

fn panel_sync(wanted: bool, rail_visible: bool, docked: bool, visible: bool) -> PanelSync {
    match (wanted, rail_visible) {
        (true, true) => {
            if docked {
                if visible {
                    PanelSync::PositionDocked
                } else {
                    PanelSync::ShowDocked
                }
            } else {
                PanelSync::ShowSide
            }
        }
        (true, false) => PanelSync::HideKeepIntent,
        (false, _) => PanelSync::HideClosed,
    }
}

/// Attachment sync, driven from the overlay's reconcile on every
/// detect event. Side mode: visible iff wanted && rail_visible, level
/// reset to NORMAL here (the panel never overlaps mail at the side, so
/// normal is unconditionally correct — and a stale floating level from
/// a docked episode would break IME there; review finding 2026-08-23).
/// Docked mode: rail parity — the panel floats while our app is
/// inactive and the level is derived from LIVE frontmost state at show
/// time (an activation that landed while the panel was hidden would
/// otherwise be missed by on_app_activation and leave it floating
/// while we're active — IME-unsafe).
pub(crate) fn sync_with_rail(app: &tauri::AppHandle, rail_visible: bool, docked: bool) {
    let Some(state) = app.try_state::<ReplyState>() else {
        return;
    };
    let (wanted, slot, docked_prev) = {
        let mut g = state.0.lock().unwrap();
        let prev = g.docked_prev;
        g.docked_prev = docked;
        (g.wanted, g.slot, prev)
    };
    // Defensive edge: a VISIBLE panel when docked mode begins would
    // instantly sink behind mail. Real users deactivated us already
    // (moving the mail window requires clicking it), but a scripted
    // move can land here — only activation keeps it above.
    if docked && !docked_prev && wanted && rail_visible {
        if let Some(panel) = app.get_webview_window("reply") {
            if panel.is_visible().unwrap_or(false) {
                activate_app(app);
            }
        }
    }
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let visible = panel.is_visible().unwrap_or(false);
    match panel_sync(wanted, rail_visible, docked, visible) {
        PanelSync::ShowSide => {
            if reposition(app, slot) {
                set_panel_level(app, false);
                if !visible {
                    let _ = panel.show();
                }
            } else if visible {
                // Defensive bail (no rail/display mid-teardown): hide,
                // keep intent — re-shows on the next sync.
                let _ = panel.hide();
            }
        }
        PanelSync::ShowDocked => {
            position_docked(app);
            set_panel_level(app, !self_frontmost(app));
            let _ = panel.show();
        }
        PanelSync::PositionDocked => position_docked(app),
        PanelSync::HideKeepIntent | PanelSync::HideClosed => {
            if visible {
                let _ = panel.hide();
            }
        }
    }
}

/// Poll-driven click focus (called from press_watch's rising edge):
/// when a click lands inside the visible panel's rect, activate +
/// focus. Covers the floating/inactive case where AppKit delivers a
/// background click with no key and no DOM event — the user's click
/// must not be lost. Harmless when the panel is already keyed.
pub(crate) fn maybe_grab_click_focus(app: &tauri::AppHandle, mx: f64, my: f64) {
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    if !panel.is_visible().unwrap_or(false) {
        return;
    }
    let scale = panel.scale_factor().unwrap_or(1.0);
    let inside = (|| {
        let pos = panel.outer_position().ok()?;
        let sz = panel.inner_size().ok()?;
        let (x, y) = (pos.x as f64 / scale, pos.y as f64 / scale);
        let (w, h) = (sz.width as f64 / scale, sz.height as f64 / scale);
        Some(super::geometry::point_in_rect(mx, my, Some((x, y, w, h))))
    })()
    .unwrap_or(false);
    if !inside {
        return;
    }
    activate_app(app);
    let focus_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = focus_panel.set_focus();
    });
}

/// Window events. Close requests funnel through `close`. (This window
/// NEVER receives Focused events — the webview takes key without the
/// NSWindow becoming AppKit-key; proven live 2026-08-23. Level
/// choreography lives in `on_app_activation`, driven by the detector's
/// activation observer.)
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == "reply" {
            close(window.app_handle());
            api.prevent_close();
        }
    }
}

/// Over-mail geometry: only the DOCKED rail places the panel over the
/// mail window. A side-mode slide keeps the pair beside the window by
/// construction (pair_anchor extends away from it), so normal level
/// stays correct there — user_slide must NOT count (review finding:
/// it floated the panel for no geometric reason).
fn over_mail(app: &tauri::AppHandle) -> bool {
    app.try_state::<super::overlay::OverlayState>()
        .and_then(|s| s.inner.lock().ok().map(|i| i.docked))
        .unwrap_or(false)
}

/// Is AnyMatter the frontmost app right now? Main thread only — used
/// to derive the panel level from LIVE state at show time (the
/// activation observer can miss transitions that land while the panel
/// is hidden).
fn self_frontmost(app: &tauri::AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    if objc2::MainThreadMarker::new().is_some() {
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        return ws
            .frontmostApplication()
            .is_some_and(|a| a.processIdentifier() as u32 == std::process::id());
    }
    let _ = app;
    false
}

/// Set the panel's window level (change-only, main thread). Logged —
/// the level choreography is otherwise invisible to the smoke suite.
fn set_panel_level(app: &tauri::AppHandle, floating: bool) {
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let l_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "macos")]
        if let Ok(ptr) = l_panel.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            let level = if floating {
                objc2_app_kit::NSFloatingWindowLevel
            } else {
                objc2_app_kit::NSNormalWindowLevel
            };
            if nswin.level() != level {
                nswin.setLevel(level);
                eprintln!(
                    "[anymatter:reply] level -> {} ({})",
                    if floating { "floating" } else { "normal" },
                    if floating {
                        "app inactive, above mail"
                    } else {
                        "IME-safe"
                    }
                );
            }
        }
    });
}

/// Level choreography hook (from the detector's did-activate observer,
/// activation-only — the watchdog poll never runs it). Rail-parity
/// visibility: the panel never parks; while toggled on it is visible
/// whenever the rail is. Over mail that means FLOATING while our app
/// is inactive (level 0 would sink behind Mail — z-order law), and
/// dropping to NORMAL the instant our app activates (clicking in to
/// type): the active app's level-0 window sits above mail legally AND
/// the IME candidate window layers correctly at normal level.
/// Deactivation also tells the rail webview to drop DOM focus — the
/// non-key panel never receives blur events, so keyboard focus rings
/// would otherwise stick (2026-08-23 review).
pub(crate) fn on_app_activation(app: &tauri::AppHandle, self_activated: bool) {
    use tauri::Emitter;
    if !self_activated {
        let _ = app.emit_to("overlay", "overlay://app-deactivated", ());
    }
    if !over_mail(app) {
        return;
    }
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    if panel.is_visible().unwrap_or(false) {
        set_panel_level(app, !self_activated);
    }
}

/// Rail moved in user-slide mode (drag): keep the panel attached —
/// reposition beside/below wherever the rail now is. The body runs on
/// the MAIN thread: callers include drag_tick on the press thread, and
/// reposition → display_bounds hits NSScreen (AppKit main-only).
pub(crate) fn on_rail_moved(app: &tauri::AppHandle) {
    let m_app = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(state) = m_app.try_state::<ReplyState>() else {
            return;
        };
        let (wanted, slot) = {
            let g = state.0.lock().unwrap();
            (g.wanted, g.slot)
        };
        if !wanted {
            return;
        }
        if let Some(panel) = m_app.get_webview_window("reply") {
            if panel.is_visible().unwrap_or(false) {
                if is_docked(&m_app) {
                    position_docked(&m_app);
                } else {
                    let _ = reposition(&m_app, slot);
                }
            }
        }
    });
}

/// Vibrancy matching the popover, WITHOUT any level change — the
/// panel's whole reason to exist is sitting at normal level.
pub(crate) fn apply_window_treatment(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
        if let Err(e) = apply_vibrancy(
            window,
            NSVisualEffectMaterial::Popover,
            Some(NSVisualEffectState::Active),
            Some(12.0),
        ) {
            eprintln!("[anymatter] apply_vibrancy failed (reply): {e:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display() -> DisplayBounds {
        DisplayBounds {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        }
    }

    #[test]
    fn pair_anchor_sits_beside_the_rail_away_from_the_window() {
        // Rail right of the window: panel extends RIGHT of the rail.
        let (x, y) = pair_anchor(1420.0, 350.0, SLOT_Y[2], PANEL_W, PANEL_H, &display(), true);
        assert_eq!(x, 1420.0 + 48.0 + GAP);
        assert_eq!(y, 350.0 + SLOT_Y[2] - PANEL_H / 2.0);
        // Rail left of the window (pair flipped): panel extends LEFT.
        let (x, _) = pair_anchor(400.0, 350.0, SLOT_Y[2], PANEL_W, PANEL_H, &display(), false);
        assert_eq!(x, 400.0 - GAP - PANEL_W);
    }

    #[test]
    fn pair_anchor_clamps_y_to_display() {
        // Slot near the display top: y clamps to the display origin
        // (rail top 0 + slot 76 − panel 90 < 0).
        let (_, y) = pair_anchor(800.0, 0.0, SLOT_Y[0], PANEL_W, PANEL_H, &display(), true);
        assert_eq!(y, 0.0);
        // Slot near the bottom: y clamps to height minus panel.
        let (_, y) = pair_anchor(800.0, 990.0, SLOT_Y[3], PANEL_W, PANEL_H, &display(), true);
        assert_eq!(y, 1080.0 - PANEL_H);
    }

    #[test]
    fn docked_panel_hangs_below_the_mini_rail_right_aligned() {
        // Mini-rail docked at the display's top-right (1728, 28): the
        // panel hangs below it, right edges aligned.
        let (x, y) = docked_panel_anchor(1728.0, 28.0, DOCKED_WIDTH, PANEL_W, PANEL_H, &display());
        assert_eq!(x, 1728.0 + DOCKED_WIDTH - PANEL_W);
        assert_eq!(y, 28.0 + DOCKED_HEIGHT + GAP);
    }

    #[test]
    fn slot_y_pins_the_frontend_contract() {
        // Exact values (the geometry module derives them and checks
        // the CSS; this pins the panel-anchoring input directly).
        assert_eq!(SLOT_Y, [76.0, 120.0, 164.0, 208.0]);
        for w in SLOT_Y.windows(2) {
            assert_eq!(w[1] - w[0], 44.0);
        }
        assert!(SLOT_Y[0] > 0.0 && *SLOT_Y.last().unwrap() < RAIL_HEIGHT);
    }

    #[test]
    fn panel_sync_covers_the_decision_matrix() {
        use PanelSync::*;
        // Side, rail up (regardless of visibility → reposition+show).
        assert_eq!(panel_sync(true, true, false, false), ShowSide);
        assert_eq!(panel_sync(true, true, false, true), ShowSide);
        // Docked: first show floats; already visible just follows.
        assert_eq!(panel_sync(true, true, true, false), ShowDocked);
        assert_eq!(panel_sync(true, true, true, true), PositionDocked);
        // Rail hidden: hide, keep intent.
        assert_eq!(panel_sync(true, false, true, true), HideKeepIntent);
        assert_eq!(panel_sync(true, false, false, true), HideKeepIntent);
        // Toggle off: hide.
        assert_eq!(panel_sync(false, true, false, true), HideClosed);
        assert_eq!(panel_sync(false, false, true, false), HideClosed);
    }
}
