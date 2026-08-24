//! The grip: the rail's drag handle. Commands for grip mousedown and
//! keyboard nudge, the armed-drag tick driven by press_watch's cursor
//! poll, and the slide bookkeeping an applied move persists.

use tauri::Manager;

use crate::detect;
use crate::ui::drag::{
    emit_drag_end, grip_drag_plan, grip_gap_to_action, nudge_seeded_slide, nudge_stored_slide,
    GripAction, RailDrag,
};
use crate::ui::geometry::{containing_display, Slide};

use super::placement::{display_bounds, rail_logical_rect};
use super::visibility::reconcile_visibility;
use super::OverlayState;

/// Grip mousedown. Two gestures, detected in Rust (a DOM dblclick
/// can't be trusted here — the system drag loop swallowed it; the
/// Rust timing check is the robust path):
/// - second mousedown within DBLCLICK_MS → reset to auto-anchoring;
/// - otherwise → ARM a custom axis-locked drag (see RailDrag). The
///   drag runs in drag_tick from press_watch's cursor poll; a slide is
///   stored only when a move is actually applied — a plain grip click
///   (no move) changes nothing.
#[tauri::command]
pub(crate) fn rail_grip_drag(app: tauri::AppHandle) {
    use std::time::Instant;
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    let now = Instant::now();
    let mut reset = false;
    let mut arm = false;
    let mut gen = 0;
    if let Ok(mut inner) = state.inner.lock() {
        let action = grip_gap_to_action(inner.last_grip_at.map(|t| now.duration_since(t)));
        match action {
            GripAction::Reset => {
                inner.last_grip_at = None;
                // Invalidate any drag a poll tick still holds + end the
                // webview's dragging look (this path never arms, so no
                // button-up will emit it later).
                inner.drag_gen = inner.drag_gen.wrapping_add(1);
                let was_armed = inner.drag.is_some();
                inner.drag = None;
                emit_drag_end(&app);
                if was_armed || inner.user_slide.is_some() {
                    inner.user_slide = None;
                    reset = true;
                }
            }
            GripAction::Arm => {
                inner.last_grip_at = Some(now);
                gen = inner.drag_gen;
                arm = true;
            }
        }
    }
    if reset {
        eprintln!("[anymatter:overlay] user-slide cleared — re-anchoring");
        reconcile_visibility(&app);
        return;
    }
    if !arm {
        // Nothing armed: make sure the webview's dragging look ends
        // (it painted the class on mousedown).
        emit_drag_end(&app);
        return;
    }
    arm_grip_drag(&app, &win, gen);
}

/// Arm a custom axis-locked drag: sample the rail's geometry and the
/// cursor, compute the clamp bounds, and store the plan (see
/// RailDrag). Any bail here also ends the webview's dragging look.
fn arm_grip_drag(app: &tauri::AppHandle, win: &tauri::WebviewWindow, gen: u64) {
    let Some((x, y, w, h)) = rail_logical_rect(win) else {
        emit_drag_end(app);
        return;
    };
    let (mx, my) = crate::detect::mouse_position();
    let rail = detect::Frame {
        x,
        y,
        width: w,
        height: h,
    };
    let horizontal = w > h;
    let (display, mail_frame) = if horizontal {
        (containing_display(&rail, &display_bounds(app)), None)
    } else {
        (None, detected_frame(app))
    };
    let Some(drag) = grip_drag_plan(gen, horizontal, &rail, (mx, my), display, mail_frame) else {
        emit_drag_end(app);
        return;
    };
    if let Some(state) = app.try_state::<OverlayState>() {
        if let Ok(mut inner) = state.inner.lock() {
            inner.drag = Some(drag);
        }
    }
}

/// The detected mail window's live frame, read from the detect
/// server's current snapshot (None while detection is momentarily
/// absent).
pub(crate) fn detected_frame(app: &tauri::AppHandle) -> Option<detect::Frame> {
    app.try_state::<detect::DetectServer>()
        .map(|s| detect::detect_status(s))
        .and_then(|st| st.frame)
}

