use super::geometry::Slide;

/// One armed grip drag: AXIS-LOCKED and clamped. Vertical rail: moves
/// vertically only, bounded by the mail window's top/bottom. Docked
/// rail: moves horizontally only, bounded by the display edges. Driven
/// by press_watch's cursor poll (16ms), NOT the system drag loop —
/// which cannot be constrained and swallows DOM clicks.
#[derive(Clone, Copy)]
pub(crate) struct RailDrag {
    /// Generation at arm time — invalidated by a reset (see drag_gen).
    pub(crate) gen: u64,
    /// True: moving axis is x (docked/horizontal rail); false: y.
    pub(crate) horizontal: bool,
    /// cursor − window-origin along the moving axis, at grab time.
    pub(crate) grab_offset: f64,
    /// Locked value for the stationary axis.
    pub(crate) fixed: f64,
    /// Inclusive clamp range for the moving axis.
    pub(crate) lo: f64,
    pub(crate) hi: f64,
    /// Rail size at grab (rect bookkeeping while dragging).
    pub(crate) w: f64,
    pub(crate) h: f64,
}

/// Double-click window for the grip reset gesture.
pub(crate) const DBLCLICK_MS: u64 = 400;

/// Pure grip-gesture decision: given the time since the last grip
/// press, is this press a new drag arm or the second half of a
/// double-click (reset)?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GripAction {
    Arm,
    Reset,
}

pub(crate) fn grip_gap_to_action(gap: Option<std::time::Duration>) -> GripAction {
    match gap {
        Some(g) if g < std::time::Duration::from_millis(DBLCLICK_MS) => GripAction::Reset,
        _ => GripAction::Arm,
    }
}

/// Pure slide-override decision: does a stored user slide apply to the
/// mode the rail is in now?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SlideUse {
    /// Side rail, vertical slide: keep (y re-derived from the frame).
    KeepSide,
    /// Docked rail, horizontal slide: keep (x re-derived from display).
    KeepDocked,
    /// Axis mismatch (side⇄docked transition): drop the slide, auto.
    Drop,
}

pub(crate) fn slide_applies(slid: Option<Slide>, docked: bool) -> SlideUse {
    match slid {
        Some(s) if !s.horizontal && !docked => SlideUse::KeepSide,
        Some(s) if s.horizontal && docked => SlideUse::KeepDocked,
        Some(_) => SlideUse::Drop,
        None => SlideUse::Drop,
    }
}

/// Tell the webview a grip interaction just ended. The non-key panel
/// never sees the mouseup or a failed arm — without this the
/// .dragging fill sticks. Idempotent frontend-side.
pub(crate) fn emit_drag_end(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let _ = app.emit_to("overlay", "overlay://drag-end", ());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::geometry::drag_target;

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
}
