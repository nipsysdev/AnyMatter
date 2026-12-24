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
//! The KB projection is stamped wholesale like the mirror, under
//! `derivation.kb` with the same stamp law: a missing stamp seeds at
//! version 1 and wipes at later versions when data is present
//! (unknown provenance); an older or unparseable stamp wipes the
//! projection tables (scope `kb`) so the rebuild reprojects from the
//! authored ledger and facts. The correction ledger
//! (`entity_events`, `matter_status_events`), the address-id map
//! (`entity_id_assignments`), and `action_items` are authored and
//! survive every wipe; a mirror wipe (`full`) empties the
//! projection too and stamps both layers in one transaction.
//!
//! The occasions layer follows the same wholesale stamp law under
//! `derivation.occasions`, reconciled after the KB and type floor
//! (matters must exist before series can be detected): a wipe drops
//! every auto assignment, flips an auto tag a user assignment still
//! references to authored ('user') instead of deleting it, deletes
//! the remaining auto tags, and re-detects.
//!
//! PRIVACY: log lines carry scope, layer, and versions only; stored
//! stamps are hand-editable text and are truncated before logging.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::occasions::{detect_occasions, OCCASION_DERIVATION_VERSION};
use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
use crate::store::sync::{SyncError, MIRROR_DERIVATION_VERSION};
use crate::store::typefloor::{sweep_typefloor, TYPE_FLOOR_DERIVATION_VERSION};

pub(crate) const META_MIRROR_STAMP: &str = "derivation.mirror";
pub(crate) const META_KB_STAMP: &str = "derivation.kb";
pub(crate) const META_TYPEFLOOR_STAMP: &str = "derivation.typefloor";
const META_OCCASIONS_STAMP: &str = "derivation.occasions";
const META_WIPE_LAST_AT: &str = "wipe.last_at";
const META_WIPE_LAST_SCOPE: &str = "wipe.last_scope";
const WIPE_SCOPE_FULL: &str = "full";
const WIPE_SCOPE_BODIES: &str = "bodies";
const WIPE_SCOPE_KB: &str = "kb";

/// Version of the KB projection as a set; the projection engine
/// owns the rows, this stamp owns their lifecycle.
pub(crate) const KB_DERIVATION_VERSION: u64 = 1;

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
    reconcile_kb_stamp(conn, now_ms)?;
    reconcile_typefloor_stamp(conn, now_ms)?;
    reconcile_occasions_stamp(conn, now_ms)?;
    Ok(DerivationReconcile::Current)
}

/// The KB projection under the mirror stamp law, its own stamp: a
/// missing stamp seeds at version 1 (wiping at later versions, where
/// unstamped data has unknown provenance); an older or unparseable
/// stamp wipes (scope `kb`). The wipe, stamp rewrite, and wipe
/// bookkeeping commit together; the rebuild engine repopulates
/// immediately — no background tick exists.
fn reconcile_kb_stamp(conn: &Connection, now_ms: u64) -> Result<(), SyncError> {
    let has_data = kb_has_rows(conn)?;
    let stored = meta_get(conn, META_KB_STAMP)?;
    match stamp_action(stored.as_deref(), KB_DERIVATION_VERSION, has_data) {
        StampAction::Seed => {
            seed_stamp(conn, META_KB_STAMP, KB_DERIVATION_VERSION)?;
            heal_empty_projection(conn, now_ms)
        }
        StampAction::Wipe => {
            let tx = conn.unchecked_transaction()?;
            wipe_kb_in_txn(&tx)?;
            meta_set(&tx, META_KB_STAMP, &KB_DERIVATION_VERSION.to_string())?;
            meta_set(&tx, META_WIPE_LAST_AT, &now_ms.to_string())?;
            meta_set(&tx, META_WIPE_LAST_SCOPE, WIPE_SCOPE_KB)?;
            tx.commit()?;
            eprintln!(
                "[anymatter:store] derivation wipe (scope=kb layer=kb from_version={} to_version={})",
                display_version(stored.as_deref()),
                KB_DERIVATION_VERSION
            );
            crate::store::kb::rebuild_kb(conn, now_ms)?;
            Ok(())
        }
        StampAction::Keep => heal_empty_projection(conn, now_ms),
    }
}

