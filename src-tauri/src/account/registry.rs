use rusqlite::params;
use serde::Serialize;

use crate::store::Store;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Apple,
    Mbox,
}

impl SourceKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Mbox => "mbox",
        }
    }

    fn from_db(value: &str) -> Option<Self> {
        match value {
            "apple" => Some(Self::Apple),
            "mbox" => Some(Self::Mbox),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ActiveSource {
    pub kind: SourceKind,
    pub label: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSource {
    pub kind: SourceKind,
    pub label: String,
}

pub(crate) fn active_source(store: &Store) -> Option<ActiveSource> {
    use rusqlite::OptionalExtension;
    store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT kind, label FROM sources WHERE active = 1 LIMIT 1",
                [],
                |row| {
                    Ok(ActiveSource {
                        kind: SourceKind::from_db(&row.get::<_, String>(0)?)
                            .expect("sources.kind is CHECK-constrained"),
                        label: row.get(1)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
        })
        .flatten()
}

pub(crate) fn insert_active(store: &Store, kind: SourceKind, label: &str) -> Result<(), String> {
    let now = crate::store::now_unix_ms();
    let written = store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES (?1, ?2, 1, ?3)",
                params![kind.as_str(), label, now as i64],
            )
        })
        .ok_or_else(|| "store not open".to_string())?
        .map(|_| ());
    written.map_err(|e| format!("source insert failed: {e}"))
}

/// Remove the registry row a failed import left behind. The guard
/// guarantees the command created it (no same-label retry row is ever
/// deleted here).
pub(crate) fn delete_active_mbox(store: &Store) {
    let _ = store.with_conn(|conn| {
        conn.execute("DELETE FROM sources WHERE active = 1 AND kind = 'mbox'", [])
    });
}

pub(crate) fn message_count(store: &Store) -> i64 {
    store
        .with_conn(|conn| conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)))
        .and_then(|count| count.ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::account::test_support::open_store;
    use crate::import::testdata::two_message_mbox;

    #[test]
    fn fresh_db_has_no_active_source() {
        let (store, dir) = open_store("registry-empty");
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn insert_then_read_round_trips_the_source() {
        let (store, dir) = open_store("registry-roundtrip");
        insert_active(&store, SourceKind::Mbox, "Archive 2024").unwrap();
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Archive 2024");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_active_row_is_rejected_by_code_and_by_index() {
        let (store, dir) = open_store("registry-one-active");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        assert!(insert_active(&store, SourceKind::Mbox, "Archive").is_err());
        // The partial unique index backstops a bypass of the check.
        let duplicate = store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES ('mbox', 'Archive', 1, 1)",
                [],
            )
        });
        assert!(duplicate.unwrap().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_wipes_the_registry() {
        let (store, dir) = open_store("registry-reset");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        store.reset(2_000).unwrap();
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_reports_live_progress_counts() {
        let (store, dir) = open_store("import-progress");
        let mbox = dir.join("Fixture Export.mbox");
        std::fs::write(&mbox, two_message_mbox()).unwrap();
        let mut calls: Vec<(u64, u64)> = Vec::new();
        let report = crate::import::import_mbox_with_progress(
            &store,
            &mbox,
            crate::import::MailboxKind::Archive,
            &mut |done, total| calls.push((done, total)),
        )
        .unwrap();
        assert_eq!(report.messages, 2);
        assert_eq!(
            calls.first(),
            Some(&(0, 2)),
            "pre-count fires before writing"
        );
        assert_eq!(calls.last(), Some(&(2, 2)), "final call reports the total");
        assert_eq!(calls.iter().map(|(done, _)| *done).max(), Some(2));
        let done_sequence: Vec<u64> = calls.iter().map(|(done, _)| *done).collect();
        assert_eq!(
            done_sequence,
            vec![0, 1, 2],
            "done advances one per message"
        );
        assert_eq!(message_count(&store), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleting_a_failed_import_leaves_no_source() {
        let (store, dir) = open_store("import-rollback");
        insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        delete_active_mbox(&store);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
