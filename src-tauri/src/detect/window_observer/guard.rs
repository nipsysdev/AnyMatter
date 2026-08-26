use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use accessibility_sys::AXUIElementRef;
use core_foundation::base::TCFType;
use tauri::{AppHandle, Manager};

use super::{Hub, FOLLOW_POLL};
use crate::detect::ax;
use crate::detect::{set_motion_owned, set_space_hidden, DetectServer, Frame, MotionOwner};

// ---- minimize guard ----

/// Bounds-departure threshold (points, any axis): CG window bounds vs
/// the AX frame. The minimize-onset PRIMARY signal is the evaluation
/// fold (it reads the window's minimized flag directly); this polling
/// path is a backstop for substrates where CG bounds visibly animate
/// during the genie, so the threshold keeps its generous margin —
/// resize/move false positives are refuted by the fresh-AX confirm in
/// `depart_step`, not by this margin. Float jitter and in-flight
/// resize lag stay far below it.
const GUARD_DEPART_PT: f64 = 48.0;

/// Pure onset heuristic: have the WindowServer-reported bounds visibly
/// departed from the (static during minimize) AX frame?
fn bounds_depart(ax: &Frame, cg: (f64, f64, f64, f64)) -> bool {
    (ax.x - cg.0).abs() > GUARD_DEPART_PT
        || (ax.y - cg.1).abs() > GUARD_DEPART_PT
        || (ax.width - cg.2).abs() > GUARD_DEPART_PT
        || (ax.height - cg.3).abs() > GUARD_DEPART_PT
}

/// Pure space-hidden step: while the target is FULLSCREEN, its CG
/// window leaving the on-screen list means the user switched to
/// another space (the fullscreen window exists only on its own space) —
/// the overlay must hide or canJoinAllSpaces would pin it over every
/// unrelated space. Returns (next_confirm, hidden_now). Not-fullscreen
/// or bounds-present → never hidden; two-poll confirm both ways to
/// avoid single-poll flicker at swipe edges.
fn space_step(target_fs: bool, cg_present: bool, confirm: u32) -> (u32, bool) {
    if !target_fs {
        return (0, false);
    }
    if cg_present {
        (0, false)
    } else {
        let next = confirm.saturating_add(1);
        (next, next >= 2)
    }
}

/// Pure departure step: two-poll confirmation of minimize onset. A
/// departure counts when the stored frame departs AND the fresh live
/// AX read of the window either departs too or is unavailable — during
/// a real genie animation the AX frame is static, so a successful read
/// departs alongside the stored one, while attribute reads can fail
/// mid-animation and an unavailable read must not block a genuine
/// hide. Only a SUCCESSFUL read that matches the CG bounds refutes:
/// that is the stale-store signature (its updating evaluation was
/// discarded; the window sits where the fresh read and CG agree), and
/// refutation also clears a held hide so a stale store can never wedge
/// the overlay hidden. Returns (next_confirm, confirmed).
fn depart_step(stored_depart: bool, fresh_depart: Option<bool>, confirm: u32) -> (u32, bool) {
    if !stored_depart || fresh_depart == Some(false) {
        return (0, false);
    }
    let next = confirm.saturating_add(1);
    (next, next >= 2)
}

/// The fresh confirm input for `depart_step`: a live AX frame read of
/// the currently attached window, compared against the same CG bounds.
/// Taken only when the stored comparison already departs, so steady
/// state pays nothing. None when there is no attach for `pid` or the
/// read fails — the guard then falls back to the stored comparison
/// alone (an unavailable read is neither a refute nor a confirm).
fn fresh_departure(hub: &Hub, pid: i32, cg: (f64, f64, f64, f64)) -> Option<bool> {
    if hub.last_attach_pid.load(Ordering::Acquire) != pid {
        return None;
    }
    let element = hub.attached_window.lock().unwrap().clone()?;
    let raw = element.0.as_CFTypeRef() as AXUIElementRef;
    unsafe { ax::ax_frame_of_element(raw) }
        .ok()
        .map(|(frame, _)| bounds_depart(&frame, cg))
}

/// The guard loop's per-tick departure decision, with the fresh live
/// AX read injected as `fresh` (called only when the stored comparison
/// already departs — steady-state ticks pay nothing). Three arms:
/// bounds departure (fresh-confirmed), on-screen-list absence while
/// the target is not fullscreen, and rest. The fullscreen-absence case
/// belongs to space_step instead.
fn guard_departure<F>(
    ax_frame: Option<&Frame>,
    cg: Option<(f64, f64, f64, f64)>,
    target_fs: bool,
    confirm: u32,
    fresh: F,
) -> (u32, bool)
where
    F: FnOnce((f64, f64, f64, f64)) -> Option<bool>,
{
    match (ax_frame, cg) {
        (Some(ax), Some(cg)) => {
            let stored_depart = bounds_depart(ax, cg);
            let fresh_depart = if stored_depart { fresh(cg) } else { None };
            depart_step(stored_depart, fresh_depart, confirm)
        }
        // No on-screen CG window while attached and detected: the
        // window left the visible desktop — minimize on this OS (the
        // bounds never animate; the window flips off-screen in one
        // frame) or a space switch away from it.
        (Some(_), None) if !target_fs => depart_step(true, None, confirm),
        _ => depart_step(false, None, confirm),
    }
}

