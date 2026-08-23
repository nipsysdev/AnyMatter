//! Window-ops side of the reply panel: the impure application of
//! `super::panel`'s decisions — show/hide/position, NSWindow level
//! choreography, focus, and following the rail.

use tauri::{Emitter, Manager};

use super::panel::{docked_panel_anchor, pair_anchor, panel_sync, PanelSync, ReplyState};
use crate::detect::Frame;
use crate::ui::geometry::{
    containing_display, point_in_rect, DisplayBounds, DOCKED_HEIGHT, DOCKED_WIDTH, PANEL_H,
    PANEL_W, RAIL_HEIGHT, RAIL_WIDTH, SLOT_Y,
};
use crate::ui::overlay::display_bounds;

/// Event to the rail window: the panel's open state changed
/// (slot toggle must follow). Payload: { open, slot }.
fn emit_state(app: &tauri::AppHandle, open: bool, slot: u8) {
    #[derive(Clone, serde::Serialize)]
    struct Payload {
        open: bool,
        slot: u8,
    }
    let _ = app.emit_to("overlay", "reply://state", Payload { open, slot });
}

/// Is the rail docked out (no side room)? Read from the overlay
/// state written by its reconcile. Only the DOCKED rail places the
/// panel over the mail window — a side-mode slide keeps the pair
/// beside the window by construction (pair_anchor extends away from
/// it), so user_slide must NOT count (it would float the panel with
/// no geometric reason).
fn is_docked(app: &tauri::AppHandle) -> bool {
    app.try_state::<crate::ui::overlay::OverlayState>()
        .and_then(|s| s.inner.lock().ok().map(|i| i.docked))
        .unwrap_or(false)
}

/// Make AnyMatter the ACTIVE app. The docked panel sits over the mail
/// window, and a layer-0 window of an inactive app composites BELOW
/// the active app's windows — activation is the only way the panel
/// renders above Mail there (the popover's launcher pattern). Main
/// thread only; deprecated API, still the reliable pre-Scene-phase way.
fn activate_app(app: &tauri::AppHandle) {
    let _ = app.run_on_main_thread(|| {
        #[cfg(target_os = "macos")]
        {
            #[allow(deprecated)]
            if let Some(mtm) = objc2::MainThreadMarker::new() {
                objc2_app_kit::NSApplication::sharedApplication(mtm)
                    .activateIgnoringOtherApps(true);
            }
        }
    });
}

/// The panel's NSWindow (macOS, main thread). The raw pointer is
/// owned by the webview window, so the reference borrows from it.
#[cfg(target_os = "macos")]
fn panel_ns_window(panel: &tauri::WebviewWindow) -> Option<&objc2_app_kit::NSWindow> {
    let ptr = panel.ns_window().ok()?;
    Some(unsafe { &*(ptr as *const objc2_app_kit::NSWindow) })
}

/// Set the panel's window level (change-only, main thread). Logged —
/// the level choreography is otherwise invisible to the smoke suite.
fn set_panel_level(app: &tauri::AppHandle, floating: bool) {
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let l_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "macos")]
        if let Some(nswin) = panel_ns_window(&l_panel) {
            let level = if floating {
                objc2_app_kit::NSFloatingWindowLevel
            } else {
                objc2_app_kit::NSNormalWindowLevel
            };
            if nswin.level() != level {
                nswin.setLevel(level);
                eprintln!(
                    "[anymatter:reply] level -> {} ({})",
                    if floating { "floating" } else { "normal" },
                    if floating {
                        "app inactive, above mail"
                    } else {
                        "IME-safe"
                    }
                );
            }
        }
    });
}

/// Queued focus + level-evidence log (after any activate/reconcile
/// closures already enqueued — main-thread FIFO is the ordering).
fn focus_closure(app: &tauri::AppHandle, panel: &tauri::WebviewWindow) {
    let focus_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        if !focus_panel.is_visible().unwrap_or(false) {
            return;
        }
        let _ = focus_panel.set_focus();
        // Log the level: normal (0) is what makes the panel IME-safe.
        #[cfg(target_os = "macos")]
        if let Some(nswin) = panel_ns_window(&focus_panel) {
            eprintln!("[anymatter:reply] shown (level={})", nswin.level());
        }
    });
}

/// Placement inputs shared by both positioning paths: the panel
/// window, the rail's logical origin, and the display containing the
/// rail frame at `rail_w`×`rail_h` (docked mini-rail or side rail —
/// the caller's mode decides the dims).
fn placement_inputs(
    app: &tauri::AppHandle,
    rail_w: f64,
    rail_h: f64,
) -> Option<(tauri::WebviewWindow, f64, f64, DisplayBounds)> {
    let rail = app.get_webview_window("overlay")?;
    let panel = app.get_webview_window("reply")?;
    let pos = rail.outer_position().ok()?;
    let scale = rail.scale_factor().unwrap_or(1.0);
    let (rx, ry) = (pos.x as f64 / scale, pos.y as f64 / scale);
    let rail_frame = Frame {
        x: rx,
        y: ry,
        width: rail_w,
        height: rail_h,
    };
    let display = containing_display(&rail_frame, &display_bounds(app))?;
    Some((panel, rx, ry, display))
}

