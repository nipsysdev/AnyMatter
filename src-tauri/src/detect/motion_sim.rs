//! MotionSim — deterministic ownership interleaving simulator (story
//! #36 item 2). Test-only (declared `#[cfg(test)]` in detect/mod.rs).
//!
//! Models the three motion writers — press_watch (via the real
//! `press_step`), follow, and the minimize guard — all mutating
//! (motion, owner) exclusively through the real `motion_transition`,
//! under a fake clock that fires the 30s caps and a script of
//! environment/writer events including the dropped-exit fault that
//! wedged the rail on 2026-08-21.
//!
//! Invariants after every event, and termination (button up, follow
//! gone, caps elapsed ⇒ motion reaches false) at every script end:
//! static table tests prove each writer's step in isolation; this
//! module proves the interleavings — the sequences green tests missed.

use super::window_observer::{press_step, PressAction};
use super::{motion_transition, MotionOwner};
use std::time::Duration;

/// Both 30s caps (PRESS_MAX_HOLD, FOLLOW_MAX_EPISODE) share this bound.
const MAX_EPISODE: Duration = Duration::from_secs(30);

/// One scripted event. `Secs` advances the fake clock (firing follow's
/// cap when due); the rest are writer/environment actions.
#[derive(Clone, Copy, Debug)]
enum Ev {
    Secs(u64),
    ButtonDown,
    ButtonUp,
    /// One press_watch tick; `in_band` is the sampled cursor_in_band.
    PressPoll {
        in_band: bool,
    },
    /// Follow armed on a confirmed frame change (drag/resize start):
    /// mirrors prod's `armed=true` — set regardless of whether the arm
    /// transition was declined by first-writer-wins.
    FollowArm,
    /// Follow episode running WITHOUT a confirmed frame change (e.g. a
    /// title flip during a click-hold): follow_active without arming.
    FollowPark,
    /// Follow exited cleanly (rest/skipped/focus/frame-err/minimized).
    FollowExit,
    /// FAULT: follow's episode ended WITHOUT clearing motion — the
    /// 2026-08-21 wedge (lost exit, dead thread, dropped path).
    FollowExitDropped,
    /// Minimize guard: sustained CG-bounds departure → hide.
    GuardDepart,
    /// Minimize guard: bounds back at rest → show.
    GuardRest,
}

struct Sim {
    motion: bool,
    owner: MotionOwner,
    now: Duration,
    button_down: bool,
    /// follow_active mirrors Hub's RAII flag: true for follow's whole
    /// episode span (arm through exit).
    follow_active: bool,
    follow_since: Duration,
    /// Follow TRIED to arm (real code sets `armed` before the
    /// transition, regardless of first-writer-wins declines) — the
    /// 30s failsafe forces only when true.
    follow_armed: bool,
    press_held: bool,
    press_since: Duration,
}

impl Sim {
    fn new() -> Self {
        Self {
            motion: false,
            owner: MotionOwner::None,
            now: Duration::ZERO,
            button_down: false,
            follow_active: false,
            follow_since: Duration::ZERO,
            follow_armed: false,
            press_held: false,
            press_since: Duration::ZERO,
        }
    }

    /// The ONLY writer of (motion, owner) — exactly like production,
    /// where set_motion_owned wraps this for every caller.
    fn transition(&mut self, on: bool, caller: MotionOwner, force: bool) {
        if let Some((m, o)) = motion_transition(self.motion, self.owner, on, caller, force) {
            self.motion = m;
            self.owner = o;
        }
    }

    /// motion ⇔ an owner is set: arming stamps the caller, every clear
    /// path returns (false, None), so one is true iff the other is.
    fn check_invariants(&self) {
        assert_eq!(
            self.motion,
            self.owner != MotionOwner::None,
            "motion must be owned: motion={} owner={:?} at t={:?}",
            self.motion,
            self.owner,
            self.now
        );
    }

    /// One press_watch driver tick, mirroring press_watch exactly:
    /// sample, decide in press_step, apply via transition.
    fn press_tick(&mut self, in_band: bool) {
        let held_elapsed = if self.press_held {
            self.now - self.press_since
        } else {
            Duration::ZERO
        };
        let (held_next, action) = press_step(
            self.press_held,
            held_elapsed,
            self.follow_active,
            self.button_down,
            self.motion,
            self.owner,
            // The regime where arming is possible; the gate matrix for
            // these is press_step's own table tests.
            true,  // detected
            false, // space_hidden
            true,  // has_frame
            in_band,
        );
        match action {
            PressAction::ArmPress => {
                self.press_since = self.now;
                self.transition(true, MotionOwner::Press, false);
            }
            PressAction::ReleasePress => self.transition(false, MotionOwner::Press, false),
            PressAction::ForceReleaseFailsafe => self.transition(false, MotionOwner::Press, true),
            PressAction::Scavenge => self.transition(false, MotionOwner::Press, true),
            PressAction::Nop => {}
        }
        self.press_held = held_next;
    }

