//! Incremental mirror engine. Each tick attaches the live Envelope
//! Index read-only and runs one bounded transaction against the store:
//! new rows arrive through a MAX(ROWID) watermark (the mail database's
//! AUTOINCREMENT ids are never reused), while flag flips and deletions
//! are picked up by a rotating reconcile scan. A mail-database rebuild
//! wipes the mirror but never the classification ledger.
//!
//! PRIVACY: log lines carry phases and counts only — never
//! message-derived text.

#[cfg(test)]
use std::path::Path;

use rusqlite::Connection;

#[cfg(test)]
use rusqlite::{params, OptionalExtension};

#[cfg(test)]
use crate::jobs::JobPhase;
#[cfg(test)]
use crate::store::rebuild::wipe_derived;
#[cfg(test)]
use crate::store::{now_unix_ms, Store};

#[cfg(test)]
const BATCH: i64 = 5000;
#[cfg(test)]
const CHUNK: i64 = 2000;
#[cfg(test)]
const KEY_WATERMARK: &str = "messages_max_rowid";
#[cfg(test)]
const KEY_RECONCILE_CURSOR: &str = "reconcile_cursor";

/// Derivation version of the mirror layer; stamp values in `meta`
/// are decimal integers as text. Bump when the mirror derivation
/// changes shape or meaning in a way rows written by older builds
/// can't serve (column semantics, classification inputs) — an older
/// stamp wipes the mirror at open time, a newer stamp is a downgrade
/// served as-is.
pub(crate) const MIRROR_DERIVATION_VERSION: u64 = 1;