/// The type floor under the same stamp law, its own stamp: Seed
/// stamps and sweeps; Wipe drops every rules-stamped type pointer
/// (history rows stay — the ledger is append-only), stamps, and
/// sweeps; Keep does nothing. Deliberately not wired onto the
/// mirror-wipe early return above: a full wipe keeps the stamp, the
/// re-mirror re-stamps each row incrementally at sniff time, and the
/// next open's Keep is correct.
fn reconcile_typefloor_stamp(conn: &Connection, _now_ms: u64) -> Result<(), SyncError> {
    let has_data = typefloor_has_rows(conn)?;
    let stored = meta_get(conn, META_TYPEFLOOR_STAMP)?;
    match stamp_action(stored.as_deref(), TYPE_FLOOR_DERIVATION_VERSION, has_data) {
        StampAction::Seed => {
            seed_stamp(conn, META_TYPEFLOOR_STAMP, TYPE_FLOOR_DERIVATION_VERSION)?;
            sweep_typefloor_logged(conn)
        }
        StampAction::Wipe => {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM classification_current WHERE kind = 'type' AND source = 'rules'",
                [],
            )?;
            meta_set(
                &tx,
                META_TYPEFLOOR_STAMP,
                &TYPE_FLOOR_DERIVATION_VERSION.to_string(),
            )?;
            tx.commit()?;
            eprintln!(
                "[anymatter:store] derivation wipe (scope=typefloor layer=typefloor from_version={} to_version={})",
                display_version(stored.as_deref()),
                TYPE_FLOOR_DERIVATION_VERSION
            );
            sweep_typefloor_logged(conn)
        }
        StampAction::Keep => Ok(()),
    }
}

/// The sweep's one log line, at the reconcile call site: counts
/// only, never content (privacy law).
fn sweep_typefloor_logged(conn: &Connection) -> Result<(), SyncError> {
    let count = sweep_typefloor(conn)?;
    eprintln!("[anymatter:store] type floor swept (count={count})");
    Ok(())
}

/// Existence probe on the type floor's own derived rows — the rules
/// pointers a missing stamp at a later version would face as data of
/// unknown provenance.
fn typefloor_has_rows(conn: &Connection) -> Result<bool, SyncError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM classification_current
           WHERE kind = 'type' AND source = 'rules')",
        [],
        |r| r.get(0),
    )
}

/// The occasions layer under the same stamp law, its own stamp:
/// Seed stamps and detects; Wipe drops every auto assignment, flips
/// auto tags still referenced by a user assignment to authored
/// ('user') instead of deleting them, deletes the remaining auto
/// tags, stamps, and detects again; Keep — current or newer, the
/// shared downgrade law — serves as-is. Deliberately not wired onto
/// the mirror-wipe early return above (the typefloor law): matters
/// re-materialize at identical ids from the ledger, so the next
/// open's Keep is correct.
fn reconcile_occasions_stamp(conn: &Connection, now_ms: u64) -> Result<(), SyncError> {
    let has_data = occasions_have_derived_rows(conn)?;
    let stored = meta_get(conn, META_OCCASIONS_STAMP)?;
    match stamp_action(stored.as_deref(), OCCASION_DERIVATION_VERSION, has_data) {
        StampAction::Seed => {
            seed_stamp(conn, META_OCCASIONS_STAMP, OCCASION_DERIVATION_VERSION)?;
            detect_occasions_logged(conn, now_ms)
        }
        StampAction::Wipe => {
            let tx = conn.unchecked_transaction()?;
            tx.execute("DELETE FROM matter_occasion_tags WHERE source = 'auto'", [])?;
            tx.execute(
                "UPDATE occasion_tags SET origin = 'user'
                   WHERE origin = 'auto'
                     AND id IN (SELECT occasion_tag_id FROM matter_occasion_tags)",
                [],
            )?;
            tx.execute("DELETE FROM occasion_tags WHERE origin = 'auto'", [])?;
            meta_set(
                &tx,
                META_OCCASIONS_STAMP,
                &OCCASION_DERIVATION_VERSION.to_string(),
            )?;
            tx.commit()?;
            eprintln!(
                "[anymatter:store] derivation wipe (scope=occasions layer=occasions from_version={} to_version={})",
                display_version(stored.as_deref()),
                OCCASION_DERIVATION_VERSION
            );
            detect_occasions_logged(conn, now_ms)
        }
        StampAction::Keep => Ok(()),
    }
}

