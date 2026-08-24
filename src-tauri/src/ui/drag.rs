use super::geometry::{DisplayBounds, Slide};
use crate::detect;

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

impl RailDrag {
    /// Pure drag target: the moving coordinate follows the cursor
    /// (minus the grab offset) clamped to the bounds; the other axis
    /// stays fixed.
    pub(super) fn target(&self, cursor: (f64, f64)) -> (f64, f64) {
        // Degenerate range (rail taller than the mail window): pin to lo.
        let (lo, hi) = if self.lo <= self.hi {
            (self.lo, self.hi)
        } else {
            (self.lo, self.lo)
        };
        if self.horizontal {
            ((cursor.0 - self.grab_offset).clamp(lo, hi), self.fixed)
        } else {
            (self.fixed, (cursor.1 - self.grab_offset).clamp(lo, hi))
        }
    }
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

/// Pure: the axis-locked drag plan for a grip press on a rail with
/// this rect. A horizontal (docked) rail slides along its display,
/// edge to edge; a side rail slides along the mail window, top to
/// bottom. None when the axis has nothing to slide along (no
/// containing display, or detection gone).
pub(crate) fn grip_drag_plan(
    gen: u64,
    horizontal: bool,
    rail: &detect::Frame,
    cursor: (f64, f64),
    display: Option<DisplayBounds>,
    mail_frame: Option<detect::Frame>,
) -> Option<RailDrag> {
    if horizontal {
        let d = display?;
        Some(RailDrag {
            gen,
            horizontal: true,
            grab_offset: cursor.0 - rail.x,
            fixed: rail.y,
            lo: d.x,
            hi: d.right() - rail.width,
            w: rail.width,
            h: rail.height,
        })
    } else {
        let f = mail_frame?;
        Some(RailDrag {
            gen,
            horizontal: false,
            grab_offset: cursor.1 - rail.y,
            fixed: rail.x,
            lo: f.y,
            hi: f.y + f.height - rail.height,
            w: rail.width,
            h: rail.height,
        })
    }
}

/// Pure: the stored slide advanced by one nudge — None when no
/// same-axis slide is stored and the offset must seed from the rail's
/// on-screen position instead.
pub(crate) fn nudge_stored_slide(
    slid: Option<Slide>,
    horizontal: bool,
    delta: f64,
) -> Option<Slide> {
    match slid {
        Some(s) if s.horizontal == horizontal => Some(Slide {
            horizontal,
            offset: s.offset + delta,
        }),
        _ => None,
    }
}

/// Pure: a fresh slide seeded `delta` beyond the rail's current
/// position relative to its axis origin (`relative` — display left
/// edge or mail window top; 0.0 when unknown), so the nudge moves
/// from what's on screen.
pub(crate) fn nudge_seeded_slide(horizontal: bool, delta: f64, relative: f64) -> Slide {
    Slide {
        horizontal,
        offset: relative + delta,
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

    fn drag(horizontal: bool, grab_offset: f64, fixed: f64, lo: f64, hi: f64) -> RailDrag {
        RailDrag {
            gen: 0,
            horizontal,
            grab_offset,
            fixed,
            lo,
            hi,
            w: 48.0,
            h: 240.0,
        }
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
            drag(false, 60.0, 1420.0, 120.0, 820.0).target((1444.0, 300.0)),
            (1420.0, 240.0)
        );
        assert_eq!(
            drag(false, 60.0, 1420.0, 120.0, 820.0).target((1444.0, 500.0)),
            (1420.0, 440.0)
        );
        // Above the window top: clamped to the top bound.
        assert_eq!(
            drag(false, 60.0, 1420.0, 120.0, 820.0).target((1444.0, 0.0)),
            (1420.0, 120.0)
        );
        // Below the window bottom: clamped to bottom − rail height.
        assert_eq!(
            drag(false, 60.0, 1420.0, 120.0, 820.0).target((1444.0, 2000.0)),
            (1420.0, 820.0)
        );
        // Horizontal rail (docked): y stays fixed, x follows clamped
        // to the display span.
        assert_eq!(
            drag(true, 40.0, 30.0, 0.0, 1692.0).target((1000.0, 60.0)),
            (960.0, 30.0)
        );
        assert_eq!(
            drag(true, 40.0, 30.0, 0.0, 1692.0).target((5.0, 60.0)),
            (0.0, 30.0)
        );
        assert_eq!(
            drag(true, 40.0, 30.0, 0.0, 1692.0).target((3000.0, 60.0)),
            (1692.0, 30.0)
        );
    }

    #[test]
    fn drag_target_degenerate_range_pins_to_lo() {
        // Rail taller than the mail window: the range inverts — pin to
        // the window top rather than producing an inverted clamp.
        assert_eq!(
            drag(false, 60.0, 1420.0, 500.0, 300.0).target((1444.0, 999.0)),
            (1420.0, 500.0)
        );
    }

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
    fn grip_drag_plan_vertical_bounds_come_from_the_mail_frame() {
        // Side rail grabbed 40pt down its face: y slides inside the mail
        // window's span (top .. bottom − rail height), x stays at the
        // rail's column; the display is irrelevant on this axis.
        let rail = frame(1420.0, 300.0, 48.0, 240.0);
        let mail = frame(100.0, 120.0, 1000.0, 700.0);
        let d = grip_drag_plan(
            7,
            false,
            &rail,
            (1450.0, 340.0),
            Some(display(0.0, 0.0, 1920.0, 1080.0)),
            Some(mail),
        )
        .expect("mail frame present");
        assert_eq!(
            (
                d.gen,
                d.horizontal,
                d.grab_offset,
                d.fixed,
                d.lo,
                d.hi,
                d.w,
                d.h
            ),
            (7, false, 40.0, 1420.0, 120.0, 580.0, 48.0, 240.0)
        );
        // Window shorter than the rail: the range inverts (hi < lo) and
        // the drag pins to the window top.
        let short = frame(100.0, 120.0, 1000.0, 100.0);
        let d = grip_drag_plan(7, false, &rail, (1450.0, 340.0), None, Some(short))
            .expect("mail frame present");
        assert_eq!((d.lo, d.hi), (120.0, -20.0));
        assert_eq!(d.target((1450.0, 999.0)), (1420.0, 120.0));
    }

    #[test]
    fn grip_drag_plan_horizontal_bounds_come_from_the_display() {
        // Docked rail grabbed 40pt in from its left edge: x slides across
        // its whole display (left edge .. right − rail width), y stays at
        // the rail's row; the mail frame is irrelevant on this axis.
        let rail = frame(500.0, 30.0, 248.0, 52.0);
        let d = grip_drag_plan(
            3,
            true,
            &rail,
            (540.0, 70.0),
            Some(display(100.0, 50.0, 1280.0, 800.0)),
            None,
        )
        .expect("display present");
        assert_eq!(
            (
                d.gen,
                d.horizontal,
                d.grab_offset,
                d.fixed,
                d.lo,
                d.hi,
                d.w,
                d.h
            ),
            (3, true, 40.0, 30.0, 100.0, 1132.0, 248.0, 52.0)
        );
        // Display narrower than the docked rail: inverted range, pinned
        // to the display's left edge.
        let d = grip_drag_plan(
            3,
            true,
            &rail,
            (540.0, 70.0),
            Some(display(0.0, 0.0, 200.0, 1080.0)),
            None,
        )
        .expect("display present");
        assert_eq!((d.lo, d.hi), (0.0, -48.0));
        assert_eq!(d.target((500.0, 70.0)), (0.0, 30.0));
    }

    #[test]
    fn grip_drag_plan_requires_only_its_own_axis_input() {
        let rail = frame(500.0, 30.0, 248.0, 52.0);
        let mail = Some(frame(100.0, 120.0, 1000.0, 700.0));
        let disp = display(0.0, 0.0, 1920.0, 1080.0);
        // No containing display: a docked rail has nothing to slide along.
        assert!(grip_drag_plan(0, true, &rail, (540.0, 70.0), None, mail.clone()).is_none());
        // Detection gone (no mail frame): a side rail has no span.
        assert!(grip_drag_plan(0, false, &rail, (540.0, 70.0), Some(disp), None).is_none());
        // Each axis ignores the OTHER input's absence.
        assert!(grip_drag_plan(0, true, &rail, (540.0, 70.0), Some(disp), None).is_some());
        assert!(grip_drag_plan(0, false, &rail, (540.0, 70.0), None, mail).is_some());
    }

    #[test]
    fn nudge_stored_slide_adds_delta_on_the_matching_axis() {
        let slid = Some(Slide {
            horizontal: false,
            offset: 100.0,
        });
        let out = nudge_stored_slide(slid, false, 12.0).expect("same axis");
        assert_eq!((out.horizontal, out.offset), (false, 112.0));
        // Negative delta walks back up the window.
        let out = nudge_stored_slide(slid, false, -30.0).expect("same axis");
        assert_eq!(out.offset, 70.0);
        // No clamp lives here: reconcile re-clamps through slide_y/slide_x.
        let out = nudge_stored_slide(slid, false, 5000.0).expect("same axis");
        assert_eq!(out.offset, 5100.0);
    }

    #[test]
    fn nudge_stored_slide_rejects_axis_mismatch_and_absence() {
        let v = Some(Slide {
            horizontal: false,
            offset: 100.0,
        });
        let h = Some(Slide {
            horizontal: true,
            offset: 100.0,
        });
        // A docked nudge with a vertical slide stored (or vice versa):
        // the offset belongs to another axis — the caller must reseed.
        assert!(nudge_stored_slide(v, true, 12.0).is_none());
        assert!(nudge_stored_slide(h, false, 12.0).is_none());
        assert!(nudge_stored_slide(None, false, 12.0).is_none());
        assert!(nudge_stored_slide(None, true, 12.0).is_none());
    }

    #[test]
    fn nudge_seeded_slide_seeds_from_current_relative_position() {
        let out = nudge_seeded_slide(true, 12.0, 500.0);
        assert_eq!((out.horizontal, out.offset), (true, 512.0));
        // Unknown on-screen position (relative 0.0): the delta alone.
        let out = nudge_seeded_slide(false, -8.0, 0.0);
        assert_eq!((out.horizontal, out.offset), (false, -8.0));
    }
}
