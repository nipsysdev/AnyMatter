//! The one data-dir resolution: `ANYMATTER_DATA_DIR` overrides
//! Tauri's `app_data_dir()` so a dev run can point at a scratch
//! archive without touching the real one. Every consumer (store db,
//! consent flag, models cache) resolves through `data_dir`; nothing
//! else in the app may call `app_data_dir()` directly.

use std::path::PathBuf;
use std::sync::OnceLock;

use tauri::Manager;

pub const DATA_DIR_ENV: &str = "ANYMATTER_DATA_DIR";

/// The default data dir under a home directory — the single owner of
/// the default layout. Tauri's `app_data_dir()` derives the same dir
/// from the bundle identifier; consumers without an AppHandle (the
/// livecheck harness) resolve through this helper instead of
/// re-spelling the path.
pub fn default_data_dir(home: &std::path::Path) -> PathBuf {
    home.join("Library/Application Support/dev.xav.anymatter")
}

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

/// The override read straight from the process environment: None when
/// unset, Some(path) for a valid absolute override, Err with the
/// operator-facing message for a non-UTF-8, empty, or relative value.
/// `std::env::var` reads as unset for a non-UTF-8 value, so the
/// var_os form is the honest read.
pub fn resolve_override_os(value: Option<&std::ffi::OsStr>) -> Result<Option<PathBuf>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let Some(text) = raw.to_str() else {
        return Err(format!(
            "{DATA_DIR_ENV} is not valid UTF-8; using the default app data dir"
        ));
    };
    resolve_override(Some(text))
}

/// The resolved data dir, resolved once per process: the override when
/// set and valid, otherwise Tauri's app_data_dir, falling back to
/// `default_data_dir` under $HOME when app_data_dir is unavailable (a
/// bare temp dir only when HOME is unset too). Every later call — and
/// every consumer (store db, consent flag, models cache) — reads the
/// cached value, so the bad-override warning prints once and no
/// consumer resolves a different dir than the first.
pub fn data_dir(app: &tauri::AppHandle) -> PathBuf {
    static RESOLVED: OnceLock<PathBuf> = OnceLock::new();
    RESOLVED.get_or_init(|| resolve_data_dir(app)).clone()
}

fn resolve_data_dir(app: &tauri::AppHandle) -> PathBuf {
    let default = || {
        app.path().app_data_dir().unwrap_or_else(|e| {
            eprintln!("[anymatter] app_data_dir unavailable ({e}); using the default layout");
            match std::env::var_os("HOME") {
                Some(home) => default_data_dir(std::path::Path::new(&home)),
                None => std::env::temp_dir().join("anymatter"),
            }
        })
    };
    match resolve_override_os(std::env::var_os(DATA_DIR_ENV).as_deref()) {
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
    fn default_data_dir_is_the_layout_owner() {
        assert_eq!(
            default_data_dir(std::path::Path::new("/Users/tester")),
            PathBuf::from("/Users/tester/Library/Application Support/dev.xav.anymatter")
        );
    }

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

    #[test]
    fn os_overrides_route_through_the_same_rules() {
        use std::os::unix::ffi::OsStrExt;

        assert_eq!(resolve_override_os(None), Ok(None));
        assert_eq!(
            resolve_override_os(Some(std::ffi::OsStr::new("/tmp/anymatter-scratch"))),
            Ok(Some(PathBuf::from("/tmp/anymatter-scratch")))
        );
        assert_eq!(
            resolve_override_os(Some(std::ffi::OsStr::new(""))),
            Err("ANYMATTER_DATA_DIR is set but empty; using the default app data dir".to_string())
        );
        let message = resolve_override_os(Some(std::ffi::OsStr::from_bytes(&[0xff]))).unwrap_err();
        assert!(
            message.contains("not valid UTF-8"),
            "a non-UTF-8 value is a named failure, never read as unset: {message}"
        );
        assert!(message.contains("ANYMATTER_DATA_DIR"));
    }
}
