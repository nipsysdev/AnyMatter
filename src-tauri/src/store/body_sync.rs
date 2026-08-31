//! Body backfill for the mirror: claim `body_state = 'pending'` rows in
//! bounded batches, read and clean the matching `.emlx` files, and
//! store the text in `messages.body_text` (FTS-indexed by trigger). A
//! row whose `message_id` already has a ready body elsewhere copies it
//! instead of re-reading a file. A rotating cursor walks rowids
//! downward, then jumps above the max to catch newly arrived rows.
//!
//! PRIVACY: body text is message-derived and never leaves the store —
//! log lines carry counts and the cursor id only; `.emlx` paths embed
//! account UUIDs and mailbox names and are never logged; unreadable,
//! missing, or unparseable files are a terminal `unavailable` state,
//! never retried and never reported with the path.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::body;
use crate::ingest::emlx_path::resolve_message_file;
use crate::jobs::JobPhase;
use crate::store::sync::SyncError;
use crate::store::{now_unix_ms, Store};

pub(crate) const BODY_CURSOR_KEY: &str = "body_cursor";
const BODY_BATCH: i64 = 200;

/// Bump when the body extraction derivation changes shape or meaning
/// (cleaner rewrite, new state machine); a mismatch flips every row
/// back to pending at open time and re-extraction overwrites them.
pub(crate) const BODIES_DERIVATION_VERSION: &str = "1";

/// `.emlx` files beyond this are pathological (inline base64 media,
/// not prose) and would spike batch memory — the row goes without a
/// body instead.
const MAX_EMLX_BYTES: u64 = 5 * 1024 * 1024;

/// A pending mirror row plus the already-extracted body of a duplicate
/// (same `message_id` in another mailbox), when one exists.
struct ClaimedRow {
    mail_rowid: i64,
    message_id: i64,
    deleted: i64,
    account_uuid: String,
    mailbox_path: String,
    sibling_body: Option<String>,
}

/// What a claimed row resolves to, computed outside the store lock —
/// file reads must never hold it.
enum BodyOutcome {
    /// Cleaned text, from the row's own file or copied from a sibling.
    Ready { text: String, copied: bool },
    /// No usable file or body. Terminal — never retried.
    Unavailable,
    /// Soft-deleted zombie row. Terminal — no body by policy.
    SkippedDeleted,
}

/// One bounded backfill step: claim, process outside the lock, write
/// guarded updates plus the cursor in a single transaction. Safe to
/// run concurrently with the lazy single-row path and the sync engine.
pub(crate) fn body_backfill_tick(store: &Store, mail_root: &Path) -> Result<(), SyncError> {
    if store.ensure_open(now_unix_ms()).is_err() {
        return Ok(());
    }
    let claimed = match store.with_conn(claim_batch) {
        Some(result) => result?,
        None => return Ok(()),
    };
    if claimed.is_empty() {
        return Ok(());
    }
    let next_cursor = claimed.iter().map(|row| row.mail_rowid).min().unwrap();
    let processed: Vec<(ClaimedRow, BodyOutcome)> = claimed
        .into_iter()
        .map(|row| {
            let outcome = process_row(&row, mail_root);
            (row, outcome)
        })
        .collect();
    store
        .with_conn(|conn| write_outcomes(conn, &processed, next_cursor))
        .transpose()?;
    let ready = processed
        .iter()
        .filter(|(_, o)| matches!(o, BodyOutcome::Ready { copied: false, .. }))
        .count();
    let copied = processed
        .iter()
        .filter(|(_, o)| matches!(o, BodyOutcome::Ready { copied: true, .. }))
        .count();
    let unavailable = processed
        .iter()
        .filter(|(_, o)| matches!(o, BodyOutcome::Unavailable))
        .count();
    let skipped = processed
        .iter()
        .filter(|(_, o)| matches!(o, BodyOutcome::SkippedDeleted))
        .count();
    eprintln!(
        "[anymatter:store] body backfill (rows={} ready={} copied={} unavailable={} skipped={} cursor={})",
        processed.len(),
        ready,
        copied,
        unavailable,
        skipped,
        next_cursor
    );
    Ok(())
}

