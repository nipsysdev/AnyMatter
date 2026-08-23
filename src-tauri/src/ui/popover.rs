//! The popover is AnyMatter's tray-anchored, transient, always-available
//! surface: it floats out of the tray icon and keeps the app fully usable
//! even with no mail client open.
//!
//! Toggling the popover closed races the window's own blur handling: hiding
//! the window drops focus, and the resulting `Focused(false)` would run the
//! blur-hide path for a window we just deliberately hid (and re-hide the
//! whole app); symmetrically, right after `show()` + `set_focus()` the OS can
//! deliver a stray blur for the previously focused window before focus
//! actually lands, which would instantly re-hide what we just showed. The
//! SHOW_GRACE and HIDE_GRACE windows exist to absorb both sides of that race:
//! a blur within SHOW_GRACE of the last show is ignored, and a toggle within
//! HIDE_GRACE of the last hide is ignored so the closing click cannot
//! re-open the popover.

use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::Manager;

const SHOW_GRACE: Duration = Duration::from_millis(150);
const HIDE_GRACE: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct TimingInner {
    last_show: Option<Instant>,
    last_hide: Option<Instant>,
}

pub(crate) struct PopoverTiming(pub(crate) Mutex<TimingInner>);

impl PopoverTiming {
    fn set_show(&self, at: Instant) {
        if let Ok(mut inner) = self.0.lock() {
            inner.last_show = Some(at);
        }
    }

    // pub(crate): the reply panel (ui/reply.rs) shares this grace
    // state for its own blur-dismiss race treatment.
    pub(crate) fn set_hide(&self, at: Instant) {
        if let Ok(mut inner) = self.0.lock() {
            inner.last_hide = Some(at);
        }
    }

    pub(crate) fn shown_recently(&self, now: Instant) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|inner| inner.last_show)
            .is_some_and(|at| now.duration_since(at) < SHOW_GRACE)
    }

    fn hidden_recently(&self, now: Instant) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|inner| inner.last_hide)
            .is_some_and(|at| now.duration_since(at) < HIDE_GRACE)
    }
}

fn popover_position(app: &tauri::AppHandle, rect: &tauri::Rect) -> tauri::PhysicalPosition<i32> {
    let pos = rect.position.to_physical::<i32>(1.0);
    let sz = rect.size.to_physical::<i32>(1.0);
    let icon_center_x = pos.x + sz.width / 2;
    let top_y = pos.y + sz.height;

    let win_w = app
        .get_webview_window("popover")
        .and_then(|w| w.inner_size().ok())
        .map(|s| s.width as i32)
        .unwrap_or(320);

    let mut x = icon_center_x - win_w / 2;
    let mut y = top_y;

    if let Ok(monitors) = app.available_monitors() {
        for m in &monitors {
            let mx = m.position().x;
            let mw = m.size().width as i32;
            if icon_center_x >= mx && icon_center_x < mx + mw {
                let min_x = mx;
                let max_x = mx + mw - win_w;
                x = if max_x >= min_x {
                    x.clamp(min_x, max_x)
                } else {
                    min_x
                };
                break;
            }
        }
    }

    y += 4;
    tauri::PhysicalPosition { x, y }
}

pub(crate) fn toggle_popover(app: &tauri::AppHandle, rect: &tauri::Rect) {
    let Some(win) = app.get_webview_window("popover") else {
        return;
    };

    if win.is_visible().unwrap_or(false) {
        if let Some(timing) = app.try_state::<PopoverTiming>() {
            timing.set_hide(Instant::now());
        }
        let _ = win.hide();
        return;
    }

    if let Some(timing) = app.try_state::<PopoverTiming>() {
        if timing.hidden_recently(Instant::now()) {
            return;
        }
        timing.set_show(Instant::now());
    }

    let pos = popover_position(app, rect);
    let _ = win.set_position(pos);
    let _ = win.show();
    let _ = win.set_focus();
}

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
            eprintln!("[anymatter] apply_vibrancy failed: {e:?}");
        }

        if let Ok(ptr) = window.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setLevel(objc2_app_kit::NSStatusWindowLevel);
        }
    }
}

pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::Focused(focused) => {
            if !focused && window.label() == "popover" {
                let recent_show = window
                    .try_state::<PopoverTiming>()
                    .is_some_and(|t| t.shown_recently(Instant::now()));
                if !recent_show {
                    if let Some(t) = window.try_state::<PopoverTiming>() {
                        t.set_hide(Instant::now());
                    }
                    let _ = window.hide();
                    #[cfg(target_os = "macos")]
                    {
                        let _ = window.app_handle().hide();
                    }
                }
            }
        }
        tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "popover" => {
            let _ = window.hide();
            api.prevent_close();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing() -> PopoverTiming {
        PopoverTiming(Mutex::new(TimingInner::default()))
    }

    #[test]
    fn shown_recently_is_true_within_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_show(now - SHOW_GRACE / 2);
        assert!(t.shown_recently(now));
    }

    #[test]
    fn shown_recently_is_false_beyond_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_show(now - SHOW_GRACE * 2);
        assert!(!t.shown_recently(now));
    }

    #[test]
    fn shown_recently_is_false_when_never_shown() {
        let t = timing();
        assert!(!t.shown_recently(Instant::now()));
    }

    #[test]
    fn shown_recently_boundary_is_exclusive() {
        let t = timing();
        let now = Instant::now();
        // Exactly at the grace duration: expired (strict less-than).
        t.set_show(now - SHOW_GRACE);
        assert!(!t.shown_recently(now));
        // One nanosecond inside the window: still recent.
        t.set_show(now - SHOW_GRACE + Duration::from_nanos(1));
        assert!(t.shown_recently(now));
    }

    #[test]
    fn hidden_recently_is_true_within_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE / 2);
        assert!(t.hidden_recently(now));
    }

    #[test]
    fn hidden_recently_is_false_beyond_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE * 2);
        assert!(!t.hidden_recently(now));
    }

    #[test]
    fn hidden_recently_is_false_when_never_hidden() {
        let t = timing();
        assert!(!t.hidden_recently(Instant::now()));
    }

    #[test]
    fn hidden_recently_boundary_is_exclusive() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE);
        assert!(!t.hidden_recently(now));
        t.set_hide(now - HIDE_GRACE + Duration::from_nanos(1));
        assert!(t.hidden_recently(now));
    }
}