pub(crate) type SyncError = rusqlite::Error;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncPhase {
    Backfill,
    Incremental,
    Reconcile,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct SyncStats {
    pub phase: SyncPhase,
    pub rows: u64,
    pub watermark: i64,
    pub mirrored: i64,
    /// Message count of the attached mail database — the honest
    /// denominator for mirror progress.
    pub mail_total: i64,
}

/// Copy one mailbox batch from the attached mail database into the
/// store (test-seeding entry point; the poll loop that drove it in
/// production is gone — imports write their rows directly).
#[cfg(test)]
pub(crate) fn sync_with(
    conn: &Connection,
    mail_db: &Path,
    batch: i64,
    chunk: i64,
) -> Result<SyncStats, SyncError> {
    ensure_attached(conn, mail_db)?;
    let tx = conn.unchecked_transaction()?;
    refresh_mailboxes(&tx)?;
    let mail_max: i64 = tx.query_row(
        "SELECT COALESCE(MAX(ROWID), 0) FROM mail.messages",
        [],
        |r| r.get(0),
    )?;
    let watermark = state_get(&tx, KEY_WATERMARK)?;

    let (phase, rows) = if mail_max > watermark {
        let hi = watermark.saturating_add(batch.max(1)).min(mail_max);
        upsert_messages(&tx, watermark, hi, false)?;
        rollup_contacts(&tx, watermark, hi)?;
        rollup_conversations(&tx, watermark, hi)?;
        state_set(&tx, KEY_WATERMARK, hi)?;
        let phase = if hi < mail_max {
            SyncPhase::Backfill
        } else {
            SyncPhase::Incremental
        };
        (phase, range_count(&tx, watermark, hi)?)
    } else {
        let start = state_get(&tx, KEY_RECONCILE_CURSOR)?.max(1);
        let end = start
            .saturating_add(chunk.max(1))
            .min(mail_max.saturating_add(1));
        upsert_messages(&tx, start - 1, end - 1, true)?;
        orphan_delete(&tx, start, end)?;
        let next = start.saturating_add(chunk.max(1));
        let cursor = if next > mail_max { 1 } else { next };
        state_set(&tx, KEY_RECONCILE_CURSOR, cursor)?;
        (SyncPhase::Reconcile, range_count(&tx, start - 1, end - 1)?)
    };

    let mirrored: i64 = tx.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
    let mail_total: i64 = tx.query_row("SELECT COUNT(*) FROM mail.messages", [], |r| r.get(0))?;
    let watermark = state_get(&tx, KEY_WATERMARK)?;
    tx.commit()?;
    Ok(SyncStats {
        phase,
        rows: rows as u64,
        watermark,
        mirrored,
        mail_total,
    })
}

/// ATTACH is per-connection runtime state, never persisted: every tick
/// after the first re-attempts it and folds the "already in use"
/// failure into success. The percent-encoded URI keeps the alias
/// read-only at the VFS level.
#[cfg(test)]
fn ensure_attached(conn: &Connection, mail_db: &Path) -> Result<(), SyncError> {
    let uri = format!(
        "file:{}?mode=ro",
        percent_encode_path(&mail_db.to_string_lossy())
    );
    match conn.execute(&format!("ATTACH DATABASE '{uri}' AS mail"), []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("already in use") => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
fn state_get(conn: &Connection, key: &str) -> Result<i64, SyncError> {
    let v: Option<i64> = conn
        .query_row("SELECT v FROM sync_state WHERE k = ?1", [key], |r| r.get(0))
        .optional()?;
    Ok(v.unwrap_or(0))
}

#[cfg(test)]
fn state_set(conn: &Connection, key: &str, value: i64) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO sync_state (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
fn range_count(conn: &Connection, gt: i64, le: i64) -> Result<i64, SyncError> {
    conn.query_row(
        "SELECT COUNT(*) FROM mail.messages WHERE ROWID > ?1 AND ROWID <= ?2",
        params![gt, le],
        |r| r.get(0),
    )
}

/// Full refresh of the small mailbox table. Rows whose ROWID vanished
/// from the mail database are swept first — messages, then mailboxes
/// (FK order) — because a mailbox renumbered in place under the same
/// URL would otherwise abort the upsert below on UNIQUE(url).
/// `change_identifier` is TEXT in the mail schema (numeric when
/// present) — normalized to an integer, -1 when absent or non-numeric.
#[cfg(test)]
fn refresh_mailboxes(conn: &Connection) -> Result<(), SyncError> {
    let mut select = conn.prepare("SELECT ROWID, url, change_identifier FROM mail.mailboxes")?;
    let rows: Vec<(i64, String, Option<String>)> = select
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    drop(select);
    // The sweeps clear only Apple-mirrored rows: mailboxes with a
    // non-apple origin (mbox imports) own their rows and survive.
    // A message survives iff an import-owned mailbox owns it; orphans count as Apple-derived.
    // Embedding rows follow their message out — the same two-table
    // cleanup as the full mirror wipe in rebuild, scoped to the
    // vanished set (the vec0 rowid space is opaque, so message_id
    // metadata maps rows back for the delete).
    const VANISHED_MESSAGES: &str = "SELECT message_id FROM messages
                                       WHERE mailbox_id NOT IN (SELECT ROWID FROM mail.mailboxes)
                                         AND mailbox_id NOT IN (SELECT mail_rowid FROM mailboxes
                                                                 WHERE origin != 'apple')";
    conn.execute(
        &format!("DELETE FROM message_embeddings WHERE message_id IN ({VANISHED_MESSAGES})"),
        [],
    )?;
    conn.execute(
        &format!("DELETE FROM message_vectors WHERE message_id IN ({VANISHED_MESSAGES})"),
        [],
    )?;
    conn.execute(
        &format!("DELETE FROM messages WHERE message_id IN ({VANISHED_MESSAGES})"),
        [],
    )?;
    conn.execute(
        "DELETE FROM mailboxes
          WHERE mail_rowid NOT IN (SELECT ROWID FROM mail.mailboxes) AND origin = 'apple'",
        [],
    )?;
    let mut upsert = conn.prepare(
        "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, change_identifier)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(mail_rowid) DO UPDATE SET
           url = excluded.url,
           account_uuid = excluded.account_uuid,
           path = excluded.path,
           kind = excluded.kind,
           change_identifier = excluded.change_identifier",
    )?;
    for (rowid, url, raw_change_id) in rows {
        let (account_uuid, path, kind) = parse_mailbox_url(&url);
        let change_id = raw_change_id
            .and_then(|raw| raw.trim().parse::<i64>().ok())
            .unwrap_or(-1);
        upsert.execute(params![rowid, url, account_uuid, path, kind, change_id])?;
    }
    Ok(())
}

/// Copy one ROWID range with the value-table joins done inside
/// SQLite. `refresh_all` also refreshes mutable text and placement
/// columns (the reconcile path); the insert path keeps only the flag
/// columns fresh. The reconcile clause carries a change WHERE so
/// unchanged rows skip the update — otherwise every reconcile pass
/// rewrites every visited row and fires the FTS update trigger.
#[cfg(test)]
fn upsert_messages(
    conn: &Connection,
    gt: i64,
    le: i64,
    refresh_all: bool,
) -> Result<(), SyncError> {
    let conflict = if refresh_all {
        "DO UPDATE SET
           mailbox_id = excluded.mailbox_id,
           remote_id = excluded.remote_id,
           subject = excluded.subject,
           summary = excluded.summary,
           sender = excluded.sender,
           recipients = excluded.recipients,
           sender_name = excluded.sender_name,
           to_names = excluded.to_names,
           date_sent = excluded.date_sent,
           date_received = excluded.date_received,
           read = excluded.read,
           flagged = excluded.flagged,
           deleted = excluded.deleted,
           conversation_id = excluded.conversation_id
         WHERE mailbox_id IS NOT excluded.mailbox_id
            OR remote_id IS NOT excluded.remote_id
            OR subject IS NOT excluded.subject
            OR summary IS NOT excluded.summary
            OR sender IS NOT excluded.sender
            OR recipients IS NOT excluded.recipients
            OR sender_name IS NOT excluded.sender_name
            OR to_names IS NOT excluded.to_names
            OR date_sent IS NOT excluded.date_sent
            OR date_received IS NOT excluded.date_received
            OR read IS NOT excluded.read
            OR flagged IS NOT excluded.flagged
            OR deleted IS NOT excluded.deleted
            OR conversation_id IS NOT excluded.conversation_id"
    } else {
        "DO UPDATE SET
           read = excluded.read,
           flagged = excluded.flagged,
           deleted = excluded.deleted"
    };
    let sql = format!(
        "INSERT INTO messages
           (mail_rowid, mailbox_id, message_id, remote_id, subject, summary, sender, recipients,
            sender_name, to_names, date_sent, date_received, read, flagged, deleted, conversation_id)
         SELECT m.ROWID, m.mailbox, m.message_id, m.remote_id,
                COALESCE(m.subject_prefix, '') || COALESCE(s.subject, ''),
                su.summary, a.address,
                (SELECT GROUP_CONCAT(ra.address, ' ')
                 FROM mail.recipients r JOIN mail.addresses ra ON ra.ROWID = r.address
                 WHERE r.message = m.ROWID),
                a.comment,
                (SELECT COALESCE(json_group_object(ra.address, COALESCE(ra.comment, json('null'))), '{{}}')
                 FROM mail.recipients r JOIN mail.addresses ra ON ra.ROWID = r.address
                 WHERE r.message = m.ROWID AND r.type = 0),
                m.date_sent, m.date_received, m.read, m.flagged, m.deleted, m.conversation_id
         FROM mail.messages m
         LEFT JOIN mail.subjects s ON s.ROWID = m.subject
         LEFT JOIN mail.summaries su ON su.ROWID = m.summary
         LEFT JOIN mail.addresses a ON a.ROWID = m.sender
         WHERE m.ROWID > ?1 AND m.ROWID <= ?2
         ON CONFLICT(mail_rowid) {conflict}"
    );
    conn.execute(&sql, params![gt, le])?;
    Ok(())
}

#[cfg(test)]
fn rollup_contacts(conn: &Connection, gt: i64, le: i64) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO contacts (address, first_seen, last_seen, message_count)
         SELECT sender,
                COALESCE(MIN(date_received), 0),
                COALESCE(MAX(date_received), 0),
                COUNT(*)
         FROM messages
         WHERE mail_rowid > ?1 AND mail_rowid <= ?2
           AND sender IS NOT NULL AND sender != ''
         GROUP BY sender
         ON CONFLICT(address) DO UPDATE SET
           last_seen = MAX(last_seen, excluded.last_seen),
           first_seen = MIN(first_seen, excluded.first_seen),
           message_count = message_count + excluded.message_count",
        params![gt, le],
    )?;
    Ok(())
}

/// Conversation membership in the mail database is many-to-many: a
/// member row may reference a conversation no mirrored message points
/// at, so the touched set is the union of both sources — inserting
/// members for a conversation that was never inserted would otherwise
/// violate the foreign key. The outer `WHERE true` disambiguates the
/// upsert clause after INSERT...SELECT.
#[cfg(test)]
const TOUCHED_CONVERSATIONS: &str = "SELECT DISTINCT conversation_id FROM (
           SELECT conversation_id FROM messages
           WHERE mail_rowid > ?1 AND mail_rowid <= ?2 AND conversation_id IS NOT NULL
           UNION
           SELECT c.conversation_id FROM mail.conversation_id_message_id c
           WHERE c.message_id IN (
             SELECT message_id FROM messages WHERE mail_rowid > ?1 AND mail_rowid <= ?2
           )
         ) WHERE true";

#[cfg(test)]
const INSERT_MEMBERS_SQL: &str =
    "INSERT INTO conversation_members (conversation_id, message_id, date_sent)
         SELECT c.conversation_id, c.message_id, c.date_sent
         FROM mail.conversation_id_message_id c
         WHERE c.message_id IN (
           SELECT message_id FROM messages WHERE mail_rowid > ?1 AND mail_rowid <= ?2
         )
         ON CONFLICT DO NOTHING";

#[cfg(test)]
fn rollup_conversations(conn: &Connection, gt: i64, le: i64) -> Result<(), SyncError> {
    conn.execute(
        &format!(
            "INSERT INTO conversations (conversation_id) {TOUCHED_CONVERSATIONS}
             ON CONFLICT DO NOTHING"
        ),
        params![gt, le],
    )?;
    conn.execute(INSERT_MEMBERS_SQL, params![gt, le])?;
    conn.execute(
        &format!(
            "UPDATE conversations SET
               message_count = (SELECT COUNT(*) FROM conversation_members cm
                                WHERE cm.conversation_id = conversations.conversation_id),
               last_date_sent = (SELECT MAX(date_sent) FROM conversation_members cm
                                 WHERE cm.conversation_id = conversations.conversation_id)
             WHERE conversation_id IN ({TOUCHED_CONVERSATIONS})"
        ),
        params![gt, le],
    )?;
    Ok(())
}

#[cfg(test)]
fn orphan_delete(conn: &Connection, start: i64, end: i64) -> Result<(), SyncError> {
    // Embedding rows follow their message out (see refresh_mailboxes).
    const ORPHAN_MESSAGES: &str = "SELECT message_id FROM messages
                                     WHERE mail_rowid >= ?1 AND mail_rowid < ?2
                                       AND mail_rowid NOT IN (
                                         SELECT ROWID FROM mail.messages
                                           WHERE ROWID >= ?1 AND ROWID < ?2
                                       )";
    conn.execute(
        &format!("DELETE FROM message_embeddings WHERE message_id IN ({ORPHAN_MESSAGES})"),
        params![start, end],
    )?;
    conn.execute(
        &format!("DELETE FROM message_vectors WHERE message_id IN ({ORPHAN_MESSAGES})"),
        params![start, end],
    )?;
    conn.execute(
        "DELETE FROM messages
          WHERE mail_rowid >= ?1 AND mail_rowid < ?2
            AND mail_rowid NOT IN (
              SELECT ROWID FROM mail.messages WHERE ROWID >= ?1 AND ROWID < ?2
            )",
        params![start, end],
    )?;
    Ok(())
}

#[cfg(test)]
const SENT_SEGMENTS: [&str; 4] = ["Sent Messages", "Sent Mail", "Sent Items", "已发送邮件"];
#[cfg(test)]
const TRASH_SEGMENTS: [&str; 3] = ["Trash", "Deleted Messages", "Bin"];
#[cfg(test)]
const JUNK_SEGMENTS: [&str; 2] = ["Junk", "Spam"];

/// url = `<scheme>://<account-uuid>/<percent-encoded-path>`. The raw
/// path is split on '/' BEFORE percent-decoding — an encoded slash
/// (%2F) is part of one segment, never a separator — and only a
/// single-segment root INBOX folds case (RFC 3501).
#[cfg(test)]
pub(crate) fn parse_mailbox_url(url: &str) -> (String, String, &'static str) {
    let (account_uuid, raw_path) = match url.split_once("://") {
        Some((_, rest)) => match rest.split_once('/') {
            Some((authority, path)) => (authority.to_string(), path.to_string()),
            None => (rest.to_string(), String::new()),
        },
        None => (String::new(), url.to_string()),
    };
    let segments: Vec<String> = raw_path.split('/').map(percent_decode).collect();
    let kind = classify_mailbox(&segments);
    (account_uuid, segments.join("/"), kind)
}

#[cfg(test)]
fn classify_mailbox(segments: &[String]) -> &'static str {
    if segments.len() == 1 && segments[0].eq_ignore_ascii_case("INBOX") {
        return "inbox";
    }
    // Bare "Sent" is a sent folder only at the account root — a nested
    // segment of that name is an ordinary user folder.
    if segments.len() == 1 && segments[0] == "Sent" {
        return "sent";
    }
    if segments.iter().any(|s| SENT_SEGMENTS.contains(&s.as_str())) {
        return "sent";
    }
    if segments
        .iter()
        .any(|s| TRASH_SEGMENTS.contains(&s.as_str()))
    {
        return "trash";
    }
    if segments.iter().any(|s| JUNK_SEGMENTS.contains(&s.as_str())) {
        return "junk";
    }
    if segments.iter().any(|s| s == "Archive") || segments.last().is_some_and(|s| s == "All Mail") {
        return "archive";
    }
    "other"
}

