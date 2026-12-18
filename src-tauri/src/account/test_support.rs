use rusqlite::params;

use crate::account::registry::{insert_active, SourceKind};
use crate::store::Store;
use std::path::Path;

pub(crate) fn open_store(tag: &str) -> (Store, std::path::PathBuf) {
    let dir = crate::store::testutil::scratch(tag);
    let store = Store::new(dir.join("anymatter.db"));
    store.ensure_open(1_000).unwrap();
    (store, dir)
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
