//! Derivation versioning: the mirror and body layers are derivations
//! of the mail database, stamped in `meta`. The open-time reconcile
//! compares stamps against the versions this build knows — a missing
//! stamp is seeded without a wipe (fresh databases and pre-stamp
//! upgrades keep their data); a mismatch wipes the affected layer and
//! rewrites the stamp in one transaction that also records the wipe
//! bookkeeping the status wire reads.
//!
//! PRIVACY: log lines carry scope, layer, and versions only.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::sync::{SyncError, MIRROR_DERIVATION_VERSION};

const META_MIRROR_STAMP: &str = "derivation.mirror";
const META_BODIES_STAMP: &str = "derivation.bodies";
const META_WIPE_LAST_AT: &str = "wipe.last_at";
const META_WIPE_LAST_SCOPE: &str = "wipe.last_scope";

/// Scope of derived data a wipe removes. Full clears the whole mirror
/// (bodies included — the mirror rows are gone); BodiesOnly keeps
/// mirror rows and their stored text, flipping every body back to
/// `pending` so re-extraction overwrites rows one by one (stale text
/// is served until then).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WipeScope {
    Full,
    BodiesOnly,
}

impl WipeScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::BodiesOnly => "bodies",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DerivationReconcile {
    Current,
    Wiped(WipeScope),
}

pub(crate) fn reconcile_derivation_versions(
    conn: &Connection,
    now_ms: u64,
) -> Result<DerivationReconcile, SyncError> {
    let mirror = meta_get(conn, META_MIRROR_STAMP)?;
    let bodies = meta_get(conn, META_BODIES_STAMP)?;
    seed_missing_stamps(conn, mirror.is_none(), bodies.is_none())?;
    if is_stale(mirror.as_deref(), MIRROR_DERIVATION_VERSION) {
        wipe_and_stamp(conn, WipeScope::Full, &mirror.unwrap_or_default(), now_ms)?;
        return Ok(DerivationReconcile::Wiped(WipeScope::Full));
    }
    if is_stale(bodies.as_deref(), BODIES_DERIVATION_VERSION) {
        wipe_and_stamp(
            conn,
            WipeScope::BodiesOnly,
            &bodies.unwrap_or_default(),
            now_ms,
        )?;
        return Ok(DerivationReconcile::Wiped(WipeScope::BodiesOnly));
    }
    Ok(DerivationReconcile::Current)
}

fn is_stale(stamp: Option<&str>, current: &str) -> bool {
    stamp.is_some_and(|v| v != current)
}

fn seed_missing_stamps(
    conn: &Connection,
    mirror_missing: bool,
    bodies_missing: bool,
) -> Result<(), SyncError> {
    if !mirror_missing && !bodies_missing {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    if mirror_missing {
        meta_set(&tx, META_MIRROR_STAMP, MIRROR_DERIVATION_VERSION)?;
    }
    if bodies_missing {
        meta_set(&tx, META_BODIES_STAMP, BODIES_DERIVATION_VERSION)?;
    }
    tx.commit()
}

/// A mirror stamp mismatch destroys bodies too, so the Full rewrite
/// carries both stamps; the wipe, stamp rewrites, and wipe
/// bookkeeping commit or roll back together.
fn wipe_and_stamp(
    conn: &Connection,
    scope: WipeScope,
    stale_version: &str,
    now_ms: u64,
) -> Result<(), SyncError> {
    let (layer, stamps): (&str, &[(&str, &str)]) = match scope {
        WipeScope::Full => (
            "mirror",
            &[
                (META_MIRROR_STAMP, MIRROR_DERIVATION_VERSION),
                (META_BODIES_STAMP, BODIES_DERIVATION_VERSION),
            ],
        ),
        WipeScope::BodiesOnly => ("bodies", &[(META_BODIES_STAMP, BODIES_DERIVATION_VERSION)]),
    };
    let tx = conn.unchecked_transaction()?;
    wipe_in_txn(&tx, scope)?;
    for (key, version) in stamps {
        meta_set(&tx, key, version)?;
    }
    meta_set(&tx, META_WIPE_LAST_AT, &now_ms.to_string())?;
    meta_set(&tx, META_WIPE_LAST_SCOPE, scope.as_str())?;
    tx.commit()?;
    eprintln!(
        "[anymatter:store] derivation wipe (scope={} layer={} from_version={} to_version={})",
        scope.as_str(),
        layer,
        stale_version,
        stamps[0].1
    );
    Ok(())
}

/// Wipe derived rows in the caller's transaction: the mirror tables
/// and job cursors for Full; body states and the body cursor for
/// BodiesOnly. The classification ledger and `meta` are never touched.
fn wipe_in_txn(tx: &Transaction, scope: WipeScope) -> Result<(), SyncError> {
    match scope {
        WipeScope::Full => {
            tx.execute("DELETE FROM conversation_members", [])?;
            tx.execute("DELETE FROM messages", [])?;
            tx.execute("DELETE FROM conversations", [])?;
            tx.execute("DELETE FROM contacts", [])?;
            tx.execute("DELETE FROM mailboxes", [])?;
            tx.execute("DELETE FROM sync_state", [])?;
        }
        WipeScope::BodiesOnly => {
            tx.execute("UPDATE messages SET body_state = 'pending'", [])?;
            tx.execute("DELETE FROM sync_state WHERE k = 'body_cursor'", [])?;
        }
    }
    Ok(())
}

pub(crate) fn wipe_derived(conn: &Connection, scope: WipeScope) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    wipe_in_txn(&tx, scope)?;
    tx.commit()
}