/// Percent-encode a filesystem path for a SQLite URI: keep unreserved
/// characters (and `/`), encode everything else as `%XX` UTF-8 bytes —
/// e.g. the space in `Envelope Index`.
#[cfg(test)]
pub(crate) fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// One `sync_tick` step's outcome for callers feeding the jobs
/// registry.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) enum SyncTick {
    /// A bounded step committed; the stats describe it.
    Ran(SyncStats),
    /// The step never ran: the store was closed or its lock
    /// unavailable, or opening it failed — an open failure is
    /// recorded in the store's `last_error` and is not itself a
    /// sync failure.
    Skipped,
    /// The step failed; the error text is in `last_sync_error`.
    Failed,
}

/// One bounded mirror step on the poll thread. Self-heals a closed
/// store (opens it) before syncing. Best-effort by design: errors
/// land in the store's last_sync_error and the fixed log line never
/// carries the error text (it can embed SQL).
#[cfg(test)]
pub(crate) fn sync_tick(store: &Store, mail_db: &Path) -> SyncTick {
    if store.ensure_open(now_unix_ms()).is_err() {
        return SyncTick::Skipped;
    }
    let Ok(mut guard) = store.inner.lock() else {
        return SyncTick::Skipped;
    };
    let Some(conn) = guard.conn.as_ref() else {
        return SyncTick::Skipped;
    };
    let outcome = sync_with(conn, mail_db, BATCH, CHUNK);
    match outcome {
        Ok(stats) => {
            guard.last_sync_error = None;
            eprintln!(
                "[anymatter:store] sync ({:?} rows={} watermark={} mirrored={})",
                stats.phase, stats.rows, stats.watermark, stats.mirrored
            );
            SyncTick::Ran(stats)
        }
        Err(e) => {
            guard.last_sync_error = Some(e.to_string());
            eprintln!("[anymatter:store] sync error");
            SyncTick::Failed
        }
    }
}

