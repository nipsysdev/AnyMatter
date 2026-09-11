//! Derivation versioning, split by layer. The mirror is stamped
//! wholesale: a `derivation.mirror` stamp in `meta` (decimal integer
//! as text) records the version of the rows as a set, and the open-time
//! reconcile compares it against this build — a missing stamp seeds at
//! version 1 (but wipes at later versions when data is present: an
//! unstamped data-bearing store has unknown provenance), an older or
//! unparseable stamp wipes the mirror and rewrites the stamp, and a
//! newer stamp is a downgrade served as-is so older and newer builds
//! never ping-pong wipes.
//!
//! Bodies are versioned per row instead: every derived write stamps
//! `messages.body_version`, stale rows simply stay claimable by the
//! ordinary backfill, and no open-time bodies wipe exists — a
//! `BODIES_DERIVATION_VERSION` bump sweeps rows incrementally with the
//! old text served until each row is overwritten (legacy
//! `derivation.bodies` meta rows are inert leftovers). Re-derivation
//! is still surfaced: when stale ready rows exist at open, wipe
//! bookkeeping with scope `bodies` is recorded so the main-window
//! notice fires; mirror wipes record scope `full`.
//!
//! PRIVACY: log lines carry scope, layer, and versions only; stored
//! stamps are hand-editable text and are truncated before logging.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
use crate::store::sync::{SyncError, MIRROR_DERIVATION_VERSION};

pub(crate) const META_MIRROR_STAMP: &str = "derivation.mirror";
const META_WIPE_LAST_AT: &str = "wipe.last_at";
const META_WIPE_LAST_SCOPE: &str = "wipe.last_scope";
const WIPE_SCOPE_FULL: &str = "full";
const WIPE_SCOPE_BODIES: &str = "bodies";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DerivationReconcile {
    Current,
    Wiped,
}

pub(crate) fn reconcile_derivation_versions(
    conn: &Connection,
    now_ms: u64,
) -> Result<DerivationReconcile, SyncError> {
    let has_data = mirror_has_rows(conn)?;
    let mirror = meta_get(conn, META_MIRROR_STAMP)?;
    let mirror_action = stamp_action(mirror.as_deref(), MIRROR_DERIVATION_VERSION, has_data);
    if mirror_action == StampAction::Wipe {
        wipe_and_stamp(conn, mirror.as_deref(), now_ms)?;
        return Ok(DerivationReconcile::Wiped);
    }
    // A downgrade is the one Keep that must not even evaluate the
    // bodies re-derivation check: this build's notion of stale is
    // wrong for newer data.
    if is_downgrade(mirror.as_deref(), MIRROR_DERIVATION_VERSION) {
        eprintln!(
            "[anymatter:store] derivation downgrade (layer=mirror from_version={} to_version={}) — serving as-is, bodies layer skipped",
            display_version(mirror.as_deref()),
            MIRROR_DERIVATION_VERSION
        );
        return Ok(DerivationReconcile::Current);
    }
    if mirror_action == StampAction::Seed {
        seed_stamp(conn, META_MIRROR_STAMP, MIRROR_DERIVATION_VERSION)?;
    }
    record_bodies_rederivation_bookkeeping(conn, now_ms)?;
    Ok(DerivationReconcile::Current)
}

/// What the mirror stamp tells this build to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StampAction {
    /// Missing on a build at version 1 (or with no data): write the
    /// stamp, keep the rows.
    Seed,
    /// Older than this build, unparseable, or missing with data of
    /// unknown provenance: wipe and rewrite.
    Wipe,
    /// Current — or newer, which is a downgrade: serve as-is.
    Keep,
}

fn stamp_action(stored: Option<&str>, current: u64, has_data: bool) -> StampAction {
    let Some(stored) = stored else {
        return if current > 1 && has_data {
            StampAction::Wipe
        } else {
            StampAction::Seed
        };
    };
    match stored.trim().parse::<u64>() {
        Ok(n) if n >= current => StampAction::Keep,
        Ok(_) | Err(_) => StampAction::Wipe,
    }
}

/// A downgrade is the one Keep that must not trigger any rewrite.
fn is_downgrade(stored: Option<&str>, current: u64) -> bool {
    stored.is_some_and(|v| v.trim().parse::<u64>().is_ok_and(|n| n > current))
}