/// One tick of an armed grip drag (from press_watch's cursor poll):
/// apply the axis-locked, clamped position while the button is held;
/// button-up ends the drag. Returns true while a drag is active (the
/// caller suppresses press-watch arming — a rail drag crossing the
/// mail title band must not hide the rail mid-drag).
pub(crate) fn drag_tick(app: &tauri::AppHandle, mx: f64, my: f64, button_down: bool) -> bool {
    let Some(state) = app.try_state::<OverlayState>() else {
        return false;
    };
    let Some(win) = app.get_webview_window("overlay") else {
        return false;
    };
    let drag = match state.inner.lock() {
        Ok(mut inner) => {
            if !button_down {
                let was_armed = inner.drag.is_some();
                inner.drag = None;
                if was_armed {
                    // Drag over: tell the webview — it can't see the
                    // mouseup (non-key panel), so the dragging class
                    // would stick without this.
                    emit_drag_end(app);
                }
                return false;
            }
            inner.drag
        }
        Err(_) => return false,
    };
    let Some(drag) = drag else {
        return false;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    // Size divergence (a mid-drag mode flip by the reconcile resizing
    // the window) invalidates the frozen bounds: drop the drag rather
    // than fight per-tick.
    let size_ok = win.inner_size().is_ok_and(|s| {
        (s.width as f64 / scale - drag.w).abs() <= 0.5
            && (s.height as f64 / scale - drag.h).abs() <= 0.5
    });
    if !size_ok {
        if let Ok(mut inner) = state.inner.lock() {
            inner.drag = None;
        }
        emit_drag_end(app);
        return false;
    }
    let (tx, ty) = drag.target((mx, my));
    let current = win
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale));
    if current.ok() != Some((tx, ty)) {
        apply_drag_move(app, &win, &state, &drag, tx, ty);
    }
    true
}

/// Pure: the slide implied by an applied drag move — the offset along
/// the drag's axis from its clamp origin.
fn drag_slide(drag: &RailDrag, tx: f64, ty: f64) -> Slide {
    Slide {
        horizontal: drag.horizontal,
        offset: if drag.horizontal { tx } else { ty } - drag.lo,
    }
}

/// Apply one armed-drag move: place the rail, persist the placement,
/// then wake the reply panel (pair follow). A drag invalidated by a
/// double-click reset mid-move skips the panel wake — the reset path
/// owns what happens next.
fn apply_drag_move(
    app: &tauri::AppHandle,
    win: &tauri::WebviewWindow,
    state: &OverlayState,
    drag: &RailDrag,
    tx: f64,
    ty: f64,
) {
    let _ = win.set_position(tauri::LogicalPosition::new(tx, ty));
    if persist_drag_move(state, drag, tx, ty) {
        crate::ui::reply::on_rail_moved(app);
    }
}

/// Fold an applied move into overlay state: refresh the stored rail
/// rect and ALWAYS the slide offset — a previous drag's slide may
/// already be stored, and an is_none guard would keep its stale
/// offset. Returns false after dropping the drag when its generation
/// went stale (a double-click reset cleared the slide between the
/// caller's read and this write — never resurrect it).
fn persist_drag_move(state: &OverlayState, drag: &RailDrag, tx: f64, ty: f64) -> bool {
    if let Ok(mut inner) = state.inner.lock() {
        if inner.drag_gen != drag.gen {
            inner.drag = None;
            return false;
        }
        inner.rail_frame = Some((tx, ty, drag.w, drag.h));
        let slid_before = inner.user_slide.is_some();
        inner.user_slide = Some(drag_slide(drag, tx, ty));
        if !slid_before {
            eprintln!("[anymatter:overlay] user-slid — offset locked to the window");
        }
    }
    true
}

/// Keyboard grip nudge (a11y — the drag is pointer-only otherwise):
/// move the slide by `delta` along the CURRENT axis (vertical rail:
/// arrows up/down; docked: left/right — the off-axis value is ignored
/// by the caller). Applies immediately via the reconcile's clamps.
#[tauri::command]
pub(crate) fn rail_grip_nudge(app: tauri::AppHandle, dx: f64, dy: f64) {
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };
    let Some(state) = app.try_state::<OverlayState>() else {
        return;
    };
    let horizontal = win.inner_size().is_ok_and(|s| s.width > s.height);
    let delta = if horizontal { dx } else { dy };
    let Some((x, y, w, h)) = rail_logical_rect(&win) else {
        return;
    };
    if let Ok(mut inner) = state.inner.lock() {
        let nudged = match nudge_stored_slide(inner.user_slide, horizontal, delta) {
            Some(s) => s,
            None => nudge_seeded_slide(
                horizontal,
                delta,
                axis_relative_position(&app, horizontal, x, y, w, h),
            ),
        };
        inner.user_slide = Some(nudged);
    }
    eprintln!("[anymatter:overlay] keyboard nudge — slide adjusted");
    reconcile_visibility(&app);
}

/// The rail's position along its slide axis relative to that axis's
/// origin: docked → the containing display's left edge, side → the
/// detected mail window's top. 0.0 when the origin is unavailable.
fn axis_relative_position(
    app: &tauri::AppHandle,
    horizontal: bool,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> f64 {
    if horizontal {
        let rail = detect::Frame {
            x,
            y,
            width: w,
            height: h,
        };
        containing_display(&rail, &display_bounds(app)).map_or(0.0, |d| x - d.x)
    } else {
        detected_frame(app).map_or(0.0, |f| y - f.y)
    }
}