/// Mirror-sync slot decision for one completed step, phase-agnostic:
/// a real gap (mirrored below the mail database's message count) is
/// Running with honest counts; caught up — including the final
/// catch-up batch that reports Incremental — is an idempotent Done
/// (change-only emission makes re-reporting free). Only a sync that
/// never ran leaves the slot Idle.
#[cfg(test)]
pub(crate) fn mirror_progress(stats: &SyncStats) -> (JobPhase, u64, u64) {
    let (mirrored, total) = (stats.mirrored as u64, stats.mail_total as u64);
    if mirrored < total {
        (JobPhase::Running, mirrored, total)
    } else {
        (JobPhase::Done, total, total)
    }
}

/// The mirror's import gap at read time: `Some((mirrored, total))`
/// while fewer live-mirrored messages exist than the attached mail
/// database holds — the ask's "still reading your mail" signal.
/// `None` when caught up, when the mail database is empty, or when no
/// mail database is attached (imported corpora are complete at import
/// time). Only positive `mail_rowid` rows count as mirrored: imported
/// archives share the table with negative ids and would inflate the
/// count against the live-mail denominator.
pub(crate) fn mirror_gap(conn: &Connection) -> Option<(u64, u64)> {
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM mail.messages", [], |r| r.get(0))
        .ok()?;
    let mirrored: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE mail_rowid > 0",
            [],
            |r| r.get(0),
        )
        .ok()?;
    (mirrored < total).then_some((mirrored as u64, total as u64))
}

/// The mail database was rebuilt or replaced: wipe the mirror and
/// sync cursors, detach the read-only attachment first so a mid-reset
/// failure cannot strand a stale alias onto the replaced file (the
/// next tick attaches fresh), and leave the classification ledger
/// untouched — message ids re-associate as the mirror refills.
#[cfg(test)]
pub(crate) fn on_mail_rebuild(store: &Store) {
    let Ok(mut guard) = store.inner.lock() else {
        return;
    };
    let Some(conn) = guard.conn.as_ref() else {
        return;
    };
    let _ = conn.execute("DETACH DATABASE mail", []);
    let outcome = reset_mirror(conn);
    match outcome {
        Ok(()) => eprintln!("[anymatter:store] mail rebuild — mirror reset"),
        Err(e) => {
            guard.last_sync_error = Some(e.to_string());
            eprintln!("[anymatter:store] sync error");
        }
    }
}