/// Stamp `derivation.occasions` FIRST, in its own committed
/// transaction, ahead of a detect the caller is about to run. The
/// detector owns its single transaction and `unchecked_transaction`
/// cannot nest, so the stamp cannot join the detect's commit;
/// stamping first closes the crash window from the other side — a
/// crash before the detect's commit leaves a stamped store (rows
/// either pre-rebuild or the detector's idempotent output), never
/// derived rows a later open would treat as unknown provenance and
/// wipe. A newer stamp stays untouched: the downgrade law serves it
/// as-is. An older or garbage stamp re-seeds here, never wipes —
/// `reconcile_occasions_stamp` owns the wipe.
pub(crate) fn stamp_occasions(conn: &Connection) -> Result<(), SyncError> {
    let stored = meta_get(conn, META_OCCASIONS_STAMP)?;
    if !is_downgrade(stored.as_deref(), OCCASION_DERIVATION_VERSION) {
        seed_stamp(conn, META_OCCASIONS_STAMP, OCCASION_DERIVATION_VERSION)?;
    }
    Ok(())
}

/// The detector's one log line, shared by the reconcile arms and the
/// post-rebuild hook: counts only, never matter names (matter names
/// are message-derived PII).
pub(crate) fn detect_occasions_logged(conn: &Connection, now_ms: u64) -> Result<(), SyncError> {
    let counts = detect_occasions(conn, now_ms)?;
    eprintln!(
        "[anymatter:store] occasions detected (minted={} attached={} pruned={})",
        counts.minted, counts.attached, counts.pruned
    );
    Ok(())
}

/// Existence probe on the occasions layer's own derived rows — the
/// auto tags and assignments a missing stamp at a later version
/// would face as data of unknown provenance.
fn occasions_have_derived_rows(conn: &Connection) -> Result<bool, SyncError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM occasion_tags WHERE origin = 'auto')
            OR EXISTS(SELECT 1 FROM matter_occasion_tags WHERE source = 'auto')",
        [],
        |r| r.get(0),
    )
}

/// An empty projection over a non-empty mirror OR correction ledger
/// is unprojected, not authored emptiness (matters live in the
/// ledger and need no mirror rows): rebuild it now. Open-time
/// reconcile is the only projection trigger besides the explicit
/// call.
fn heal_empty_projection(conn: &Connection, now_ms: u64) -> Result<(), SyncError> {
    if !kb_has_rows(conn)? && (mirror_has_rows(conn)? || ledger_has_events(conn)?) {
        crate::store::kb::rebuild_kb(conn, now_ms)?;
    }
    Ok(())
}

/// Existence probe on the correction ledger: matters re-materialize
/// from `entity_events` alone, so ledger rows gate the heal exactly
/// like mirror rows do.
fn ledger_has_events(conn: &Connection) -> Result<bool, SyncError> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM entity_events)", [], |r| {
        r.get(0)
    })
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

/// Existence probe on the KB projection: every projection row hangs
/// off an `entities` row, so one probe answers for the layer.
fn kb_has_rows(conn: &Connection) -> Result<bool, SyncError> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM entities)", [], |r| r.get(0))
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

/// The mirror wipe destroys bodies too (the rows are gone); the KB
/// projection goes with it (the wipe, both stamp rewrites, and wipe
/// bookkeeping commit or roll back together). Re-mirrored rows arrive
/// NULL-version and the backfill sweeps them; the KB rebuild
/// reprojects from the surviving ledger and facts.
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
    meta_set(&tx, META_KB_STAMP, &KB_DERIVATION_VERSION.to_string())?;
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

/// The KB projection tables a `kb`-scope wipe empties wholesale: the
/// rebuild engine reallocates every row deterministically, so rows
/// are never partially retained. The correction ledger
/// (`entity_events`, `matter_status_events`), the address-id map
/// (`entity_id_assignments`), and `action_items` are authored and
/// never appear here.
pub(crate) const KB_PROJECTION_TABLES: &[&str] = &[
    "persons",
    "shared_mailboxes",
    "organizations",
    "matters",
    "matter_members",
    "person_sightings",
    "entity_links",
    "entity_aliases",
    "entities",
];

pub(crate) fn wipe_kb_in_txn(tx: &Transaction) -> Result<(), SyncError> {
    for table in KB_PROJECTION_TABLES {
        tx.execute(&format!("DELETE FROM {table}"), [])?;
    }
    // The projection's AUTOINCREMENT sequences restart with the
    // tables so from-scratch rebuilds stay byte-identical; the
    // authored AUTOINCREMENT tables never appear here.
    let has_sequence: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
           WHERE type = 'table' AND name = 'sqlite_sequence')",
        [],
        |r| r.get(0),
    )?;
    if has_sequence {
        tx.execute(
            "DELETE FROM sqlite_sequence WHERE name IN ('entity_aliases','entity_links')",
            [],
        )?;
    }
    Ok(())
}

