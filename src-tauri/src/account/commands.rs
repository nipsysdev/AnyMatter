use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use super::errors::{
    import_error_code, ERR_CLEAR_NOT_ALLOWED, ERR_IMPORT_FAILED, ERR_IMPORT_NOT_MBOX,
    ERR_IMPORT_READ, ERR_SOURCE_EXISTS, ERR_STORE_RESET_FAILED, ERR_STORE_UNAVAILABLE,
};
use super::progress::{progress_emit_due, AccountProgress, ACCOUNT_EVENT};
use super::registry::{
    active_source, active_source_row_id, delete_source_row, insert_active, message_count,
    AccountSource, ActiveSource, ActiveSourceRow, SourceKind, APPLE_MAIL_LABEL,
};
use crate::store::Store;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessStatus {
    pub access: &'static str,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub source: Option<AccountSource>,
    pub message_count: i64,
    pub access: &'static str,
}

/// The one-account guard: importing or choosing is only valid with no
/// active source, or as an Apple Mail retry against the active Apple
/// Mail source (idempotent re-choose). Any active mbox source answers
/// `source_exists` regardless of label — a same-stem retry could
/// otherwise import a different file's contents under the same name.
/// A failed import is not a retry: its rollback removed the row, so
/// the guard passes again. A successful re-import of the same file is
/// a swap by the one-account rule and goes through the wipe.
fn source_guard(active: Option<&ActiveSource>, wanted: SourceKind) -> Result<(), &'static str> {
    match active {
        None => Ok(()),
        Some(current) if current.kind == SourceKind::Apple && wanted == SourceKind::Apple => Ok(()),
        Some(_) => Err(ERR_SOURCE_EXISTS),
    }
}

/// Backend path validation for mbox imports (the webview check is
/// advisory only). Accepts a regular `.mbox` file, or an Apple Mail
/// export package — a folder named `*.mbox` holding the real mailbox
/// file named `mbox` — resolved to that inner file. The registry label
/// comes from the name the user chose (the package's stem), never the
/// inner file. Everything else answers `import_not_mbox`; the raw
/// path never crosses the command boundary.
fn resolve_mbox_source(path: &str) -> Result<(PathBuf, String), &'static str> {
    let wanted = Path::new(path);
    let stem = wanted
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .ok_or(ERR_IMPORT_NOT_MBOX)?;
    let is_mbox_named = |candidate: &Path| {
        candidate
            .extension()
            .is_some_and(|extension| extension == "mbox")
    };
    let canonical = match wanted.canonicalize() {
        Ok(canonical) => canonical,
        // TOCTOU is accepted (single-user local app): the import read
        // re-checks size and parse, so a mid-flight swap fails rather than poisons.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ERR_IMPORT_NOT_MBOX);
        }
        Err(error) => {
            eprintln!(
                "[anymatter:account] import path resolution failed ({})",
                error.kind()
            );
            return Err(ERR_IMPORT_READ);
        }
    };
    if canonical.is_file() && is_mbox_named(&canonical) {
        return Ok((canonical, stem));
    }
    if canonical.is_dir() && is_mbox_named(&canonical) {
        let inner = canonical.join("mbox");
        if inner.is_file() {
            return Ok((inner, stem));
        }
    }
    Err(ERR_IMPORT_NOT_MBOX)
}

fn access_label(probe: &crate::ingest::access::AccessProbe) -> &'static str {
    match probe {
        crate::ingest::access::AccessProbe::Granted(_) => "granted",
        crate::ingest::access::AccessProbe::Denied => "denied",
        crate::ingest::access::AccessProbe::MailAbsent => "mail_absent",
    }
}

fn account_status_snapshot(app: &AppHandle) -> AccountStatus {
    let store = app.try_state::<Store>();
    if let Some(store) = store.as_ref() {
        store.reopen_if_closed_on_disk(crate::store::now_unix_ms());
    }
    let source = store.as_ref().and_then(|store| active_source(store));
    let probe = crate::ingest::access::probe();
    let message_count = store
        .as_ref()
        .map(|store| message_count(store))
        .unwrap_or(0);
    AccountStatus {
        source: source.map(|active| AccountSource {
            kind: active.kind,
            label: active.label,
        }),
        message_count,
        access: access_label(&probe),
    }
}

