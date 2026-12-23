use tauri::{AppHandle, Manager};

use super::status::{account_status_snapshot, AccountStatus};
use crate::account::errors::{ERR_CLEAR_NOT_ALLOWED, ERR_STORE_RESET_FAILED};
use crate::store::Store;

/// Undo path for a superseded import whose write transaction
/// committed into the store a wipe had already replaced: the user's
/// clear asked for a wipe, so the undo performs the same full reset
/// the clear performs (store reset, then the jobs reset). A
/// registry-row-only rollback would leave the imported mail rows
/// behind, and a later launch's backfill would resurrect the account
/// from them.
pub(super) fn rollback_wiped_import(
    store: &Store,
    reset_side_effects: &mut dyn FnMut(),
) -> Result<(), &'static str> {
    if store.reset(crate::store::now_unix_ms()).is_err() {
        // Store::reset's error text can embed the db path; the log
        // carries the code only.
        eprintln!("[anymatter:account] superseded import reset failed (code=store_reset_failed)");
        return Err(ERR_STORE_RESET_FAILED);
    }
    reset_side_effects();
    Ok(())
}

/// The clear's full store reset: the registry lives in the db, so it
/// clears with everything else. The error text can embed the db path;
/// the log carries the code only.
fn reset_store(store: &Store) -> Result<(), &'static str> {
    if store.reset(crate::store::now_unix_ms()).is_err() {
        eprintln!("[anymatter:account] store reset failed (code=store_reset_failed)");
        return Err(ERR_STORE_RESET_FAILED);
    }
    Ok(())
}

/// Blocking body of `account_clear`: the reset deletes database
/// files and the snapshot touches disk.
fn clear_body(app: &AppHandle) -> Result<AccountStatus, String> {
    let store = app.state::<Store>();
    reset_store(&store).map_err(|code| code.to_string())?;
    crate::jobs::reset(app);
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
        .map_err(|error| {
            eprintln!("[anymatter:account] clear task failed: {error}");
            ERR_STORE_RESET_FAILED.to_string()
        })
        .and_then(|outcome| outcome)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::super::import::SourceGateState;
    use super::*;
    use crate::account::registry::{active_source, insert_active, message_count, SourceKind};
    use crate::import::testdata::two_message_mbox;

    #[test]
    fn failed_reset_answers_the_stable_code() {
        // The chmod-0o500 failure injection needs a non-root euid:
        // root reads and writes straight through the mode bits.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (store, dir) = crate::account::test_support::open_store("clear-reset-failure");
        let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o500);
        std::fs::set_permissions(&dir, permissions).unwrap();
        let outcome = reset_store(&store);
        let mut restore = std::fs::metadata(&dir).unwrap().permissions();
        restore.set_mode(0o755);
        std::fs::set_permissions(&dir, restore).unwrap();
        assert_eq!(outcome, Err(ERR_STORE_RESET_FAILED));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A clear that lands while the import is parsing must not leave
    /// the import's write committed into the fresh post-wipe store
    /// under a registry-row-only rollback — the undo performs the
    /// full wipe the user asked for, or the next launch's backfill
    /// would resurrect the account from the surviving mail rows.
    #[test]
    fn a_superseded_after_write_import_resets_the_whole_store() {
        let (store, scratch) =
            crate::account::test_support::open_store_guarded("import-superseded-reset");
        let dir = scratch.path().to_path_buf();
        insert_active(&store, SourceKind::Mbox, "Archive.mbox").unwrap();
        let mbox = dir.join("Archive.mbox");
        std::fs::write(&mbox, two_message_mbox()).unwrap();

        // The freshness gate answers true at the pre-write check and
        // false after the write — the shape of a wipe landing
        // mid-parse.
        let mut gate = SourceGateState::default();
        let mut first_gate = true;
        let outcome = crate::import::import_mbox_with_progress(
            &store,
            &mbox,
            crate::import::MailboxKind::Archive,
            &mut |_, _| {},
            &mut || {
                let source_current = first_gate;
                first_gate = false;
                gate.check(source_current)
            },
        );
        assert_eq!(outcome, Err(crate::import::ImportError::Superseded));
        assert!(
            gate.superseded_after_write,
            "the committed-then-superseded shape is recognized"
        );
        assert_eq!(
            message_count(&store),
            2,
            "the write committed into the store before the supersede"
        );

        let mut side_effects = 0;
        rollback_wiped_import(&store, &mut || side_effects += 1).unwrap();
        assert_eq!(
            side_effects, 1,
            "the jobs reset follows the store reset, like the clear"
        );
        let table_count = |sql: &str| -> i64 {
            store
                .with_conn(|conn| conn.query_row(sql, [], |count_row| count_row.get::<_, i64>(0)))
                .unwrap()
                .unwrap()
        };
        assert_eq!(message_count(&store), 0, "no imported mail survives");
        assert_eq!(table_count("SELECT COUNT(*) FROM mailboxes"), 0);
        assert_eq!(table_count("SELECT COUNT(*) FROM sources"), 0);
        assert_eq!(active_source(&store), None);
    }
}
