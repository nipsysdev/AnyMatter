use rusqlite::params;

use crate::store::Store;
use std::path::Path;

pub(crate) fn open_store(tag: &str) -> (Store, std::path::PathBuf) {
    let dir = crate::store::testutil::scratch(tag);
    let store = Store::new(dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    (store, dir)
}

/// Scratch dir with Drop cleanup: the dir is removed when the guard
/// drops, so a failed assert cannot leak a store into the temp tree.
/// Tests that chmod the dir to inject failures must restore the mode
/// before the last assertion, or the drop's removal silently fails.
pub(crate) struct ScratchGuard {
    path: std::path::PathBuf,
}

impl ScratchGuard {
    pub(crate) fn new(tag: &str) -> Self {
        Self {
            path: crate::store::testutil::scratch(tag),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A store inside a `ScratchGuard`, paired so the test holds one value
/// and cleans up on every exit path.
pub(crate) fn open_store_guarded(tag: &str) -> (Store, ScratchGuard) {
    let scratch = ScratchGuard::new(tag);
    let store = Store::new(scratch.path().join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    (store, scratch)
}

pub(crate) fn insert_mailbox(store: &Store, mail_rowid: i64, url: &str, origin: &str) {
    store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, change_identifier, origin)
                 VALUES (?1, ?2, '', ?3, 'inbox', NULL, ?4)",
                params![mail_rowid, url, url, origin],
            )
        })
        .unwrap()
        .unwrap();
}

pub(crate) fn write_consent_flag(dir: &Path) {
    std::fs::write(crate::ingest::consent_flag_path(dir), b"").unwrap();
}
