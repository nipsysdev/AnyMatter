use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::hub;
use super::input::{left_mouse_down, mouse_position, title_bar_pressed};
use crate::detect::{
    motion_owner, set_motion_owned, DetectServer, DragTickFn, Frame, MotionOwner, RailFrameFn,
};
use crate::geometry::point_in_rect;

/// Press-watch poll cadence (one display frame). Each tick: one state
/// read; CG queries run only on the un-held path.
const PRESS_POLL: Duration = Duration::from_millis(16);

/// Failsafe cap: a stuck button state (event taps, broken HID) would
/// hold an owner=Press episode forever — nothing else heals it.
const PRESS_MAX_HOLD: Duration = Duration::from_secs(30);

/// Clear a held press only once follow is gone AND the button is up —
/// waiting for both keeps press_watch the safety net for follow exits
/// that strand motion armed.
fn press_should_reconcile(follow_active: bool, button_down: bool) -> bool {
    !follow_active && !button_down
}

/// True when motion is a dead FOLLOW episode: follow_active is
/// RAII-true for follow's whole span, so owner=Follow with no live
/// follow means an exit path failed to clear. Only Follow is
/// scavenged — press and guard clear on their own.
fn scavenge_orphan(
    motion: bool,
    owner: MotionOwner,
    follow_active: bool,
    button_down: bool,
) -> bool {
    motion && owner == MotionOwner::Follow && !follow_active && !button_down
}

/// One step of the press watcher's decision logic, pure: returns the
/// next `held` state plus the action the driver must take. `held` and
/// `held_elapsed` are episode-local (tests pass symbolic durations —
/// no real 30s waits). Branch order is load-bearing: reconcile beats
/// the failsafe; motion scavenge beats arming; detection/visibility/
/// frame gates beat the hit test.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::detect) enum PressAction {
    /// Arm a press episode: motion on, owner Press.
    ArmPress,
    /// Plain-click release: motion off, owner Press.
    ReleasePress,
    /// Phantom-button cap exceeded: force-clear the held episode.
    ForceReleaseFailsafe,
    /// Dead follow episode: force-heal motion.
    Scavenge,
    /// Nothing to do this tick.
    Nop,
}

/// The press watcher's per-tick sample: follow/motion/button state and
/// the detector gates, gathered by the driver loop each poll.
pub(in crate::detect) struct PressTick {
    pub(in crate::detect) follow_active: bool,
    pub(in crate::detect) button_down: bool,
    pub(in crate::detect) motion: bool,
    pub(in crate::detect) owner: MotionOwner,
    pub(in crate::detect) detected: bool,
    pub(in crate::detect) space_hidden: bool,
    pub(in crate::detect) has_frame: bool,
    pub(in crate::detect) press_on_title_bar: bool,
}

// pub(in crate::detect): the detect::motion_sim test module is the only
// consumer outside this module's own tests.
pub(in crate::detect) fn press_step(
    held: bool,
    held_elapsed: Duration,
    tick: PressTick,
) -> (bool, PressAction) {
    let PressTick {
        follow_active,
        button_down,
        motion,
        owner,
        detected,
        space_hidden,
        has_frame,
        press_on_title_bar,
    } = tick;
    if held {
        // Wait out any live follow, then clear our own episode on
        // release.
        if press_should_reconcile(follow_active, button_down) {
            return (false, PressAction::ReleasePress);
        }
        // Phantom-button failsafe (PRESS_MAX_HOLD).
        if held_elapsed > PRESS_MAX_HOLD {
            return (false, PressAction::ForceReleaseFailsafe);
        }
        return (true, PressAction::Nop);
    }
    if motion {
        if scavenge_orphan(motion, owner, follow_active, button_down) {
            return (false, PressAction::Scavenge);
        }
        return (false, PressAction::Nop);
    }
    if !(detected && !space_hidden) || !has_frame {
        return (false, PressAction::Nop);
    }
    // `press_on_title_bar` is title_bar_pressed's full result
    // (button-down included) — the driver only computes it when a
    // frame exists.
    if press_on_title_bar {
        return (true, PressAction::ArmPress);
    }
    (false, PressAction::Nop)
}

/// The press watcher's detector-state sample for one tick.
struct PressInputs {
    detected: bool,
    motion: bool,
    space_hidden: bool,
    frame: Option<Frame>,
}

/// Sample the press watcher's detector inputs (detected, motion,
/// space_hidden, frame) under one lock take. None while the detector
/// state is not yet managed.
fn press_inputs(app: &AppHandle) -> Option<PressInputs> {
    let state = app.try_state::<DetectServer>()?;
    let g = state.0.lock().unwrap();
    Some(PressInputs {
        detected: g.detected,
        motion: g.motion,
        space_hidden: g.space_hidden,
        frame: g.frame.clone(),
    })
}