    fn follow_arm(&mut self) {
        self.follow_active = true;
        self.follow_since = self.now;
        self.follow_armed = true; // set before the arm attempt, as in prod
        self.transition(true, MotionOwner::Follow, false);
    }

    fn follow_exit(&mut self, force: bool) {
        self.follow_active = false;
        self.transition(false, MotionOwner::Follow, force);
    }

    fn follow_park(&mut self) {
        self.follow_active = true;
        self.follow_since = self.now;
    }

    fn ev(&mut self, ev: Ev) {
        match ev {
            Ev::Secs(s) => {
                self.now += Duration::from_secs(s);
                // Follow's per-poll cap: an episode past 30s force-exits
                // — but only force-CLEARS when follow was the armer.
                if self.follow_active && self.now - self.follow_since > MAX_EPISODE {
                    self.follow_exit(self.follow_armed);
                }
            }
            Ev::ButtonDown => self.button_down = true,
            Ev::ButtonUp => self.button_down = false,
            Ev::PressPoll { in_band } => self.press_tick(in_band),
            Ev::FollowArm => self.follow_arm(),
            Ev::FollowPark => self.follow_park(),
            Ev::FollowExit => self.follow_exit(false),
            Ev::FollowExitDropped => self.follow_active = false,
            Ev::GuardDepart => self.transition(true, MotionOwner::Guard, false),
            Ev::GuardRest => self.transition(false, MotionOwner::Guard, false),
        }
        self.check_invariants();
    }

    /// TERMINATION (the story's formal wedge check): with the button
    /// up, follow gone, and the caps elapsed, press polls must drive
    /// motion to false. Guard episodes normalize first — the guard's
    /// rest-clear is a bounds-rest POLL, not a notification, so it
    /// fires by construction here (its residual wedge risk is the
    /// documented wrong-CG-pick case in minimize_guard, not modeled).
    fn assert_quiesces(&mut self) {
        self.button_down = false;
        self.now += MAX_EPISODE + Duration::from_secs(5);
        if self.follow_active && self.now - self.follow_since > MAX_EPISODE {
            self.follow_exit(self.follow_armed);
        }
        if self.owner == MotionOwner::Guard {
            self.transition(false, MotionOwner::Guard, false);
        }
        for _ in 0..3 {
            if !self.motion {
                break;
            }
            self.press_tick(false);
        }
        assert!(
            !self.motion,
            "motion wedged on: owner={:?} button={} follow_active={} at t={:?}",
            self.owner, self.button_down, self.follow_active, self.now
        );
        self.check_invariants();
    }
}

// ---- targeted sequences (readable by name) ----

#[test]
fn sim_dropped_follow_exit_is_scavenged() {
    // The 2026-08-21 wedge, formalized: follow armed, its exit DROPPED
    // — motion stays armed with a dead owner until a press poll
    // scavenges it.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::FollowArm);
    s.ev(Ev::ButtonUp); // follow still live: rest exit owns the clear
    assert!(s.motion);
    s.ev(Ev::FollowExitDropped); // the fault: no clear happens
    assert!(s.motion, "dropped exit must wedge (nothing ran yet)");
    assert_eq!(s.owner, MotionOwner::Follow);
    s.ev(Ev::PressPoll { in_band: false }); // scavenge heals
    assert!(!s.motion);
    s.assert_quiesces();
}

#[test]
fn sim_press_defers_to_live_follow_then_reconciles() {
    // Press-then-drag: Press owns the episode; follow's clean exit is
    // DECLINED (not its owner); press reconciles once follow is gone
    // AND the button is up — the exact sequencing static tables can't
    // express.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::PressPoll { in_band: true });
    assert_eq!(s.owner, MotionOwner::Press);
    s.ev(Ev::FollowArm);
    assert_eq!(s.owner, MotionOwner::Press, "first writer wins");
    s.ev(Ev::ButtonUp);
    s.ev(Ev::FollowExit); // owner-checked: declined
    assert!(s.motion, "follow's exit must not clear a Press episode");
    assert_eq!(s.owner, MotionOwner::Press);
    s.ev(Ev::PressPoll { in_band: false }); // reconcile
    assert!(!s.motion);
    s.assert_quiesces();
}

