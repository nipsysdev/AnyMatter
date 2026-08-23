//! Shared geometry constants and pure helpers — the SINGLE home of the
//! rail/panel size contract (story #37 review: it was triplicated
//! across overlay.rs, reply.rs, and the frontend CSS, pinned only by
//! comments). The CSS side is enforced by a contract test below that
//! parses OverlayRail.css and recomputes the slot centers.

/// Rail window size in logical points — must mirror the `overlay`
/// window entry in tauri.conf.json.
pub(crate) const RAIL_WIDTH: f64 = 48.0;
pub(crate) const RAIL_HEIGHT: f64 = 240.0;

/// Slot track layout (mirrors OverlayRail.css .rail/.rail-slot):
/// track starts below the edge-anchored brand cluster, 32pt slots,
/// 12pt gaps, 44pt pitch. Deriving SLOT_Y from the formula IS the
/// cross-reference — a CSS padding change must edit this too (the
/// contract test catches drift).
pub(crate) const SLOT_SIZE: f64 = 32.0;
pub(crate) const SLOT_GAP: f64 = 12.0;
pub(crate) const RAIL_TRACK_TOP: f64 = 60.0;

/// Vertical centers of the four rail slots, window-local points.
pub(crate) const SLOT_Y: [f64; 4] = [
    RAIL_TRACK_TOP + SLOT_SIZE / 2.0,
    RAIL_TRACK_TOP + SLOT_SIZE / 2.0 + SLOT_SIZE + SLOT_GAP,
    RAIL_TRACK_TOP + SLOT_SIZE / 2.0 + 2.0 * (SLOT_SIZE + SLOT_GAP),
    RAIL_TRACK_TOP + SLOT_SIZE / 2.0 + 3.0 * (SLOT_SIZE + SLOT_GAP),
];

/// Docked-out (mini-rail) size: the four 32pt slots PLUS the drag grip
/// laid out horizontally (5×32 + 4×12 gap + 2×10 pad), plus 20pt of
/// brand↔slot clearance — the vertical rail's comfortable gap,
/// mirrored.
pub(crate) const DOCKED_WIDTH: f64 = 5.0 * SLOT_SIZE + 4.0 * SLOT_GAP + 2.0 * 10.0 + 20.0;
pub(crate) const DOCKED_HEIGHT: f64 = 52.0;

/// Gap between the mail window's edge and the rail, in points
/// (2026-08-23 spacing pass; equals the docked rail's menu-bar
/// clearance — DOCK_TOP_GAP − 30). Pure code constant: the
/// overlay.margin hand-edited knob was removed by user decision —
/// tuning is a code change now.
pub(crate) const MARGIN: f64 = 10.0;

/// Press-band height: the macOS title bar — the top strip of the mail
/// window where a left press hides the rail. A taller value could
/// cover Safari's tab strip if it ever proves worth it (was the
/// overlay.titlebar knob; constant now).
pub(crate) const TITLE_BAND: f64 = 28.0;

/// Docked-out anchor offsets: below the menu bar. 40pt = the ~30pt
/// menu-bar bottom (macOS clamps y<30 there) plus 10pt of clearance —
/// deliberately equal to MARGIN, so the docked rail breathes the same
/// distance from the bar as the side rail does from the window
/// (2026-08-23 spacing pass).
pub(crate) const DOCK_TOP_GAP: f64 = 40.0;
/// Fallback side gap (tray icon's rect unavailable): right-aligned
/// with breathing room from the display edge.
pub(crate) const DOCK_SIDE_GAP: f64 = 12.0;

/// Reply panel size — must mirror the `reply` window entry in
/// tauri.conf.json (resizable: false, so no runtime drift).
pub(crate) const PANEL_W: f64 = 340.0;
pub(crate) const PANEL_H: f64 = 180.0;

/// Gap between the rail's edge and the panel.
pub(crate) const GAP: f64 = 8.0;

/// Extra strip the rail's side must fit while the panel is wanted.
pub(crate) const PAIR_W: f64 = GAP + PANEL_W;

