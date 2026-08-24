//! Pure decision core of the reply panel: intent state plus the
//! placement/sync choices derived from inputs. `super::window` applies
//! these to the real windows; nothing here touches AppKit.

use std::sync::Mutex;
use tauri::Manager;

use crate::ui::geometry::{DisplayBounds, DOCKED_HEIGHT, GAP, PAIR_W, RAIL_WIDTH};

/// The slot whose toggle owns the reply panel (mirrors the frontend's
/// REPLY_SLOT) — single Rust source for the routing check.
pub(crate) const REPLY_SLOT: u8 = 3;

pub(super) struct ReplyInner {
    /// User intent: the slot toggle is on. The panel is visible iff
    /// wanted && rail visible (rail parity; see sync_with_rail).
    pub(super) wanted: bool,
    /// The slot whose panel is open (drives re-anchoring height).
    pub(super) slot: u8,
    /// Last-seen docked mode (transition detection for the defensive
    /// activation when a visible panel suddenly sits over mail).
    pub(super) docked_prev: bool,
}

pub(crate) struct ReplyState(pub(super) Mutex<ReplyInner>);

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
        PAIR_W
    } else {
        0.0
    }
}

/// Pure docked-out panel placement: right-aligned under the mini-rail
/// (launcher dropdown). The panel is over the mail window here — legal
/// ONLY while our app is active (z-order law); see open_from_rail.
pub(super) fn docked_panel_anchor(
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

/// Pure placement of the panel BESIDE the rail — the rail's pair-aware
/// anchor (overlay.rs) already chose and fitted the side; the panel
/// just extends away from the mail window at the open slot's height,
/// y clamped to the display. `rail_right_of_window` says which side of
/// the mail window the rail sits on.
pub(super) fn pair_anchor(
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

/// Pure panel-sync decision: what to do with the panel given live
/// inputs. The caller applies window ops.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PanelSync {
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

pub(super) fn panel_sync(
    wanted: bool,
    rail_visible: bool,
    docked: bool,
    visible: bool,
) -> PanelSync {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::geometry::{DOCKED_WIDTH, PANEL_H, PANEL_W, RAIL_HEIGHT, SLOT_Y};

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
