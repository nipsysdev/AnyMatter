use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use core_foundation::base::CFType;
use tauri::AppHandle;

use super::follow::follow;
use super::{floor_wait, hub, Cmd, ReEval, SendElement};
use crate::detect::observer::{self, FrameOutcome};
use crate::detect::ApplyOutcome;

// ---- eval steering: pure decision + impure dispatch ----

/// What the push observer should do after one evaluation folded into the
/// detector state.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Keep the current attach (or the absence of one).
    None,
    /// (Re-)attach to the freshly evaluated app/window.
    Retarget,
    /// Detach — the attached app is no longer worth watching.
    Clear,
}

/// Pure steering table. Inputs: the `apply_evaluation` outcome, whether
/// the evaluation produced an owned window element, whether the evaluated
/// pid differs from the attached one, whether the evaluation was spawned
/// by a focus pick, whether the evaluation's gen is ahead of the attached
/// ctx's gen (the state advanced past the attach — e.g. a same-app
/// re-activation bumped the generation without changing the pid), and
/// whether the app is an email-client candidate.
fn eval_decision(
    outcome: ApplyOutcome,
    has_element: bool,
    pid_changed: bool,
    focus_pick: bool,
    gen_ahead: bool,
    candidate: bool,
) -> Decision {
    match outcome {
        // The target quit/crashed (dead pid): stop its event stream.
        ApplyOutcome::ClearedAfterFailures => Decision::Clear,
        // Superseded or trust-demoted: the next successful evaluation
        // steers; acting here would race the writer that won.
        ApplyOutcome::Stale | ApplyOutcome::DemotedTrust => Decision::None,
        // Frontmost moved to a non-candidate: the old app's events are
        // pure waste from here on. Takes precedence over retargeting.
        ApplyOutcome::Updated if !candidate => Decision::Clear,
        // A usable window element plus a new target app, a focus-picked
        // new window within it, or a generation refresh (the attach's ctx
        // gen fell behind the state gen — re-attach with the fresh gen so
        // push evaluations stop being discarded as stale).
        ApplyOutcome::Updated | ApplyOutcome::NoChange
            if has_element && (pid_changed || focus_pick || gen_ahead) =>
        {
            Decision::Retarget
        }
        // Steady state (NoChange, same pid, same window, current gen):
        // re-attaching per event would churn the runloop for nothing.
        _ => Decision::None,
    }
}

/// Called from `observer::evaluate` AFTER the state lock: folds one
/// evaluation's outcome into the push-observer attach state. `identity`
/// is (bundle_id, app_name) of the evaluated app, carried into the
/// Retarget command so push re-evaluations classify correctly. Never
/// touches detector state and never blocks (two channel sends at most),
/// so it cannot deadlock or extend the detector's critical section.
pub(in crate::detect) fn handle_eval_outcome(
    pid: i32,
    gen: u64,
    outcome: ApplyOutcome,
    element: Option<CFType>,
    candidate: bool,
    focus_pick: bool,
    identity: (&Option<String>, &Option<String>),
) {
    let attached = hub().last_attach_pid.load(Ordering::Acquire);
    let gen_ahead = gen > hub().attached_gen.load(Ordering::Acquire);
    let decision = eval_decision(
        outcome,
        element.is_some(),
        pid != attached,
        focus_pick,
        gen_ahead,
        candidate,
    );
    if matches!(decision, Decision::None) {
        return;
    }
    let Some(cmd_tx) = hub().cmd_tx.lock().unwrap().clone() else {
        return; // observer never started (or is shutting down) — watchdog covers
    };
    match decision {
        Decision::Retarget => {
            if let Some(element) = element {
                let _ = cmd_tx.send(Cmd::Retarget {
                    pid,
                    gen,
                    window: SendElement(element),
                    bundle_id: identity.0.clone(),
                    app_name: identity.1.clone(),
                });
            }
        }
        Decision::Clear => {
            let _ = cmd_tx.send(Cmd::Clear);
        }
        Decision::None => {}
    }
}

// ---- eval worker ----