/// Pure: is the point inside the rect (half-open)? None excludes
/// nothing. Shared by the press watcher's rail exclusion and the reply
/// panel's click-steal hit test.
pub(crate) fn point_in_rect(px: f64, py: f64, rect: Option<(f64, f64, f64, f64)>) -> bool {
    rect.is_some_and(|(x, y, w, h)| px >= x && px < x + w && py >= y && py < y + h)
}

use crate::detect;

/// Logical bounds of one display: top-left origin, points — the same
/// coordinate space as `detect::Frame` (AX top-left points == Tauri
/// logical), so window-in-display math needs no flipping or scaling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayBounds {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl DisplayBounds {
    pub(crate) fn right(&self) -> f64 {
        self.x + self.width
    }

    pub(crate) fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// Intersection area with a window frame (0.0 when disjoint).
    pub(crate) fn intersection_area(&self, f: &detect::Frame) -> f64 {
        let w = (self.right().min(f.x + f.width) - self.x.max(f.x)).max(0.0);
        let h = (self.bottom().min(f.y + f.height) - self.y.max(f.y)).max(0.0);
        w * h
    }
}

/// The display with the largest intersection with `frame` — the rail
/// never spans screens. Ties keep the LAST max (matches the smoke
/// suite's zsh tie-break).
pub(crate) fn containing_display(
    frame: &detect::Frame,
    displays: &[DisplayBounds],
) -> Option<DisplayBounds> {
    displays
        .iter()
        .copied()
        .max_by(|a, b| {
            a.intersection_area(frame)
                .total_cmp(&b.intersection_area(frame))
        })
        .filter(|d| d.intersection_area(frame) > 0.0)
}

/// Rail top-left beside `frame` inside `display`: fully outside the
/// window, near edge `margin` away, RIGHT preferred, LEFT fallback —
/// `None` when neither side fits. Vertically centered on the window,
/// clamped to the display. Pure.
///
/// `pair_extra`: when the reply panel is open, rail+panel place as ONE
/// unit — the side must fit rail+margin PLUS the panel strip, so they
/// flip to the other side of the window TOGETHER (rail always adjacent
/// to the window, panel beyond it) or dock out TOGETHER when neither
/// side fits the pair. 0.0 when the panel is closed restores the
/// rail-only rule.
pub(crate) fn rail_anchor(
    frame: &detect::Frame,
    display: &DisplayBounds,
    rail_width: f64,
    rail_height: f64,
    margin: f64,
    pair_extra: f64,
) -> Option<(f64, f64)> {
    let need = rail_width + margin + pair_extra;
    let room_right = display.right() - (frame.x + frame.width);
    let room_left = frame.x - display.x;
    let x = if room_right >= need {
        frame.x + frame.width + margin
    } else if room_left >= need {
        frame.x - margin - rail_width
    } else {
        return None;
    };
    let y_max = display.y + (display.height - rail_height).max(0.0);
    let y = (frame.y + frame.height / 2.0 - rail_height / 2.0).clamp(display.y, y_max);
    Some((x, y))
}

/// Pure docked-out anchor: under the menu bar, CENTERED on the tray
/// icon's x when known (the HUD docks out right below its menu-bar
/// mark — one home, top-right), else right-aligned with a side gap.
/// The rail is high-level + CanJoinAllSpaces, so it floats fine over a
/// maximized/fullscreen mail window.
pub(crate) fn docked_anchor(display: &DisplayBounds, tray_center_x: Option<f64>) -> (f64, f64) {
    // (right - width).max(x) guards displays narrower than the rail —
    // clamp panics when min > max.
    let x = match tray_center_x {
        Some(cx) => (cx - DOCKED_WIDTH / 2.0)
            .clamp(display.x, (display.right() - DOCKED_WIDTH).max(display.x)),
        None => (display.right() - DOCKED_WIDTH - DOCK_SIDE_GAP).max(display.x),
    };
    (x, display.y + DOCK_TOP_GAP)
}

