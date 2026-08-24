//! The visibility decision core: the pure gate/action folds over live
//! detect status, the main-thread reconcile that applies them, and the
//! detect-feed DTO the listener parses.

use serde::Deserialize;
use tauri::Manager;

use crate::detect;
use crate::ui::fade::{fading_out, hide_overlay, show_overlay};

use super::placement::position_overlay;
use super::OverlayState;

/// Visibility intent, derived from the two live inputs.
fn shown(enabled: bool, detected: bool) -> bool {
    enabled && detected
}

/// Pure visibility gate from live detect status: the overlay shows only
/// while a mail client is detected, its window is at rest, and its
/// space is the active one.
fn gate(detected: bool, motion_active: bool, space_hidden: bool) -> bool {
    detected && !motion_active && !space_hidden
}

/// Pure fold of the live detect snapshot into the gate's `detected`
/// input: the gate must hold AND a placement must exist; a missing
/// detect server reads as not-detected.
fn detected_with_placement(status: Option<&detect::DetectStatus>, placed: bool) -> bool {
    status
        .map(|s| gate(s.detected, s.motion_active, s.space_hidden) && placed)
        .unwrap_or(false)
}

/// The overlay window's current visibility — false when the window
/// is missing or its state errors. Also fade's hide guard.
pub(crate) fn overlay_visible(app: &tauri::AppHandle) -> bool {
    app.get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

// Pure reconcile decision. (true, true) is not always a no-op: a
// window mid-fade-OUT is still is_visible, and letting the fade
// finish would strand it hidden.
#[derive(PartialEq, Eq, Debug)]
enum VisAction {
    Show,
    Hide,
    None,
}

fn vis_action(show_wanted: bool, visible: bool, fade_out_in_flight: bool) -> VisAction {
    match (show_wanted, visible) {
        (true, false) => VisAction::Show,
        (true, true) => {
            if fade_out_in_flight {
                VisAction::Show
            } else {
                VisAction::None
            }
        }
        (false, true) => VisAction::Hide,
        (false, false) => VisAction::None,
    }
}

// pub(crate): reply's open/close re-run it so the rail re-anchors for
// the pair (or back to rail-only) immediately, not on the next detect
// event.
pub(crate) fn reconcile_visibility(app: &tauri::AppHandle) {
    let cb_app = app.clone();
    // Non-blocking enqueue: safe from the detect worker (inside the
    // emit chain) and from the main thread (menu handler).
    let _ = app.run_on_main_thread(move || {
        let enabled = cb_app
            .try_state::<OverlayState>()
            .and_then(|s| s.inner.lock().ok().map(|i| i.enabled));
        let Some(enabled) = enabled else {
            return;
        };
        let margin = crate::ui::geometry::MARGIN;
        let status = cb_app
            .try_state::<detect::DetectServer>()
            .map(|s| detect::detect_status(s));
        // Pair-aware anchoring: with the reply panel wanted, the side
        // must fit rail+panel as a unit (see rail_anchor).
        let pair_extra = crate::ui::reply::pair_extra(&cb_app);
        // Re-anchor on every frame-bearing event, ordered before the
        // show below so the window can't flash at a stale spot. Always
        // places: side anchor or docked-out — `None` (no geometry at
        // all) gates visibility.
        let docked = status
            .as_ref()
            .and_then(|s| s.frame.as_ref())
            .and_then(|frame| position_overlay(&cb_app, frame, margin, pair_extra));
        // Visibility gate (see `gate`): detected, at rest, space
        // active — plus placement existing above.
        let detected = detected_with_placement(status.as_ref(), docked.is_some());
        // A mid-fade-out window is "dying", not "shown" (see
        // vis_action).
        let fade_out_in_flight = fading_out();
        match vis_action(
            shown(enabled, detected),
            overlay_visible(&cb_app),
            fade_out_in_flight,
        ) {
            VisAction::Show => show_overlay(&cb_app, "mail frontmost, rail anchored"),
            VisAction::Hide => hide_overlay(&cb_app, "disabled, no mail frontmost, or moving"),
            VisAction::None => {}
        }
        // Attachment sync: the reply panel follows the rail (pair
        // model). Docked mode changes the panel's rules: position below
        // the mini-rail, park on focus loss (never sink behind mail).
        crate::ui::reply::sync_with_rail(&cb_app, shown(enabled, detected), docked == Some(true));
    });
}

/// Minimal detect-status payload: only the field the listener must
/// forward. Everything else (frame, motion, detection) is re-read live
/// in the reconcile, so forwarding it would invite staleness.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DetectFeed {
    /// Drives the dynamic canJoinAllSpaces toggle. Defaulted: a
    /// payload without it reads as "not fullscreen" (safe no-op).
    #[serde(default)]
    pub(super) target_fullscreen: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- vis_action (reconcile decision incl. mid-hide reversal) ----

    #[test]
    fn vis_action_shows_hidden_window_when_gate_open() {
        assert_eq!(vis_action(true, false, false), VisAction::Show);
        // Fade state irrelevant when the window is outright hidden.
        assert_eq!(vis_action(true, false, true), VisAction::Show);
    }

    #[test]
    fn vis_action_hides_visible_window_when_gate_closed() {
        assert_eq!(vis_action(false, true, false), VisAction::Hide);
    }

    #[test]
    fn vis_action_noops_on_stable_states() {
        // Stably shown: gate open, visible, nothing fading out.
        assert_eq!(vis_action(true, true, false), VisAction::None);
        // Stably hidden: gate closed, window hidden.
        assert_eq!(vis_action(false, false, true), VisAction::None);
    }

    #[test]
    fn vis_action_reverses_a_mid_hide_fade() {
        // Gate re-opened by a fast release while the 120ms fade-out
        // still had the window is_visible — (true, true) must SHOW
        // (reverse), not no-op.
        assert_eq!(vis_action(true, true, true), VisAction::Show);
    }

    // ---- visibility gate ----

    #[test]
    fn gate_requires_detected_at_rest_on_active_space() {
        assert!(gate(true, false, false));
    }

    #[test]
    fn gate_blocks_on_motion_or_space_hidden_or_undetected() {
        assert!(!gate(false, false, false));
        assert!(!gate(true, true, false));
        assert!(!gate(true, false, true));
        assert!(!gate(true, true, true));
    }

    // ---- DetectFeed DTO ----

    #[test]
    fn feed_parses_target_fullscreen_and_ignores_the_rest() {
        // The payload is the full DetectStatus; the listener needs only
        // the space-membership driver, and every other field must be
        // ignored (frame included — anchoring re-reads it live on the
        // main thread).
        let feed: DetectFeed = serde_json::from_str(
            r#"{"phase":"watching","detected":true,"motionActive":false,"targetFullscreen":true,"frame":{"x":10,"y":20,"width":30,"height":40}}"#,
        )
        .expect("full payload must parse");
        assert!(feed.target_fullscreen);
    }

    #[test]
    fn feed_defaults_target_fullscreen_false_when_absent() {
        let feed: DetectFeed = serde_json::from_str(r#"{"detected":false,"phase":"watching"}"#)
            .expect("payload without targetFullscreen must parse");
        assert!(!feed.target_fullscreen);
    }
}
