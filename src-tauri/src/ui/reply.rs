//! Reply panel (story #37 spike): the proof-of-concept text-bearing
//! surface opened from a rail slot. Text NEVER lives in the rail
//! window — the system IME/candidate window layers behind high-level
//! windows — so this panel is a normal-level (0), focus-taking window:
//! opening it hands focus over deliberately, and the rail stays
//! floating beside it.

use tauri::Manager;

use super::overlay::{containing_display, display_bounds, DisplayBounds};
use crate::detect::Frame;

/// Panel size — must mirror the `reply` window entry in
/// tauri.conf.json.
const PANEL_W: f64 = 340.0;
const PANEL_H: f64 = 180.0;

/// Gap between the rail's right edge and the panel.
const GAP: f64 = 12.0;

/// Vertical centers of the four rail slots, window-local points —
/// mirrors OverlayRail.css (48×240 window, 10px pad, 32px slots, 12px
/// gaps; top offset 38, centers 54/98/142/186). Keep in sync.
const SLOT_Y: [f64; 4] = [54.0, 98.0, 142.0, 186.0];

/// Rail window width (same value as overlay.rs RAIL_WIDTH).
const RAIL_W: f64 = 48.0;

/// Pure anchor for the panel: right of the rail at the clicked slot's
/// height, clamped to the display (it MAY overlap the mail window —
/// it's a focused normal-level panel, that's allowed). Mirrors
/// rail_anchor's coordinate space (logical, top-left origin).
pub(crate) fn reply_anchor(
    rail_x: f64,
    rail_y: f64,
    slot_local_y: f64,
    panel_w: f64,
    panel_h: f64,
    display: &DisplayBounds,
) -> (f64, f64) {
    let x = (rail_x + RAIL_W + GAP).min(display.right() - panel_w);
    let y_max = display.y + (display.height - panel_h).max(0.0);
    let y = (rail_y + slot_local_y - panel_h / 2.0).clamp(display.y, y_max);
    (x, y)
}

/// Open (or re-anchor + focus) the reply panel beside the rail slot.
pub(crate) fn open_from_rail(app: &tauri::AppHandle, slot: u8) {
    let Some(rail) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let Some(slot_y) = SLOT_Y.get(slot.saturating_sub(1) as usize).copied() else {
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
        width: RAIL_W,
        height: 240.0,
    };
    let Some(display) = containing_display(&rail_frame, &display_bounds(app)) else {
        return;
    };
    let (x, y) = reply_anchor(rx, ry, slot_y, PANEL_W, PANEL_H, &display);
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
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
}

/// Blur-dismiss with the same show-grace treatment as the popover
/// (see popover.rs for the race it absorbs), but window-scoped only:
/// hiding the panel must never hide the app — the rail stays up.
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::Focused(focused) => {
            if !focused && window.label() == "reply" {
                let recent_show = window
                    .try_state::<super::popover::PopoverTiming>()
                    .is_some_and(|t| t.shown_recently(std::time::Instant::now()));
                if !recent_show {
                    if let Some(t) = window.try_state::<super::popover::PopoverTiming>() {
                        t.set_hide(std::time::Instant::now());
                    }
                    let _ = window.hide();
                }
            }
        }
        tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "reply" => {
            let _ = window.hide();
            api.prevent_close();
        }
        _ => {}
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
    fn reply_anchor_sits_right_of_rail_at_slot_height() {
        // Rail at (1420, 350): panel starts at rail right + 12, vertically
        // centered on the slot's local y.
        let (x, y) = reply_anchor(1420.0, 350.0, 142.0, PANEL_W, PANEL_H, &display());
        assert_eq!(x, 1420.0 + 48.0 + 12.0);
        assert_eq!(y, 350.0 + 142.0 - PANEL_H / 2.0);
    }

    #[test]
    fn reply_anchor_clamps_to_display() {
        // Rail at the display's right edge: panel x clamps so the panel
        // stays on-screen (overlapping the mail window is fine).
        let (x, _) = reply_anchor(1890.0, 350.0, 142.0, PANEL_W, PANEL_H, &display());
        assert_eq!(x, 1920.0 - PANEL_W);
        // Slot near the display top: y clamps to the display origin.
        let (_, y) = reply_anchor(800.0, 20.0, 54.0, PANEL_W, PANEL_H, &display());
        assert_eq!(y, 0.0);
        // Slot near the bottom: y clamps to height minus panel.
        let (_, y) = reply_anchor(800.0, 990.0, 186.0, PANEL_W, PANEL_H, &display());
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
