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
#[path = "registry_tests.rs"]
mod tests;