#[test]
fn sim_phantom_button_hits_press_cap() {
    // Button stuck down past 30s: the failsafe force-clears even with
    // the button still held — nothing else heals a phantom press.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::PressPoll { in_band: true });
    assert!(s.motion);
    s.ev(Ev::Secs(31));
    s.ev(Ev::PressPoll { in_band: true }); // held, past cap
    assert!(!s.motion, "press cap must force-clear a phantom button");
    assert!(s.button_down);
    s.assert_quiesces();
}

#[test]
fn sim_follow_cap_force_depends_on_armed() {
    // Armed follow past 30s: force-clear (wedged frame stream).
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::FollowArm);
    s.ev(Ev::Secs(31));
    assert!(!s.motion, "follow cap must force-clear its own episode");
    // Press owns, follow ARMED (drag confirmed but declined — armed is
    // set on the frame change, not on transition success): past 30s
    // the failsafe force-clears BOTH episodes — correct, the rail has
    // been hidden half a minute by something wedged.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::PressPoll { in_band: true });
    s.ev(Ev::FollowArm);
    s.ev(Ev::Secs(31));
    assert!(
        !s.motion,
        "armed follow's cap force-clears even a Press owner"
    );
    s.assert_quiesces();
    // Press owns, follow UNARMED (parked: no confirmed frame change —
    // the prod comment's "a Press episode survives" case): the cap is
    // owner-checked and declines.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::PressPoll { in_band: true });
    s.ev(Ev::FollowPark);
    s.ev(Ev::Secs(31));
    assert!(
        s.motion,
        "unarmed follow's cap must not clear a Press episode"
    );
    assert_eq!(s.owner, MotionOwner::Press);
    s.ev(Ev::ButtonUp);
    s.ev(Ev::PressPoll { in_band: false });
    assert!(!s.motion);
    s.assert_quiesces();
}

#[test]
fn sim_guard_interleaves_without_stealing() {
    // Guard hides on minimize departure and restores at bounds rest;
    // it cannot steal a live Press/Follow episode (owner-checked) and
    // its hide cannot be armed over an existing episode.
    let mut s = Sim::new();
    s.ev(Ev::GuardDepart);
    assert_eq!(s.owner, MotionOwner::Guard);
    s.ev(Ev::GuardRest);
    assert!(!s.motion);
    // Guard hide during a press episode: arm declined.
    s.ev(Ev::ButtonDown);
    s.ev(Ev::PressPoll { in_band: true });
    s.ev(Ev::GuardDepart);
    assert_eq!(s.owner, MotionOwner::Press);
    // Guard rest while Press owns: clear declined.
    s.ev(Ev::GuardRest);
    assert!(s.motion);
    s.ev(Ev::ButtonUp);
    s.ev(Ev::PressPoll { in_band: false });
    assert!(!s.motion);
    s.assert_quiesces();
}

#[test]
fn sim_button_hold_over_follow_exit_waits_for_release() {
    // Drag with the button still down at follow's rest exit: follow's
    // rest exit is gated on show_at_rest (button up) in prod, so the
    // sim models the realistic order — exit only after ButtonUp. What
    // must hold either way: motion never clears while a Press episode
    // is held with the button down.
    let mut s = Sim::new();
    s.ev(Ev::ButtonDown);
    s.ev(Ev::FollowArm);
    s.ev(Ev::Secs(1));
    s.ev(Ev::FollowExitDropped); // wedge with button held
    s.ev(Ev::PressPoll { in_band: false }); // scavenge waits: button down
    assert!(s.motion, "scavenge must wait for the button");
    s.ev(Ev::ButtonUp);
    s.ev(Ev::PressPoll { in_band: false });
    assert!(!s.motion);
    s.assert_quiesces();
}

// ---- deterministic enumeration (randomized seeds: Tier-2 proptest batch) ----

#[test]
fn sim_enumerated_sequences_hold_invariants_and_quiesce() {
    // All length-4 sequences over the event alphabet (both short and
    // cap-firing clock advances): invariants after every event,
    // termination at every end. 12^4 = 20_736 runs.
    const EVENTS: [Ev; 12] = [
        Ev::Secs(1),
        Ev::Secs(45),
        Ev::ButtonDown,
        Ev::ButtonUp,
        Ev::PressPoll { in_band: true },
        Ev::PressPoll { in_band: false },
        Ev::FollowArm,
        Ev::FollowPark,
        Ev::FollowExit,
        Ev::FollowExitDropped,
        Ev::GuardDepart,
        Ev::GuardRest,
    ];
    const DEPTH: usize = 4;
    let total = EVENTS.len().pow(DEPTH as u32);
    for mut digits in 0..total {
        let mut sim = Sim::new();
        for _ in 0..DEPTH {
            sim.ev(EVENTS[digits % EVENTS.len()]);
            digits /= EVENTS.len();
        }
        sim.assert_quiesces();
    }
}