fn access_status() -> AccessStatus {
    AccessStatus {
        access: access_label(&crate::ingest::access::probe()),
    }
}

fn ensure_open_or_log(store: &Store) -> Result<(), &'static str> {
    store.ensure_open(crate::store::now_unix_ms()).map_err(|_| {
        eprintln!("[anymatter:account] store open failed");
        ERR_STORE_UNAVAILABLE
    })
}

/// The shared command prologue, one deliberate order: state first,
/// then the one-account guard against the registry as it reads, the
/// disk open last — a rejected command never touches the store files.
fn open_guarded_store<'a>(
    app: &'a AppHandle,
    wanted: SourceKind,
) -> Result<tauri::State<'a, Store>, String> {
    let store = app
        .try_state::<Store>()
        .ok_or(ERR_STORE_UNAVAILABLE)
        .map_err(|code| code.to_string())?;
    source_guard(active_source(&store).as_ref(), wanted).map_err(|code| code.to_string())?;
    ensure_open_or_log(&store).map_err(|code| code.to_string())?;
    Ok(store)
}

#[tauri::command]
pub async fn account_status(app: AppHandle) -> Result<AccountStatus, String> {
    // The snapshot takes the store lock and probes the disk; async
    // commands run on async-runtime workers, so this goes to the
    // blocking pool instead of stalling the runtime.
    tauri::async_runtime::spawn_blocking(move || account_status_snapshot(&app))
        .await
        .map_err(|error| format!("[anymatter:account] status task failed: {error}"))
}

#[tauri::command]
pub async fn account_check_access() -> Result<AccessStatus, String> {
    // The probe reads the disk; async commands run on async-runtime
    // workers, so this goes to the blocking pool.
    tauri::async_runtime::spawn_blocking(access_status)
        .await
        .map_err(|error| format!("[anymatter:account] access probe task failed: {error}"))
}

/// Blocking body of `account_choose_apple_mail`: registry reads, the
/// consent-flag write, and the snapshot all touch disk.
fn choose_apple_mail_body(app: &AppHandle) -> Result<AccountStatus, String> {
    let store = open_guarded_store(app, SourceKind::Apple)?;
    if active_source(&store).is_none() {
        insert_active(&store, SourceKind::Apple, APPLE_MAIL_LABEL)
            .map_err(|code| code.to_string())?;
    }
    crate::ingest::start_with_consent(app);
    eprintln!("[anymatter:account] source active (kind=apple)");
    Ok(account_status_snapshot(app))
}

#[tauri::command]
pub async fn account_choose_apple_mail(app: AppHandle) -> Result<AccountStatus, String> {
    // Blocking body: the async runtime worker must not stall on the
    // store and flag IO inside it.
    tauri::async_runtime::spawn_blocking(move || choose_apple_mail_body(&app))
        .await
        .map_err(|error| format!("[anymatter:account] apple choose task failed: {error}"))
        .and_then(|outcome| outcome)
}

/// Blocking body of `account_import_mbox`: path resolution, registry
/// writes, the import transaction, and the rollback all touch disk.
fn import_body(app: &AppHandle, path: &str) -> Result<AccountStatus, String> {
    let (import_path, stem) = resolve_mbox_source(path).map_err(|code| code.to_string())?;
    let store = open_guarded_store(app, SourceKind::Mbox)?;
    let created: ActiveSourceRow =
        insert_active(&store, SourceKind::Mbox, &stem).map_err(|code| code.to_string())?;

    let expected_row_id = created.id;
    let result = crate::import::import_mbox_with_progress(
        &store,
        &import_path,
        crate::import::MailboxKind::Archive,
        &mut |done, total| {
            if progress_emit_due(done, total) {
                let _ = app.emit(ACCOUNT_EVENT, AccountProgress::Importing { done, total });
            }
        },
        &mut || active_source_row_id(&store) == Some(expected_row_id),
    );

    match result {
        Ok(_) => {
            crate::ingest::spawn_kb_loops(app.clone());
            eprintln!("[anymatter:account] source active (kind=mbox)");
            Ok(account_status_snapshot(app))
        }
        Err(error) => {
            let code = import_error_code(&error);
            // The original import code only answers when the rollback
            // took the row with it: a surviving row walls the first-run
            // dialog in on `source_exists`, so it gets its own code.
            match delete_source_row(&store, &created) {
                Ok(()) => Err(code.to_string()),
                Err(rollback_code) => Err(rollback_code.to_string()),
            }
        }
    }
}