/// A user-slid position: axis + offset from the anchoring origin
/// (side mode: window top; docked: display left).
#[derive(Clone, Copy)]
pub(crate) struct Slide {
    pub(crate) horizontal: bool,
    pub(crate) offset: f64,
}

/// Pure: the slid rail's y in side mode — window-relative, clamped to
/// the CURRENT window span (a resize that shortens the span pulls the
/// rail back in).
pub(crate) fn slide_y(frame: &detect::Frame, offset: f64, rail_h: f64) -> f64 {
    let hi = (frame.y + frame.height - rail_h).max(frame.y);
    (frame.y + offset).clamp(frame.y, hi)
}

/// Pure: the slid rail's x in docked mode — display-relative, clamped
/// to the CURRENT display width.
pub(crate) fn slide_x(display: &DisplayBounds, offset: f64, w: f64) -> f64 {
    let hi = (display.right() - w).max(display.x);
    (display.x + offset).clamp(display.x, hi)
}

/// Pure drag target: the moving coordinate follows the cursor (minus
/// the grab offset) clamped to the bounds; the other axis stays fixed.
pub(crate) fn drag_target(
    horizontal: bool,
    cursor: (f64, f64),
    grab_offset: f64,
    fixed: f64,
    lo: f64,
    hi: f64,
) -> (f64, f64) {
    // Degenerate range (rail taller than the mail window): pin to lo.
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (lo, lo) };
    if horizontal {
        ((cursor.0 - grab_offset).clamp(lo, hi), fixed)
    } else {
        (fixed, (cursor.1 - grab_offset).clamp(lo, hi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_y_pins_the_frontend_contract() {
        assert_eq!(SLOT_Y, [76.0, 120.0, 164.0, 208.0]);
        for w in SLOT_Y.windows(2) {
            assert_eq!(w[1] - w[0], SLOT_SIZE + SLOT_GAP);
        }
        assert!(SLOT_Y[0] > 0.0 && *SLOT_Y.last().unwrap() < RAIL_HEIGHT);
    }

    #[test]
    fn docked_width_formula_pins_the_brand_clearance() {
        assert_eq!(DOCKED_WIDTH, 248.0);
    }

    /// The CSS↔Rust geometry contract: parse OverlayRail.css and
    /// recompute the vertical slot centers from the actual padding and
    /// gap. A CSS layout edit without the matching Rust change (or
    /// vice versa) fails here instead of silently shifting every slot.
    #[test]
    fn css_layout_matches_slot_y() {
        let css = include_str!("../../../src/modules/overlay/OverlayRail.css");
        // .rail vertical: `padding: <top>px <side>px <bottom>px;`
        let pad_line = css
            .lines()
            .find(|l| l.trim_start().starts_with("padding:") && l.contains("12px"))
            .expect("vertical .rail padding rule");
        let nums: Vec<f64> = pad_line
            .split_whitespace()
            .filter_map(|t| {
                t.trim_matches(|c: char| !c.is_ascii_digit() && c != '.')
                    .parse()
                    .ok()
            })
            .collect();
        // padding: 60px 8px 12px → [60, 8, 12]; slot size from .rail-slot.
        assert!(nums.len() >= 3, "unexpected padding tokens: {pad_line}");
        let gap: f64 = 12.0;
        let centers: Vec<f64> = (0..4)
            .map(|i| nums[0] + SLOT_SIZE / 2.0 + i as f64 * (SLOT_SIZE + gap))
            .collect();
        assert_eq!(centers, SLOT_Y.to_vec(), "CSS padding drifted from SLOT_Y");
    }

    #[test]
    fn point_in_rect_half_open() {
        let r = Some((100.0, 200.0, 50.0, 30.0));
        assert!(point_in_rect(100.0, 200.0, r));
        assert!(point_in_rect(149.99, 229.99, r));
        assert!(!point_in_rect(150.0, 220.0, r));
        assert!(!point_in_rect(120.0, 230.0, r));
        assert!(!point_in_rect(120.0, 220.0, None));
    }
}