/// Wipe the Apple-mirrored rows and job cursors in the caller's
/// transaction. Imported rows are not re-derivable from any source,
/// so they survive: messages keep their origin='import' mailboxes,
/// conversations and members keep the reserved band. The KB
/// projection is wiped wholesale. Embeddings follow their message
/// (bodies law: per-row stamps, never a wipe of their own). The
/// classification ledger, KB correction ledger, action items, and
/// `meta` are never touched.
fn wipe_in_txn(tx: &Transaction) -> Result<(), SyncError> {
    tx.execute(
        "DELETE FROM conversation_members WHERE conversation_id < ?1",
        params![IMPORT_CONVERSATION_BAND_BASE],
    )?;
    // A message survives iff an import-owned mailbox owns it; orphans count as Apple-derived.
    tx.execute(
        "DELETE FROM messages
           WHERE mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE origin = 'apple')
              OR mailbox_id NOT IN (SELECT mail_rowid FROM mailboxes)",
        [],
    )?;
    // Embedding rows outlive their message only until here: the vec0
    // rowid space is opaque, so message_id metadata maps rows back for
    // the delete. Imported messages survive above and keep theirs.
    tx.execute(
        "DELETE FROM message_embeddings
           WHERE message_id NOT IN (SELECT message_id FROM messages)",
        [],
    )?;
    tx.execute(
        "DELETE FROM message_vectors
           WHERE message_id NOT IN (SELECT message_id FROM messages)",
        [],
    )?;
    tx.execute(
        "DELETE FROM conversations WHERE conversation_id < ?1",
        params![IMPORT_CONVERSATION_BAND_BASE],
    )?;
    tx.execute("DELETE FROM contacts", [])?;
    tx.execute("DELETE FROM mailboxes WHERE origin = 'apple'", [])?;
    tx.execute("DELETE FROM sync_state", [])?;
    wipe_kb_in_txn(tx)?;
    Ok(())
}

