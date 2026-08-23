pub(crate) mod drag;
pub(crate) mod fade;
pub(crate) mod geometry;
pub(crate) mod overlay;
pub(crate) mod popover;
pub(crate) mod reply;

/// Frosted-glass material shared by every surface (popover, rail,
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
