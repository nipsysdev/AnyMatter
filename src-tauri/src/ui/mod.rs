pub(crate) mod drag;
pub(crate) mod fade;
pub(crate) mod main_window;
pub(crate) mod overlay;
pub(crate) mod reply;

/// The tray icon's id — the docked rail centers under this icon, so
/// the builder here and the `tray_by_id` lookup in overlay placement
/// must agree; drift silently re-anchors the rail to the display
/// corner.
pub(crate) const TRAY_ID: &str = "tray";

/// Frosted-glass material shared by every floating surface (rail,
/// reply panel); `fail_log` prefixes the error line so each site keeps
/// its own tag.
#[cfg(target_os = "macos")]
pub(crate) fn apply_frost(window: &tauri::WebviewWindow, fail_log: &str) {
    use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
    if let Err(e) = apply_vibrancy(
        window,
        NSVisualEffectMaterial::Popover,
        Some(NSVisualEffectState::Active),
        Some(12.0),
    ) {
        eprintln!("{fail_log}: {e:?}");
    }
}