#[tauri::command]
pub async fn account_import_mbox(app: AppHandle, path: String) -> Result<AccountStatus, String> {
    // Blocking body: the async runtime worker must not stall on the
    // parse and the single write transaction inside it.
    tauri::async_runtime::spawn_blocking(move || import_body(&app, &path))
        .await
        .map_err(|error| {
            eprintln!("[anymatter:account] import task failed: {error}");
            ERR_IMPORT_FAILED.to_string()
        })
        .and_then(|outcome| outcome)
}

/// Reset-first clear: the full store reset runs before anything is
/// forgotten, so a failed reset leaves the Apple Mail consent flag in
/// place and a later launch can still spawn the mirror loop. Only a
/// completed reset drops the flag.
fn reset_store_then_forget_consent(
    store: &Store,
    forget_consent: &mut dyn FnMut(),
) -> Result<(), &'static str> {
    if let Err(error) = store.reset(crate::store::now_unix_ms()) {
        eprintln!("[anymatter:account] store reset failed: {error}");
        return Err(ERR_STORE_RESET_FAILED);
    }
    forget_consent();
    Ok(())
}

/// Blocking body of `account_clear`: the reset deletes database
/// files, the consent-flag removal and the snapshot touch disk.
fn clear_body(app: &AppHandle) -> Result<AccountStatus, String> {
    let store = app.state::<Store>();
    let mut forget = || crate::ingest::forget_consent(app);
    reset_store_then_forget_consent(&store, &mut forget).map_err(|code| code.to_string())?;
    crate::jobs::reset(app);
    // The ingest phase and stats describe the wiped account; the jobs
    // reset event is followed by the ingest reset event, so the
    // frontend never reconciles the new source against stale progress.
    crate::ingest::reset_state(app);
    eprintln!("[anymatter:account] source cleared");
    Ok(account_status_snapshot(app))
}

