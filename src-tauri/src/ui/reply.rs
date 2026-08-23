//! Reply panel (story #37): the text-bearing surface opened from a
//! rail slot toggle. Text NEVER lives in the rail window — the system
//! IME/candidate window layers behind high-level windows — so this
//! panel is a normal-level (0), focus-taking window.
//!
//! Connection invariant (2026-08-23 feedback): the panel is ATTACHED to
//! the rail — `sync_with_rail` runs from the overlay's reconcile on
//! every detect event, so the panel follows rail re-anchors, hides with
//! the rail (motion/minimize/undetected) and re-shows with it (no
//! focus steal on re-show), and never floats orphaned.
//!
//! Dismissal is TOGGLES-ONLY (2026-08-23 feedback): no ESC, no close
//! button, no click-away blur — an unfocused panel swallows the first
//! click/keystroke (WKWebView), which made both unreliable. The rail
//! slot re-click is the close path; close() still funnels everything
//! through the wanted-flag + reply://state emit so the rail toggle and
//! the panel can never disagree.

use std::sync::Mutex;
use tauri::{Emitter, Manager};

use super::overlay::{containing_display, display_bounds, DisplayBounds};
use crate::detect::Frame;

/// Panel size — must mirror the `reply` window entry in
/// tauri.conf.json.
const PANEL_W: f64 = 340.0;
const PANEL_H: f64 = 180.0;

/// Gap between the rail's right edge and the panel — small enough to
/// read as attached to the rail.
const GAP: f64 = 8.0;

/// Vertical centers of the four rail slots, window-local points —
/// mirrors OverlayRail.css (48×240 window, 10px pad, 32px slots, 12px
/// gaps; top offset 38, centers 54/98/142/186). Keep in sync.
const SLOT_Y: [f64; 4] = [54.0, 98.0, 142.0, 186.0];

/// Rail window width (same value as overlay.rs RAIL_WIDTH).
const RAIL_W: f64 = 48.0;

/// Rail window height (same value as overlay.rs RAIL_HEIGHT).
const RAIL_H: f64 = 240.0;

pub(crate) struct ReplyInner {
    /// User intent: the slot toggle is on. The panel is VISIBLE iff
    /// wanted && rail visible (see sync_with_rail).
    wanted: bool,
    /// The slot whose panel is open (drives re-anchoring height).
    slot: u8,
}

pub(crate) struct ReplyState(pub(crate) Mutex<ReplyInner>);

impl ReplyState {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(ReplyInner {
            wanted: false,
            slot: 3,
        }))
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

/// Pure anchor for the panel, side-aware (2026-08-23 feedback): the
/// panel goes on the side of the rail AWAY from the mail window (free
/// display space) when it fits fully on-screen there; None otherwise
/// = no side room, caller must not show. The TOWARD side (over the
/// mail window) is NEVER used: the panel is a layer-0 window of an
/// inactive accessory app, so the moment Mail is active again its
/// windows composite above ours — verified live via CGWindowList
/// (panel z sinks below Mail's window on activation). Y is
/// slot-centered, clamped to the display. Mirrors rail_anchor's
/// coordinate space (logical, top-left origin).
pub(crate) fn panel_anchor(
    rail_x: f64,
    rail_y: f64,
    slot_local_y: f64,
    panel_w: f64,
    panel_h: f64,
    display: &DisplayBounds,
    mail_on_left: bool,
) -> Option<(f64, f64)> {
    // Away = into free display space (rail right-anchored → mail is
    // left → away is right; left-flipped rail → away is left).
    let away_x = if mail_on_left {
        rail_x + RAIL_W + GAP
    } else {
        rail_x - GAP - panel_w
    };
    if !(away_x >= display.x && away_x + panel_w <= display.right()) {
        return None;
    }
    let y_max = display.y + (display.height - panel_h).max(0.0);
    let y = (rail_y + slot_local_y - panel_h / 2.0).clamp(display.y, y_max);
    Some((away_x, y))
}

/// Position the panel beside the rail's CURRENT position for `slot`.
/// No show/focus — callers decide visibility. False = no side room on
/// No room on the away side (or no rail/display): the caller must not
/// show — see panel_anchor for why the mail side is never used.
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
        width: RAIL_W,
        height: RAIL_H,
    };
    let Some(display) = containing_display(&rail_frame, &display_bounds(app)) else {
        return false;
    };
    // Which side of the rail the mail window occupies — from the detect
    // frame (rail right-anchored → rail sits at/beyond the window's
    // right edge). Absent (no detection while the rail is somehow up),
    // assume the common right-anchored layout.
    let mail_on_left = app
        .try_state::<crate::detect::DetectServer>()
        .map(|s| crate::detect::detect_status(s))
        .and_then(|st| st.frame.map(|f| rx >= f.x + f.width - 0.5))
        .unwrap_or(true);
    let Some((x, y)) = panel_anchor(rx, ry, slot_y, PANEL_W, PANEL_H, &display, mail_on_left)
    else {
        return false;
    };
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
    true
}

