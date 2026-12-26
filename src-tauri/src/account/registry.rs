use rusqlite::params;
use serde::Serialize;

use crate::store::Store;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Mbox,
}

impl SourceKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Mbox => "mbox",
        }
    }

    fn from_db(value: &str) -> Option<Self> {
        match value {
            "mbox" => Some(Self::Mbox),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ActiveSource {
    pub kind: SourceKind,
    pub label: String,
    pub address: Option<String>,
}

/// The full identity captured at insert: the rollback may only ever delete THIS row, even if a
/// wipe + re-insert later reused the id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ActiveSourceRow {
    pub id: i64,
    pub label: String,
    pub created_at_unix_ms: i64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSource {
    pub kind: SourceKind,
    pub label: String,
    /// The mailbox owner's derived email address; None keeps the label
    /// as the source's identity.
    pub address: Option<String>,
}

/// Row identity and kind read together; every consumer runs one query shape.
pub(crate) fn active_source_row(store: &Store) -> Option<(ActiveSource, i64)> {
    use rusqlite::OptionalExtension;
    let read = store.with_conn(|conn| {
        conn.query_row(
            "SELECT kind, label, address, id FROM sources WHERE active = 1 LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()
    });
    let row = match read {
        Some(Ok(row)) => row,
        // A read failure (schema mismatch, locked db) reads as absent
        // only once it is named — never swallowed.
        Some(Err(error)) => {
            let sql_code = error.sqlite_error_code();
            eprintln!("[anymatter:account] active source read failed (sql_code={sql_code:?})");
            None
        }
        None => None,
    };
    row.and_then(
        |(kind, label, address, id)| match SourceKind::from_db(&kind) {
            Some(parsed_kind) => Some((
                ActiveSource {
                    kind: parsed_kind,
                    label,
                    address,
                },
                id,
            )),
            None => {
                eprintln!("[anymatter:account] active source kind not recognized — ignored");
                None
            }
        },
    )
}

pub(crate) fn active_source(store: &Store) -> Option<ActiveSource> {
    active_source_row(store).map(|(active, _)| active)
}

pub(crate) fn active_source_row_id(store: &Store) -> Option<i64> {
    active_source_row(store).map(|(_, id)| id)
}

/// Stable error codes only: the raw sqlite/open detail goes to stderr, the code reaches the
/// webview. A lost check-then-insert race lands on the partial unique index and answers
/// `source_exists`.
pub(crate) fn insert_active(
    store: &Store,
    kind: SourceKind,
    label: &str,
) -> Result<ActiveSourceRow, &'static str> {
    use super::errors::{ERR_SOURCE_EXISTS, ERR_SOURCE_STORE, ERR_STORE_UNAVAILABLE};
    let now = crate::store::now_unix_ms();
    let written = store.with_conn(|conn| -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO sources (kind, label, active, created_at_unix_ms)
             VALUES (?1, ?2, 1, ?3)",
            params![kind.as_str(), label, now as i64],
        )?;
        Ok(conn.last_insert_rowid())
    });
    match written {
        None => {
            eprintln!("[anymatter:account] source insert failed: store closed");
            Err(ERR_STORE_UNAVAILABLE)
        }
        Some(Err(e)) => {
            let unique_race =
                e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation);
            let sql_code = e.sqlite_error_code();
            eprintln!("[anymatter:account] source insert failed (sql_code={sql_code:?})");
            if unique_race {
                Err(ERR_SOURCE_EXISTS)
            } else {
                Err(ERR_SOURCE_STORE)
            }
        }
        Some(Ok(id)) => Ok(ActiveSourceRow {
            id,
            label: label.to_string(),
            created_at_unix_ms: now as i64,
        }),
    }
}

/// Rollback matches by the FULL identity captured at insert, not the id — a wipe can make SQLite reuse ids, and
/// a row a different, later command created must never be deleted. A failed or store-closed first attempt gets
/// one reopen-and-retry; when even that leaves the row behind, the dedicated `rollback_failed` code answers —
/// never report the import failure as if the row were gone.
pub(crate) fn delete_source_row(store: &Store, row: &ActiveSourceRow) -> Result<(), &'static str> {
    use super::errors::ERR_ROLLBACK_FAILED;
    let delete = || -> Option<rusqlite::Result<usize>> {
        store.with_conn(|conn| {
            conn.execute(
                "DELETE FROM sources WHERE id = ?1 AND label = ?2 AND created_at_unix_ms = ?3",
                params![row.id, row.label, row.created_at_unix_ms],
            )
        })
    };
    if matches!(delete(), Some(Ok(_))) {
        return Ok(());
    }
    if store.ensure_open(crate::store::now_unix_ms()).is_err() {
        eprintln!("[anymatter:account] rollback failed (code=store_unavailable)");
        return Err(ERR_ROLLBACK_FAILED);
    }
    match delete() {
        Some(Ok(_)) => Ok(()),
        Some(Err(error)) => {
            let sql_code = error.sqlite_error_code();
            eprintln!(
                "[anymatter:account] rollback failed (code=rollback_failed, sql_code={sql_code:?})"
            );
            Err(ERR_ROLLBACK_FAILED)
        }
        None => {
            eprintln!("[anymatter:account] rollback failed (code=store_unavailable)");
            Err(ERR_ROLLBACK_FAILED)
        }
    }
}