/// Replace-by-wipe support: stop everything, run the full reset (the
/// registry lives in the db, so it clears with the rest), drop the
/// consent flag only once the reset succeeded, leave no active
/// source. The loops keep running and skip their ticks while no
/// source is active.
#[tauri::command]
pub async fn account_clear(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<AccountStatus, String> {
    if !crate::store::reset_allowed_from(window.label()) {
        eprintln!("[anymatter:account] account clear rejected (code=clear_not_allowed)");
        return Err(ERR_CLEAR_NOT_ALLOWED.to_string());
    }
    // The destructive body hops to the blocking pool; the window-label
    // guard has already run inline.
    tauri::async_runtime::spawn_blocking(move || clear_body(&app))
        .await
        .map_err(|error| format!("[anymatter:account] clear task failed: {error}"))
        .and_then(|outcome| outcome)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::account::test_support::{open_store, write_consent_flag};
    use crate::import::testdata::two_message_mbox;

    #[test]
    fn guard_admits_fresh_and_apple_retry_only() {
        let apple = ActiveSource {
            kind: SourceKind::Apple,
            label: APPLE_MAIL_LABEL.to_string(),
        };
        let mbox = ActiveSource {
            kind: SourceKind::Mbox,
            label: "Archive".to_string(),
        };
        assert_eq!(source_guard(None, SourceKind::Apple), Ok(()));
        assert_eq!(source_guard(None, SourceKind::Mbox), Ok(()));
        // Apple retry is an idempotent re-choose.
        assert_eq!(source_guard(Some(&apple), SourceKind::Apple), Ok(()));
        // Any active mbox source blocks: a same-stem retry could
        // import a different file's contents under the same label.
        assert_eq!(
            source_guard(Some(&mbox), SourceKind::Mbox),
            Err(ERR_SOURCE_EXISTS)
        );
        assert_eq!(
            source_guard(Some(&mbox), SourceKind::Apple),
            Err(ERR_SOURCE_EXISTS)
        );
        assert_eq!(
            source_guard(Some(&apple), SourceKind::Mbox),
            Err(ERR_SOURCE_EXISTS)
        );
    }

    #[test]
    fn mbox_path_resolution_accepts_file_package_and_rejects_the_rest() {
        let dir = crate::store::testutil::scratch("import-resolve");
        let plain = dir.join("Archive.mbox");
        std::fs::write(&plain, two_message_mbox()).unwrap();

        let (resolved, stem) = resolve_mbox_source(&plain.to_string_lossy()).unwrap();
        assert_eq!(resolved, plain.canonicalize().unwrap());
        assert_eq!(stem, "Archive");

        let package = dir.join("Mail Export.mbox");
        std::fs::create_dir_all(package.join("Messages")).unwrap();
        std::fs::write(package.join("Info.plist"), b"").unwrap();
        std::fs::write(package.join("mbox"), two_message_mbox()).unwrap();
        let (resolved, stem) = resolve_mbox_source(&package.to_string_lossy()).unwrap();
        assert_eq!(resolved, package.join("mbox").canonicalize().unwrap());
        assert_eq!(stem, "Mail Export", "the label keeps the chosen name");

        let bare_dir = dir.join("Broken.mbox");
        std::fs::create_dir_all(&bare_dir).unwrap();
        assert_eq!(
            resolve_mbox_source(&bare_dir.to_string_lossy()),
            Err(ERR_IMPORT_NOT_MBOX),
            "a .mbox-named folder without an inner mbox file is refused"
        );

        let wrong_ext = dir.join("Archive.txt");
        std::fs::write(&wrong_ext, two_message_mbox()).unwrap();
        assert_eq!(
            resolve_mbox_source(&wrong_ext.to_string_lossy()),
            Err(ERR_IMPORT_NOT_MBOX)
        );

        assert_eq!(
            resolve_mbox_source(&dir.join("missing.mbox").to_string_lossy()),
            Err(ERR_IMPORT_NOT_MBOX)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A parent directory that denies traversal reads as a read
    /// failure (`import_read`), not as a format refusal; root sees no
    /// denial, so the assertion is skipped there.
    #[test]
    fn resolver_answers_import_read_for_an_unreadable_path() {
        let dir = crate::store::testutil::scratch("import-resolve-io");
        let inner = dir.join("Locked.mbox");
        std::fs::create_dir_all(&inner).unwrap();
        let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o000);
        std::fs::set_permissions(&dir, permissions).unwrap();
        let outcome = resolve_mbox_source(&inner.to_string_lossy());
        let mut restore = std::fs::metadata(&dir).unwrap().permissions();
        restore.set_mode(0o755);
        std::fs::set_permissions(&dir, restore).unwrap();
        if unsafe { libc::geteuid() } == 0 {
            std::fs::remove_dir_all(&dir).unwrap();
            return;
        }
        assert_eq!(
            outcome,
            Err(ERR_IMPORT_READ),
            "permission denied is a read failure, never import_not_mbox"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_reset_keeps_the_consent_flag() {
        // The chmod-0o500 failure injection needs a non-root euid:
        // root reads and writes straight through the mode bits.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (store, dir) = open_store("clear-reset-first");
        write_consent_flag(&dir);
        let flag = crate::ingest::consent_flag_path(&dir);
        let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o500);
        std::fs::set_permissions(&dir, permissions).unwrap();
        let mut forgotten = false;
        let mut forget = || forgotten = true;
        let outcome = reset_store_then_forget_consent(&store, &mut forget);
        let mut restore = std::fs::metadata(&dir).unwrap().permissions();
        restore.set_mode(0o755);
        std::fs::set_permissions(&dir, restore).unwrap();
        assert_eq!(outcome, Err(ERR_STORE_RESET_FAILED));
        assert!(!forgotten, "consent is only dropped after a full reset");
        assert!(flag.exists(), "a failed reset must not lose the flag");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn successful_reset_forgot_the_consent_flag() {
        let (store, dir) = open_store("clear-success-order");
        write_consent_flag(&dir);
        let flag = crate::ingest::consent_flag_path(&dir);
        let mut forgotten = false;
        let mut forget = || forgotten = true;
        reset_store_then_forget_consent(&store, &mut forget).unwrap();
        assert!(forgotten);
        assert!(flag.exists(), "the helper deletes nothing itself");
    }
}