/// Full derived wipe (messages, rollups, sync state, KB projection)
/// in one transaction — the test-seeding reset entry point.
#[cfg(test)]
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
    use crate::import::testdata::three_message_mbox;
    use crate::import::{import_mbox_bytes, MailboxKind};
    use crate::ingest::fixture;
    use crate::store::body_sync::BODY_CURSOR_KEY;
    use crate::store::ledger::{self, ClassificationKind, ClassificationSource};
    use crate::store::occasions::{
        assign_occasion_tag, create_occasion_tag, delete_occasion_tag, detect_occasions,
        unassign_occasion_tag,
    };
    use crate::store::schema;
    use crate::store::test_support::{sync_tick, sync_with, SyncTick};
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
            ClassificationKind::Type,
            "receipt",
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
            29
        );
        assert_eq!(meta(&raw, META_MIRROR_STAMP), None);
        assert_eq!(meta(&raw, META_KB_STAMP), None);
        drop(raw);

        let store = Store::new(db);
        store.ensure_open(1_000).unwrap();
        store.with_conn(|conn| {
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_KB_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_WIPE_LAST_AT), None);
            assert_eq!(meta(conn, META_WIPE_LAST_SCOPE), None);
        });
        assert_eq!(store.status().schema_version, 29);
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
                29
            );
            assert_eq!(count(conn, "messages"), 1);
            assert_eq!(count(conn, "mailboxes"), 1);
            assert_eq!(count(conn, "sync_state"), 1);
            assert_eq!(meta(conn, META_MIRROR_STAMP).as_deref(), Some("1"));
            assert_eq!(meta(conn, META_KB_STAMP).as_deref(), Some("1"));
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

        let report = import_mbox_bytes(
            &store,
            &three_message_mbox(),
            "wipe-scope",
            MailboxKind::Archive,
        )
        .unwrap();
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

    /// One row in every KB table: the projection (entities, type
    /// details, members, sightings, links, aliases) plus the authored
    /// correction ledger, status events, and action items.
    fn seed_kb_projection_and_authored(conn: &Connection) {
        conn.execute(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
              VALUES (1, 'person', 1, 1), (5, 'matter', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO persons (entity_id, display_name, display_source)
              VALUES (1, 'Alice Martin', 'signature')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matters (entity_id, name, summary, status)
              VALUES (5, 'Estate transfer', '', 'active')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_status_events (matter_entity_id, from_status, to_status, at_unix_ms, source)
              VALUES (5, NULL, 'active', 1, 'model')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_aliases
                (entity_id, kind, value, source_rfc_message_id, rule, confidence, created_at_unix_ms)
              VALUES (1, 'address', 'alice@example.test', '<a@example.test>', 'from_header', 'exact', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_id_assignments (address, entity_id)
              VALUES ('alice@example.test', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_events (at_unix_ms, kind, winner_entity_id, loser_entity_id, source)
              VALUES (1, 'merge', 1, 2, 'user')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_members (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
              VALUES (5, 42, 'model', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO action_items
                (assignee_entity_id, matter_entity_id, description, status, source,
                 created_at_unix_ms, updated_at_unix_ms)
              VALUES (1, 5, 'Send notary letter', 'open', 'model', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO person_sightings (entity_id, message_id, direction, role, conversation_id, date_unix)
              VALUES (1, 1001, 'in', 'from', 42, 1740000000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_links (from_entity_id, to_entity_id, relation, temporal_status, source, created_at_unix_ms)
              VALUES (1, 5, 'works_on', 'unscoped', 'model', 1)",
            [],
        )
        .unwrap();
    }

    fn assert_kb_authored_survives(conn: &Connection) {
        for table in [
            "entity_events",
            "matter_status_events",
            "action_items",
            "entity_id_assignments",
        ] {
            assert_eq!(count(conn, table), 1, "authored table {table} survives");
        }
    }

    /// The kb wipe law: an older `derivation.kb` stamp empties every
    /// projection table while the correction ledger, status events,
    /// and action items survive; the stamp rewrites and the wipe
    /// records scope `kb`.
    #[test]
    fn stale_kb_stamp_wipes_projection_only() {
        let (conn, dir) = seeded_conn("stale-kb");
        seed_kb_projection_and_authored(&conn);
        meta_set(&conn, META_KB_STAMP, "0").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);

        for table in KB_PROJECTION_TABLES {
            assert_eq!(count(&conn, table), 0, "projection table {table} emptied");
        }
        assert_kb_authored_survives(&conn);
        assert_eq!(meta(&conn, META_KB_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT).as_deref(), Some("20000"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("kb"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A missing kb stamp over projection rows at version 1 seeds
    /// rather than wipes — the version the stamp law reserves wipes
    /// for (missing-with-data has unknown provenance only from
    /// version 2 on, the same rule the mirror stamp follows).
    #[test]
    fn missing_kb_stamp_with_projection_data_seeds_at_version_1() {
        let (conn, dir) = seeded_conn("missing-kb-stamp");
        seed_kb_projection_and_authored(&conn);
        conn.execute("DELETE FROM meta WHERE k = ?1", [META_KB_STAMP])
            .unwrap();

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);

        assert_eq!(count(&conn, "entities"), 2);
        assert_eq!(count(&conn, "entity_links"), 1);
        assert_kb_authored_survives(&conn);
        assert_eq!(meta(&conn, META_KB_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT), None);
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A newer kb stamp is a downgrade: the projection is served
    /// as-is, no wipe, no bookkeeping.
    #[test]
    fn newer_kb_stamp_serves_projection_as_is() {
        let (conn, dir) = seeded_conn("newer-kb-stamp");
        seed_kb_projection_and_authored(&conn);
        meta_set(&conn, META_KB_STAMP, "99").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Current);

        assert_eq!(count(&conn, "entities"), 2);
        assert_eq!(count(&conn, "entity_links"), 1);
        assert_kb_authored_survives(&conn);
        assert_eq!(meta(&conn, META_KB_STAMP).as_deref(), Some("99"));
        assert_eq!(meta(&conn, META_WIPE_LAST_AT), None);
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The full mirror wipe swallows the KB projection with it, but
    /// the authored KB surfaces survive; both stamps rewrite and the
    /// wipe records scope `full`.
    #[test]
    fn mirror_full_wipe_empties_kb_projection_and_preserves_authored() {
        let (conn, dir) = seeded_conn("full-wipe-kb");
        seed_kb_projection_and_authored(&conn);
        meta_set(&conn, META_MIRROR_STAMP, "0").unwrap();

        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped);

        for table in KB_PROJECTION_TABLES {
            assert_eq!(count(&conn, table), 0, "projection table {table} emptied");
        }
        assert_kb_authored_survives(&conn);
        assert_eq!(meta(&conn, META_MIRROR_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_KB_STAMP).as_deref(), Some("1"));
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE).as_deref(), Some("full"));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The embedding cascade rides the mirror wipe's origin scoping:
    /// vectors and bookkeeping follow their messages — Apple-mirrored
    /// rows go (vec0 rowids are opaque, message_id metadata maps them
    /// for the delete), imported rows with negative message ids
    /// survive — and no row orphans in either table afterwards.
    #[test]
    fn mirror_wipe_cascades_embeddings_by_origin() {
        use crate::store::schema::EMBEDDING_DIMS;
        use crate::store::vec;

        let (conn, dir) = seeded_conn("wipe-embeddings");
        for (rowid, origin) in [(1, "apple"), (2, "import")] {
            conn.execute(
                "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
                  VALUES (?1, 'imap://t/mbox' || ?1, 'acct', 'INBOX', 'inbox', ?2)",
                params![rowid, origin],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, conversation_id)
              VALUES (10, 1, 1001, 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, conversation_id)
              VALUES (11, 2, -5, ?1)",
            params![IMPORT_CONVERSATION_BAND_BASE],
        )
        .unwrap();
        let one_chunk = vec![vec![0.5; EMBEDDING_DIMS]];
        let two_chunks = vec![vec![0.25; EMBEDDING_DIMS], vec![0.5; EMBEDDING_DIMS]];
        vec::upsert_embeddings_for_message(&conn, 1001, 10, "model-hash", 1, 1, &one_chunk)
            .unwrap();
        vec::upsert_embeddings_for_message(
            &conn,
            -5,
            IMPORT_CONVERSATION_BAND_BASE,
            "model-hash",
            1,
            1,
            &two_chunks,
        )
        .unwrap();
        assert_eq!(count(&conn, "message_vectors"), 3);

        meta_set(&conn, META_MIRROR_STAMP, "0").unwrap();
        let outcome = reconcile_derivation_versions(&conn, 20_000).unwrap();
        assert_eq!(outcome, DerivationReconcile::Wiped);

        assert_eq!(count(&conn, "messages"), 1);
        assert_eq!(count(&conn, "message_embeddings"), 1);
        assert_eq!(count(&conn, "message_vectors"), 2);
        for table in ["message_embeddings", "message_vectors"] {
            let orphans: i64 = conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {table}
                          WHERE message_id NOT IN (SELECT message_id FROM messages)"
                    ),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(orphans, 0, "no orphans in {table}");
        }
        // The vec0 table stays queryable after the metadata-keyed delete.
        let hits = vec::knn_search(
            &conn,
            &[0.25; EMBEDDING_DIMS],
            1,
            Some(IMPORT_CONVERSATION_BAND_BASE),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, -5);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The heal gate counts the correction ledger: an empty projection
    /// over a ledger (no mirror rows at all) still rebuilds at open,
    /// because matters and members are ledger-derived.
    #[test]
    fn ledger_only_store_heals_empty_projection_on_open() {
        let (conn, dir) = seeded_conn("heal-ledger-only");
        conn.execute(
            "INSERT INTO entity_events
                (at_unix_ms, kind, matter_entity_id, conversation_id, payload, source)
              VALUES (1, 'matter_file', 5, 42, '{}', 'user')",
            [],
        )
        .unwrap();
        assert_eq!(count(&conn, "entities"), 0);

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        assert_eq!(
            count(&conn, "matters"),
            1,
            "the ledger alone reprojections its matter"
        );
        let members: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM matter_members WHERE matter_entity_id = 5",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(members, 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two yearly matters with dated messages via member
    /// conversations — enough for the occasions detector to mint one
    /// auto tag.
    fn seed_occasion_matters(conn: &Connection) {
        const DAY: i64 = 86_400;
        const MID_2024: i64 = 1_704_067_200 + 152 * DAY;
        conn.execute(MAILBOX, []).unwrap();
        for (entity, name, offset) in [
            (9001, "Annual report 2024", 0i64),
            (9002, "Annual report 2025", 365),
        ] {
            conn.execute(
                "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
                 VALUES (?1, 'matter', 1, 1)",
                params![entity],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO matters (entity_id, name, summary, status)
                 VALUES (?1, ?2, '', 'active')",
                params![entity, name],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO matter_members
                     (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
                 VALUES (?1, ?1, 'model', 1)",
                params![entity],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages
                     (mail_rowid, mailbox_id, message_id, conversation_id, date_received)
                 VALUES (?1, 1, ?2, ?1, ?3)",
                params![entity, entity * 10, MID_2024 + offset * DAY],
            )
            .unwrap();
        }
    }

    /// A missing occasions stamp on a data-bearing store seeds at
    /// version 1 (version 1 never wipes) and detects.
    #[test]
    fn missing_occasions_stamp_seeds_and_detects() {
        let (conn, dir) = seeded_conn("occasions-seed");
        seed_occasion_matters(&conn);
        conn.execute("DELETE FROM meta WHERE k = ?1", [META_OCCASIONS_STAMP])
            .unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        assert_eq!(meta(&conn, META_OCCASIONS_STAMP).as_deref(), Some("1"));
        assert_eq!(count(&conn, "occasion_tags"), 1);
        assert_eq!(count(&conn, "matter_occasion_tags"), 2);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The occasions wipe law: auto assignments go, an auto tag a
    /// user assignment still references flips to 'user' and
    /// survives, the remaining auto tags delete, the user tag is
    /// untouched, and the detector re-derives over the surviving
    /// vocabulary (the flipped tag re-attaches without a mint; the
    /// deleted one re-mints).
    #[test]
    fn stale_occasions_stamp_wipes_auto_rows_flips_and_rederives() {
        let (conn, dir) = seeded_conn("occasions-wipe");
        seed_occasion_matters(&conn);
        create_occasion_tag(&conn, "Estate transfer", 10_000).unwrap();
        detect_occasions(&conn, 10_000).unwrap();
        let annual: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // The user attached the annual tag to one matter: that
        // assignment is authored and its tag must survive the wipe.
        conn.execute(
            "UPDATE matter_occasion_tags SET source = 'user' WHERE matter_entity_id = 9001",
            [],
        )
        .unwrap();
        meta_set(&conn, META_OCCASIONS_STAMP, "0").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        assert_eq!(meta(&conn, META_OCCASIONS_STAMP).as_deref(), Some("1"));
        let estate: (String, i64) = conn
            .query_row(
                "SELECT origin, created_at_unix_ms FROM occasion_tags
                  WHERE name = 'Estate transfer'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(estate, ("user".to_string(), 10_000));
        let annual_after: (String, String) = conn
            .query_row(
                "SELECT origin, name FROM occasion_tags WHERE id = ?1",
                params![annual],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            annual_after,
            ("user".to_string(), "Annual report".to_string()),
            "the user-referenced auto tag flipped instead of deleting"
        );
        let annual_assignments: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT matter_entity_id, source FROM matter_occasion_tags
                      WHERE occasion_tag_id = ?1 ORDER BY matter_entity_id",
                )
                .unwrap();
            let mapped = stmt
                .query_map(params![annual], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            annual_assignments,
            vec![(9001, "user".to_string()), (9002, "auto".to_string()),],
            "the user row survived, the auto row re-derived"
        );
        // The occasions wipe records no wipe bookkeeping.
        assert_eq!(meta(&conn, META_WIPE_LAST_SCOPE), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A newer occasions stamp is a downgrade: rows stay as they
    /// are, the stamp is not rewritten, nothing re-detects.
    #[test]
    fn newer_occasions_stamp_serves_as_is() {
        let (conn, dir) = seeded_conn("occasions-downgrade");
        seed_occasion_matters(&conn);
        detect_occasions(&conn, 10_000).unwrap();
        let before: (i64, String) = conn
            .query_row(
                "SELECT created_at_unix_ms, origin FROM occasion_tags",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        meta_set(&conn, META_OCCASIONS_STAMP, "99").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        let after: (i64, String) = conn
            .query_row(
                "SELECT created_at_unix_ms, origin FROM occasion_tags",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(after, before);
        assert_eq!(meta(&conn, META_OCCASIONS_STAMP).as_deref(), Some("99"));
        assert_eq!(count(&conn, "matter_occasion_tags"), 2);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The suppression law through the wipe path: a user-deleted auto
    /// tag stays deleted — the authored suppression row survives the
    /// occasions wipe and blocks the re-detect from re-minting.
    #[test]
    fn deleted_auto_tag_does_not_resurrect_through_occasions_wipe() {
        let (conn, dir) = seeded_conn("occasions-suppress-wipe");
        seed_occasion_matters(&conn);
        detect_occasions(&conn, 10_000).unwrap();
        let tag: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        delete_occasion_tag(&conn, tag, 15_000).unwrap();
        meta_set(&conn, META_OCCASIONS_STAMP, "0").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        assert_eq!(meta(&conn, META_OCCASIONS_STAMP).as_deref(), Some("1"));
        assert_eq!(count(&conn, "occasion_tags"), 0);
        assert_eq!(count(&conn, "matter_occasion_tags"), 0);
        assert_eq!(count(&conn, "occasion_suppressions"), 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The assign seam through the wipe path: the user assignment is
    /// authored, the auto row it displaced goes with the wipe, the
    /// tag flips to 'user' instead of deleting, and the re-detect
    /// re-attaches the remaining matter without ever overwriting the
    /// user row.
    #[test]
    fn assigned_user_pair_survives_occasions_wipe() {
        let (conn, dir) = seeded_conn("occasions-assign-wipe");
        seed_occasion_matters(&conn);
        detect_occasions(&conn, 10_000).unwrap();
        let tag: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assign_occasion_tag(&conn, 9001, tag).unwrap();
        meta_set(&conn, META_OCCASIONS_STAMP, "0").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        let origin: String = conn
            .query_row(
                "SELECT origin FROM occasion_tags WHERE id = ?1",
                params![tag],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin, "user", "the tag flipped instead of deleting");
        let assignments: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT matter_entity_id, source FROM matter_occasion_tags
                       WHERE occasion_tag_id = ?1 ORDER BY matter_entity_id",
                )
                .unwrap();
            let mapped = stmt
                .query_map(params![tag], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            assignments,
            vec![(9001, "user".to_string()), (9002, "auto".to_string())],
            "the user row survived the wipe, the auto row re-derived"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pair-suppression law through the wipe path: an unassigned
    /// pair authors a suppression, assigning the pair back clears it
    /// and lands a user-source row, and that authored row survives
    /// the occasions wipe with its tag flipped to 'user'.
    #[test]
    fn reassigned_pair_survives_occasions_wipe_with_suppression_cleared() {
        let (conn, dir) = seeded_conn("occasions-pair-suppress-wipe");
        seed_occasion_matters(&conn);
        detect_occasions(&conn, 10_000).unwrap();
        let tag: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        unassign_occasion_tag(&conn, 9002, tag, 15_000).unwrap();
        assert_eq!(count(&conn, "occasion_pair_suppressions"), 1);

        assign_occasion_tag(&conn, 9002, tag).unwrap();
        assert_eq!(
            count(&conn, "occasion_pair_suppressions"),
            0,
            "assign outranks the past unassign"
        );
        meta_set(&conn, META_OCCASIONS_STAMP, "0").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        let origin: String = conn
            .query_row(
                "SELECT origin FROM occasion_tags WHERE id = ?1",
                params![tag],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            origin, "user",
            "the user-referenced tag flipped, not deleted"
        );
        let assignments: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT matter_entity_id, source FROM matter_occasion_tags
                       WHERE occasion_tag_id = ?1 ORDER BY matter_entity_id",
                )
                .unwrap();
            let mapped = stmt
                .query_map(params![tag], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            assignments,
            vec![(9001, "auto".to_string()), (9002, "user".to_string())],
            "the reassigned pair survived the wipe as user-source"
        );
        assert_eq!(
            count(&conn, "occasion_pair_suppressions"),
            0,
            "authored unassign markers survive wipes; this one was cleared by assign"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pair-suppression wipe-survival law: an authored unassign is
    /// keyed by tag NAME, so a stamp wipe that deletes the auto tag and
    /// re-mints the series at a NEW id keeps that matter detached while
    /// the rest of the series re-attaches.
    #[test]
    fn unassigned_pair_stays_detached_through_occasions_wipe_remint() {
        let (conn, dir) = seeded_conn("occasions-pair-wipe-remint");
        seed_occasion_matters(&conn);
        detect_occasions(&conn, 10_000).unwrap();
        // A user tag minted after the detector holds the highest
        // rowid and survives the wipe, so the re-minted series lands
        // at a genuinely fresh id.
        create_occasion_tag(&conn, "Estate transfer", 10_500).unwrap();
        let old_tag: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        unassign_occasion_tag(&conn, 9001, old_tag, 15_000).unwrap();
        meta_set(&conn, META_OCCASIONS_STAMP, "0").unwrap();

        reconcile_derivation_versions(&conn, 20_000).unwrap();

        let new_tag: i64 = conn
            .query_row(
                "SELECT id FROM occasion_tags WHERE normalized_name = 'annual report'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(new_tag, old_tag, "the series re-minted at a fresh tag id");
        let assignments: Vec<(i64, i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT matter_entity_id, occasion_tag_id, source
                       FROM matter_occasion_tags
                      ORDER BY matter_entity_id",
                )
                .unwrap();
            let mapped = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            assignments,
            vec![(9002, new_tag, "auto".to_string())],
            "9001 stays detached by name; 9002 re-attached onto the re-minted tag"
        );
        let suppressed: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT matter_entity_id, tag_normalized_name
                       FROM occasion_pair_suppressions",
                )
                .unwrap();
            let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            suppressed,
            vec![(9001, "annual report".to_string())],
            "the authored suppression survived the wipe by name"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