/// Existence probe on mirror rows — cheap at open, and decides whether
/// a missing stamp faces data of unknown provenance.
fn mirror_has_rows(conn: &Connection) -> Result<bool, SyncError> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM messages)", [], |r| r.get(0))
}

/// Stored stamps are hand-editable text; a bloated meta row must not
/// flood the log.
fn display_version(stored: Option<&str>) -> String {
    match stored {
        Some(v) => v.chars().take(32).collect(),
        None => "none".to_string(),
    }
}

fn seed_stamp(conn: &Connection, key: &str, version: u64) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    meta_set(&tx, key, &version.to_string())?;
    tx.commit()
}

/// Ready rows this build would re-derive are the honest definition of
/// "re-processing your mail": pending rows are ordinary first-time
/// work, terminal rows are never re-claimed, and newer stamps belong
/// to a newer build. When such rows exist, record the wipe
/// bookkeeping (scope `bodies`) the status wire reads, so the
/// main-window notice fires with zero frontend changes. Check and
/// write share one transaction; a clean store writes nothing.
fn record_bodies_rederivation_bookkeeping(conn: &Connection, now_ms: u64) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    let stale: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM messages
               WHERE body_state = 'ready'
                 AND (body_version IS NULL OR body_version < {BODIES_DERIVATION_VERSION}))"
        ),
        [],
        |r| r.get(0),
    )?;
    if stale {
        meta_set(&tx, META_WIPE_LAST_AT, &now_ms.to_string())?;
        meta_set(&tx, META_WIPE_LAST_SCOPE, WIPE_SCOPE_BODIES)?;
        eprintln!(
            "[anymatter:store] bodies re-derivation pending (scope=bodies to_version={BODIES_DERIVATION_VERSION})"
        );
    }
    tx.commit()
}

/// The mirror wipe destroys bodies too (the rows are gone); the wipe,
/// stamp rewrite, and wipe bookkeeping commit or roll back together.
/// Re-mirrored rows arrive NULL-version and the backfill sweeps them.
fn wipe_and_stamp(
    conn: &Connection,
    stored_version: Option<&str>,
    now_ms: u64,
) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    wipe_in_txn(&tx)?;
    meta_set(
        &tx,
        META_MIRROR_STAMP,
        &MIRROR_DERIVATION_VERSION.to_string(),
    )?;
    meta_set(&tx, META_WIPE_LAST_AT, &now_ms.to_string())?;
    meta_set(&tx, META_WIPE_LAST_SCOPE, WIPE_SCOPE_FULL)?;
    tx.commit()?;
    eprintln!(
        "[anymatter:store] derivation wipe (scope=full layer=mirror from_version={} to_version={})",
        display_version(stored_version),
        MIRROR_DERIVATION_VERSION
    );
    Ok(())
}

/// Wipe the Apple-mirrored rows and job cursors in the caller's
/// transaction. Imported rows are not re-derivable from any source,
/// so they survive: messages keep their origin='import' mailboxes,
/// conversations and members keep the reserved band. The
/// classification ledger and `meta` are never touched.
fn wipe_in_txn(tx: &Transaction) -> Result<(), SyncError> {
    tx.execute(
        "DELETE FROM conversation_members WHERE conversation_id < ?1",
        params![IMPORT_CONVERSATION_BAND_BASE],
    )?;
    tx.execute(
        "DELETE FROM messages
          WHERE mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE origin = 'apple')
             OR mailbox_id NOT IN (SELECT mail_rowid FROM mailboxes)",
        [],
    )?;
    tx.execute(
        "DELETE FROM conversations WHERE conversation_id < ?1",
        params![IMPORT_CONVERSATION_BAND_BASE],
    )?;
    tx.execute("DELETE FROM contacts", [])?;
    tx.execute("DELETE FROM mailboxes WHERE origin = 'apple'", [])?;
    tx.execute("DELETE FROM sync_state", [])?;
    Ok(())
}