/// The tick's hit test: a button-down inside the target's title band,
/// excluding the rail's own rect (both rail modes can sit under the
/// band) and an active rail drag.
fn press_on_mail_title_bar(
    frame: Option<&Frame>,
    cursor: (f64, f64),
    button_down: bool,
    rail_rect: Option<(f64, f64, f64, f64)>,
    drag_active: bool,
    band: f64,
) -> bool {
    frame.is_some_and(|f| title_bar_pressed(f, cursor, button_down, band))
        && !point_in_rect(cursor.0, cursor.1, rail_rect)
        && !drag_active
}

/// Apply one decided press action: the motion writes, the failsafe log
/// line, and the episode-start stamp on arm.
fn apply_press_action(app: &AppHandle, action: PressAction, held_since: &mut Instant) {
    match action {
        PressAction::ReleasePress => {
            set_motion_owned(app, false, MotionOwner::Press, false, "press release");
        }
        PressAction::ForceReleaseFailsafe => {
            eprintln!(
                "[anymatter:detect] press episode exceeded 30s — phantom button? force-clearing"
            );
            set_motion_owned(app, false, MotionOwner::Press, true, "press hold failsafe");
        }
        PressAction::Scavenge => {
            set_motion_owned(
                app,
                false,
                MotionOwner::Press,
                true,
                "scavenge: dead follow episode",
            );
        }
        PressAction::ArmPress => {
            *held_since = Instant::now();
            set_motion_owned(app, true, MotionOwner::Press, false, "title-bar press");
        }
        PressAction::Nop => {}
    }
}

// UI hooks injected once by the composition root before this
// module's watcher thread starts — detect never imports ui. A missing
// hook degrades exactly like the callee's own absent-state path: no
// drag serviced (press arming unaffected), focus steal and rail
// exclusion inert.
static DRAG_TICK: OnceLock<DragTickFn> = OnceLock::new();
static GRAB_CLICK_FOCUS: OnceLock<fn(&AppHandle, f64, f64)> = OnceLock::new();
static RAIL_FRAME: OnceLock<RailFrameFn> = OnceLock::new();

/// One-shot registration from the composition root (lib.rs setup).
/// Benign by construction: called once before the watcher thread
/// exists, and a second `set` is ignored (first registration wins).
pub(in crate::detect) fn register_ui_hooks(
    drag_tick: DragTickFn,
    grab_click_focus: fn(&AppHandle, f64, f64),
    rail_frame: RailFrameFn,
) {
    let _ = DRAG_TICK.set(drag_tick);
    let _ = GRAB_CLICK_FOCUS.set(grab_click_focus);
    let _ = RAIL_FRAME.set(rail_frame);
}

/// One tick of grip-drag servicing. Runs before the press decision:
/// while a drag is active it owns the cursor and the press watcher
/// must not arm (a rail drag crossing the mail title band would hide
/// the rail mid-drag). Returns true while a drag is active.
fn service_grip_drag(app: &AppHandle, mx: f64, my: f64, button_down: bool) -> bool {
    DRAG_TICK
        .get()
        .is_some_and(|tick| tick(app, mx, my, button_down))
}

/// Floating-panel click focus (rising edge): at floating level with
/// the app inactive, AppKit delivers background clicks to the reply
/// panel WITHOUT key/activation and the webview never sees the event —
/// poll-detected here and stolen: activate + focus so the click lands
/// where the user aimed.
fn steal_reply_click_focus(
    app: &AppHandle,
    mx: f64,
    my: f64,
    button_down: bool,
    prev_button_down: &mut bool,
) {
    if button_down && !*prev_button_down {
        if let Some(grab_click_focus) = GRAB_CLICK_FOCUS.get() {
            grab_click_focus(app, mx, my);
        }
    }
    *prev_button_down = button_down;
}

