//! Rail placement: the pure anchoring decision (side vs docked-out,
//! user-slide re-derivation) and its window application — sizing,
//! positioning, rect bookkeeping, and the Moved-event maintenance.

use tauri::Manager;

use crate::detect;
use crate::ui::drag::{slide_applies, SlideUse};

// Rail/panel geometry constants and pure helpers live in
// geometry.rs — the single source shared across ui and detect, pinned
// against the frontend CSS by a contract test.
use crate::geometry::{
    containing_display, docked_anchor, rail_anchor, slide_x, slide_y, DisplayBounds, Slide,
    DOCKED_HEIGHT, DOCKED_WIDTH, RAIL_HEIGHT, RAIL_WIDTH,
};

use super::OverlayState;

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
    app.tray_by_id(crate::ui::TRAY_ID)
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
pub(super) fn position_overlay(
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
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        // The app menu's ⌘W lands on whichever window is key — a
        // closed static window never comes back, so the rail only
        // ever hides.
        api.prevent_close();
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
    crate::ui::reply::on_rail_moved(app);
}

/// The rail window's on-screen rect in logical points, read live from
/// the window (None when a geometry query fails).
pub(super) fn rail_logical_rect(win: &tauri::WebviewWindow) -> Option<(f64, f64, f64, f64)> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::DOCK_TOP_GAP;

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

    // ---- rail_placement (side/docked mode + slide re-derivation) ----

    #[test]
    fn rail_placement_side_anchors_from_rail_anchor() {
        // Room on the right: side mode at the auto anchor, and no
        // stored slide can be stale without one existing.
        let p = rail_placement(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            None,
            12.0,
            0.0,
        );
        assert!(!p.docked);
        assert_eq!((p.x, p.y), (1312.0, 330.0));
        assert!(!p.slide_stale);
    }

    #[test]
    fn rail_placement_docks_out_when_no_side_room() {
        // Maximized window (fullscreen is the same rule): no side fits →
        // docked under the menu bar, right-aligned via the no-tray-rect
        // fallback.
        let p = rail_placement(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            None,
            12.0,
            0.0,
        );
        assert!(p.docked);
        assert_eq!((p.x, p.y), (1920.0 - DOCKED_WIDTH - 12.0, DOCK_TOP_GAP));
        assert!(!p.slide_stale);
    }

    #[test]
    fn rail_placement_docked_out_centers_under_the_tray_mark() {
        let p = rail_placement(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            Some(1549.0),
            None,
            12.0,
            0.0,
        );
        assert!(p.docked);
        assert_eq!((p.x, p.y), (1549.0 - DOCKED_WIDTH / 2.0, DOCK_TOP_GAP));
    }

    #[test]
    fn rail_placement_keep_side_rederives_y_through_frame_changes() {
        // Vertical slide stored at 300: y re-derives from the CURRENT
        // window top, clamped into the current span — through both a
        // move and a shrink. x keeps the auto anchor column.
        let slid = Some(Slide {
            horizontal: false,
            offset: 300.0,
        });
        let p = rail_placement(
            &frame(100.0, 120.0, 1000.0, 869.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            slid,
            12.0,
            0.0,
        );
        assert!(!p.docked);
        assert_eq!(p.x, 1112.0);
        assert_eq!(p.y, 420.0);
        // Window moved: the slide follows the new top.
        let p = rail_placement(
            &frame(700.0, 300.0, 1000.0, 869.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            slid,
            12.0,
            0.0,
        );
        assert_eq!(p.y, 600.0);
        // Window resized shorter (span 120..280): re-clamped, never
        // left floating outside.
        let p = rail_placement(
            &frame(100.0, 120.0, 1000.0, 400.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            slid,
            12.0,
            0.0,
        );
        assert_eq!(p.y, 280.0);
        assert!(!p.slide_stale);
    }

    #[test]
    fn rail_placement_keep_docked_rederives_x_from_display() {
        let p = rail_placement(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            Some(Slide {
                horizontal: true,
                offset: 500.0,
            }),
            12.0,
            0.0,
        );
        assert!(p.docked);
        assert_eq!(p.x, 500.0);
        assert_eq!(p.y, DOCK_TOP_GAP);
        assert!(!p.slide_stale);
        // Offset beyond the display's right: re-clamped inside.
        let p = rail_placement(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            Some(Slide {
                horizontal: true,
                offset: 5000.0,
            }),
            12.0,
            0.0,
        );
        assert_eq!(p.x, 1920.0 - DOCKED_WIDTH);
    }

    #[test]
    fn rail_placement_axis_mismatch_drops_slide_and_marks_stale() {
        // Horizontal slide against a side-mode placement (the mode
        // flipped since the slide was stored): auto anchor, and the
        // caller learns to drop the stored slide.
        let p = rail_placement(
            &frame(100.0, 50.0, 1200.0, 800.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            Some(Slide {
                horizontal: true,
                offset: 500.0,
            }),
            12.0,
            0.0,
        );
        assert!(!p.docked);
        assert_eq!((p.x, p.y), (1312.0, 330.0));
        assert!(p.slide_stale);
        // The mirror: vertical slide while docked out.
        let p = rail_placement(
            &frame(0.0, 0.0, 1920.0, 1080.0),
            &display(0.0, 0.0, 1920.0, 1080.0),
            None,
            Some(Slide {
                horizontal: false,
                offset: 300.0,
            }),
            12.0,
            0.0,
        );
        assert!(p.docked);
        assert_eq!((p.x, p.y), (1920.0 - DOCKED_WIDTH - 12.0, DOCK_TOP_GAP));
        assert!(p.slide_stale);
    }
}