pub(crate) fn wipe_derived(conn: &Connection) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    wipe_in_txn(&tx)?;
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
    use crate::import::import_mbox_bytes;
    use crate::ingest::fixture;
    use crate::store::body_sync::BODY_CURSOR_KEY;
    use crate::store::ledger::{self, ClassificationSource};
    use crate::store::schema;
    use crate::store::sync::{sync_tick, sync_with, SyncTick};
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

    fn seeded_conn(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        reconcile_derivation_versions(&conn, 1_000).unwrap();
        (conn, dir)
    }

    /// Derived data (mirrored fixture rows with ready bodies of
    /// unknown provenance — the pre-v5 legacy shape — plus cursors)
    /// and an authored classification with its pointer.
    fn seed_derived_and_authored(conn: &Connection, mail_db: &std::path::Path) {
        sync_with(conn, mail_db, 100, 100).unwrap();
        conn.execute(
            "INSERT INTO sync_state (k, v) VALUES (?1, 3)",
            [BODY_CURSOR_KEY],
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

    fn ready_body_text(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE body_state = 'ready'
               AND body_text = 'synthetic fixture text'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn fresh_open_is_v9_with_mirror_stamp_and_no_bookkeeping() {
        let dir = scratch("v7-fresh");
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
            11
        );
        assert_eq!(meta(&raw, META_MIRROR_STAMP), None);
        drop(raw);

        let store = Store::new(db);
        store.ensure_open(1_000).unwrap();
        store.with_conn(|conn| {
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_WIPE_LAST_AT), None);
            assert_eq!(meta(conn, META_WIPE_LAST_SCOPE), None);
        });
        assert_eq!(store.status().schema_version, 11);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v3_upgrade_seeds_mirror_stamp_without_wiping() {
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
                11
            );
            assert_eq!(count(conn, "messages"), 1);
            assert_eq!(count(conn, "mailboxes"), 1);
            assert_eq!(count(conn, "sync_state"), 1);
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_WIPE_LAST_SCOPE), None);
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_mirror_stamp_wipes_full() {
        let (conn, dir) = seeded_conn("stale-mirror");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        meta_set(&conn, META_MIRROR_STAMP, "0").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped);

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
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("20000"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("full"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn wipe_scope_mbox() -> Vec<u8> {
        "From ann@example.test Thu Feb 20 14:04:05 2025\n\
         From: ann@example.test\n\
         To: ben@example.test\n\
         Subject: Scope root\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <root@example.test>\n\
         \n\
         Root body.\n\
         \n\
         From bob@example.test Fri Feb 21 09:00:00 2025\n\
         From: bob@example.test\n\
         Subject: Re: Scope root\n\
         Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
         Message-ID: <reply@example.test>\n\
         In-Reply-To: <root@example.test>\n\
         \n\
         Reply body.\n\
         \n\
         From news@example.test Sat Feb 22 10:00:00 2025\n\
         From: newsletter@example.test\n\
         Subject: Scope digest\n\
         \n\
         Digest body.\n"
            .to_string()
            .into_bytes()
    }

    /// The derivation wipe is origin-scoped: Apple rows are
    /// re-derivable by re-syncing and go; imported rows have no
    /// source path and stay, band conversations and members included.
    #[test]
    fn derivation_wipe_removes_apple_rows_but_imports_survive() {
        let dir = scratch("wipe-scope");
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 4);

        let report = import_mbox_bytes(&store, &wipe_scope_mbox(), "wipe-scope").unwrap();
        assert_eq!(report.messages, 3);
        assert_eq!(report.conversations, 2);

        store
            .with_conn(|conn| meta_set(conn, META_MIRROR_STAMP, "0"))
            .unwrap()
            .unwrap();
        let outcome = store
            .with_conn(|conn| reconcile_derivation_versions(conn, 20_000))
            .unwrap()
            .unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped);

        store
            .with_conn(|conn| {
                let apple_messages: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE mailbox_id IN
                           (SELECT mail_rowid FROM mailboxes WHERE origin = 'apple')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(apple_messages, 0);
                assert_eq!(count(conn, "messages"), 3);
                assert_eq!(count(conn, "conversation_members"), 3);
                let band_conversations: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM conversations WHERE conversation_id >= ?1",
                        [IMPORT_CONVERSATION_BAND_BASE],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(band_conversations, 2);
                assert_eq!(count(conn, "conversations"), 2);
                let import_mailboxes: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM mailboxes WHERE origin = 'import'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(import_mailboxes, 1);
                assert_eq!(count(conn, "contacts"), 0);
            })
            .unwrap();

        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 7);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Stale ready rows at open record scope='bodies' bookkeeping so
    /// the main-window notice fires, but wipe nothing — the sweep
    /// overwrites rows in place. Once every ready row carries the
    /// current stamp, opens write no further bookkeeping.
    #[test]
    fn stale_ready_rows_record_bookkeeping_then_go_quiet() {
        let (conn, dir) = seeded_conn("bodies-bookkeeping");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);
        assert_eq!(count(&conn, "messages"), 4);
        assert_eq!(ready_body_text(&conn), 3);
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("20000"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("bodies"));
        assert_eq!(count(&conn, "classifications"), 1);

        conn.execute(
            "UPDATE messages SET body_version = ?1 WHERE body_state = 'ready'",
            [BODIES_DERIVATION_VERSION as i64],
        )
        .unwrap();
        reconcile_derivation_versions(&conn, 30_000).unwrap();
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("20000"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pending-only fresh mirror is first-time work, not
    /// re-processing: no bookkeeping.
    #[test]
    fn pending_only_mirror_records_no_bookkeeping() {
        let (conn, dir) = seeded_conn("pending-only");
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        assert_eq!(count(&conn, "messages"), 4);

        let outcome = reconcile_derivation_versions(&conn, 2_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);
        assert_eq!(meta(&conn, META_WIPE_LAST_AT), None);
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A leftover `derivation.bodies` stamp from a pre-v5 build is
    /// inert: never read, never rewritten, never a wipe.
    #[test]
    fn legacy_bodies_stamp_is_inert() {
        let (conn, dir) = seeded_conn("legacy-bodies-stamp");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        meta_set(&conn, "derivation.bodies", "0").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 40_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);
        assert_eq!(count(&conn, "messages"), 4);
        assert_eq!(ready_body_text(&conn), 3);
        assert_eq!(meta(&conn, "derivation.bodies").as_deref(), Some("0"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("bodies"));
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

    #[test]
    fn stamp_action_decides_seed_wipe_and_downgrade_keep() {
        use StampAction::{Keep, Seed, Wipe};
        let cases: &[(Option<&str>, u64, bool, StampAction)] = &[
            (None, 1, false, Seed),
            (None, 1, true, Seed),
            (None, 2, false, Seed),
            // Missing stamp with data at a later version: the data's
            // provenance is unknown.
            (None, 2, true, Wipe),
            (Some("1"), 1, true, Keep),
            (Some("2"), 2, false, Keep),
            (Some("0"), 1, true, Wipe),
            (Some("1"), 2, false, Wipe),
            // Newer stamps are downgrades: serve, never wipe.
            (Some("99"), 2, true, Keep),
            (Some("2"), 1, false, Keep),
            // Unparseable stamps self-heal through a wipe.
            (Some("garbage"), 1, true, Wipe),
            (Some(""), 2, false, Wipe),
            (Some("1.5"), 1, true, Wipe),
            // Whitespace padding trims to a valid stamp; only garbage
            // wipes.
            (Some(" 1"), 1, false, Keep),
            (Some(" 1 "), 1, true, Keep),
        ];
        for (stored, current, has_data, expected) in cases {
            assert_eq!(
                stamp_action(*stored, *current, *has_data),
                *expected,
                "stored={stored:?} current={current} has_data={has_data}"
            );
        }
    }

    /// A newer mirror stamp is a downgrade: rows stay, stamps are not
    /// rewritten, no bookkeeping appears — even with stale ready body
    /// rows present, this build's notion of stale is wrong for newer
    /// data.
    #[test]
    fn newer_stamp_downgrade_serves_as_is_and_writes_no_bookkeeping() {
        let (conn, dir) = seeded_conn("downgrade-serve");
        let fix = fixture::build();
        seed_derived_and_authored(&conn, &fix.db);
        meta_set(&conn, META_MIRROR_STAMP, "99").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 50_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);

        assert_eq!(count(&conn, "messages"), 4);
        assert_eq!(count(&conn, "mailboxes"), 2);
        assert_eq!(count(&conn, "classifications"), 1);
        assert_eq!(ready_body_text(&conn), 3);
        let body_cursor_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_state WHERE k = ?1",
                [BODY_CURSOR_KEY],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(body_cursor_rows, 1);
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("99"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT), None);
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