pub(crate) struct LastDerivationWipe {
    pub(crate) unix_ms: u64,
    pub(crate) scope: String,
}

/// Both wipe rows must be present and the timestamp parseable — a
/// partial or malformed record reads as "never wiped".
pub(crate) fn last_derivation_wipe(
    conn: &Connection,
) -> Result<Option<LastDerivationWipe>, SyncError> {
    let at = meta_get(conn, META_WIPE_LAST_AT)?;
    let scope = meta_get(conn, META_WIPE_LAST_SCOPE)?;
    Ok(match (at, scope) {
        (Some(at), Some(scope)) => at
            .parse::<u64>()
            .ok()
            .map(|unix_ms| LastDerivationWipe { unix_ms, scope }),
        _ => None,
    })
}

fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>, SyncError> {
    conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |r| r.get(0))
        .optional()
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fixture;
    use crate::store::ledger::{self, ClassificationSource};
    use crate::store::schema;
    use crate::store::sync::sync_with;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    const MAILBOX: &str = "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
         VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')";
    const MESSAGE: &str =
        "INSERT INTO messages (mail_rowid, mailbox_id, message_id) VALUES (10, 1, 1001)";

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn meta(conn: &Connection, key: &str) -> Option<String> {
        conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |r| r.get(0))
            .optional()
            .unwrap()
    }

    fn set_meta(conn: &Connection, key: &str, value: &str) {
        conn.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )
        .unwrap();
    }

    fn seeded_conn(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        reconcile_derivation_versions(&conn, 1_000).unwrap();
        (conn, dir)
    }

    /// Derived data (mirrored fixture rows with ready bodies, cursors)
    /// plus an authored classification with its pointer.
    fn seed_derived_and_authored(conn: &Connection, mail_db: &std::path::Path) {
        sync_with(conn, mail_db, 100, 100).unwrap();
        conn.execute(
            "INSERT INTO sync_state (k, v) VALUES ('body_cursor', 3)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET body_state = 'ready', body_text = 'synthetic fixture text'
             WHERE mail_rowid <= 3",
            [],
        )
        .unwrap();
        ledger::set_classification(
            conn,
            1001,
            "receipts",
            ClassificationSource::User,
            None,
            None,
            None,
            9_999,
        )
        .unwrap();
    }

    #[test]
    fn fresh_open_is_v4_with_meta_and_current_stamps() {
        let dir = scratch("v4-fresh");
        let db = dir.join("anymatter.db");
        let raw = schema::open(&db).unwrap();
        let tables: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(meta(&raw, META_MIRROR_STAMP), None);
        drop(raw);

        let store = Store::new(db);
        store.ensure_open(1_000).unwrap();
        store.with_conn(|conn| {
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_BODIES_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_WIPE_LAST_AT), None);
            assert_eq!(meta(conn, META_WIPE_LAST_SCOPE), None);
        });
        assert_eq!(store.status().schema_version, 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v3_upgrade_seeds_stamps_without_wiping() {
        let dir = scratch("v3-upgrade-stamps");
        let db = dir.join("anymatter.db");
        let mut legacy = Connection::open(&db).unwrap();
        schema::MIGRATIONS.to_version(&mut legacy, 3).unwrap();
        legacy.execute(MAILBOX, []).unwrap();
        legacy.execute(MESSAGE, []).unwrap();
        legacy
            .execute(
                "INSERT INTO sync_state (k, v) VALUES ('messages_max_rowid', 10)",
                [],
            )
            .unwrap();
        drop(legacy);

        let store = Store::new(db);
        store.ensure_open(1_000).unwrap();
        store.with_conn(|conn| {
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                4
            );
            assert_eq!(count(conn, "messages"), 1);
            assert_eq!(count(conn, "mailboxes"), 1);
            assert_eq!(count(conn, "sync_state"), 1);
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_BODIES_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_WIPE_LAST_SCOPE), None);
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_mirror_stamp_wipes_full() {
        let (conn, dir) = seeded_conn("stale-mirror");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        set_meta(&conn, META_MIRROR_STAMP, "0");

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped(WipeScope::Full));

        for table in [
            "messages",
            "mailboxes",
            "contacts",
            "conversations",
            "conversation_members",
            "sync_state",
        ] {
            assert_eq!(count(&conn, table), 0, "table {table} should be empty");
        }
        assert_eq!(count(&conn, "classifications"), 1);
        assert_eq!(count(&conn, "classification_current"), 1);
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_BODIES_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("20000"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("full"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_bodies_stamp_wipes_bodies_only() {
        let (conn, dir) = seeded_conn("stale-bodies");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        set_meta(&conn, META_BODIES_STAMP, "0");

        let outcome = reconcile_derivation_versions(&conn, 30_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped(WipeScope::BodiesOnly));

        assert_eq!(count(&conn, "messages"), 4);
        assert_eq!(count(&conn, "mailboxes"), 2);
        assert_eq!(count(&conn, "contacts"), 2);
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body_state = 'pending'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending, 4);
        let with_text: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body_text IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(with_text, 3);
        let watermark: Option<i64> = conn
            .query_row(
                "SELECT v FROM sync_state WHERE k = 'messages_max_rowid'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(watermark, Some(4));
        let body_cursor_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_state WHERE k = 'body_cursor'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(body_cursor_rows, 0);
        assert_eq!(count(&conn, "classifications"), 1);
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_BODIES_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("30000"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("bodies"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stale bodies stamp on reopen wipes only the bodies derivation
    /// (authored rows intact, stamps current); a second reopen with
    /// matching stamps wipes nothing.
    #[test]
    fn derivation_bump_keeps_authored_and_second_reopen_is_noop() {
        let dir = scratch("ac-derivation-bump");
        let db = dir.join("anymatter.db");
        let first = Store::new(db.clone());
        first.ensure_open(1_000).unwrap();

        let writer = schema::open(&db).unwrap();
        let fix = fixture::build();
        seed_derived_and_authored(&writer, &fix.db);
        set_meta(&writer, META_BODIES_STAMP, "0");
        drop(writer);

        let second = Store::new(db.clone());
        second.ensure_open(2_000).unwrap();
        second.with_conn(|conn| {
            assert_eq!(count(conn, "classifications"), 1);
            assert_eq!(count(conn, "classification_current"), 1);
            assert!(ledger::effective_classification(conn, 1001)
                .unwrap()
                .is_some());
            assert_eq!(count(conn, "messages"), 4);
            let pending: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM messages WHERE body_state = 'pending'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(pending, 4);
            let body_cursor: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sync_state WHERE k = 'body_cursor'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(body_cursor, 0);
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_BODIES_STAMP).as_deref(), Some("1"));
        });

        second
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'ready' WHERE mail_rowid = 1",
                    [],
                )
            })
            .unwrap()
            .unwrap();

        let third = Store::new(db.clone());
        third.ensure_open(3_000).unwrap();
        third.with_conn(|conn| {
            let ready: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM messages WHERE body_state = 'ready'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(ready, 1);
            assert_eq!(count(conn, "messages"), 4);
            assert_eq!(count(conn, "classifications"), 1);
            assert_eq!(meta(conn, META_WIPE_LAST_AT).as_deref(), Some("2000"));
        });

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_bodies_stamp_alongside_stale_mirror_still_wipes_full() {
        let (conn, dir) = seeded_conn("stale-mirror-missing-bodies");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        conn.execute("DELETE FROM meta WHERE k = ?1", [META_BODIES_STAMP])
            .unwrap();
        set_meta(&conn, META_MIRROR_STAMP, "0");

        let outcome = reconcile_derivation_versions(&conn, 40_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped(WipeScope::Full));
        assert_eq!(count(&conn, "messages"), 0);
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_BODIES_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("full"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn last_derivation_wipe_is_none_when_rows_absent_or_malformed() {
        let (conn, dir) = seeded_conn("wipe-meta-read");
        assert!(last_derivation_wipe(&conn).unwrap().is_none());
        meta_set(&conn, META_WIPE_LAST_SCOPE, "bodies").unwrap();
        assert!(last_derivation_wipe(&conn).unwrap().is_none());
        meta_set(&conn, META_WIPE_LAST_AT, "not-a-number").unwrap();
        assert!(last_derivation_wipe(&conn).unwrap().is_none());
        meta_set(&conn, META_WIPE_LAST_AT, "1234").unwrap();
        let wipe = last_derivation_wipe(&conn).unwrap().unwrap();
        assert_eq!(wipe.unix_ms, 1_234);
        assert_eq!(wipe.scope, "bodies");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
