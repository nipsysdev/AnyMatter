use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter};

use super::clear::rollback_wiped_import;
use super::status::{account_status_snapshot, open_guarded_store, AccountStatus};
use crate::account::errors::{
    import_error_code, ERR_IMPORT_FAILED, ERR_IMPORT_NOT_MBOX, ERR_IMPORT_READ,
};
use crate::account::progress::{progress_emit_due, AccountProgress, ACCOUNT_EVENT};
use crate::account::registry::{
    active_source_row_id, delete_source_row, insert_active, set_source_address, ActiveSourceRow,
    SourceKind,
};

/// Backend path validation for mbox imports (the webview check is
/// advisory only). Accepts a regular `.mbox` file, or an Apple Mail
/// export package — a folder named `*.mbox` holding the real mailbox
/// file named `mbox` — resolved to that inner file. The registry label
/// is the name with its `.mbox` extension, exactly what the dialog
/// showed when the user chose it; the import's own url stem stays the
/// extension-less id-space form. Everything else answers
/// `import_not_mbox`; the raw path never crosses the command boundary.
fn resolve_mbox_source(path: &str) -> Result<(PathBuf, String), &'static str> {
    let wanted = Path::new(path);
    let chosen_name = wanted
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(ERR_IMPORT_NOT_MBOX)?;
    let is_mbox_named = |candidate: &Path| {
        candidate
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mbox"))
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
        return Ok((canonical, chosen_name));
    }
    if canonical.is_dir() && is_mbox_named(&canonical) {
        let Ok(inner) = canonical.join("mbox").canonicalize() else {
            return Err(ERR_IMPORT_NOT_MBOX);
        };
        if inner.is_file() {
            return Ok((inner, chosen_name));
        }
    }
    Err(ERR_IMPORT_NOT_MBOX)
}

/// Tracking for the import's freshness gate, which runs before and
/// after the write transaction: a false answer after a true one means
/// the transaction committed and was then superseded — the undo is
/// the full wipe, not the row rollback.
#[derive(Default)]
pub(super) struct SourceGateState {
    pub(super) saw_current: bool,
    pub(super) superseded_after_write: bool,
}

impl SourceGateState {
    pub(super) fn check(&mut self, source_current: bool) -> bool {
        if source_current {
            self.saw_current = true;
        } else if self.saw_current {
            self.superseded_after_write = true;
        }
        source_current
    }
}

/// Blocking body of `account_import_mbox`: path resolution, registry
/// writes, the import transaction, and the rollback all touch disk.
fn import_body(app: &AppHandle, path: &str) -> Result<AccountStatus, String> {
    let (import_path, label) = resolve_mbox_source(path).map_err(|code| code.to_string())?;
    let store = open_guarded_store(app)?;
    let created: ActiveSourceRow =
        insert_active(&store, SourceKind::Mbox, &label).map_err(|code| code.to_string())?;

    let expected_row_id = created.id;
    let mut gate = SourceGateState::default();
    let result = crate::import::import_mbox_with_progress(
        &store,
        &import_path,
        crate::import::MailboxKind::Archive,
        &mut |done, total| {
            if progress_emit_due(done, total) {
                let _ = app.emit(ACCOUNT_EVENT, AccountProgress::Importing { done, total });
            }
        },
        &mut || gate.check(active_source_row_id(&store) == Some(expected_row_id)),
    );

    match result {
        Ok(report) => {
            // The derived address is presentation metadata: a failed
            // stamp keeps the import's success on the label fallback.
            if let Some(address) = report.owner_address.as_deref() {
                if let Err(code) = set_source_address(&store, created.id, address) {
                    eprintln!("[anymatter:account] address stamp failed (code={code})");
                }
            }
            crate::ingest::spawn_kb_loops(app.clone());
            eprintln!("[anymatter:account] source active (kind=mbox)");
            Ok(account_status_snapshot(app))
        }
        Err(error) => {
            let code = import_error_code(&error);
            // The original import code only answers when the rollback
            // took the row with it: a surviving row walls the first-run
            // dialog in on `source_exists`, so it gets its own code.
            let rollback = if gate.superseded_after_write {
                rollback_wiped_import(&store, &mut || {
                    crate::jobs::reset(app);
                })
            } else {
                delete_source_row(&store, &created)
            };
            match rollback {
                Ok(()) => Err(code.to_string()),
                Err(rollback_code) => Err(rollback_code.to_string()),
            }
        }
    }
}