/// The one close path: hide, clear intent, tell the rail toggle.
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
    if !reposition(app, slot) {
        // No room on the away side: not shown. Clear intent and
        // spring the toggle back — a pressed toggle with no panel
        // would be a lie.
        {
            let mut g = state.0.lock().unwrap();
            g.wanted = false;
        }
        emit_state(app, false, slot);
        eprintln!("[anymatter:reply] no side room — panel not shown");
        return;
    }
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let _ = panel.show();
    // Focus handoff: show()+set_focus() reliably makes the panel the
    // KEY window (verified live: keystrokes land in the textarea
    // immediately after open, no click needed), even though System
    // Events' frontmost probe keeps reporting Mail — for an accessory
    // app the window can be key without the app reading "frontmost".
    // set_focus and the level read are main-thread-only.
    let focus_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = focus_panel.set_focus();
        // Level evidence for the IME-safety claim: normal level is 0.
        #[cfg(target_os = "macos")]
        if let Ok(ptr) = focus_panel.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            eprintln!("[anymatter:reply] shown (level={})", nswin.level());
        }
    });
    emit_state(app, true, slot);
}

/// Attachment sync, driven from the overlay's reconcile on every
/// detect event: the panel is visible iff wanted && rail_visible.
/// Re-anchors to the rail's current position when both are up; never
/// steals focus on re-show (the user is mid-drag or returning to the
/// mail app — focus returns by clicking the panel).
pub(crate) fn sync_with_rail(app: &tauri::AppHandle, rail_visible: bool) {
    let Some(state) = app.try_state::<ReplyState>() else {
        return;
    };
    let (wanted, slot) = {
        let g = state.0.lock().unwrap();
        (g.wanted, g.slot)
    };
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let visible = panel.is_visible().unwrap_or(false);
    match (wanted, rail_visible) {
        (true, true) => {
            if reposition(app, slot) {
                if !visible {
                    let _ = panel.show();
                }
            } else if visible {
                // Side room lost at runtime (window dragged/resized into
                // the edge): hide, keep intent — re-shows when room
                // returns, same cycle as minimize-restore.
                let _ = panel.hide();
            }
        }
        // Wanted but rail hidden (motion/minimize/undetected): hide
        // with it; the flag stays set so the panel comes back with the
        // rail at rest.
        (true, false) => {
            if visible {
                let _ = panel.hide();
            }
        }
        (false, _) => {
            if visible {
                let _ = panel.hide();
            }
        }
    }
}

/// Window events: NO blur-dismiss (toggles-only — click-away keeps the
/// panel attached). A close request (⌘W) still routes through `close`
/// so the wanted-flag and rail toggle stay in sync.
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == "reply" {
            close(window.app_handle());
            api.prevent_close();
        }
    }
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
    fn panel_anchor_prefers_away_side_when_it_fits() {
        // Right-anchored rail (mail left), free space right: panel sits
        // right of the rail, slot-centered.
        let (x, y) =
            panel_anchor(1420.0, 350.0, 142.0, PANEL_W, PANEL_H, &display(), true).expect("fits");
        assert_eq!(x, 1420.0 + 48.0 + GAP);
        assert_eq!(y, 350.0 + 142.0 - PANEL_H / 2.0);
        // Left-flipped rail (mail right) with free space left: panel
        // sits LEFT of the rail.
        let (x, _) =
            panel_anchor(400.0, 350.0, 142.0, PANEL_W, PANEL_H, &display(), false).expect("fits");
        assert_eq!(x, 400.0 - GAP - PANEL_W);
    }

    #[test]
    fn panel_anchor_refuses_the_mail_side() {
        // Rail hugging the display's right edge (mail left, away side
        // too narrow): NO placement — the toward/left side overlaps
        // the mail window, and a layer-0 panel of an inactive app
        // composites BELOW the active Mail's windows there (verified
        // via CGWindowList 2026-08-23). Showing it occluded is worse
        // than not showing it.
        assert!(panel_anchor(1890.0, 350.0, 142.0, PANEL_W, PANEL_H, &display(), true).is_none());
        // Left-flipped rail hugging the left edge (mail right, away
        // side too narrow): same refusal.
        assert!(panel_anchor(100.0, 350.0, 142.0, PANEL_W, PANEL_H, &display(), false).is_none());
    }

    #[test]
    fn panel_anchor_none_when_neither_side_fits() {
        // Display narrower than two panels + rail: nothing fits → the
        // caller must not show. (Unreachable on the 1920pt target
        // display — a tiny-display safety net.)
        let tiny = DisplayBounds {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 1080.0,
        };
        assert!(panel_anchor(276.0, 350.0, 142.0, PANEL_W, PANEL_H, &tiny, true).is_none());
        assert!(panel_anchor(276.0, 350.0, 142.0, PANEL_W, PANEL_H, &tiny, false).is_none());
    }

    #[test]
    fn panel_anchor_clamps_y_to_display() {
        // Slot near the display top: y clamps to the display origin.
        let (_, y) =
            panel_anchor(800.0, 20.0, 54.0, PANEL_W, PANEL_H, &display(), true).expect("fits");
        assert_eq!(y, 0.0);
        // Slot near the bottom: y clamps to height minus panel.
        let (_, y) =
            panel_anchor(800.0, 990.0, 186.0, PANEL_W, PANEL_H, &display(), true).expect("fits");
        assert_eq!(y, 1080.0 - PANEL_H);
    }

    #[test]
    fn slot_y_table_spans_the_rail() {
        // The four slot centers stay inside the 240pt rail and are
        // 44pt apart (32pt slot + 12px gap, see OverlayRail.css).
        for w in SLOT_Y.windows(2) {
            assert_eq!(w[1] - w[0], 44.0);
        }
        assert!(SLOT_Y[0] > 0.0 && *SLOT_Y.last().unwrap() < 240.0);
    }
}
