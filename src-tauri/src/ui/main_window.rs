//! The main window: AnyMatter's primary surface — a regular,
//! decorated window. The tray icon doubles as a toggle: restore when
//! hidden or minimized, focus when visible in the background, hide
//! when it already holds focus. Hiding never closes (CloseRequested
//! is prevented) so the webview and its state live for the whole app
//! session.

use tauri::Manager;

pub(crate) enum MainToggle {
    Restore,
    Focus,
    Hide,
}

/// Pure decision core of the tray toggle, from live window state.
pub(crate) fn toggle_action(visible: bool, minimized: bool, focused: bool) -> MainToggle {
    if !visible || minimized {
        MainToggle::Restore
    } else if focused {
        MainToggle::Hide
    } else {
        MainToggle::Focus
    }
}

pub(crate) fn toggle_main(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    match toggle_action(
        win.is_visible().unwrap_or(false),
        win.is_minimized().unwrap_or(false),
        win.is_focused().unwrap_or(false),
    ) {
        MainToggle::Restore => {
            // app.show() first: it also unhides a Cmd-H-hidden app,
            // which a plain window show/focus cannot recover from.
            let _ = app.show();
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
        MainToggle::Focus => {
            let _ = win.set_focus();
        }
        MainToggle::Hide => {
            let _ = win.hide();
            // app.hide() hands focus back to the app underneath (the
            // mail client) instead of leaving an active, windowless
            // app. The rail shares the hide (canHide) and returns on
            // the next detect event.
            let _ = app.hide();
        }
    }
}

/// Dock-icon reopen: show the main window when it is the hidden one —
/// its own visibility, not has_visible_windows, because the overlay
/// can be the visible window while main is hidden.
pub(crate) fn reopen(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    if !win.is_visible().unwrap_or(false) {
        let _ = win.show();
    }
    let _ = win.set_focus();
}

pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == "main" {
            let _ = window.hide();
            api.prevent_close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_or_minimized_restores() {
        assert!(matches!(
            toggle_action(false, false, false),
            MainToggle::Restore
        ));
        assert!(matches!(
            toggle_action(false, true, false),
            MainToggle::Restore
        ));
        assert!(matches!(
            toggle_action(true, true, false),
            MainToggle::Restore
        ));
        assert!(matches!(
            toggle_action(true, true, true),
            MainToggle::Restore
        ));
    }

    #[test]
    fn visible_and_focused_hides() {
        assert!(matches!(toggle_action(true, false, true), MainToggle::Hide));
    }

    #[test]
    fn visible_unfocused_focuses() {
        assert!(matches!(
            toggle_action(true, false, false),
            MainToggle::Focus
        ));
    }
}
