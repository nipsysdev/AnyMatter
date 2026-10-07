//! The main window: AnyMatter's primary surface — a regular,
//! decorated window. The tray icon opens a menu whose Open AnyMatter
//! entry runs the raise sequence. Hiding never closes (CloseRequested
//! is prevented) so the webview and its state live for the whole app
//! session. The settings window shares both patterns: `raise` for
//! its ⌘, menu handler, the same close guard for its own webview.

use tauri::Manager;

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

/// Dock-icon reopen: raise main unconditionally — the raise sequence
/// restores hidden, Cmd-H-hidden, and minimized alike, so there is no
/// state worth checking first.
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
    fn main_and_settings_hide_instead_of_closing() {
        assert!(hides_on_close("main"));
        assert!(hides_on_close("settings"));
        assert!(!hides_on_close("reply"));
    }
}