/// Position the panel for docked mode (below the mini-rail). No
/// show/focus — callers decide.
fn position_docked(app: &tauri::AppHandle) {
    let Some((panel, rx, ry, display)) = placement_inputs(app, DOCKED_WIDTH, DOCKED_HEIGHT) else {
        return;
    };
    let (x, y) = docked_panel_anchor(rx, ry, DOCKED_WIDTH, PANEL_W, PANEL_H, &display);
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
}

/// Position the panel beside the rail's CURRENT position for `slot`.
/// No show/focus — callers decide visibility. False only as a
/// defensive bail (no rail/panel/slot/display) — the pair fit is the
/// rail anchor's job.
fn reposition(app: &tauri::AppHandle, slot: u8) -> bool {
    let Some(slot_y) = SLOT_Y.get(slot.saturating_sub(1) as usize).copied() else {
        return false;
    };
    let Some((panel, rx, ry, display)) = placement_inputs(app, RAIL_WIDTH, RAIL_HEIGHT) else {
        return false;
    };
    // Which side of the mail window the rail sits on — from the detect
    // frame (rail at/beyond the window's right edge = right-anchored).
    // Absent (no detection while the rail is somehow up), assume the
    // common right-anchored layout.
    let rail_right_of_window = app
        .try_state::<crate::detect::DetectServer>()
        .map(|s| crate::detect::detect_status(s))
        .and_then(|st| st.frame.map(|f| rx >= f.x + f.width - 0.5))
        .unwrap_or(true);
    let (x, y) = pair_anchor(
        rx,
        ry,
        slot_y,
        PANEL_W,
        PANEL_H,
        &display,
        rail_right_of_window,
    );
    let _ = panel.set_position(tauri::LogicalPosition::new(x, y));
    true
}

/// The one close path: hide, clear intent, tell the rail toggle, and
/// re-run the overlay reconcile so the rail re-anchors under its
/// rail-only rule (pair no longer constrains the side).
fn close(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<ReplyState>() {
        let (was_wanted, slot) = {
            let mut g = state.0.lock().unwrap();
            let was = g.wanted;
            g.wanted = false;
            (was, g.slot)
        };
        if was_wanted {
            emit_state(app, false, slot);
        }
    }
    if let Some(panel) = app.get_webview_window("reply") {
        let _ = panel.hide();
    }
    crate::ui::overlay::reconcile_visibility(app);
}

/// Rail slot toggle: open (anchored + focused) or close.
pub(crate) fn open_from_rail(app: &tauri::AppHandle, slot: u8) {
    let Some(state) = app.try_state::<ReplyState>() else {
        return;
    };
    let wanted = {
        let g = state.0.lock().unwrap();
        g.wanted
    };
    if wanted {
        close(app);
        return;
    }
    {
        let mut g = state.0.lock().unwrap();
        g.wanted = true;
        g.slot = slot;
    }
    emit_state(app, true, slot);
    let docked = is_docked(app);
    if docked {
        // Launcher pattern: show FLOATING (visible over mail even
        // before activation lands), then activate — the observer's
        // self-activation drops the level to normal (active app,
        // IME-safe), and focus lands in the textarea.
        position_docked(app);
        set_panel_level(app, true);
        if let Some(panel) = app.get_webview_window("reply") {
            let _ = panel.show();
            activate_app(app);
            focus_closure(app, &panel);
        }
        return;
    }
    // Side mode: the reconcile owns pair placement (side fits both or
    // docks out), sync_with_rail shows the panel, then focus lands via
    // a queued closure — only if the panel actually came up visible.
    crate::ui::overlay::reconcile_visibility(app);
    if let Some(panel) = app.get_webview_window("reply") {
        focus_closure(app, &panel);
    }
}

/// Attachment sync, driven from the overlay's reconcile on every
/// detect event. Side mode: visible iff wanted && rail_visible, level
/// reset to NORMAL here (the panel never overlaps mail at the side, so
/// normal is unconditionally correct — and a stale floating level from
/// a docked episode would break IME there). Docked mode: rail parity —
/// the panel floats while our app is inactive and the level is derived
/// from LIVE frontmost state at show time (an activation that landed
/// while the panel was hidden would otherwise be missed by
/// on_app_activation and leave it floating while we're active —
/// IME-unsafe).
pub(crate) fn sync_with_rail(app: &tauri::AppHandle, rail_visible: bool, docked: bool) {
    let Some(state) = app.try_state::<ReplyState>() else {
        return;
    };
    let (wanted, slot, docked_prev) = {
        let mut g = state.0.lock().unwrap();
        let prev = g.docked_prev;
        g.docked_prev = docked;
        (g.wanted, g.slot, prev)
    };
    // Defensive edge: a VISIBLE panel when docked mode begins would
    // instantly sink behind mail. Real users deactivated us already
    // (moving the mail window requires clicking it), but a scripted
    // move can land here — only activation keeps it above.
    if docked && !docked_prev && wanted && rail_visible {
        if let Some(panel) = app.get_webview_window("reply") {
            if panel.is_visible().unwrap_or(false) {
                activate_app(app);
            }
        }
    }
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    let visible = panel.is_visible().unwrap_or(false);
    match panel_sync(wanted, rail_visible, docked, visible) {
        PanelSync::ShowSide => {
            if reposition(app, slot) {
                set_panel_level(app, false);
                if !visible {
                    let _ = panel.show();
                }
            } else if visible {
                // Defensive bail (no rail/display mid-teardown): hide,
                // keep intent — re-shows on the next sync.
                let _ = panel.hide();
            }
        }
        PanelSync::ShowDocked => {
            position_docked(app);
            set_panel_level(app, !self_frontmost(app));
            let _ = panel.show();
        }
        PanelSync::PositionDocked => position_docked(app),
        PanelSync::HideKeepIntent | PanelSync::HideClosed => {
            if visible {
                let _ = panel.hide();
            }
        }
    }
}

