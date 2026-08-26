//! Reply panel: the text-bearing surface opened from a rail slot
//! toggle. Text NEVER lives in the rail window — the system
//! IME/candidate window layers behind high-level windows — so this
//! panel is a normal-level (0), focus-taking window.
//!
//! PAIR MODEL: rail + panel place as ONE unit. The RAIL's anchor owns
//! the side decision (overlay.rs rail_anchor takes `pair_extra` =
//! GAP+PANEL_W while the panel is wanted): the chosen side must fit
//! the pair, so when the near side runs out both FLIP to the other
//! side of the mail window together (rail adjacent to the window,
//! panel beyond it), and when neither side fits the pair they hide
//! TOGETHER (no room for the panel means no room for the rail). The
//! panel never computes its own side — it sits beside wherever the
//! rail landed, same slot-centered height.
//!
//! Dismissal is TOGGLES-ONLY: no ESC, no close button, no click-away
//! blur — an unfocused WKWebView panel swallows the first
//! click/keystroke, making those paths unreliable. The rail slot
//! re-click is the close path; close() still funnels everything
//! through the wanted-flag + reply://state emit so the rail toggle and
//! the panel can never disagree.

mod panel;
mod window;

pub(crate) use panel::{pair_extra, ReplyState, REPLY_SLOT};
pub(crate) use window::{
    apply_window_treatment, handle_window_event, maybe_grab_click_focus, on_app_activation,
    on_rail_moved, open_from_rail, sync_with_rail,
};