/// The minimize guard's detector-state sample for one tick.
struct GuardInputs {
    last_pid: Option<i32>,
    frame: Option<Frame>,
    detected: bool,
    motion: bool,
    target_fullscreen: bool,
    space_hidden: bool,
}

/// Sample the minimize guard's detector inputs (last_pid, frame,
/// detected, motion, target_fullscreen, space_hidden) under one lock
/// take. None while the detector state is not yet managed.
fn guard_inputs(app: &AppHandle) -> Option<GuardInputs> {
    let state = app.try_state::<DetectServer>()?;
    let g = state.0.lock().unwrap();
    Some(GuardInputs {
        last_pid: g.last_pid,
        frame: g.frame.clone(),
        detected: g.detected,
        motion: g.motion,
        target_fullscreen: g.target_fullscreen,
        space_hidden: g.space_hidden,
    })
}

/// Minimize-onset backstop poller. The PRIMARY onset/restore signal is
/// the evaluation fold (it reads the window's minimized flag directly
/// and drives the minimize departure/rest transitions); this guard
/// covers what the eval pipeline cannot see and owns the space-hidden
/// flag. It polls the WindowServer's on-screen CG list: a window that
/// left the list while attached and detected (two-poll confirm) left
/// the visible desktop, and where CG bounds DO depart from the stored
/// AX frame, the departure must survive a fresh live AX read (see
/// `depart_step`): the store is only as fresh as the last evaluation
/// that folded, so a settled window can look departed through a stale
/// store. It defers while follow runs and clears its own flag when the
/// window is back at rest (a false positive can't wedge the overlay
/// hidden; residual risk: a persistently-departing wrong CG pick would
/// defer the rest-clear — bounded by detection folding on app switch).
/// No 30s episode cap (unlike press/follow) — ACCEPTED RISK, with the
/// clear paths named: an episode armed HERE clears on its own rest
/// detection, and an episode armed by the EVAL fold (whose departure
/// also drops detection) is released by the eval's restore fold —
/// which always fires, because un-minimizing or un-hiding the mail app
/// requires activating it — or by a re-detected guard tick at rest.
/// While detection is absent the overlay is hidden-by-detection
/// regardless of motion, so a stranded episode costs no visible state;
/// the notification-loss fault classes that justified the press/follow
/// caps don't apply to poll-driven episodes. Also owns the space-hidden
/// flag (see `space_step`).
pub(super) fn minimize_guard(hub: Arc<Hub>, app: AppHandle) {
    let mut confirm: u32 = 0;
    let mut space_confirm: u32 = 0;
    loop {
        thread::sleep(FOLLOW_POLL);
        if hub.follow_active.load(Ordering::Acquire) {
            confirm = 0;
            space_confirm = 0;
            continue;
        }
        let Some(GuardInputs {
            last_pid: pid,
            frame: ax_frame,
            detected,
            motion,
            target_fullscreen: target_fs,
            space_hidden,
        }) = guard_inputs(&app)
        else {
            continue;
        };
        let Some(pid) = pid.filter(|_| detected) else {
            confirm = 0;
            space_confirm = 0;
            continue;
        };
        // Closest-to-AX-frame CG pick (see cg_front_bounds): a persistent
        // wrong window would hold the departure signal and wedge motion.
        let cg = ax_frame
            .as_ref()
            .and_then(|ax| unsafe { ax::cg_front_bounds(pid, ax) });
        // Space-hidden first (it also consumes cg): with the target
        // fullscreen and off-screen there is nothing for the departure
        // heuristic to compare against anyway.
        let (next_space_confirm, hidden_now) = space_step(target_fs, cg.is_some(), space_confirm);
        space_confirm = next_space_confirm;
        if hidden_now != space_hidden {
            set_space_hidden(&app, hidden_now);
        }
        let (next_confirm, departed) =
            guard_departure(ax_frame.as_ref(), cg, target_fs, confirm, |cg| {
                fresh_departure(&hub, pid, cg)
            });
        confirm = next_confirm;
        // Two-poll confirmation both ways: enter/leave the hidden state
        // only on sustained departure / sustained rest.
        if departed && !motion {
            set_motion_owned(
                &app,
                true,
                MotionOwner::Guard,
                false,
                "minimize departure (guard backstop)",
            );
        } else if !departed && motion {
            // Bounds back at rest (false positive, or the animation
            // ended without the AX notifications landing): reshow.
            set_motion_owned(
                &app,
                false,
                MotionOwner::Guard,
                false,
                "minimize rest (guard backstop)",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- bounds_depart (minimize-onset heuristic) ----

    fn frame_at(x: f64, y: f64, w: f64, h: f64) -> Frame {
        Frame {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn bounds_depart_quiet_while_bounds_match_the_ax_frame() {
        let ax = frame_at(281.0, 30.0, 1324.0, 940.0);
        // Rest state: CG == AX exactly, and small drift (float noise, or
        // a resize the AX frame catches on the next poll).
        assert!(!bounds_depart(&ax, (281.0, 30.0, 1324.0, 940.0)));
        assert!(!bounds_depart(&ax, (283.0, 32.0, 1322.0, 940.0)));
    }

    #[test]
    fn bounds_depart_fires_on_genie_onset_shrink() {
        let ax = frame_at(281.0, 30.0, 1324.0, 940.0);
        // ~80ms into the genie animation: the bounds have left the AX
        // frame far behind on multiple axes.
        assert!(bounds_depart(&ax, (293.0, 92.0, 1312.0, 941.0)));
        assert!(bounds_depart(&ax, (664.0, 395.0, 926.0, 656.0)));
    }

    #[test]
    fn bounds_depart_axis_thresholds() {
        let ax = frame_at(0.0, 0.0, 1000.0, 800.0);
        // Just under on one axis: quiet. Over on any single axis: fires.
        assert!(!bounds_depart(&ax, (48.0, 0.0, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (48.1, 0.0, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 48.1, 1000.0, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 0.0, 1048.1, 800.0)));
        assert!(bounds_depart(&ax, (0.0, 0.0, 1000.0, 848.1)));
    }

    // ---- depart_step (two-poll departure confirm) ----

    #[test]
    fn depart_step_requires_stored_departure_or_refutes_on_fresh_rest() {
        // Stored frame at rest: never departing, confirm reset.
        assert_eq!(depart_step(false, Some(true), 2), (0, false));
        // Stored frame departs but the fresh live read refutes it —
        // the store is stale and the window sits where the CG bounds
        // say: rest, so a stale store can never wedge a hide.
        assert_eq!(depart_step(true, Some(false), 1), (0, false));
    }

    #[test]
    fn depart_step_confirms_on_the_second_sustained_poll() {
        assert_eq!(depart_step(true, Some(true), 0), (1, false));
        assert_eq!(depart_step(true, Some(true), 1), (2, true));
        assert_eq!(depart_step(true, Some(true), 2), (3, true));
    }

    #[test]
    fn depart_step_treats_an_unavailable_fresh_read_as_stored_only() {
        // Read failing mid-genie (or no attach): the stored comparison
        // alone drives the confirm — an unavailable read must not
        // block a genuine hide.
        assert_eq!(depart_step(true, None, 0), (1, false));
        assert_eq!(depart_step(true, None, 1), (2, true));
    }

    // ---- guard_departure (per-tick arm selection) ----

    #[test]
    fn guard_departure_confirms_absence_while_not_fullscreen() {
        let ax = frame_at(100.0, 100.0, 800.0, 600.0);
        // Window off the on-screen list, target not fullscreen: the
        // absence arm counts toward the two-poll confirm without any
        // fresh read.
        assert_eq!(
            guard_departure(Some(&ax), None, false, 0, |_| unreachable!()),
            (1, false)
        );
        assert_eq!(
            guard_departure(Some(&ax), None, false, 1, |_| unreachable!()),
            (2, true)
        );
        // Fullscreen targets route through space_step instead — rest.
        assert_eq!(
            guard_departure(Some(&ax), None, true, 1, |_| unreachable!()),
            (0, false)
        );
        // No stored frame at all: rest.
        assert_eq!(
            guard_departure(None, None, false, 1, |_| unreachable!()),
            (0, false)
        );
    }

    #[test]
    fn guard_departure_gates_the_fresh_read_on_stored_departure() {
        let ax = frame_at(100.0, 100.0, 800.0, 600.0);
        let at_rest = (100.0, 100.0, 800.0, 600.0);
        let departed = (200.0, 200.0, 700.0, 500.0);
        // Stored comparison at rest: the fresh read must never run.
        assert_eq!(
            guard_departure(Some(&ax), Some(at_rest), false, 1, |_| unreachable!()),
            (0, false)
        );
        // Stored departure confirmed/refuted by the injected read.
        assert_eq!(
            guard_departure(Some(&ax), Some(departed), false, 1, |_| Some(true)),
            (2, true)
        );
        assert_eq!(
            guard_departure(Some(&ax), Some(departed), false, 1, |_| Some(false)),
            (0, false)
        );
        assert_eq!(
            guard_departure(Some(&ax), Some(departed), false, 1, |_| None),
            (2, true)
        );
    }

    // ---- space_step (fullscreen space-hidden) ----

    #[test]
    fn space_step_never_hides_when_target_not_fullscreen() {
        // Normal spaces: the CG window off-screen just means minimized or
        // quit — the detect pipeline owns those transitions.
        assert_eq!(space_step(false, false, 5), (0, false));
        assert_eq!(space_step(false, true, 2), (0, false));
    }

    #[test]
    fn space_step_fullscreen_bounds_present_shows() {
        assert_eq!(space_step(true, true, 3), (0, false));
    }

    #[test]
    fn space_step_fullscreen_bounds_gone_needs_two_polls() {
        // First absent poll: counting. Second: hidden.
        assert_eq!(space_step(true, false, 0), (1, false));
        assert_eq!(space_step(true, false, 1), (2, true));
        assert_eq!(space_step(true, false, 2), (3, true));
    }
}