#[cfg(test)]
pub(crate) fn reset_mirror(conn: &Connection) -> Result<(), SyncError> {
    wipe_derived(conn)?;
    // The wipe emptied the KB projection: reproject now so matters and
    // members read from the ledger and persons reseed from surviving
    // (imported) rows for the whole session. A failure here leaves the
    // projection empty, which the open-time heal gate rebuilds.
    crate::store::kb::rebuild_kb(conn, now_unix_ms())?;
    let _ = conn.execute("DETACH DATABASE mail", []);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embeddings::{Embedder, FakeEmbedder};
    use crate::ingest::fixture;
    use crate::store::embedding_sync::embedding_backfill_tick;
    use crate::store::ledger::{self, ClassificationKind, ClassificationSource};
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use crate::store::vec::knn_search;

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn backfill(conn: &Connection, mail_db: &Path) -> SyncStats {
        sync_with(conn, mail_db, 100, 100).unwrap()
    }

    /// The ask-time import-gap probe: a real gap while the backfill
    /// runs, None once caught up, and None with no mail database
    /// attached — an import-only store is never "still reading".
    /// Imported rows sharing the table must not mask a live gap.
    #[test]
    fn mirror_gap_reports_the_gap_until_caught_up() {
        let dir = scratch("mirror-gap");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        assert_eq!(mirror_gap(&conn), None, "never attached");

        let fix = fixture::build();
        sync_with(&conn, &fix.db, 2, 2).unwrap();
        assert_eq!(mirror_gap(&conn), Some((2, 4)));

        // An imported archive shares the messages table with negative
        // ids: it inflates neither the gap nor the counts.
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject)
             VALUES (-1, (SELECT MIN(mail_rowid) FROM mailboxes), -1, 'imported')",
            [],
        )
        .unwrap();
        assert_eq!(mirror_gap(&conn), Some((2, 4)));

        sync_with(&conn, &fix.db, 100, 100).unwrap();
        assert_eq!(mirror_gap(&conn), None);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backfill_advances_in_batches_then_settles_into_reconcile() {
        let dir = scratch("backfill");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();

        let first = sync_with(&conn, &fix.db, 2, 2).unwrap();
        assert_eq!(first.phase, SyncPhase::Backfill);
        assert_eq!(first.rows, 2);
        assert_eq!(first.watermark, 2);
        assert_eq!(first.mirrored, 2);
        assert_eq!(first.mail_total, 4);
        assert_eq!(count(&conn, "mailboxes"), 2);

        let second = sync_with(&conn, &fix.db, 2, 2).unwrap();
        assert_eq!(second.phase, SyncPhase::Incremental);
        assert_eq!(second.rows, 2);
        assert_eq!(second.watermark, 4);
        assert_eq!(second.mirrored, 4);
        assert_eq!(second.mail_total, 4);

        let third = sync_with(&conn, &fix.db, 2, 2).unwrap();
        assert_eq!(third.phase, SyncPhase::Reconcile);
        assert_eq!(third.rows, 2);
        assert_eq!(third.watermark, 4);
        assert_eq!(third.mirrored, 4);
        assert_eq!(count(&conn, "sync_state"), 2);

        let (subject, summary, sender): (Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT subject, summary, sender FROM messages WHERE mail_rowid = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(subject.as_deref(), Some("Hello"));
        assert_eq!(summary.as_deref(), Some("quarterly numbers overview"));
        assert_eq!(sender.as_deref(), None);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mailboxes_refresh_with_parsed_urls() {
        let dir = scratch("mailboxes");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        let (kind, path, account): (String, String, String) = conn
            .query_row(
                "SELECT kind, path, account_uuid FROM mailboxes WHERE mail_rowid = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(kind, "inbox");
        assert_eq!(path, "INBOX");
        assert_eq!(account, "FD0BACE8-1111-2222-3333-444455556666");

        let (kind, path): (String, String) = conn
            .query_row(
                "SELECT kind, path FROM mailboxes WHERE mail_rowid = 2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "sent");
        assert_eq!(path, "Sent Messages");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn incremental_tick_pulls_only_new_rows() {
        let dir = scratch("incremental");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, subject, date_sent, date_received,
                        mailbox, flags, read, flagged, deleted, size, conversation_id)
                     VALUES (1005, 2005, 1, 1740001000, 1740001100, 1, 0, 0, 0, 0, 512, 1)",
                    [],
                )
                .unwrap();
        }
        let stats = sync_with(&conn, &fix.db, 100, 100).unwrap();
        assert_eq!(stats.phase, SyncPhase::Incremental);
        assert_eq!(stats.rows, 1);
        assert_eq!(stats.watermark, 5);
        assert_eq!(stats.mirrored, 5);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reconcile_refreshes_flag_flips() {
        let dir = scratch("flag-flip");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute("UPDATE messages SET read = 1 WHERE ROWID = 1", [])
                .unwrap();
        }
        let stats = sync_with(&conn, &fix.db, 100, 4).unwrap();
        assert_eq!(stats.phase, SyncPhase::Reconcile);

        let read: i64 = conn
            .query_row("SELECT read FROM messages WHERE mail_rowid = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(read, 1);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reconcile_drops_mirror_rows_deleted_from_mail() {
        let dir = scratch("orphan");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute("DELETE FROM messages WHERE ROWID = 2", [])
                .unwrap();
        }
        let stats = sync_with(&conn, &fix.db, 100, 4).unwrap();
        assert_eq!(stats.phase, SyncPhase::Reconcile);
        assert_eq!(stats.mirrored, 3);

        let present: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE mail_rowid = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(present, 0);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Mirror-sync deletes must take the embedding bookkeeping and
    /// vec rows out with the message — both normal delete paths (a
    /// rowid vanished inside the reconcile range, and a whole mailbox
    /// vanished from the mail database) — or deleted mail would
    /// resurface as semantic hits.
    #[test]
    fn mirror_deletes_sweep_embedding_and_vector_rows() {
        let dir = scratch("sync-embed-delete");
        let store = Store::new(dir.join("anymatter.db"));
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'ready', body_version = 1,
                                            body_text = 'a body worth embedding'",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let mut fake = FakeEmbedder::new();
        for _ in 0..10 {
            embedding_backfill_tick(&store, &mut fake, 10_000).unwrap();
        }

        let embedding_rows = |store: &Store, message_id: i64| {
            let bookkeeping = store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM message_embeddings WHERE message_id = ?1",
                        [message_id],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .unwrap()
                .unwrap();
            let vectors = store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM message_vectors WHERE message_id = ?1",
                        [message_id],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .unwrap()
                .unwrap();
            (bookkeeping, vectors)
        };
        let query = fake.embed_query("hello").unwrap();
        let knn_ids = |store: &Store| -> std::collections::BTreeSet<i64> {
            store
                .with_conn(|conn| {
                    knn_search(conn, &query, 20, None)
                        .map(|hits| hits.iter().map(|h| h.message_id).collect())
                })
                .unwrap()
                .unwrap()
        };

        for message_id in [1001, 1002, 1003, 1004] {
            let (bookkeeping, vectors) = embedding_rows(&store, message_id);
            assert_eq!(bookkeeping, 1);
            assert!(vectors >= 1, "message {message_id} has chunk vectors");
        }
        assert_eq!(
            knn_ids(&store),
            std::collections::BTreeSet::from([1001, 1002, 1003, 1004])
        );

        // Path one: the mail row vanished inside the reconcile range.
        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute("DELETE FROM messages WHERE ROWID = 2", [])
                .unwrap();
        }
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(embedding_rows(&store, 1002), (0, 0));
        assert_eq!(
            knn_ids(&store),
            std::collections::BTreeSet::from([1001, 1003, 1004]),
            "the deleted message no longer surfaces as a semantic hit"
        );

        // Path two: the whole mailbox vanished from the mail database.
        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute("DELETE FROM messages WHERE mailbox = 2", [])
                .unwrap();
            writer
                .execute("DELETE FROM mailboxes WHERE ROWID = 2", [])
                .unwrap();
        }
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(embedding_rows(&store, 1003), (0, 0));
        assert_eq!(
            knn_ids(&store),
            std::collections::BTreeSet::from([1001, 1004])
        );
        assert_eq!(embedding_rows(&store, 1001).0, 1, "survivors keep theirs");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A mailbox keeps its URL but is renumbered to a new ROWID by a
    /// mail-database rebuild: without the stale-mailbox sweep the
    /// successor row aborts the upsert on UNIQUE(url).
    #[test]
    fn sweeps_mailboxes_renumbered_in_place() {
        let dir = scratch("sweep");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute("UPDATE messages SET mailbox = 21 WHERE mailbox = 1", [])
                .unwrap();
            writer
                .execute("DELETE FROM mailboxes WHERE ROWID = 1", [])
                .unwrap();
            writer
                .execute(
                    "INSERT INTO mailboxes (ROWID, url) VALUES (21, 'imap://FD0BACE8-1111-2222-3333-444455556666/INBOX')",
                    [],
                )
                .unwrap();
        }
        let stats = sync_with(&conn, &fix.db, 100, 100).unwrap();

        let mailbox = |rowid: i64| {
            conn.query_row(
                "SELECT COUNT(*) FROM mailboxes WHERE mail_rowid = ?1",
                [rowid],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(mailbox(21), 1);
        assert_eq!(mailbox(1), 0);
        assert_eq!(stats.mirrored, 4);
        let under_21: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE mailbox_id = 21",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(under_21, 3);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sync_tick_self_heals_closed_store_and_populates() {
        let dir = scratch("self-heal");
        let store = Store::new(dir.join("anymatter.db"));
        assert!(!store.status().active);
        let fix = fixture::build();

        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));

        let st = store.status();
        assert!(st.active);
        assert_eq!(st.messages, 4);
        assert!(st.last_sync_error.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sync_tick_on_non_sqlite_mail_db_fails_and_records_error() {
        let dir = scratch("sync-fail");
        let store = Store::new(dir.join("anymatter.db"));
        let junk = dir.join("junk.db");
        std::fs::write(&junk, b"not a database").unwrap();
        assert!(matches!(sync_tick(&store, &junk), SyncTick::Failed));
        assert!(store.status().last_sync_error.is_some());

        // The failed attach left no alias behind — a good tick runs
        // and clears the recorded error.
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert!(store.status().last_sync_error.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rebuild_replaces_attachment_and_resyncs_new_file() {
        let dir = scratch("rebuild-attach");
        let store = Store::new(dir.join("anymatter.db"));
        let fix_a = fixture::build();
        assert!(matches!(sync_tick(&store, &fix_a.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 4);

        let fix_b = fixture::build();
        {
            let writer = Connection::open(&fix_b.db).unwrap();
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, subject, date_sent, date_received,
                        mailbox, flags, read, flagged, deleted, size, conversation_id)
                     VALUES (1005, 2005, 1, 1740001000, 1740001100, 1, 0, 0, 0, 0, 512, 1)",
                    [],
                )
                .unwrap();
        }
        // New inode at the old path: the live attachment still reads
        // the replaced file.
        std::fs::rename(&fix_b.db, &fix_a.db).unwrap();
        assert!(matches!(sync_tick(&store, &fix_a.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 4);

        on_mail_rebuild(&store);
        assert!(matches!(sync_tick(&store, &fix_a.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 5);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn attached_mail_alias_is_read_only() {
        let dir = scratch("ro-attach");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();

        let err = conn
            .execute("INSERT INTO mail.messages (message_id) VALUES (999999)", [])
            .unwrap_err();
        assert!(err.to_string().to_lowercase().contains("read"), "{err}");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn change_identifier_normalizes_numeric_text_and_defaults_the_rest() {
        let dir = scratch("change-id");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        {
            let writer = Connection::open(&fix.db).unwrap();
            writer
                .execute(
                    "UPDATE mailboxes SET change_identifier = ' 4321 ' WHERE ROWID = 1",
                    [],
                )
                .unwrap();
            writer
                .execute(
                    "UPDATE mailboxes SET change_identifier = 'nope' WHERE ROWID = 2",
                    [],
                )
                .unwrap();
        }
        sync_with(&conn, &fix.db, 100, 100).unwrap();

        let ids: Vec<(i64, i64)> = {
            let mut stmt = conn
                .prepare("SELECT mail_rowid, change_identifier FROM mailboxes ORDER BY mail_rowid")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(ids, vec![(1, 4321), (2, -1)]);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn percent_decode_passes_malformed_escapes_through() {
        assert_eq!(percent_decode("Sent%"), "Sent%");
        assert_eq!(percent_decode("%G41"), "%G41");
        assert_eq!(percent_decode("a%2fb"), "a/b");
    }

    #[test]
    fn contacts_and_conversations_rollup_after_backfill() {
        let dir = scratch("rollups");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        assert_eq!(count(&conn, "contacts"), 2);
        let (a_count,): (i64,) = conn
            .query_row(
                "SELECT message_count FROM contacts WHERE address = 'a@example.test'",
                [],
                |r| Ok((r.get(0)?,)),
            )
            .unwrap();
        assert_eq!(a_count, 1);
        let (b_count, b_first, b_last): (i64, i64, i64) = conn
            .query_row(
                "SELECT message_count, first_seen, last_seen
                 FROM contacts WHERE address = 'b@example.test'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(b_count, 2);
        assert_eq!(b_first, 1_740_000_500);
        assert_eq!(b_last, 1_740_000_700);

        assert_eq!(count(&conn, "conversations"), 2);
        assert_eq!(count(&conn, "conversation_members"), 3);
        let (c1_count, c1_last): (i64, i64) = conn
            .query_row(
                "SELECT message_count, last_date_sent FROM conversations WHERE conversation_id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((c1_count, c1_last), (2, 1_740_000_200));
        let (c2_count, c2_last): (i64, i64) = conn
            .query_row(
                "SELECT message_count, last_date_sent FROM conversations WHERE conversation_id = 2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((c2_count, c2_last), (1, 1_740_000_400));

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The mirror never writes rfc_message_id (it has no RFC
    /// Message-ID source): the column stays NULL for synced rows —
    /// only mbox imports fill it.
    #[test]
    fn mirror_rows_leave_rfc_message_id_null() {
        let dir = scratch("rfc-null");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);
        let stamped: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE rfc_message_id IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stamped, 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_mirror_wipes_mirror_but_preserves_ledger_and_resyncs() {
        let dir = scratch("rebuild");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        ledger::set_classification(
            &conn,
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

        reset_mirror(&conn).unwrap();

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
        assert!(
            ledger::effective_classification(&conn, 1001, ClassificationKind::Type)
                .unwrap()
                .is_some()
        );

        let stats = backfill(&conn, &fix.db);
        assert_eq!(stats.phase, SyncPhase::Incremental);
        assert_eq!(stats.mirrored, 4);
        assert_eq!(count(&conn, "classifications"), 1);
        assert!(
            ledger::effective_classification(&conn, 1001, ClassificationKind::Type)
                .unwrap()
                .is_some()
        );

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A mirror reset reprojects the KB immediately: matters and
    /// members read from the ledger, and persons reseed from the
    /// imported rows the origin-scoped wipe spares — no empty-window
    /// between the reset and the next open.
    #[test]
    fn reset_mirror_reprojects_kb_immediately() {
        use crate::import::testdata::three_message_mbox;
        use crate::import::{import_mbox_bytes, MailboxKind};
        use crate::store::kb::matters::{
            create_matter, file_matter, matter_member_conversations, KbSource,
        };
        use crate::store::Store;

        let dir = scratch("reset-reproject");
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        import_mbox_bytes(
            &store,
            &three_message_mbox(),
            "reset-reproject",
            MailboxKind::Archive,
        )
        .unwrap();
        let (matter, conversation) = store
            .with_conn(|conn| {
                crate::store::kb::rebuild_kb(conn, 2_000).unwrap();
                let conversation: i64 = conn
                    .query_row("SELECT MIN(conversation_id) FROM conversations", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                let matter =
                    create_matter(conn, "Estate transfer", "", 3_000, KbSource::User).unwrap();
                file_matter(conn, matter, conversation, 3_100, KbSource::User).unwrap();
                Ok::<_, rusqlite::Error>((matter, conversation))
            })
            .unwrap()
            .unwrap();

        store.with_conn(reset_mirror).unwrap().unwrap();

        store
            .with_conn(|conn| {
                assert_eq!(
                    matter_member_conversations(conn, matter).unwrap(),
                    vec![conversation],
                    "ledger-derived members read immediately after the reset"
                );
                let persons: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entities WHERE type = 'person'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(persons >= 2, "persons reprojected from surviving imports");
            })
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mirror_progress_runs_on_gap_and_done_when_caught_up() {
        let stats = |phase, mirrored, mail_total| SyncStats {
            phase,
            rows: 1,
            watermark: 1,
            mirrored,
            mail_total,
        };
        // Real gap, whatever the phase: Running with honest counts.
        assert_eq!(
            mirror_progress(&stats(SyncPhase::Backfill, 3, 4)),
            (JobPhase::Running, 3, 4)
        );
        assert_eq!(
            mirror_progress(&stats(SyncPhase::Incremental, 3, 4)),
            (JobPhase::Running, 3, 4)
        );
        // The final catch-up batch reports Incremental — it must close
        // the lingering Running into Done, not leave it stale forever.
        assert_eq!(
            mirror_progress(&stats(SyncPhase::Incremental, 4, 4)),
            (JobPhase::Done, 4, 4)
        );
        // Steady reconcile, caught up: Done, and re-reporting the same
        // step yields the same tuple, so apply_slot sees no diff.
        let steady = stats(SyncPhase::Reconcile, 4, 4);
        assert_eq!(mirror_progress(&steady), (JobPhase::Done, 4, 4));
        assert_eq!(mirror_progress(&steady), mirror_progress(&steady));
        // Mirror rows pending deletion reconcile: Done, never a
        // negative gap.
        assert_eq!(
            mirror_progress(&stats(SyncPhase::Reconcile, 5, 4)),
            (JobPhase::Done, 4, 4)
        );
    }

    #[test]
    fn parse_mailbox_url_kinds_and_paths() {
        let uuid = "FD0BACE8-1111-2222-3333-444455556666";
        let parse = |path: &str| {
            let url = format!("imap://{uuid}/{path}");
            let (account, decoded, kind) = parse_mailbox_url(&url);
            assert_eq!(account, uuid);
            (decoded, kind)
        };

        assert_eq!(parse("INBOX"), ("INBOX".to_string(), "inbox"));
        // RFC 3501: only a single-segment root INBOX folds case.
        assert_eq!(parse("Inbox"), ("Inbox".to_string(), "inbox"));
        assert_eq!(parse("INBOX/Sub"), ("INBOX/Sub".to_string(), "other"));

        assert_eq!(parse("Sent"), ("Sent".to_string(), "sent"));
        assert_eq!(
            parse("Sent%20Messages"),
            ("Sent Messages".to_string(), "sent")
        );
        assert_eq!(
            parse("%5BGmail%5D/Sent%20Mail"),
            ("[Gmail]/Sent Mail".to_string(), "sent")
        );
        assert_eq!(parse("Sent%20Items"), ("Sent Items".to_string(), "sent"));
        assert_eq!(
            parse("%E5%B7%B2%E5%8F%91%E9%80%81%E9%82%AE%E4%BB%B6"),
            ("已发送邮件".to_string(), "sent")
        );

        assert_eq!(parse("Trash"), ("Trash".to_string(), "trash"));
        assert_eq!(
            parse("Deleted%20Messages"),
            ("Deleted Messages".to_string(), "trash")
        );
        assert_eq!(parse("Bin"), ("Bin".to_string(), "trash"));

        assert_eq!(parse("Junk"), ("Junk".to_string(), "junk"));
        assert_eq!(parse("Spam"), ("Spam".to_string(), "junk"));

        assert_eq!(parse("Archive"), ("Archive".to_string(), "archive"));
        assert_eq!(
            parse("Work/Archive"),
            ("Work/Archive".to_string(), "archive")
        );
        assert_eq!(
            parse("%5BGmail%5D/All%20Mail"),
            ("[Gmail]/All Mail".to_string(), "archive")
        );
        assert_eq!(
            parse("All%20Mail/Sub"),
            ("All Mail/Sub".to_string(), "other")
        );

        assert_eq!(
            parse("Projects/2026"),
            ("Projects/2026".to_string(), "other")
        );
        // Empty path segments are meaningful, not trimmed.
        assert_eq!(parse("A//B"), ("A//B".to_string(), "other"));
    }

    #[test]
    fn parse_mailbox_url_splits_before_decoding_embedded_slashes() {
        // %2F inside a segment decodes to a literal '/', it must not
        // act as a separator — decode-first would classify both of
        // these from the wrong segment list.
        let (account, path, kind) =
            parse_mailbox_url("imap://FD0BACE8-1111-2222-3333-444455556666/Acme%2FAll%20Mail");
        assert_eq!(account, "FD0BACE8-1111-2222-3333-444455556666");
        assert_eq!(path, "Acme/All Mail");
        assert_eq!(kind, "other");

        let (_, path, kind) =
            parse_mailbox_url("imap://FD0BACE8-1111-2222-3333-444455556666/R%26D%2FSent");
        assert_eq!(path, "R&D/Sent");
        assert_eq!(kind, "other");
    }

    /// GROUP_CONCAT order is unspecified — compare as a sorted set.
    fn sorted_recipients(conn: &Connection, rowid: i64) -> Vec<String> {
        let raw: Option<String> = conn
            .query_row(
                "SELECT recipients FROM messages WHERE mail_rowid = ?1",
                [rowid],
                |r| r.get(0),
            )
            .unwrap();
        let mut parts: Vec<String> = raw
            .unwrap_or_default()
            .split(' ')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        parts.sort();
        parts
    }

    #[test]
    fn backfill_mirrors_recipients() {
        let dir = scratch("recipients");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        // Message ROWID 1 has two to- and one cc-recipient; ROWID 3 the
        // sent-mailbox message has a to-recipient; ROWID 2 has none.
        assert_eq!(
            sorted_recipients(&conn, 1),
            vec![
                "a@example.test".to_string(),
                "b@example.test".to_string(),
                "c@example.test".to_string()
            ]
        );
        assert_eq!(
            sorted_recipients(&conn, 3),
            vec!["a@example.test".to_string()]
        );
        assert_eq!(sorted_recipients(&conn, 2), Vec::<String>::new());

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Rows mirrored before recipients existed arrive as NULL; the
    /// rotating reconcile scan restores them through the normal
    /// change-guarded update — no special backfill phase.
    #[test]
    fn reconcile_restores_recipients_on_legacy_rows() {
        let dir = scratch("recipients-reconcile");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);
        conn.execute("UPDATE messages SET recipients = NULL", [])
            .unwrap();
        assert_eq!(sorted_recipients(&conn, 1), Vec::<String>::new());

        let stats = sync_with(&conn, &fix.db, 100, 100).unwrap();
        assert_eq!(stats.phase, SyncPhase::Reconcile);
        assert_eq!(
            sorted_recipients(&conn, 1),
            vec![
                "a@example.test".to_string(),
                "b@example.test".to_string(),
                "c@example.test".to_string()
            ]
        );

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn to_names_map(conn: &Connection, rowid: i64) -> serde_json::Map<String, serde_json::Value> {
        let raw: String = conn
            .query_row(
                "SELECT to_names FROM messages WHERE mail_rowid = ?1",
                [rowid],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn backfill_mirrors_display_names() {
        let dir = scratch("display-names");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);

        // Inbox message 1: no sender; To a (comment '' → empty string)
        // and c (comment 'null' — plain text never carries the JSON
        // subtype, so it mirrors as the string "null"); the Cc
        // recipient is excluded.
        let (sender_name, to_names): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT sender_name, to_names FROM messages WHERE mail_rowid = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(sender_name, None);
        let map = to_names_map(&conn, 1);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("a@example.test"),
            Some(&serde_json::Value::String(String::new()))
        );
        assert_eq!(
            map.get("c@example.test"),
            Some(&serde_json::Value::String("null".to_string()))
        );
        let _ = to_names;

        // Sent message 3: sender b carries 'Rollo Dupont'; its single
        // To recipient a is nameless.
        let sender_name: Option<String> = conn
            .query_row(
                "SELECT sender_name FROM messages WHERE mail_rowid = 3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sender_name.as_deref(), Some("Rollo Dupont"));
        let map = to_names_map(&conn, 3);
        assert_eq!(map.len(), 1);
        assert_eq!(
            map.get("a@example.test"),
            Some(&serde_json::Value::String(String::new()))
        );

        // Message 2: sender a is nameless ('' comment mirrors through);
        // no recipients → to_names is the empty object.
        let (sender_name, to_names): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT sender_name, to_names FROM messages WHERE mail_rowid = 2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(sender_name.as_deref(), Some(""));
        assert_eq!(to_names.as_deref(), Some("{}"));

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Rows mirrored before the name columns existed arrive NULL; the
    /// rotating reconcile scan restores them through the normal
    /// change-guarded update.
    #[test]
    fn reconcile_restores_names_on_legacy_rows() {
        let dir = scratch("names-reconcile");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        backfill(&conn, &fix.db);
        conn.execute(
            "UPDATE messages SET sender_name = NULL, to_names = NULL",
            [],
        )
        .unwrap();
        let wiped: Option<String> = conn
            .query_row(
                "SELECT sender_name FROM messages WHERE mail_rowid = 3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(wiped, None);

        let stats = sync_with(&conn, &fix.db, 100, 100).unwrap();
        assert_eq!(stats.phase, SyncPhase::Reconcile);
        let sender_name: Option<String> = conn
            .query_row(
                "SELECT sender_name FROM messages WHERE mail_rowid = 3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sender_name.as_deref(), Some("Rollo Dupont"));
        let map = to_names_map(&conn, 1);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("c@example.test"),
            Some(&serde_json::Value::String("null".to_string()))
        );

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The fixture keeps the verbatim macOS 26 DDL, where
    /// addresses.comment is NOT NULL — so the COALESCE(comment,
    /// json('null')) arm of the to_names subquery needs a relaxed
    /// mail table to be observable: a NULL comment must land as a real
    /// JSON null (Rust consumers treat non-string values as absent).
    #[test]
    fn to_names_null_for_recipient_with_null_comment() {
        let dir = scratch("names-null-comment");
        let mail_db = dir.join("relaxed.db");
        {
            let writer = Connection::open(&mail_db).unwrap();
            writer
                .execute_batch(
                    r#"
CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY, url TEXT, change_identifier TEXT);
CREATE TABLE messages (ROWID INTEGER PRIMARY KEY, message_id INTEGER, remote_id INTEGER,
 subject_prefix TEXT, subject INTEGER, summary INTEGER, sender INTEGER,
 date_sent INTEGER, date_received INTEGER, mailbox INTEGER,
 read INTEGER, flagged INTEGER, deleted INTEGER, conversation_id INTEGER);
CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY, subject TEXT);
CREATE TABLE summaries (ROWID INTEGER PRIMARY KEY, summary TEXT);
CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY, address TEXT, comment TEXT);
CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message INTEGER, address INTEGER,
 type INTEGER, position INTEGER);
CREATE TABLE conversation_id_message_id (conversation_id INTEGER, message_id INTEGER,
 date_sent INTEGER, PRIMARY KEY(conversation_id, message_id));
INSERT INTO mailboxes (ROWID, url) VALUES (1, 'imap://relaxed/INBOX');
INSERT INTO subjects (ROWID, subject) VALUES (1, 'Hello');
INSERT INTO addresses (ROWID, address, comment) VALUES (1, 'named@x.test', 'Rollo Dupont'), (2, 'nameless@x.test', NULL);
INSERT INTO messages (ROWID, message_id, subject, mailbox, read, flagged, deleted) VALUES (10, 3001, 1, 1, 0, 0, 0);
INSERT INTO recipients (message, address, type, position) VALUES (10, 1, 0, 0), (10, 2, 0, 1);
"#,
                )
                .unwrap();
        }
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        backfill(&conn, &mail_db);

        let map = to_names_map(&conn, 10);
        assert_eq!(
            map.get("named@x.test"),
            Some(&serde_json::Value::String("Rollo Dupont".to_string()))
        );
        assert_eq!(map.get("nameless@x.test"), Some(&serde_json::Value::Null));

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