pub(crate) fn set_source_address(
    store: &Store,
    row_id: i64,
    address: &str,
) -> Result<(), &'static str> {
    use super::errors::{ERR_SOURCE_STORE, ERR_STORE_UNAVAILABLE};
    let written = store.with_conn(|conn| -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE sources SET address = ?1 WHERE id = ?2",
            rusqlite::params![address, row_id],
        )
    });
    match written {
        // A 0-row UPDATE means the stamp never happened: the stamp
        // contract must answer, never report silent success.
        Some(Ok(0)) => {
            eprintln!("[anymatter:account] address stamp failed (code=no_row_stamped)");
            Err(ERR_SOURCE_STORE)
        }
        Some(Ok(_)) => Ok(()),
        Some(Err(error)) => {
            let sql_code = error.sqlite_error_code();
            eprintln!("[anymatter:account] address stamp failed (sql_code={sql_code:?})");
            Err(ERR_SOURCE_STORE)
        }
        None => {
            eprintln!("[anymatter:account] address stamp failed: store closed");
            Err(ERR_STORE_UNAVAILABLE)
        }
    }
}

pub(crate) fn message_count(store: &Store) -> i64 {
    store
        .with_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM messages", [], |message_row| {
                message_row.get(0)
            })
        })
        .and_then(|count| count.ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::errors::{
        ERR_ROLLBACK_FAILED, ERR_SOURCE_EXISTS, ERR_SOURCE_STORE, ERR_STORE_UNAVAILABLE,
    };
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
        assert_eq!(
            active.address, None,
            "a fresh row starts on the label fallback"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_active_row_answers_the_stable_code_and_the_index_backstops() {
        let (store, dir) = open_store("registry-one-active");
        insert_active(&store, SourceKind::Mbox, "Archive 2023").unwrap();
        assert_eq!(
            insert_active(&store, SourceKind::Mbox, "Archive"),
            Err(ERR_SOURCE_EXISTS),
            "a lost check-then-insert race maps to the stable code, never raw sqlite text"
        );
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
    fn the_derived_address_round_trips_through_the_active_row() {
        let (store, dir) = open_store("registry-address");
        let created = insert_active(&store, SourceKind::Mbox, "Archive.mbox").unwrap();
        set_source_address(&store, created.id, "owner@example.test").unwrap();
        let active = active_source(&store).unwrap();
        assert_eq!(active.address.as_deref(), Some("owner@example.test"));
        assert_eq!(
            active.label, "Archive.mbox",
            "the label is untouched by the address stamp"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_address_stamp_on_a_missing_row_answers_an_error() {
        let (store, dir) = open_store("registry-address-missing-row");
        assert_eq!(
            set_source_address(&store, 42, "owner@example.test"),
            Err(ERR_SOURCE_STORE),
            "a 0-row UPDATE is never reported as a stamp"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_closed_store_insert_answers_the_stable_code() {
        let dir = crate::store::testutil::scratch("registry-closed");
        let store = Store::new(dir.join("anymatter.db"));
        assert_eq!(
            insert_active(&store, SourceKind::Mbox, "Archive"),
            Err(ERR_STORE_UNAVAILABLE)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_wipes_the_registry() {
        let (store, dir) = open_store("registry-reset");
        insert_active(&store, SourceKind::Mbox, "Archive 2023").unwrap();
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
            &mut || true,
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
    fn an_unknown_kind_row_answers_none_instead_of_panicking() {
        let (store, dir) = open_store("registry-unknown-kind");
        store
            .with_conn(|conn| {
                // The column is CHECK-constrained, so the bad row needs
                // the constraint off for the insert alone.
                conn.execute("PRAGMA ignore_check_constraints = ON", [])?;
                let inserted = conn.execute(
                    "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                     VALUES ('carrier-pigeon', 'Archive', 1, 1)",
                    [],
                );
                conn.execute("PRAGMA ignore_check_constraints = OFF", [])?;
                inserted
            })
            .unwrap()
            .unwrap();
        assert_eq!(active_source(&store), None);
        assert_eq!(active_source_row_id(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_deletes_only_the_row_it_created() {
        let (store, dir) = open_store("import-rollback-scoped");
        let created = insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        // A row a different, later command created: distinct identity,
        // parked inactive because the unique index holds one active row.
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                     VALUES ('mbox', 'Later Import', 0, 999)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        delete_source_row(&store, &created).unwrap();
        assert_eq!(
            active_source(&store),
            None,
            "the failed import's own row is gone"
        );
        let survivors = |store: &Store| -> i64 {
            store
                .with_conn(|conn| {
                    conn.query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))
                })
                .unwrap()
                .unwrap()
        };
        assert_eq!(survivors(&store), 1, "the other command's row survives");
        // A near-miss identity (same id and label, different created_at) must not delete either.
        let stale = ActiveSourceRow {
            created_at_unix_ms: created.created_at_unix_ms + 1,
            ..created.clone()
        };
        delete_source_row(&store, &stale).unwrap();
        assert_eq!(
            survivors(&store),
            1,
            "a mismatched identity deletes nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_failure_answers_the_dedicated_code_instead_of_silence() {
        let (store, dir) = open_store("rollback-failure");
        let created = insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        // The delete itself fails, and the reopen-and-retry fails the
        // same way — the row survives and the caller must hear it.
        store
            .with_conn(|conn| conn.execute("DROP TABLE sources", []))
            .unwrap()
            .unwrap();
        assert_eq!(
            delete_source_row(&store, &created),
            Err(ERR_ROLLBACK_FAILED),
            "a failed rollback is never reported as clean"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_with_an_unopenable_store_answers_the_dedicated_code() {
        let dir = crate::store::testutil::scratch("rollback-unopenable");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        // Neither the first attempt nor the reopen can reach the row: the failure must be
        // answered, never swallowed.
        let store = Store::new(blocker.join("anymatter.db"));
        let row = ActiveSourceRow {
            id: 1,
            label: "Fixture Export".to_string(),
            created_at_unix_ms: 1,
        };
        assert_eq!(
            delete_source_row(&store, &row),
            Err(ERR_ROLLBACK_FAILED),
            "an unopenable store cannot pretend the rollback happened"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
