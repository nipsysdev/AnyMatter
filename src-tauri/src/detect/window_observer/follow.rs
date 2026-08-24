use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use accessibility_sys::AXUIElementRef;
use core_foundation::base::TCFType;
use tauri::AppHandle;

use super::eval::stable_next;
use super::input::left_mouse_down;
use super::{hub, FollowFlag, ReEval, FOLLOW_POLL};
use crate::detect::ax;
use crate::detect::observer::{self, FrameOutcome};
use crate::detect::{set_motion_owned, MotionOwner};

/// Pure rest-exit gate: stillness AND button release. A mid-drag
/// pause must stay hidden or the rail pops in under a window that
/// moves again. Programmatic moves (no button) are unaffected.
fn show_at_rest(stable_reached: bool, drag_button_down: bool) -> bool {
    stable_reached && !drag_button_down
}

/// The follow episode's shared exit: clear our motion (owner-checked;
/// `force` only for the failsafe) and re-sync through one full
/// evaluation — follow polls frames only, so whatever it swallowed
/// (mid-drag title change, minimize, element death) is folded back in
/// by the full pipeline.
fn follow_exit(app: &AppHandle, full_eval: &dyn Fn(&AppHandle), force: bool, why: &str) {
    set_motion_owned(app, false, MotionOwner::Follow, force, why);
    full_eval(app);
}

/// Follow mode — the drag fast path. Armed by the first move/resize
/// notification, it polls the attached element's frame at
/// 125Hz (two attribute copies per tick, no pick chain, no
/// classification) until the frame is stable for ~160ms AND the button
/// is released (see `show_at_rest`). The first confirmed motion hides
/// the overlay (trailing a live drag looks worse than hiding); every
/// exit clears it and re-anchors on the settled frame. A FocusPick, a
/// minimized read (the AX attribute flips at genie-animation END), or
/// a query error exits to a full evaluation. Polling runs only while
/// armed — zero idle cost.
pub(super) fn follow(
    app: &AppHandle,
    eval_rx: &mpsc::Receiver<ReEval>,
    pid: i32,
    gen: u64,
    bundle_id: Option<String>,
    app_name: Option<String>,
) {
    let Some(element) = hub().attached_window.lock().unwrap().clone() else {
        // No usable attach (e.g. the AXWindows[0] borrowed path): one
        // full evaluation is the best a notification can buy.
        observer::evaluate(app.clone(), pid, bundle_id, app_name, gen, false);
        return;
    };
    let raw = element.0.as_CFTypeRef() as AXUIElementRef;
    let full_eval = |app: &AppHandle| {
        observer::evaluate(
            app.clone(),
            pid,
            bundle_id.clone(),
            app_name.clone(),
            gen,
            false,
        )
    };
    // RAII: defers the minimize guard for the whole episode.
    let _flag = FollowFlag::arm();
    let mut armed = false;
    let mut stable: u32 = 0;
    // Episode cap: a stream that never settles, or a button that
    // never releases, must not own motion forever.
    let episode_start = std::time::Instant::now();
    const FOLLOW_MAX_EPISODE: Duration = Duration::from_secs(30);
    loop {
        if let Ok(next) = eval_rx.try_recv() {
            if matches!(next, ReEval::FocusPick { .. }) {
                set_motion_owned(
                    app,
                    false,
                    MotionOwner::Follow,
                    false,
                    "follow focuspick exit",
                );
                // focus_pick=true re-attaches the observer to the
                // NEW focused window (full_eval's `false` would skip
                // the retarget even for the same pid).
                observer::evaluate(
                    app.clone(),
                    pid,
                    bundle_id.clone(),
                    app_name.clone(),
                    gen,
                    true,
                );
                return;
            }
            // Change while armed: the poll loop below is already the
            // authority on the freshest frame — fall through.
        }
        let (frame, minimized) = match unsafe { ax::ax_frame_of_element(raw) } {
            Ok(v) => v,
            // Element lost (window torn down, app quitting): re-sync via
            // the full pipeline — its fail-strike logic handles death.
            Err(_) => {
                follow_exit(app, &full_eval, false, "follow frame-err exit");
                return;
            }
        };
        if minimized {
            // Minimize landed (macOS flips the attribute at animation
            // end): full eval folds the not-detected transition.
            follow_exit(app, &full_eval, false, "follow minimized exit");
            return;
        }
        let outcome = observer::evaluate_frame(app, pid, gen, frame, !armed);
        // Not gated on `armed`: a follow whose frame never moves
        // (e.g. a title flip during a click-hold) parks at the
        // rest-hold forever. force=armed keeps an unarmed clear
        // owner-checked, so a Press episode survives.
        if episode_start.elapsed() > FOLLOW_MAX_EPISODE {
            eprintln!(
                "[anymatter:detect] follow episode exceeded 30s — forcing rest exit (wedged frame stream or held button?)"
            );
            follow_exit(app, &full_eval, armed, "follow 30s failsafe");
            return;
        }
        if outcome == FrameOutcome::Skipped {
            // Guards tripped (app switch superseded the attach, or a
            // stale fold edge): the full pipeline re-syncs state.
            follow_exit(app, &full_eval, false, "follow skipped exit");
            return;
        }
        match stable_next(outcome, stable) {
            None => {
                // Mid-drag pause: stay hidden while the button is held
                // (see `show_at_rest`); frame reads above stay live, so
                // resumed motion just resets the stability counter.
                if !show_at_rest(true, left_mouse_down()) {
                    thread::sleep(FOLLOW_POLL);
                    continue;
                }
                // Stable at rest, button released: clear OUR motion
                // (the emit re-anchors and reshows), then one full
                // evaluation — follow polls frames only, so a
                // mid-drag title change (tab switch) was swallowed.
                follow_exit(app, &full_eval, false, "follow rest exit");
                return;
            }
            Some(next_stable) => {
                stable = next_stable;
                if outcome == FrameOutcome::Updated && !armed {
                    // First confirmed motion: hide the overlay.
                    armed = true;
                    set_motion_owned(app, true, MotionOwner::Follow, false, "follow arm");
                }
            }
        }
        thread::sleep(FOLLOW_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- show_at_rest (follow rest-exit gate) ----

    #[test]
    fn show_at_rest_requires_both_stillness_and_release() {
        // Still + button up → re-show (programmatic moves never hold a
        // button).
        assert!(show_at_rest(true, false));
        // Mid-drag pause: still frame but button held → stay hidden.
        assert!(!show_at_rest(true, true));
        // Still moving, button irrelevant → hidden.
        assert!(!show_at_rest(false, false));
        assert!(!show_at_rest(false, true));
    }
}