/// Title-bar press watcher driver: hides the rail the instant a left
/// press lands on the mail window's title bar (follow's first frame
/// change would already be several frames late). Arming is
/// first-writer-wins: for a press-initiated drag the press watcher
/// owns the whole episode and clears on release once follow is done; a
/// plain click clears on release (quick clicks read as a brief
/// hide-flash — accepted). Also force-heals dead follow episodes
/// (`scavenge_orphan`) and caps held episodes at PRESS_MAX_HOLD. All
/// press decisions live in `press_step`; the loop samples inputs,
/// applies actions, and interleaves two per-tick side jobs — grip-drag
/// servicing (`service_grip_drag`) and reply-panel click-focus steal
/// (`steal_reply_click_focus`).
pub(super) fn press_watch(app: AppHandle, band: f64) {
    let mut held = false;
    let mut held_since = Instant::now();
    let mut prev_button_down = false;
    loop {
        thread::sleep(PRESS_POLL);
        let follow = hub()
            .follow_active
            .load(std::sync::atomic::Ordering::Acquire);
        let Some(PressInputs {
            detected,
            motion,
            space_hidden,
            frame,
        }) = press_inputs(&app)
        else {
            continue;
        };
        let button_down = left_mouse_down();
        let (mx, my) = mouse_position();
        let drag_active = service_grip_drag(&app, mx, my, button_down);
        // Clicks/drags on OUR rail must not arm the press-hide: the
        // rail rect is excluded in BOTH modes (side mode never overlaps
        // the band anyway; docked mode floats over it, and a user drag
        // passes the cursor across it).
        let rail_rect = RAIL_FRAME.get().and_then(|rail_frame| rail_frame(&app));
        let press_on_title_bar = press_on_mail_title_bar(
            frame.as_ref(),
            (mx, my),
            button_down,
            rail_rect,
            drag_active,
            band,
        );
        let (held_next, action) = press_step(
            held,
            held_since.elapsed(),
            PressTick {
                follow_active: follow,
                button_down,
                motion,
                owner: motion_owner(&app),
                detected,
                space_hidden,
                has_frame: frame.is_some(),
                press_on_title_bar,
            },
        );
        apply_press_action(&app, action, &mut held_since);
        steal_reply_click_focus(&app, mx, my, button_down, &mut prev_button_down);
        held = held_next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- rail-rect exclusion (press_on_mail_title_bar) ----

    #[test]
    fn rail_rect_excludes_only_its_own_area() {
        // Rail at (1728, 30) 248×52: inside → excluded (half-open
        // edges), outside (mail's actual title bar) → not.
        let r = Some((1728.0, 30.0, 248.0, 52.0));
        assert!(point_in_rect(1728.0, 30.0, r));
        assert!(point_in_rect(1975.99, 81.99, r));
        assert!(!point_in_rect(1976.0, 50.0, r));
        assert!(!point_in_rect(1700.0, 50.0, r));
        // No rect: nothing excluded.
        assert!(!point_in_rect(1728.0, 30.0, None));
    }

    // ---- scavenge_orphan (dead-follow heal) ----

    #[test]
    fn scavenge_heals_only_dead_follow_episodes() {
        use super::MotionOwner as M;
        // A dead-follow wedge: follow armed, follow thread gone,
        // button up → heal.
        assert!(scavenge_orphan(true, M::Follow, false, false));
        // Live follow still running → it owns the clear.
        assert!(!scavenge_orphan(true, M::Follow, true, false));
        // Button still held → wait for release.
        assert!(!scavenge_orphan(true, M::Follow, false, true));
        // Other owners' episodes are not ours to heal.
        assert!(!scavenge_orphan(true, M::Press, false, false));
        assert!(!scavenge_orphan(true, M::Guard, false, false));
        // Nothing armed → nothing to do.
        assert!(!scavenge_orphan(false, M::Follow, false, false));
    }

    // ---- press_should_reconcile (press-watch ownership) ----

    #[test]
    fn press_reconcile_waits_for_follow_gone_and_button_up() {
        // Plain click release: no follow, button up → reconcile.
        assert!(press_should_reconcile(false, false));
        // Follow episode running (drag): it owns the re-show → wait,
        // even after the button is up (its rest exit clears first).
        assert!(!press_should_reconcile(true, false));
        // Still holding (mid-drag or mid-press) → hidden either way.
        assert!(!press_should_reconcile(false, true));
        assert!(!press_should_reconcile(true, true));
    }

    // ---- press_step (full tick matrix, symbolic durations) ----

    use super::PressAction as PA;

    /// Baseline arming conditions: idle, detected, visible, frame, and
    /// a button-down press inside the title band.
    fn armed_step(held: bool, elapsed: Duration) -> (bool, PA) {
        press_step(
            held,
            elapsed,
            PressTick {
                follow_active: false,
                button_down: true,
                motion: false,
                owner: super::MotionOwner::None,
                detected: true,
                space_hidden: false,
                has_frame: true,
                press_on_title_bar: true,
            },
        )
    }

    #[test]
    fn press_step_arms_on_title_band_press() {
        assert_eq!(armed_step(false, Duration::ZERO), (true, PA::ArmPress));
    }

    #[test]
    fn press_step_holds_while_button_down_or_follow_active() {
        // Press-then-drag: follow owns the re-show, press defers.
        assert_eq!(armed_step(true, Duration::ZERO), (true, PA::Nop));
        // Press-and-hold without motion yet.
        assert_eq!(armed_step(true, Duration::from_secs(29)), (true, PA::Nop));
        // Button up but follow still live: keep waiting (follow's rest
        // exit clears first).
        assert_eq!(
            press_step(
                true,
                Duration::ZERO,
                PressTick {
                    follow_active: true,
                    button_down: false,
                    motion: false,
                    owner: super::MotionOwner::Follow,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: true,
                },
            ),
            (true, PA::Nop)
        );
    }

    #[test]
    fn press_step_plain_click_releases() {
        assert_eq!(
            press_step(
                true,
                Duration::from_millis(120),
                PressTick {
                    follow_active: false,
                    button_down: false,
                    motion: true,
                    owner: super::MotionOwner::Press,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (false, PA::ReleasePress)
        );
    }

    #[test]
    fn press_step_reconcile_beats_failsafe() {
        // 31s held AND releasable: release wins — the failsafe must
        // never fire when a normal exit is available (ordering row).
        assert_eq!(
            press_step(
                true,
                PRESS_MAX_HOLD + Duration::from_millis(1),
                PressTick {
                    follow_active: false,
                    button_down: false,
                    motion: true,
                    owner: super::MotionOwner::Press,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (false, PA::ReleasePress)
        );
    }

    #[test]
    fn press_step_phantom_button_failsafe() {
        // Stuck button past the cap → force-clear (symbolic elapsed —
        // no real 30s wait).
        assert_eq!(
            press_step(
                true,
                PRESS_MAX_HOLD + Duration::from_millis(1),
                PressTick {
                    follow_active: false,
                    button_down: true,
                    motion: true,
                    owner: super::MotionOwner::Press,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (false, PA::ForceReleaseFailsafe)
        );
        // Wedged follow past the cap → force-clear too.
        assert_eq!(
            press_step(
                true,
                PRESS_MAX_HOLD + Duration::from_millis(1),
                PressTick {
                    follow_active: true,
                    button_down: true,
                    motion: true,
                    owner: super::MotionOwner::Press,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (false, PA::ForceReleaseFailsafe)
        );
        // Exactly at the cap is NOT over it (strictly greater).
        assert_eq!(
            press_step(
                true,
                PRESS_MAX_HOLD,
                PressTick {
                    follow_active: false,
                    button_down: true,
                    motion: true,
                    owner: super::MotionOwner::Press,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (true, PA::Nop)
        );
    }

    #[test]
    fn press_step_scavenges_only_dead_follow() {
        use super::MotionOwner as M;
        // Dead follow (owner=Follow, no live follow, button up) → heal.
        assert_eq!(
            press_step(
                false,
                Duration::ZERO,
                PressTick {
                    follow_active: false,
                    button_down: false,
                    motion: true,
                    owner: M::Follow,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: false,
                },
            ),
            (false, PA::Scavenge)
        );
        // Live follow / held button / other owners → not ours to touch.
        for (follow, down, owner) in [
            (true, false, M::Follow),
            (false, true, M::Follow),
            (false, false, M::Press),
            (false, false, M::Guard),
            (false, false, M::None),
        ] {
            assert_eq!(
                press_step(
                    false,
                    Duration::ZERO,
                    PressTick {
                        follow_active: follow,
                        button_down: down,
                        motion: true,
                        owner,
                        detected: true,
                        space_hidden: false,
                        has_frame: true,
                        press_on_title_bar: false,
                    },
                ),
                (false, PA::Nop),
                "follow={follow} down={down} owner={owner:?}"
            );
        }
    }

    #[test]
    fn press_step_motion_blocks_arming() {
        // Motion held by someone else, but the cursor just pressed
        // into the title band: scavenge-or-nop, never a second arm.
        assert_eq!(
            press_step(
                false,
                Duration::ZERO,
                PressTick {
                    follow_active: true,
                    button_down: true,
                    motion: true,
                    owner: super::MotionOwner::Follow,
                    detected: true,
                    space_hidden: false,
                    has_frame: true,
                    press_on_title_bar: true,
                },
            ),
            (false, PA::Nop)
        );
    }

    #[test]
    fn press_step_arming_requires_full_preconditions() {
        for (detected, space_hidden, has_frame, in_band) in [
            (false, false, true, true),
            (true, true, true, true),
            (true, false, false, true),
            (true, false, true, false),
            (false, true, false, false),
        ] {
            assert_eq!(
                press_step(
                    false,
                    Duration::ZERO,
                    PressTick {
                        follow_active: false,
                        button_down: true,
                        motion: false,
                        owner: super::MotionOwner::None,
                        detected,
                        space_hidden,
                        has_frame,
                        press_on_title_bar: in_band,
                    },
                ),
                (false, PA::Nop),
                "detected={detected} hidden={space_hidden} frame={has_frame} band={in_band}"
            );
        }
    }
}