/// Cumulative body-state counts for progress reporting — the honest
/// source is the table itself, not per-tick deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BodyStateCounts {
    pub pending: u64,
    pub ready: u64,
    pub unavailable: u64,
    pub skipped_deleted: u64,
    /// Rows in a state this build does not know — counted as
    /// processed, never pending, so a future state cannot vanish from
    /// totals or false-trigger the empty-mirror skip.
    pub other: u64,
}

impl BodyStateCounts {
    pub(crate) fn total(&self) -> u64 {
        self.pending + self.ready + self.unavailable + self.skipped_deleted + self.other
    }

    /// Every non-pending state is finished with the row.
    pub(crate) fn processed(&self) -> u64 {
        self.total() - self.pending
    }
}

/// None when the store is closed — nothing honest to report.
pub(crate) fn body_state_counts(store: &Store) -> Option<BodyStateCounts> {
    store.with_conn(count_body_states).and_then(|r| r.ok())
}

fn count_body_states(conn: &Connection) -> Result<BodyStateCounts, SyncError> {
    let mut counts = BodyStateCounts::default();
    let mut stmt = conn.prepare("SELECT body_state, COUNT(*) FROM messages GROUP BY body_state")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (state, n) = row?;
        let n = n as u64;
        match state.as_str() {
            "pending" => counts.pending = n,
            "ready" => counts.ready = n,
            "unavailable" => counts.unavailable = n,
            "skipped_deleted" => counts.skipped_deleted = n,
            _ => counts.other += n,
        }
    }
    Ok(counts)
}

/// Body-backfill slot decision from cumulative counts: pending>0 is
/// Running with honest counts, a drained mirror is an idempotent Done
/// (change-only emission makes re-reporting free). None when there is
/// nothing to say yet — an empty mirror keeps the slot Idle instead
/// of flashing Done 0/0 before the first sync lands rows.
pub(crate) fn body_progress(counts: &BodyStateCounts) -> Option<(JobPhase, u64, u64)> {
    let total = counts.total();
    if total == 0 {
        return None;
    }
    if counts.pending > 0 {
        Some((JobPhase::Running, counts.processed(), total))
    } else {
        Some((JobPhase::Done, total, total))
    }
}

/// Single-row lazy extraction, reserved for the classification stage.
#[allow(dead_code)]
pub(crate) fn ensure_body(store: &Store, mail_root: &Path, mail_rowid: i64) -> Option<String> {
    if store.ensure_open(now_unix_ms()).is_err() {
        return None;
    }
    let fetch = store
        .with_conn(|conn| fetch_single(conn, mail_rowid))
        .and_then(|r| r.ok())?;
    match fetch {
        SingleFetch::Ready(text) => text,
        SingleFetch::Terminal | SingleFetch::Missing => None,
        SingleFetch::Pending(row) => {
            let outcome = process_row(&row, mail_root);
            let text = match &outcome {
                BodyOutcome::Ready { text, .. } => Some(text.clone()),
                _ => None,
            };
            // Guarded like the batch writes; never touches the batch
            // cursor — moving it for a single row would skip the rows
            // in between.
            let _ = store
                .with_conn(|conn| write_single(conn, row.mail_rowid, &outcome))
                .transpose();
            text
        }
    }
}

const CLAIM_SQL: &str = "SELECT m.mail_rowid, m.message_id, m.deleted, mb.account_uuid, mb.path,
       (SELECT b.body_text FROM messages b
         WHERE b.message_id = m.message_id AND b.body_state = 'ready'
           AND b.body_text IS NOT NULL LIMIT 1) AS sibling_body
FROM messages m JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
WHERE m.body_state = 'pending' AND m.mail_rowid < ?1
ORDER BY m.mail_rowid DESC LIMIT ?2";