#[tauri::command]
pub async fn account_import_mbox(app: AppHandle, path: String) -> Result<AccountStatus, String> {
    tauri::async_runtime::spawn_blocking(move || import_body(&app, &path))
        .await
        .map_err(|error| {
            eprintln!("[anymatter:account] import task failed: {error}");
            ERR_IMPORT_FAILED.to_string()
        })
        .and_then(|outcome| outcome)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::import::testdata::two_message_mbox;

    #[test]
    fn mbox_path_resolution_accepts_file_package_and_rejects_the_rest() {
        let scratch = crate::account::test_support::ScratchGuard::new("import-resolve");
        let dir = scratch.path().to_path_buf();
        let plain = dir.join("Archive.mbox");
        std::fs::write(&plain, two_message_mbox()).unwrap();

        let (resolved, label) = resolve_mbox_source(&plain.to_string_lossy()).unwrap();
        assert_eq!(resolved, plain.canonicalize().unwrap());
        assert_eq!(
            label, "Archive.mbox",
            "the registry label carries the .mbox extension, like the dialog's copy"
        );

        let package = dir.join("Mail Export.mbox");
        std::fs::create_dir_all(package.join("Messages")).unwrap();
        std::fs::write(package.join("Info.plist"), b"").unwrap();
        std::fs::write(package.join("mbox"), two_message_mbox()).unwrap();
        let (resolved, label) = resolve_mbox_source(&package.to_string_lossy()).unwrap();
        assert_eq!(resolved, package.join("mbox").canonicalize().unwrap());
        assert_eq!(
            label, "Mail Export.mbox",
            "the label keeps the chosen name, extension included"
        );

        // The inner mbox path is canonicalized and re-checked: a
        // symlinked inner file resolves to its target's identity.
        let linked = dir.join("Linked.mbox");
        std::fs::create_dir_all(&linked).unwrap();
        let target = dir.join("real-corpus.mbox");
        std::fs::write(&target, two_message_mbox()).unwrap();
        std::os::unix::fs::symlink(&target, linked.join("mbox")).unwrap();
        let (resolved, label) = resolve_mbox_source(&linked.to_string_lossy()).unwrap();
        assert_eq!(resolved, target.canonicalize().unwrap());
        assert_eq!(label, "Linked.mbox");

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
    }

    /// Real-world Apple Mail exports present `.mbox` in any letter
    /// case, so the resolution matches the extension without regard
    /// to case, and the registry label keeps the chosen name as-is.
    #[test]
    fn mbox_extension_matches_regardless_of_case() {
        let scratch = crate::account::test_support::ScratchGuard::new("import-resolve-case");
        let dir = scratch.path().to_path_buf();
        let upper = dir.join("Archive.MBOX");
        std::fs::write(&upper, two_message_mbox()).unwrap();
        let (resolved, label) = resolve_mbox_source(&upper.to_string_lossy()).unwrap();
        assert_eq!(resolved, upper.canonicalize().unwrap());
        assert_eq!(label, "Archive.MBOX");

        let mixed = dir.join("Archive.Mbox");
        std::fs::write(&mixed, two_message_mbox()).unwrap();
        let (resolved, label) = resolve_mbox_source(&mixed.to_string_lossy()).unwrap();
        assert_eq!(resolved, mixed.canonicalize().unwrap());
        assert_eq!(label, "Archive.Mbox");

        let lower = dir.join("Archive.mbox");
        std::fs::write(&lower, two_message_mbox()).unwrap();
        let (resolved, label) = resolve_mbox_source(&lower.to_string_lossy()).unwrap();
        assert_eq!(resolved, lower.canonicalize().unwrap());
        assert_eq!(label, "Archive.mbox");
    }

    /// An Apple Mail export package resolves to its inner mbox file,
    /// and the derivation reads the owner from exactly those bytes —
    /// the folder wrapper never hides the headers.
    #[test]
    fn a_package_folder_import_derives_from_the_inner_mbox() {
        let scratch = crate::account::test_support::ScratchGuard::new("package-owner");
        let dir = scratch.path().to_path_buf();
        let package = dir.join("Mail Export.mbox");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("mbox"),
            b"From a@example.test Thu Feb 20 14:04:05 2025\n\
                 Delivered-To: owner@example.test\n\
                 From: a@example.test\n\
                 To: owner@example.test\n\
                 Subject: Root\n\
                 Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
                 \n\
                 Root body.\n\
                 \n\
                 From b@example.test Fri Feb 21 09:00:00 2025\n\
                 Delivered-To: owner@example.test\n\
                 From: b@example.test\n\
                 To: owner@example.test\n\
                 Subject: Second root\n\
                 Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
                 \n\
                 Second body.\n",
        )
        .unwrap();
        let (resolved, label) = resolve_mbox_source(&package.to_string_lossy()).unwrap();
        assert_eq!(label, "Mail Export.mbox");
        let (store, dir) = crate::account::test_support::open_store("package-owner-store");
        let report =
            crate::import::import_mbox(&store, &resolved, crate::import::MailboxKind::Archive)
                .unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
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

    /// The gate flags only the committed-then-superseded shape: a
    /// false answer after a true one. A pre-write supersede (false
    /// first) keeps the registry-row-only rollback.
    #[test]
    fn the_gate_marks_only_a_false_after_a_true_as_superseded_after_write() {
        let mut gate = SourceGateState::default();
        assert!(gate.check(true));
        assert!(!gate.check(false));
        assert!(gate.superseded_after_write);

        let mut pre_write = SourceGateState::default();
        assert!(!pre_write.check(false));
        assert!(
            !pre_write.superseded_after_write,
            "nothing was written, so the row-only rollback applies"
        );
    }
}