/// Consumes coalesced re-evaluation requests. Full evaluations (focus
/// picks, minimize/destroy semantics, watchdog path) keep the 16ms
/// start-to-start floor; Change requests (move/resize) ARM follow mode
/// instead — the drag fast path below. Runs for the process lifetime.
pub(super) fn eval_worker(app: AppHandle, eval_rx: mpsc::Receiver<ReEval>) {
    let mut last_start: Option<Instant> = None;
    while let Ok(req) = eval_rx.recv() {
        // Latest-wins drain: a notification storm (window drag) collapses
        // to its newest request — only the final state matters. A
        // FocusPick anywhere in the batch beats the newest Change: it
        // carries window-identity semantics (new window focused) that a
        // frame poll cannot recover — arming follow on the OLD attached
        // element while discarding the pick would silently degrade the
        // new window's tracking to the watchdog.
        let mut req = req;
        while let Ok(next) = eval_rx.try_recv() {
            if !matches!(req, ReEval::FocusPick { .. }) {
                req = next;
            }
        }
        let focus_pick = matches!(req, ReEval::FocusPick { .. });
        let (pid, gen) = match req {
            ReEval::Change { pid, gen } | ReEval::FocusPick { pid, gen } => (pid, gen),
        };
        // Identity of the ATTACHED app, written at retarget: push events
        // carry no bundle/name of their own. Note this read can pair an
        // old request's pid with a NEW attach's identity (retarget raced
        // the dispatch) — benign ONLY because the verbatim gen then
        // stale-discards the request inside apply_evaluation; the gen
        // gate is the correctness backstop for this pairing, by design.
        let (bundle_id, app_name) = hub().last_identity.lock().unwrap().clone();
        if !focus_pick {
            // Move/resize: enter follow mode rather than one full eval —
            // one full pipeline run answers ONE notification, and the
            // AX server coalesces AXMoved to roughly 10-15Hz (macOS
            // documents no rate; treat the number as app- and
            // version-variable), which reads as visible lag at drag
            // speed.
            follow(&app, &eval_rx, pid, gen, bundle_id, app_name);
            last_start = None;
            continue;
        }
        if let Some(t0) = last_start {
            let wait = floor_wait(t0);
            if !wait.is_zero() {
                thread::sleep(wait);
            }
        }
        last_start = Some(Instant::now());
        // The request's gen rides VERBATIM — no clamping to the live
        // detector gen. The write-time guard inside apply_evaluation is
        // the single serialization point: clamping here (read-then-write,
        // not atomic) would let a request queued before an app switch
        // pass the guard with the NEW gen and resurrect the OLD app's
        // detection under the wrong frontmost app. The cost of verbatim
        // gens — a same-app re-activation (popover close re-fires
        // didActivate) bumping the gen without changing the pid — is
        // paid in stale-discarded push evals for at most one evaluation:
        // the re-activation's own evaluation sees gen-ahead and the
        // gen-refresh retarget re-attaches with the fresh gen (see
        // eval_decision).
        observer::evaluate(app.clone(), pid, bundle_id, app_name, gen, focus_pick);
    }
}

/// Follow mode disarms after this many consecutive unchanged polls
/// (~160ms): the drag has ended, the stream is idle again, and polling
/// stops (zero idle cost — the loop only runs while armed).
const FOLLOW_STABLE_POLLS: u32 = 20;