fn claim_batch(conn: &Connection) -> Result<Vec<ClaimedRow>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let mut cursor = state_get(&tx, BODY_CURSOR_KEY)?;
    if cursor == 0 {
        cursor = next_after_max(&tx)?;
    }
    let rows = {
        let mut stmt = tx.prepare(CLAIM_SQL)?;
        let mapped: Vec<ClaimedRow> = stmt
            .query_map(params![cursor, BODY_BATCH], |row| {
                Ok(ClaimedRow {
                    mail_rowid: row.get(0)?,
                    message_id: row.get(1)?,
                    deleted: row.get(2)?,
                    account_uuid: row.get(3)?,
                    mailbox_path: row.get(4)?,
                    sibling_body: row.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        mapped
    };
    if rows.is_empty() {
        // Rotation: everything below the cursor is drained, so jump to
        // just above the current max — rowids are never reused, so
        // only newly arrived rows remain claimable.
        let fresh = next_after_max(&tx)?;
        state_set(&tx, BODY_CURSOR_KEY, fresh)?;
    }
    tx.commit()?;
    Ok(rows)
}

fn next_after_max(conn: &Connection) -> Result<i64, SyncError> {
    conn.query_row(
        "SELECT IFNULL(MAX(mail_rowid), 0) + 1 FROM messages",
        [],
        |r| r.get(0),
    )
}

fn process_row(row: &ClaimedRow, mail_root: &Path) -> BodyOutcome {
    if row.deleted != 0 {
        return BodyOutcome::SkippedDeleted;
    }
    if let Some(text) = &row.sibling_body {
        return BodyOutcome::Ready {
            text: text.clone(),
            copied: true,
        };
    }
    let Some(file) = resolve_message_file(
        mail_root,
        &row.account_uuid,
        &row.mailbox_path,
        row.mail_rowid,
    ) else {
        return BodyOutcome::Unavailable;
    };
    if std::fs::metadata(&file).map_or(true, |m| m.len() > MAX_EMLX_BYTES) {
        return BodyOutcome::Unavailable;
    }
    match std::fs::read(&file) {
        Ok(bytes) => match body::extract_clean_body(&bytes) {
            Some(text) => BodyOutcome::Ready {
                text,
                copied: false,
            },
            None => BodyOutcome::Unavailable,
        },
        Err(_) => BodyOutcome::Unavailable,
    }
}

/// The `body_state = 'pending'` guard makes each statement a no-op when
/// the lazy path (or a crashed tick's re-run) already resolved the row,
/// so lazy and batch writes interleave idempotently.
fn write_outcomes(
    conn: &Connection,
    processed: &[(ClaimedRow, BodyOutcome)],
    next_cursor: i64,
) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut set_ready = tx.prepare(
            "UPDATE messages SET body_text = ?1, body_state = 'ready'
             WHERE mail_rowid = ?2 AND body_state = 'pending'",
        )?;
        for (row, outcome) in processed {
            if let BodyOutcome::Ready { text, .. } = outcome {
                set_ready.execute(params![text, row.mail_rowid])?;
            }
        }
    }
    // Duplicates claimed together can't see each other at claim time;
    // once one carries a ready body, propagate it to the still-pending
    // copies in the same transaction so a fileless duplicate never
    // lands in terminal `unavailable` next to a ready twin. This runs
    // BEFORE the terminal marks — their pending-guard then skips
    // propagated rows naturally.
    {
        let mut ids: Vec<i64> = processed.iter().map(|(row, _)| row.message_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let placeholders = vec!["?"; ids.len()].join(",");
        let mut propagate = tx.prepare(&format!(
            "UPDATE messages
                SET body_text = (SELECT b.body_text FROM messages b
                                  WHERE b.message_id = messages.message_id
                                    AND b.body_state = 'ready'
                                    AND b.body_text IS NOT NULL LIMIT 1),
                    body_state = 'ready'
              WHERE body_state = 'pending'
                AND message_id IN ({placeholders})
                AND EXISTS (SELECT 1 FROM messages b
                             WHERE b.message_id = messages.message_id
                               AND b.body_state = 'ready'
                               AND b.body_text IS NOT NULL)"
        ))?;
        propagate.execute(rusqlite::params_from_iter(ids.iter()))?;
    }
    {
        let mut mark_unavailable = tx.prepare(
            "UPDATE messages SET body_state = 'unavailable'
             WHERE mail_rowid = ?1 AND body_state = 'pending'",
        )?;
        let mut mark_skipped = tx.prepare(
            "UPDATE messages SET body_state = 'skipped_deleted'
             WHERE mail_rowid = ?1 AND body_state = 'pending'",
        )?;
        for (row, outcome) in processed {
            match outcome {
                BodyOutcome::Unavailable => {
                    mark_unavailable.execute(params![row.mail_rowid])?;
                }
                BodyOutcome::SkippedDeleted => {
                    mark_skipped.execute(params![row.mail_rowid])?;
                }
                BodyOutcome::Ready { .. } => {}
            }
        }
    }
    // Same txn as the writes: the cursor never advances past work that
    // did not land, and never lags behind work that did.
    state_set(&tx, BODY_CURSOR_KEY, next_cursor)?;
    tx.commit()?;
    Ok(())
}

fn write_single(
    conn: &Connection,
    mail_rowid: i64,
    outcome: &BodyOutcome,
) -> Result<(), SyncError> {
    match outcome {
        BodyOutcome::Ready { text, .. } => conn.execute(
            "UPDATE messages SET body_text = ?1, body_state = 'ready'
             WHERE mail_rowid = ?2 AND body_state = 'pending'",
            params![text, mail_rowid],
        ),
        BodyOutcome::Unavailable => conn.execute(
            "UPDATE messages SET body_state = 'unavailable'
             WHERE mail_rowid = ?1 AND body_state = 'pending'",
            params![mail_rowid],
        ),
        BodyOutcome::SkippedDeleted => conn.execute(
            "UPDATE messages SET body_state = 'skipped_deleted'
             WHERE mail_rowid = ?1 AND body_state = 'pending'",
            params![mail_rowid],
        ),
    }?;
    Ok(())
}

enum SingleFetch {
    Ready(Option<String>),
    Pending(ClaimedRow),
    /// `unavailable` or `skipped_deleted` — terminal, no body to serve.
    Terminal,
    Missing,
}

fn fetch_single(conn: &Connection, mail_rowid: i64) -> Result<SingleFetch, SyncError> {
    let row = conn
        .query_row(
            "SELECT m.mail_rowid, m.message_id, m.deleted, m.body_state, m.body_text,
                    mb.account_uuid, mb.path,
                    (SELECT b.body_text FROM messages b
                      WHERE b.message_id = m.message_id AND b.body_state = 'ready'
                        AND b.body_text IS NOT NULL LIMIT 1) AS sibling_body
             FROM messages m JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
             WHERE m.mail_rowid = ?1",
            [mail_rowid],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        mail_rowid,
        message_id,
        deleted,
        state,
        body_text,
        account_uuid,
        mailbox_path,
        sibling_body,
    )) = row
    else {
        return Ok(SingleFetch::Missing);
    };
    Ok(match state.as_str() {
        "ready" => SingleFetch::Ready(body_text),
        "pending" => SingleFetch::Pending(ClaimedRow {
            mail_rowid,
            message_id,
            deleted,
            account_uuid,
            mailbox_path,
            sibling_body,
        }),
        _ => SingleFetch::Terminal,
    })
}

fn state_get(conn: &Connection, key: &str) -> Result<i64, SyncError> {
    let v: Option<i64> = conn
        .query_row("SELECT v FROM sync_state WHERE k = ?1", [key], |r| r.get(0))
        .optional()?;
    Ok(v.unwrap_or(0))
}

fn state_set(conn: &Connection, key: &str, value: i64) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO sync_state (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::framing::build_emlx;
    use crate::ingest::fixture;
    use crate::store::rebuild::{wipe_derived, WipeScope};
    use crate::store::sync::{sync_tick, SyncTick};
    use crate::store::testutil::scratch;
    use std::path::PathBuf;

    const PLIST: &[u8] = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict></dict></plist>";
    const MAILBOX_ID_DIR: &str = "11111111-2222-3333-4444-555555555555";

    struct Harness {
        dir: PathBuf,
        mail_root: PathBuf,
        store: Store,
        fix: fixture::Fixture,
    }

    fn harness(tag: &str) -> Harness {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 4);
        let mail_root = dir.join("mail-root");
        std::fs::create_dir_all(&mail_root).unwrap();
        Harness {
            dir,
            mail_root,
            store,
            fix,
        }
    }

    /// Materialize `<rowid>.emlx` under the mirrored mailbox's on-disk
    /// tree. Fixture rowids are all < 1000, so no shard dirs.
    fn write_emlx(h: &Harness, mailbox_rowid: i64, message_rowid: i64, body: &str) {
        let (account, path): (String, String) = h
            .store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT account_uuid, path FROM mailboxes WHERE mail_rowid = ?1",
                    [mailbox_rowid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
            .unwrap();
        let mut mbox = h.mail_root.join(account);
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            mbox.push(format!("{seg}.mbox"));
        }
        let messages = mbox.join(MAILBOX_ID_DIR).join("Data").join("Messages");
        std::fs::create_dir_all(&messages).unwrap();
        let message = format!("Content-Type: text/plain; charset=utf-8\n\n{body}");
        std::fs::write(
            messages.join(format!("{message_rowid}.emlx")),
            build_emlx(message.as_bytes(), PLIST),
        )
        .unwrap();
    }

    /// Grow the mail fixture by one message and mirror it in.
    fn insert_into_mailbox(h: &Harness, message_id: i64, mailbox_rowid: i64) {
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, subject, date_sent, date_received,
                    mailbox, flags, read, flagged, deleted, size, conversation_id)
                 VALUES (?1, ?2, 1, 1740001000, 1740001100, ?3, 0, 0, 0, 0, 512, 1)",
                params![message_id, message_id + 1000, mailbox_rowid],
            )
            .unwrap();
        drop(writer);
        assert!(matches!(sync_tick(&h.store, &h.fix.db), SyncTick::Ran(_)));
    }

    fn tick(h: &Harness) {
        body_backfill_tick(&h.store, &h.mail_root).unwrap();
    }

    /// Enough ticks for any batch split plus the rotation ticks.
    fn drain(h: &Harness) {
        for _ in 0..10 {
            tick(h);
        }
    }

    fn body_state(h: &Harness, rowid: i64) -> String {
        h.store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_state FROM messages WHERE mail_rowid = ?1",
                    [rowid],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn body_text(h: &Harness, rowid: i64) -> Option<String> {
        h.store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_text FROM messages WHERE mail_rowid = ?1",
                    [rowid],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn cursor(h: &Harness) -> i64 {
        h.store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT v FROM sync_state WHERE k = ?1",
                    [BODY_CURSOR_KEY],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn cleanup(h: Harness) {
        let Harness { dir, .. } = h;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backfill_populates_ready_state_and_body() {
        let h = harness("body-ready");
        write_emlx(&h, 1, 1, "quarterly xenonflax body");
        write_emlx(&h, 1, 2, "plain body two");
        write_emlx(&h, 2, 3, "sent body three");
        tick(&h);

        assert_eq!(body_state(&h, 1), "ready");
        assert_eq!(body_state(&h, 2), "ready");
        assert_eq!(body_state(&h, 3), "ready");
        assert_eq!(
            body_text(&h, 1).as_deref(),
            Some("quarterly xenonflax body")
        );
        assert_eq!(body_text(&h, 2).as_deref(), Some("plain body two"));
        assert_eq!(body_text(&h, 3).as_deref(), Some("sent body three"));
        // Fixture row 4 is the soft-deleted zombie.
        assert_eq!(body_state(&h, 4), "skipped_deleted");
        assert_eq!(body_text(&h, 4), None);
        cleanup(h);
    }

    #[test]
    fn body_only_term_matches_in_fts() {
        let h = harness("body-fts");
        write_emlx(&h, 1, 1, "xenonflax");
        write_emlx(&h, 1, 2, "unrelated filler words");
        write_emlx(&h, 2, 3, "entirely different prose");
        tick(&h);

        let hit: Option<i64> = h
            .store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT rowid FROM messages_fts WHERE messages_fts MATCH 'xenonflax'",
                    [],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap()
            .unwrap();
        assert_eq!(hit, Some(1));
        cleanup(h);
    }

    #[test]
    fn missing_file_becomes_unavailable_not_error() {
        let h = harness("body-missing");
        write_emlx(&h, 1, 1, "present body");
        // Rows 2 and 3 never get a file on disk.
        tick(&h);
        assert_eq!(body_state(&h, 1), "ready");
        assert_eq!(body_state(&h, 2), "unavailable");
        assert_eq!(body_state(&h, 3), "unavailable");
        assert_eq!(body_text(&h, 2), None);
        // Terminal: later ticks never retry.
        tick(&h);
        assert_eq!(body_state(&h, 2), "unavailable");
        cleanup(h);
    }

    #[test]
    fn deleted_row_is_skipped() {
        let h = harness("body-deleted");
        h.store
            .with_conn(|conn| {
                conn.execute("UPDATE messages SET deleted = 1 WHERE mail_rowid = 2", [])
            })
            .unwrap()
            .unwrap();
        write_emlx(&h, 1, 1, "kept body");
        write_emlx(&h, 1, 2, "file exists but row is deleted");
        tick(&h);

        assert_eq!(body_state(&h, 2), "skipped_deleted");
        assert_eq!(body_text(&h, 2), None);
        assert_eq!(body_state(&h, 1), "ready");
        cleanup(h);
    }

    /// Same message_id lands in a second mailbox with no file of its
    /// own; the drained sibling's body is copied, not re-read.
    #[test]
    fn sibling_dedupe_copies_body() {
        let h = harness("body-sibling");
        write_emlx(&h, 2, 3, "shared duplicate body");
        drain(&h);
        assert_eq!(body_state(&h, 3), "ready");

        insert_into_mailbox(&h, 1003, 1);
        for _ in 0..10 {
            if body_state(&h, 5) != "pending" {
                break;
            }
            tick(&h);
        }
        assert_eq!(body_state(&h, 5), "ready");
        assert_eq!(body_text(&h, 5).as_deref(), Some("shared duplicate body"));
        assert_eq!(body_text(&h, 5), body_text(&h, 3));
        cleanup(h);
    }

    /// Two copies of one message claimed in the SAME batch: the
    /// fileless duplicate is rescued by within-batch propagation, not
    /// lost to terminal `unavailable`.
    #[test]
    fn within_batch_sibling_is_propagated_not_lost() {
        let h = harness("body-batch-sibling");
        insert_into_mailbox(&h, 1003, 1);
        write_emlx(&h, 2, 3, "batch shared body");
        // One tick claims both rows (5 > 3, same descending batch).
        tick(&h);
        assert_eq!(body_state(&h, 3), "ready");
        assert_eq!(body_state(&h, 5), "ready");
        assert_eq!(body_text(&h, 5), body_text(&h, 3));
        cleanup(h);
    }

    #[test]
    fn oversized_emlx_file_is_skipped() {
        let h = harness("body-oversize");
        write_emlx(&h, 1, 1, &"x".repeat(6_000_000));
        drain(&h);
        assert_eq!(body_state(&h, 1), "unavailable");
        assert_eq!(body_text(&h, 1), None);
        cleanup(h);
    }

    #[test]
    fn cursor_rotates() {
        let h = harness("body-cursor");
        write_emlx(&h, 1, 1, "first body");
        drain(&h);
        assert_eq!(cursor(&h), 5);

        insert_into_mailbox(&h, 1005, 1);
        write_emlx(&h, 1, 5, "late body");
        assert_eq!(body_state(&h, 5), "pending");
        for _ in 0..10 {
            if body_state(&h, 5) == "ready" {
                break;
            }
            tick(&h);
        }
        assert_eq!(body_state(&h, 5), "ready");
        assert_eq!(body_text(&h, 5).as_deref(), Some("late body"));
        drain(&h);
        assert_eq!(cursor(&h), 6);
        cleanup(h);
    }

    /// The reconcile upsert rewrites a changed row; its column list
    /// must not clobber the backfilled body or its state.
    #[test]
    fn metadata_resync_preserves_body() {
        let h = harness("body-resync");
        write_emlx(&h, 1, 1, "durable body");
        tick(&h);
        assert_eq!(body_state(&h, 1), "ready");

        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute("UPDATE messages SET read = 1 WHERE ROWID = 1", [])
            .unwrap();
        drop(writer);
        assert!(matches!(sync_tick(&h.store, &h.fix.db), SyncTick::Ran(_)));

        assert_eq!(body_state(&h, 1), "ready");
        assert_eq!(body_text(&h, 1).as_deref(), Some("durable body"));
        cleanup(h);
    }

    #[test]
    fn body_state_counts_derives_totals_and_processed() {
        let h = harness("body-counts");
        write_emlx(&h, 1, 1, "ready one");
        write_emlx(&h, 2, 3, "ready two");
        drain(&h);
        // Row 2 never gets a file; row 4 is the soft-deleted zombie.
        let c = body_state_counts(&h.store).unwrap();
        assert_eq!(
            (
                c.pending,
                c.ready,
                c.unavailable,
                c.skipped_deleted,
                c.other
            ),
            (0, 2, 1, 1, 0)
        );
        assert_eq!((c.processed(), c.total()), (4, 4));

        // A state this build doesn't know lands in `other`: counted in
        // total and processed, never pending, and never a phantom
        // empty mirror.
        h.store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages (mail_rowid, mailbox_id, message_id, body_state)
                     VALUES (9001, 1, 9001, 'teleported')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let c = body_state_counts(&h.store).unwrap();
        assert_eq!(c.other, 1);
        assert_eq!((c.processed(), c.total()), (5, 5));

        insert_into_mailbox(&h, 1005, 1);
        let c = body_state_counts(&h.store).unwrap();
        assert_eq!(c.pending, 1);
        assert_eq!((c.processed(), c.total()), (5, 6));
        cleanup(h);
    }

    #[test]
    fn body_progress_runs_on_pending_done_when_drained_none_when_empty() {
        let counts = |pending, ready, unavailable, skipped_deleted, other| BodyStateCounts {
            pending,
            ready,
            unavailable,
            skipped_deleted,
            other,
        };
        assert_eq!(
            body_progress(&counts(2, 1, 0, 0, 0)),
            Some((JobPhase::Running, 1, 3))
        );
        // Unknown states are processed, not pending.
        assert_eq!(
            body_progress(&counts(1, 0, 0, 0, 2)),
            Some((JobPhase::Running, 2, 3))
        );
        assert_eq!(
            body_progress(&counts(0, 2, 1, 1, 0)),
            Some((JobPhase::Done, 4, 4))
        );
        assert_eq!(body_progress(&BodyStateCounts::default()), None);
    }

    #[test]
    fn body_state_counts_on_empty_table_is_zero_and_closed_store_is_none() {
        let dir = scratch("body-counts-empty");
        let store = Store::new(dir.join("anymatter.db"));
        assert!(body_state_counts(&store).is_none());
        store.ensure_open(1_000).unwrap();
        let c = body_state_counts(&store).unwrap();
        assert_eq!(
            (c.pending, c.ready, c.unavailable, c.skipped_deleted),
            (0, 0, 0, 0)
        );
        assert_eq!((c.processed(), c.total()), (0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ensure_body_returns_cleaned_text_for_single_row() {
        let h = harness("body-lazy");
        write_emlx(&h, 1, 2, "Visible line.\n\nOn Sun wrote:\n> quoted tail");
        assert_eq!(
            ensure_body(&h.store, &h.mail_root, 2).as_deref(),
            Some("Visible line.")
        );
        assert_eq!(body_state(&h, 2), "ready");

        // Already-ready rows serve the stored copy.
        assert_eq!(
            ensure_body(&h.store, &h.mail_root, 2).as_deref(),
            Some("Visible line.")
        );
        // Missing row and the fixture's soft-deleted row yield None.
        assert_eq!(ensure_body(&h.store, &h.mail_root, 999), None);
        assert_eq!(ensure_body(&h.store, &h.mail_root, 4), None);
        assert_eq!(body_state(&h, 4), "skipped_deleted");
        cleanup(h);
    }

    /// A full wipe between claim and write_outcomes strands a stale
    /// body_cursor in the fresh sync_state; the next claim comes back
    /// empty once (rotating the cursor above the max) and pending rows
    /// are claimable again right after.
    #[test]
    fn full_wipe_between_claim_and_write_outcomes_self_heals() {
        let h = harness("body-wipe-race");
        let claimed = h.store.with_conn(claim_batch).unwrap().unwrap();
        assert_eq!(claimed.len(), 4);
        let next_cursor = claimed.iter().map(|row| row.mail_rowid).min().unwrap();
        let processed: Vec<(ClaimedRow, BodyOutcome)> = claimed
            .into_iter()
            .map(|row| (row, BodyOutcome::Unavailable))
            .collect();

        h.store
            .with_conn(|conn| wipe_derived(conn, WipeScope::Full))
            .unwrap()
            .unwrap();
        h.store
            .with_conn(|conn| write_outcomes(conn, &processed, next_cursor))
            .unwrap()
            .unwrap();
        let stale_cursor: i64 = h
            .store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT v FROM sync_state WHERE k = ?1",
                    [BODY_CURSOR_KEY],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(stale_cursor, next_cursor);

        assert!(matches!(sync_tick(&h.store, &h.fix.db), SyncTick::Ran(_)));
        let rotated = h.store.with_conn(claim_batch).unwrap().unwrap();
        assert!(rotated.is_empty());
        let healed = h.store.with_conn(claim_batch).unwrap().unwrap();
        assert_eq!(healed.len(), 4);
        cleanup(h);
    }
}
