//! The overlay is the transparent, always-on-top pane that floats above
//! other apps: it presents inbox intelligence without replacing or
//! modifying the app underneath, so it never takes focus and stays
//! visually passive.
//!
//! It sits one window level below the tray popover (floating vs status
//! level) so an open popover always layers above the overlay.
//! Click-through is static and whole-window for now; making only chosen
//! regions of the overlay interactive is future work.

use std::sync::Mutex;
use tauri::Manager;

pub(crate) struct OverlayState(pub(crate) Mutex<bool>);

impl OverlayState {
    pub(crate) fn visible(&self) -> bool {
        self.0.lock().map(|guard| *guard).unwrap_or(false)
    }

    pub(crate) fn set_visible(&self, v: bool) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = v;
        }
    }
}

pub(crate) fn apply_overlay_treatment(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(ptr) = window.ns_window() {
            let nswin: &objc2_app_kit::NSWindow =
                unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            nswin.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        }

        if let Err(e) = window.set_ignore_cursor_events(true) {
            eprintln!("[anymatter] set_ignore_cursor_events failed: {e:?}");
        }
    }
}

pub(crate) fn toggle_overlay(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };

    let next = !app
        .try_state::<OverlayState>()
        .is_some_and(|state| state.visible());

    if next {
        // No set_focus: the overlay must never steal focus from the
        // app it floats over.
        let _ = win.show();
    } else {
        let _ = win.hide();
    }

    if let Some(state) = app.try_state::<OverlayState>() {
        state.set_visible(next);
    }

    // Keep the tray check item in sync with the window state; the item
    // is managed during setup so it stays reachable here.
    match app.try_state::<tauri::menu::CheckMenuItem<tauri::Wry>>() {
        Some(item) => {
            if let Err(e) = item.set_checked(next) {
                eprintln!("[anymatter] set_checked failed: {e:?}");
            }
        }
        None => eprintln!("[anymatter] overlay check menu item unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> OverlayState {
        OverlayState(Mutex::new(false))
    }

    #[test]
    fn overlay_starts_hidden() {
        assert!(!state().visible());
    }

    #[test]
    fn set_visible_round_trips() {
        let s = state();
        s.set_visible(true);
        assert!(s.visible());
        s.set_visible(false);
        assert!(!s.visible());
    }

    #[test]
    fn toggle_flips_state() {
        let s = state();
        s.set_visible(!s.visible());
        assert!(s.visible());
        s.set_visible(!s.visible());
        assert!(!s.visible());
    }
}
