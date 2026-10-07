//! The main window: AnyMatter's primary surface — a regular,
//! decorated window. The tray icon opens a menu whose first entry is
//! state-aware (Show Window / Hide Window, decided at menu-open
//! time); Hide runs here, Show runs the raise sequence. Hiding never
//! closes (CloseRequested is prevented) so the webview and its state
//! live for the whole app session. The settings window shares both
//! patterns: `raise` for its ⌘, menu handler, the same close guard
//! for its own webview.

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

/// Pure decision core: whether the main window is presented to the
/// user right now. A ⌘W close-guard hide reads visible=false, a
/// Dock-minimized window (⌘M) still reports visible=true, and an
/// app hide (⌘H) never touches window visibility — all three
/// signals are needed for the truth.
pub(crate) fn is_shown(app_hidden: bool, visible: bool, minimized: bool) -> bool {
    !app_hidden && visible && !minimized
}

pub(crate) fn main_is_shown(app: &tauri::AppHandle) -> bool {
    let Some(win) = app.get_webview_window("main") else {
        return false;
    };
    is_shown(
        app_is_hidden(),
        win.is_visible().unwrap_or(false),
        win.is_minimized().unwrap_or(false),
    )
}

#[cfg(target_os = "macos")]
fn app_is_hidden() -> bool {
    use objc2_app_kit::NSApplication;
    objc2::MainThreadMarker::new()
        .map(|mtm| NSApplication::sharedApplication(mtm).isHidden())
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn app_is_hidden() -> bool {
    false
}

/// Tray menu action behind the state-aware entry. The menu label
/// and this read agree because both sample the same state — the
/// label at menu-open time, this at click time. Hide drops the
/// window first, then the app — but only when no other window (say,
/// settings) is still on screen — so focus lands on the app
/// underneath instead of an active, windowless app.
pub(crate) fn show_or_hide(app: &tauri::AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    if main_is_shown(app) {
        let _ = win.hide();
        let others_visible = app
            .webview_windows()
            .iter()
            .any(|(label, w)| label != "main" && w.is_visible().unwrap_or(false));
        if !others_visible {
            #[cfg(target_os = "macos")]
            {
                let _ = app.hide();
            }
        }
    } else {
        raise(app, &win);
    }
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

    #[test]
    fn shown_requires_visible_unminimized_and_unhidden_app() {
        assert!(is_shown(false, true, false));
        assert!(!is_shown(true, true, false));
        assert!(!is_shown(false, false, false));
        assert!(!is_shown(false, true, true));
    }
}