/// Poll-driven click focus (called from press_watch's rising edge):
/// when a click lands inside the visible panel's rect, activate +
/// focus. Covers the floating/inactive case where AppKit delivers a
/// background click with no key and no DOM event — the user's click
/// must not be lost. Harmless when the panel is already keyed.
pub(crate) fn maybe_grab_click_focus(app: &tauri::AppHandle, mx: f64, my: f64) {
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    if !panel.is_visible().unwrap_or(false) {
        return;
    }
    let scale = panel.scale_factor().unwrap_or(1.0);
    let inside = (|| {
        let pos = panel.outer_position().ok()?;
        let sz = panel.inner_size().ok()?;
        let (x, y) = (pos.x as f64 / scale, pos.y as f64 / scale);
        let (w, h) = (sz.width as f64 / scale, sz.height as f64 / scale);
        Some(point_in_rect(mx, my, Some((x, y, w, h))))
    })()
    .unwrap_or(false);
    if !inside {
        return;
    }
    activate_app(app);
    let focus_panel = panel.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = focus_panel.set_focus();
    });
}

/// Window events. Close requests funnel through `close`. This window
/// never receives Focused events — the webview takes key without the
/// NSWindow becoming AppKit-key. Level choreography lives in
/// `on_app_activation`, driven by the detector's activation observer.
pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == "reply" {
            close(window.app_handle());
            api.prevent_close();
        }
    }
}

/// Is AnyMatter the frontmost app right now? Main thread only — used
/// to derive the panel level from LIVE state at show time (the
/// activation observer can miss transitions that land while the panel
/// is hidden).
fn self_frontmost(app: &tauri::AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    if objc2::MainThreadMarker::new().is_some() {
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        return ws
            .frontmostApplication()
            .is_some_and(|a| a.processIdentifier() as u32 == std::process::id());
    }
    let _ = app;
    false
}

/// Level choreography hook (from the detector's did-activate observer,
/// activation-only — the watchdog poll never runs it). Rail-parity
/// visibility: the panel never parks; while toggled on it is visible
/// whenever the rail is. Over mail that means FLOATING while our app
/// is inactive (level 0 would sink behind Mail — z-order law), and
/// dropping to NORMAL the instant our app activates (clicking in to
/// type): the active app's level-0 window sits above mail legally AND
/// the IME candidate window layers correctly at normal level.
/// Deactivation also tells the rail webview to drop DOM focus — the
/// non-key panel never receives blur events, so keyboard focus rings
/// would otherwise stick.
pub(crate) fn on_app_activation(app: &tauri::AppHandle, self_activated: bool) {
    if !self_activated {
        let _ = app.emit_to("overlay", "overlay://app-deactivated", ());
    }
    if !is_docked(app) {
        return;
    }
    let Some(panel) = app.get_webview_window("reply") else {
        return;
    };
    if panel.is_visible().unwrap_or(false) {
        set_panel_level(app, !self_activated);
    }
}

/// Rail moved in user-slide mode (drag): keep the panel attached —
/// reposition beside/below wherever the rail now is. The body runs on
/// the MAIN thread: callers include drag_tick on the press thread, and
/// reposition → display_bounds hits NSScreen (AppKit main-only).
pub(crate) fn on_rail_moved(app: &tauri::AppHandle) {
    let m_app = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(state) = m_app.try_state::<ReplyState>() else {
            return;
        };
        let (wanted, slot) = {
            let g = state.0.lock().unwrap();
            (g.wanted, g.slot)
        };
        if !wanted {
            return;
        }
        if let Some(panel) = m_app.get_webview_window("reply") {
            if panel.is_visible().unwrap_or(false) {
                if is_docked(&m_app) {
                    position_docked(&m_app);
                } else {
                    let _ = reposition(&m_app, slot);
                }
            }
        }
    });
}

/// Vibrancy matching the popover, WITHOUT any level change — the
/// panel's whole reason to exist is sitting at normal level.
pub(crate) fn apply_window_treatment(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
        if let Err(e) = apply_vibrancy(
            window,
            NSVisualEffectMaterial::Popover,
            Some(NSVisualEffectState::Active),
            Some(12.0),
        ) {
            eprintln!("[anymatter] apply_vibrancy failed (reply): {e:?}");
        }
    }
}
