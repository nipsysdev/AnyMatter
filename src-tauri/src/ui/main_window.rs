//! The main window: AnyMatter's primary surface — a regular,
//! decorated window. The tray icon doubles as a toggle: restore when
//! hidden or minimized, focus when visible in the background, hide
//! when it already holds focus. Hiding never closes (CloseRequested
//! is prevented) so the webview and its state live for the whole app
//! session. The settings window shares both patterns: `raise` for
//! its ⌘, menu handler, the same close guard for its own webview.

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

/// Full restore sequence, safe in every starting state: app.show()
/// recovers a Cmd-H-hidden app (a plain window show cannot),
/// unminimize + show recover hidden and Dock-minimized windows (a
/// miniaturized window still reports is_visible() == true, so a
/// visibility-gated show would skip it), focus brings it forward.
pub(crate) fn raise(app: &tauri::AppHandle, win: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.show();
    }
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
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
        MainToggle::Restore => raise(app, &win),
        MainToggle::Focus => {
            let _ = win.set_focus();
        }
        MainToggle::Hide => {
            let _ = win.hide();
            // app.hide() hands focus back to the app underneath (the
            // mail client) instead of leaving an active, windowless
            // app. The rail shares the hide (canHide) and returns on
            // the next detect event.
            #[cfg(target_os = "macos")]
            {
                let _ = app.hide();
            }
        }
    }
}

/// Dock-icon reopen: raise main unconditionally — the raise sequence
/// restores hidden, Cmd-H-hidden, and minimized alike, and the
/// overlay can be the visible window while main is down, so there is
/// no state worth checking first.
pub(crate) fn reopen(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    raise(app, &win);
}

/// Hidden-on-close windows: webviews whose state must survive for
/// the whole app session (their content is not re-created on show).
fn hides_on_close(label: &str) -> bool {
    matches!(label, "main" | "settings")
}

pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if hides_on_close(window.label()) {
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

    #[test]
    fn main_and_settings_hide_instead_of_closing() {
        assert!(hides_on_close("main"));
        assert!(hides_on_close("settings"));
        assert!(!hides_on_close("overlay"));
        assert!(!hides_on_close("reply"));
    }
}