/// Pure stability counter for the follow loop: `Some(next_count)` keeps
/// polling, `None` means the unchanged-streak reached the exit limit.
/// The caller resets to 0 on every Updated (one frame of motion
/// restarts the exit timer); Skipped leaves the count alone (the caller
/// exits to a full evaluation anyway).
pub(super) fn stable_next(outcome: FrameOutcome, stable: u32) -> Option<u32> {
    match outcome {
        FrameOutcome::Updated => Some(0),
        FrameOutcome::NoChange => {
            let next = stable + 1;
            (next < FOLLOW_STABLE_POLLS).then_some(next)
        }
        FrameOutcome::Skipped => Some(stable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- latest-wins drain ----

    #[test]
    fn drain_keeps_only_the_latest_request() {
        let (tx, rx) = mpsc::channel();
        for pid in 1..=5 {
            tx.send(ReEval::Change { pid, gen: 0 }).unwrap();
        }
        // Same shape as the eval worker: one blocking recv, then a
        // try_recv drain keeping the last.
        let mut req = rx.recv().unwrap();
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        assert_eq!(req, ReEval::Change { pid: 5, gen: 0 });
    }

    #[test]
    fn drain_collapses_mixed_kinds_to_the_latest() {
        let (tx, rx) = mpsc::channel();
        tx.send(ReEval::Change { pid: 9, gen: 1 }).unwrap();
        tx.send(ReEval::FocusPick { pid: 9, gen: 2 }).unwrap();
        let mut req = rx.recv().unwrap();
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        assert_eq!(req, ReEval::FocusPick { pid: 9, gen: 2 });
    }

    // ---- eval_decision table ----

    #[test]
    fn decision_cleared_after_failures_clears() {
        assert_eq!(
            eval_decision(
                ApplyOutcome::ClearedAfterFailures,
                true,
                false,
                false,
                false,
                true
            ),
            Decision::Clear
        );
    }

    #[test]
    fn decision_stale_and_demoted_trust_are_ignored() {
        // Maximal other-inputs: stale/trust outcomes win regardless.
        assert_eq!(
            eval_decision(ApplyOutcome::Stale, true, true, true, true, true),
            Decision::None
        );
        assert_eq!(
            eval_decision(ApplyOutcome::DemotedTrust, true, true, true, true, true),
            Decision::None
        );
    }

    #[test]
    fn decision_updated_non_candidate_clears() {
        // Switched to Finder while a mail observer is attached: the old
        // app's event stream is pure waste — even when a gen refresh
        // would otherwise retarget.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, true, false, true, false),
            Decision::Clear
        );
    }

    #[test]
    fn decision_updated_with_element_and_new_pid_retargets() {
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, true, false, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_focus_pick_retargets_even_for_same_pid() {
        // A focus pick selected a new window in the SAME app: the
        // observer must follow the new window element.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, false, true, false, true),
            Decision::Retarget
        );
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, true, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_gen_ahead_retargets_for_same_pid() {
        // The gen-refresh trigger: a same-app re-activation (e.g. popover
        // close) bumped the state gen past the attached ctx's gen —
        // without this, every push evaluation would be discarded as
        // stale forever. Re-attach with the fresh gen.
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, false, true, true),
            Decision::Retarget
        );
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, true, false, false, true, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_steady_state_same_pid_does_not_retarget() {
        // THE no-churn invariant: NoChange + same pid + not a focus pick
        // + current gen must not re-attach, no matter what else is true.
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, false, false, false, true),
            Decision::None
        );
    }

    #[test]
    fn decision_nochange_with_element_and_new_pid_retargets() {
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, true, true, false, false, true),
            Decision::Retarget
        );
    }

    #[test]
    fn decision_without_element_never_retargets() {
        // e.g. the AXWindows[0] borrowed path: nothing safe to attach to.
        assert_eq!(
            eval_decision(ApplyOutcome::Updated, false, true, true, true, true),
            Decision::None
        );
        assert_eq!(
            eval_decision(ApplyOutcome::NoChange, false, false, false, false, true),
            Decision::None
        );
    }

    // ---- stable_next (follow stability counter) ----

    #[test]
    fn stable_next_updated_resets_the_counter() {
        assert_eq!(stable_next(FrameOutcome::Updated, 0), Some(0));
        assert_eq!(
            stable_next(FrameOutcome::Updated, FOLLOW_STABLE_POLLS - 1),
            Some(0)
        );
    }

    #[test]
    fn stable_next_nochange_counts_up_to_the_limit_then_exits() {
        assert_eq!(stable_next(FrameOutcome::NoChange, 0), Some(1));
        assert_eq!(
            stable_next(FrameOutcome::NoChange, FOLLOW_STABLE_POLLS - 2),
            Some(FOLLOW_STABLE_POLLS - 1)
        );
        // The poll that reaches the limit returns None: exit.
        assert_eq!(
            stable_next(FrameOutcome::NoChange, FOLLOW_STABLE_POLLS - 1),
            None
        );
    }

    #[test]
    fn stable_next_skipped_leaves_the_counter_alone() {
        // Caller exits to a full evaluation on Skipped regardless.
        assert_eq!(stable_next(FrameOutcome::Skipped, 5), Some(5));
    }
}
