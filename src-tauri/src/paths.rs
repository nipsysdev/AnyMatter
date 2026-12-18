//! The one data-dir resolution: `ANYMATTER_DATA_DIR` overrides
//! Tauri's `app_data_dir()` so a dev run can point at a scratch
//! archive without touching the real one. Every consumer (store db,
//! consent flag, models cache) resolves through `data_dir`; nothing
//! else in the app may call `app_data_dir()` directly.

use std::path::PathBuf;

use tauri::Manager;

pub const DATA_DIR_ENV: &str = "ANYMATTER_DATA_DIR";

/// The pure part of the override: None when unset (the default data
/// dir applies), Some(path) for a valid absolute override, Err with
/// the operator-facing message for an empty or relative value (the
/// caller prints it and falls back to the default).
pub fn resolve_override(value: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "{DATA_DIR_ENV} is set but empty; using the default app data dir"
        ));
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(format!(
            "{DATA_DIR_ENV} must be an absolute path (got {raw:?}); using the default app data dir"
        ));
    }
    Ok(Some(path))
}

/// The resolved data dir: the override when set and valid, otherwise
/// Tauri's app_data_dir (temp-dir fallback as before). The error
/// branch prints one stderr line and keeps the app running on the
/// default — a bad override must not become a launch failure.
pub fn data_dir(app: &tauri::AppHandle) -> PathBuf {
    let default = || {
        app.path().app_data_dir().unwrap_or_else(|e| {
            eprintln!("[anymatter] app_data_dir unavailable ({e}); using temp dir");
            std::env::temp_dir().join("anymatter")
        })
    };
    match resolve_override(std::env::var(DATA_DIR_ENV).ok().as_deref()) {
        Ok(Some(dir)) => dir,
        Ok(None) => default(),
        Err(message) => {
            eprintln!("[anymatter] {message}");
            default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_whitespace_mean_the_default() {
        assert_eq!(resolve_override(None), Ok(None));
        assert_eq!(
            resolve_override(Some("   ")),
            Err("ANYMATTER_DATA_DIR is set but empty; using the default app data dir".to_string())
        );
        assert_eq!(
            resolve_override(Some("")),
            Err("ANYMATTER_DATA_DIR is set but empty; using the default app data dir".to_string())
        );
    }

    #[test]
    fn relative_values_are_rejected() {
        let message = resolve_override(Some("scratch/data")).unwrap_err();
        assert!(message.contains("absolute path"), "got: {message}");
        assert!(message.contains("ANYMATTER_DATA_DIR"));
        assert!(resolve_override(Some("./data")).is_err());
        assert!(resolve_override(Some("~/anymatter-scratch")).is_err());
    }

    #[test]
    fn absolute_values_pass_through() {
        assert_eq!(
            resolve_override(Some("/tmp/anymatter-scratch")),
            Ok(Some(PathBuf::from("/tmp/anymatter-scratch")))
        );
    }
}
