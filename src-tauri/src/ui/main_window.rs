//! The main window: AnyMatter's primary surface — a regular,
//! decorated window. Closing it QUITS the app (the MLX sidecar is
//! shut down first through the shared quit path). The settings window
//! is an ordinary secondary window: closing it closes just the
//! window. `raise` runs the restore sequence for the ⌘, menu handler
//! and the Dock reopen path.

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

pub(crate) fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { .. } = event {
        if window.label() == "main" {
            // Closing the main window quits the app; the settings
            // window (if open) dies with the process.
            crate::quit_now(window.app_handle());
        }
        // Every other window closes normally.
    }
}
