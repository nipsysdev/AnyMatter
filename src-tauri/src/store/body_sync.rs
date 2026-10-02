//! Body backfill for the mirror: claim rows needing derivation in
//! bounded batches, read and clean the matching `.emlx` files, and
//! store the text in `messages.body_text` (FTS-indexed by trigger).
//! A row whose `message_id` already has a current-version ready body
//! elsewhere copies it instead of re-reading a file. A rotating cursor
//! walks rowids downward, then jumps above the max to catch newly
//! arrived rows.
//!
//! Provenance is per row: every derived write stamps
//! `messages.body_version` with `BODIES_DERIVATION_VERSION`, so a
//! version bump needs no wipe — stale rows (older or NULL stamp)
//! simply become claimable again and are overwritten in place, with
//! the old text served until each row lands.
//!
//! PRIVACY: body text is message-derived and never leaves the store —
//! log lines carry counts and the cursor id only; `.emlx` paths embed
//! account UUIDs and mailbox names and are never logged; unreadable,
//! missing, or unparseable files are a terminal `unavailable` state,
//! never retried and never reported with the path.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::body;
use crate::body::framing;
use crate::ingest::emlx_path::resolve_message_file;
use crate::jobs::JobPhase;
use crate::store::filing::automated::SniffHeaders;
use crate::store::sync::SyncError;
use crate::store::typefloor::{clear_type_floor, floor_type, stamp_type_floor};
use crate::store::{now_unix_ms, Store};

pub(crate) const BODY_CURSOR_KEY: &str = "body_cursor";
const BODY_BATCH: i64 = 200;

/// Derivation version of the bodies layer, stamped per row in
/// `messages.body_version` on every derived write. Bump when the body
/// extraction derivation changes shape or meaning (cleaner rewrite,
/// new state machine) — stale rows become claimable again and the
/// existing backfill sweeps them incrementally, no wipe and no empty
/// window. Rows stamped by a newer build are never touched (a
/// downgrade must not clobber newer-derived content).
pub(crate) const BODIES_DERIVATION_VERSION: u64 = 1;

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
    subject: Option<String>,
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
/// guarded updates plus the cursor in a single transaction. An idle
/// store costs one grouped count — the claim scan is skipped while
/// nothing is claimable. Safe to run concurrently with the lazy
/// single-row path and the sync engine.
pub(crate) fn body_backfill_tick(store: &Store, mail_root: &Path) -> Result<(), SyncError> {
    if store.ensure_open(now_unix_ms()).is_err() {
        return Ok(());
    }
    let claimable = match store.with_conn(|conn| count_body_states(conn).map(|c| c.claimable)) {
        Some(result) => result?,
        None => return Ok(()),
    };
    // Nothing claimable: skip the scan, and leave the cursor stale on
    // purpose — the empty-claim rotation inside claim_batch
    // self-corrects it within a tick of new work appearing.
    if claimable == 0 {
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
    let mut processed: Vec<(ClaimedRow, BodyOutcome)> = Vec::with_capacity(claimed.len());
    let mut sniff_captures: Vec<(i64, SniffHeaders)> = Vec::new();
    for row in claimed {
        let (outcome, sniff) = process_row(&row, mail_root);
        if let Some(capture) = sniff {
            sniff_captures.push((row.message_id, capture));
        }
        processed.push((row, outcome));
    }
    store
        .with_conn(|conn| write_outcomes(conn, &processed, &sniff_captures, next_cursor))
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
    /// Rows in a state this build does not know. The claim predicate
    /// whitelists states, so these are never claimable whatever their
    /// version; they count as processed and cannot vanish from totals
    /// or false-trigger the empty-mirror skip.
    pub other: u64,
    /// Rows the claim predicate would take (pending plus stale ready
    /// rows) — the honest remaining-work number once provenance is
    /// per row.
    pub claimable: u64,
}

impl BodyStateCounts {
    pub(crate) fn total(&self) -> u64 {
        self.pending + self.ready + self.unavailable + self.skipped_deleted + self.other
    }

    /// Everything the current derivation is finished with.
    pub(crate) fn processed(&self) -> u64 {
        self.total() - self.claimable
    }
}

/// None when the store is closed — nothing honest to report.
pub(crate) fn body_state_counts(store: &Store) -> Option<BodyStateCounts> {
    store.with_conn(count_body_states).and_then(|r| r.ok())
}

/// One grouped scan produces the state totals; `claimable` is derived
/// in Rust from the same groups, mirroring the whitelisted claim
/// predicate exactly.
fn count_body_states(conn: &Connection) -> Result<BodyStateCounts, SyncError> {
    let mut counts = BodyStateCounts::default();
    let mut stmt = conn.prepare(&format!(
        "SELECT body_state,
                body_version IS NULL,
                body_version IS NOT NULL AND body_version < {BODIES_DERIVATION_VERSION},
                COUNT(*)
           FROM messages
          GROUP BY body_state,
                   body_version IS NULL,
                   body_version IS NOT NULL AND body_version < {BODIES_DERIVATION_VERSION}"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, bool>(1)?,
            row.get::<_, bool>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (state, unstamped, stale, n) = row?;
        let n = n as u64;
        match state.as_str() {
            "pending" => {
                counts.pending += n;
                counts.claimable += n;
            }
            "ready" => {
                counts.ready += n;
                if unstamped || stale {
                    counts.claimable += n;
                }
            }
            "unavailable" => counts.unavailable += n,
            "skipped_deleted" => counts.skipped_deleted += n,
            _ => counts.other += n,
        }
    }
    Ok(counts)
}

/// Body-backfill slot decision from cumulative counts: remaining
/// claimable work is Running with honest counts, a drained mirror is
/// an idempotent Done (change-only emission makes re-reporting free).
/// None when there is nothing to say yet — an empty mirror keeps the
/// slot Idle instead of flashing Done 0/0 before the first sync lands
/// rows.
pub(crate) fn body_progress(counts: &BodyStateCounts) -> Option<(JobPhase, u64, u64)> {
    let total = counts.total();
    if total == 0 {
        return None;
    }
    if counts.claimable > 0 {
        Some((JobPhase::Running, counts.processed(), total))
    } else {
        Some((JobPhase::Done, total, total))
    }
}

/// The one predicate for rows this build may (re)derive, whitelisted
/// by state: only 'pending' and 'ready' ever claim. Pending rows
/// always claim — a pending row holds no derived content to clobber,
/// even when a newer build stamped it, and the write then honestly
/// re-stamps this build's version. Ready rows claim only when their
/// `body_version` is NULL (unknown provenance) or older than this
/// build. Every other state — terminal today, or coined by a future
/// build — is untouchable by construction, whatever its version.
fn claimable(prefix: &str) -> String {
    format!(
        "({prefix}body_state = 'pending'
            OR ({prefix}body_state = 'ready'
                AND ({prefix}body_version IS NULL
                     OR {prefix}body_version < {BODIES_DERIVATION_VERSION})))"
    )
}

/// Claim the rows below the rotating cursor. The sibling lookup only
/// trusts current-version ready bodies — copying older or
/// unknown-version text and stamping it current would lie about
/// provenance.
fn claim_sql() -> String {
    format!(
        "SELECT m.mail_rowid, m.message_id, m.deleted, m.subject, mb.account_uuid, mb.path,
       (SELECT b.body_text FROM messages b
         WHERE b.message_id = m.message_id AND b.body_state = 'ready'
           AND b.body_version = {BODIES_DERIVATION_VERSION}
           AND b.body_text IS NOT NULL LIMIT 1) AS sibling_body
FROM messages m JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
WHERE {} AND m.mail_rowid < ?1
ORDER BY m.mail_rowid DESC LIMIT ?2",
        claimable("m.")
    )
}

fn claim_batch(conn: &Connection) -> Result<Vec<ClaimedRow>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let mut cursor = state_get(&tx, BODY_CURSOR_KEY)?;
    if cursor == 0 {
        cursor = next_after_max(&tx)?;
    }
    let rows = {
        let mut stmt = tx.prepare(&claim_sql())?;
        let mapped: Vec<ClaimedRow> = stmt
            .query_map(params![cursor, BODY_BATCH], |row| {
                Ok(ClaimedRow {
                    mail_rowid: row.get(0)?,
                    message_id: row.get(1)?,
                    deleted: row.get(2)?,
                    subject: row.get(3)?,
                    account_uuid: row.get(4)?,
                    mailbox_path: row.get(5)?,
                    sibling_body: row.get(6)?,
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
        if fresh != cursor {
            state_set(&tx, BODY_CURSOR_KEY, fresh)?;
        }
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

/// File reads happen here, outside the store lock. The sniff-header
/// capture rides the same read: whenever the `.emlx` bytes are in
/// hand, the header block is scanned (no second MIME parse) and the
/// capture returned alongside the body outcome — the sibling-copy,
/// deleted, missing-file, and oversized paths read no file and
/// capture nothing.
fn process_row(row: &ClaimedRow, mail_root: &Path) -> (BodyOutcome, Option<SniffHeaders>) {
    if row.deleted != 0 {
        return (BodyOutcome::SkippedDeleted, None);
    }
    if let Some(text) = &row.sibling_body {
        return (
            BodyOutcome::Ready {
                text: text.clone(),
                copied: true,
            },
            None,
        );
    }
    let Some(file) = resolve_message_file(
        mail_root,
        &row.account_uuid,
        &row.mailbox_path,
        row.mail_rowid,
    ) else {
        return (BodyOutcome::Unavailable, None);
    };
    if std::fs::metadata(&file).map_or(true, |m| m.len() > MAX_EMLX_BYTES) {
        return (BodyOutcome::Unavailable, None);
    }
    match std::fs::read(&file) {
        Ok(bytes) => {
            let sniff = framing::split(&bytes)
                .ok()
                .map(SniffHeaders::from_raw_message)
                .filter(|capture| !capture.is_absent());
            let outcome = match body::extract_clean_body(&bytes) {
                Some(text) => BodyOutcome::Ready {
                    text,
                    copied: false,
                },
                None => BodyOutcome::Unavailable,
            };
            (outcome, sniff)
        }
        Err(_) => (BodyOutcome::Unavailable, None),
    }
}

/// Guarded, version-stamping writes. The guard is the same claim
/// predicate that selected the rows, so a re-run after a crash (or a
/// racing lazy write) is a no-op on already-resolved rows, and a row
/// stamped by a newer build is never downgraded. Every write stamps
/// `body_version` — the row now carries this build's derivation.
/// Sniff captures from this batch's file reads land in the same
/// transaction, write-once — a re-derivation that re-reads a file
/// cannot rewrite a captured row.
fn write_outcomes(
    conn: &Connection,
    processed: &[(ClaimedRow, BodyOutcome)],
    sniff_captures: &[(i64, SniffHeaders)],
    next_cursor: i64,
) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    for (message_id, capture) in sniff_captures {
        capture.write_once(&tx, *message_id)?;
    }
    // The type floor rides the same transaction: with the sniff
    // capture in hand and the cleaned body known, the deterministic
    // verdict lands before any model pass — also for rows whose body
    // never cleaned (a DSN's headers prove `bounce` on their own).
    // A rules pointer whose rule no longer fires is deleted here —
    // the sweep's heal, at hook time. Duplicates of one message
    // share a message_id and the same floor, so each message stamps
    // once.
    {
        let now = now_unix_ms();
        let sniff_by_id: HashMap<i64, &SniffHeaders> =
            sniff_captures.iter().map(|(id, c)| (*id, c)).collect();
        let mut stamped: HashSet<i64> = HashSet::new();
        for (row, outcome) in processed {
            if !stamped.insert(row.message_id) {
                continue;
            }
            let body = match outcome {
                BodyOutcome::Ready { text, .. } => Some(text.as_str()),
                _ => None,
            };
            let sniff = sniff_by_id.get(&row.message_id).copied();
            match floor_type(sniff, row.subject.as_deref(), body) {
                Some(category) => {
                    stamp_type_floor(&tx, row.message_id, category, now)?;
                }
                None => {
                    clear_type_floor(&tx, row.message_id)?;
                }
            }
        }
    }
    {
        let mut set_ready = tx.prepare(&format!(
            "UPDATE messages SET body_text = ?1, body_state = 'ready',
                   body_version = {BODIES_DERIVATION_VERSION}
             WHERE mail_rowid = ?2 AND {}",
            claimable("")
        ))?;
        for (row, outcome) in processed {
            if let BodyOutcome::Ready { text, .. } = outcome {
                set_ready.execute(params![text, row.mail_rowid])?;
            }
        }
    }
    // Duplicates claimed together can't see each other at claim time;
    // once one carries a current-version ready body, propagate it to
    // the still-claimable copies in the same transaction so a fileless
    // duplicate never lands in terminal `unavailable` next to a ready
    // twin. This runs BEFORE the terminal marks — their guard then
    // skips propagated rows naturally.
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
                                    AND b.body_version = {BODIES_DERIVATION_VERSION}
                                    AND b.body_text IS NOT NULL LIMIT 1),
                    body_state = 'ready',
                    body_version = {BODIES_DERIVATION_VERSION}
              WHERE {}
                AND message_id IN ({placeholders})
                AND EXISTS (SELECT 1 FROM messages b
                             WHERE b.message_id = messages.message_id
                               AND b.body_state = 'ready'
                               AND b.body_version = {BODIES_DERIVATION_VERSION}
                               AND b.body_text IS NOT NULL)",
            claimable("")
        ))?;
        propagate.execute(rusqlite::params_from_iter(ids.iter()))?;
    }
    {
        // Terminal outcomes clear any stale text: an `unavailable`
        // stamped by this build must not keep serving (or FTS-index)
        // an older derivation's body.
        let mut mark_unavailable = tx.prepare(&format!(
            "UPDATE messages SET body_text = NULL, body_state = 'unavailable',
                   body_version = {BODIES_DERIVATION_VERSION}
             WHERE mail_rowid = ?1 AND {}",
            claimable("")
        ))?;
        let mut mark_skipped = tx.prepare(&format!(
            "UPDATE messages SET body_text = NULL, body_state = 'skipped_deleted',
                   body_version = {BODIES_DERIVATION_VERSION}
             WHERE mail_rowid = ?1 AND {}",
            claimable("")
        ))?;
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
    use crate::store::rebuild::wipe_derived;
    use crate::store::sync::{sync_tick, SyncTick};
    use crate::store::testutil::{crafted, scratch};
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
        write_emlx_raw(
            h,
            mailbox_rowid,
            message_rowid,
            &format!("Content-Type: text/plain; charset=utf-8\n\n{body}"),
        );
    }

    /// Same, but with the full raw message bytes (headers included) —
    /// the sniff-capture seam.
    fn write_emlx_raw(h: &Harness, mailbox_rowid: i64, message_rowid: i64, message: &str) {
        std::fs::create_dir_all(emlx_dir(h, mailbox_rowid)).unwrap();
        std::fs::write(
            emlx_dir(h, mailbox_rowid).join(format!("{message_rowid}.emlx")),
            build_emlx(message.as_bytes(), PLIST),
        )
        .unwrap();
    }

    /// The on-disk Messages dir a row's `.emlx` lives under.
    fn emlx_dir(h: &Harness, mailbox_rowid: i64) -> PathBuf {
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
        mbox.join(MAILBOX_ID_DIR).join("Data").join("Messages")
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

    fn body_version(h: &Harness, rowid: i64) -> Option<i64> {
        h.store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_version FROM messages WHERE mail_rowid = ?1",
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

    fn write_single(
        conn: &Connection,
        mail_rowid: i64,
        outcome: &BodyOutcome,
    ) -> Result<(), SyncError> {
        let (state, text) = match outcome {
            BodyOutcome::Ready { text, .. } => ("ready", Some(text.as_str())),
            BodyOutcome::Unavailable => ("unavailable", None),
            BodyOutcome::SkippedDeleted => ("skipped_deleted", None),
        };
        conn.execute(
            &format!(
                "UPDATE messages SET body_text = ?1, body_state = ?2,
                       body_version = {BODIES_DERIVATION_VERSION}
                  WHERE mail_rowid = ?3 AND {}",
                claimable("")
            ),
            params![text, state, mail_rowid],
        )?;
        Ok(())
    }

    /// A version change is a deliberate release-time decision — tests, fixtures, and the bump checklist ride along.
    #[test]
    fn bodies_derivation_version_is_deliberate() {
        assert_eq!(BODIES_DERIVATION_VERSION, 1);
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
        for rowid in 1..=4 {
            assert_eq!(
                body_version(&h, rowid),
                Some(BODIES_DERIVATION_VERSION as i64),
                "row {rowid} must carry this build's stamp"
            );
        }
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
        assert_eq!(body_version(&h, 5), Some(BODIES_DERIVATION_VERSION as i64));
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
        // Idle ticks skip the claim scan, so the cursor rests at the
        // last claim's floor instead of rotating above the max.
        assert_eq!(cursor(&h), 1);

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
        assert_eq!(cursor(&h), 5);
        // A direct empty claim still rotates above the max.
        assert!(h.store.with_conn(claim_batch).unwrap().unwrap().is_empty());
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
                c.other,
                c.claimable
            ),
            (0, 2, 1, 1, 0, 0)
        );
        assert_eq!((c.processed(), c.total()), (4, 4));

        // A state this build doesn't know, written at this build's
        // version: counted in total and processed, never claimable,
        // and never a phantom empty mirror.
        h.store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages (mail_rowid, mailbox_id, message_id, body_state, body_version)
                     VALUES (9001, 1, 9001, 'teleported', ?1)",
                    [BODIES_DERIVATION_VERSION as i64],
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
        assert_eq!(c.claimable, 1);
        assert_eq!((c.processed(), c.total()), (5, 6));
        cleanup(h);
    }

    #[test]
    fn body_progress_runs_on_claimable_done_when_drained_none_when_empty() {
        let counts =
            |claimable, pending, ready, unavailable, skipped_deleted, other| BodyStateCounts {
                claimable,
                pending,
                ready,
                unavailable,
                skipped_deleted,
                other,
            };
        assert_eq!(
            body_progress(&counts(2, 2, 1, 0, 0, 0)),
            Some((JobPhase::Running, 1, 3))
        );
        // Stale ready rows keep the slot Running until the sweep
        // overwrites them.
        assert_eq!(
            body_progress(&counts(1, 0, 3, 0, 0, 0)),
            Some((JobPhase::Running, 2, 3))
        );
        // Unknown states written by newer builds are processed, not
        // claimable.
        assert_eq!(
            body_progress(&counts(1, 1, 0, 0, 0, 2)),
            Some((JobPhase::Running, 2, 3))
        );
        assert_eq!(
            body_progress(&counts(0, 0, 2, 1, 1, 0)),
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
            (
                c.pending,
                c.ready,
                c.unavailable,
                c.skipped_deleted,
                c.claimable
            ),
            (0, 0, 0, 0, 0)
        );
        assert_eq!((c.processed(), c.total()), (0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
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

        h.store.with_conn(wipe_derived).unwrap().unwrap();
        h.store
            .with_conn(|conn| write_outcomes(conn, &processed, &[], next_cursor))
            .unwrap()
            .unwrap();
        let stale_cursor = cursor(&h);
        assert_eq!(stale_cursor, next_cursor);

        assert!(matches!(sync_tick(&h.store, &h.fix.db), SyncTick::Ran(_)));
        let rotated = h.store.with_conn(claim_batch).unwrap().unwrap();
        assert!(rotated.is_empty());
        let healed = h.store.with_conn(claim_batch).unwrap().unwrap();
        assert_eq!(healed.len(), 4);
        cleanup(h);
    }

    fn craft_row(store: &Store, rowid: i64, message_id: i64, state: &str, version: Option<i64>) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, body_state, body_version)
                     VALUES (?1, 1, ?2, ?3, ?4)",
                    params![rowid, message_id, state, version],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// The claim predicate, row by row: pending always claims (a newer
    /// stamp on a pending row has no content to protect); ready rows
    /// obey their version strictly — NULL or older claims, current or
    /// newer does not; terminal rows are never re-claimed by version;
    /// unknown states are untouchable whatever their version.
    #[test]
    fn claim_predicate_table() {
        let (store, dir) = crafted("claim-predicate");
        craft_row(&store, 1, 101, "pending", None);
        craft_row(&store, 2, 102, "pending", Some(99));
        craft_row(
            &store,
            3,
            103,
            "ready",
            Some(BODIES_DERIVATION_VERSION as i64),
        );
        craft_row(&store, 4, 104, "ready", Some(0));
        craft_row(&store, 5, 105, "ready", None);
        craft_row(&store, 6, 106, "ready", Some(99));
        craft_row(&store, 7, 107, "unavailable", None);
        craft_row(&store, 8, 108, "skipped_deleted", Some(0));
        craft_row(&store, 9, 109, "teleported", None);
        craft_row(&store, 10, 110, "teleported", Some(0));

        let claimed = store.with_conn(claim_batch).unwrap().unwrap();
        let mut ids: Vec<i64> = claimed.iter().map(|row| row.mail_rowid).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2, 4, 5]);

        // The same predicate guards writes: unknown-state rows stay
        // untouched even when a Ready outcome is aimed at them by
        // hand. A whitelisted row confirms the writes did land.
        let processed: Vec<(ClaimedRow, BodyOutcome)> = claimed
            .into_iter()
            .map(|row| {
                (
                    row,
                    BodyOutcome::Ready {
                        text: "swept text".to_string(),
                        copied: false,
                    },
                )
            })
            .collect();
        store
            .with_conn(|conn| write_outcomes(conn, &processed, &[], 1))
            .unwrap()
            .unwrap();
        for (rowid, version) in [(9, None), (10, Some(0))] {
            let (state, text, v): (String, Option<String>, Option<i64>) = store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT body_state, body_text, body_version FROM messages
                          WHERE mail_rowid = ?1",
                        [rowid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                (state.as_str(), text.as_deref(), v),
                ("teleported", None, version),
                "unknown-state row {rowid} must be unclaimed and untouched"
            );
        }
        let (state, text): (String, Option<String>) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_state, body_text FROM messages WHERE mail_rowid = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (state.as_str(), text.as_deref()),
            ("ready", Some("swept text"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The one-time v5 sweep: ready rows with unknown (NULL)
    /// provenance are claimable again, re-derived from their files,
    /// and re-stamped — with the old text served until each overwrite.
    #[test]
    fn legacy_null_ready_rows_are_swept_and_restamped() {
        let h = harness("legacy-sweep");
        write_emlx(&h, 1, 1, "freshly re-derived body");
        h.store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'ready', body_text = 'legacy body'
                     WHERE mail_rowid <= 3",
                    [],
                )
            })
            .unwrap()
            .unwrap();

        drain(&h);

        assert_eq!(body_state(&h, 1), "ready");
        assert_eq!(body_text(&h, 1).as_deref(), Some("freshly re-derived body"));
        assert_eq!(body_version(&h, 1), Some(BODIES_DERIVATION_VERSION as i64));
        // Rows 2 and 3 have no files: re-derived to a terminal state,
        // still stamped — this build made the decision.
        assert_eq!(body_state(&h, 2), "unavailable");
        assert_eq!(body_text(&h, 2), None);
        assert_eq!(body_version(&h, 2), Some(BODIES_DERIVATION_VERSION as i64));
        assert_eq!(body_state(&h, 3), "unavailable");
        assert_eq!(body_version(&h, 3), Some(BODIES_DERIVATION_VERSION as i64));
        // Row 4 (pending zombie) sweeps as always.
        assert_eq!(body_state(&h, 4), "skipped_deleted");
        let c = body_state_counts(&h.store).unwrap();
        assert_eq!(body_progress(&c), Some((JobPhase::Done, 4, 4)));
        cleanup(h);
    }

    /// The write guards are the claim predicate: a row stamped by a
    /// newer build is never downgraded — even when it is hand-smuggled
    /// into the write path past the claim stage — and every row this
    /// build does write carries its stamp.
    #[test]
    fn write_outcomes_never_downgrades_newer_stamped_rows() {
        let (store, dir) = crafted("no-downgrade");
        craft_row(&store, 1, 101, "pending", None);
        craft_row(&store, 2, 102, "ready", Some(99));
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_text = 'future build text' WHERE mail_rowid = 2",
                    [],
                )
            })
            .unwrap()
            .unwrap();

        let claimed = store.with_conn(claim_batch).unwrap().unwrap();
        assert_eq!(claimed.len(), 1);
        let mut processed: Vec<(ClaimedRow, BodyOutcome)> = claimed
            .into_iter()
            .map(|row| {
                (
                    row,
                    BodyOutcome::Ready {
                        text: "this build text".to_string(),
                        copied: false,
                    },
                )
            })
            .collect();
        // claim_batch would never select the ready@99 row, so only the
        // write guard can protect it from here on.
        processed.push((
            ClaimedRow {
                mail_rowid: 2,
                message_id: 102,
                deleted: 0,
                subject: None,
                account_uuid: "acct-uuid".to_string(),
                mailbox_path: "INBOX".to_string(),
                sibling_body: None,
            },
            BodyOutcome::Ready {
                text: "downgrade attempt".to_string(),
                copied: false,
            },
        ));
        store
            .with_conn(|conn| write_outcomes(conn, &processed, &[], 1))
            .unwrap()
            .unwrap();

        let future_row = || {
            store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT body_text, body_state, body_version FROM messages
                          WHERE mail_rowid = 2",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<i64>>(2)?,
                            ))
                        },
                    )
                })
                .unwrap()
                .unwrap()
        };
        let (text, state, version): (Option<String>, String, Option<i64>) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_text, body_state, body_version FROM messages WHERE mail_rowid = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (text.as_deref(), state.as_str()),
            (Some("this build text"), "ready")
        );
        assert_eq!(version, Some(BODIES_DERIVATION_VERSION as i64));
        assert_eq!(
            future_row(),
            (
                Some("future build text".to_string()),
                "ready".to_string(),
                Some(99)
            )
        );

        store
            .with_conn(|conn| {
                write_single(
                    conn,
                    2,
                    &BodyOutcome::Ready {
                        text: "single-path downgrade attempt".to_string(),
                        copied: false,
                    },
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            future_row(),
            (
                Some("future build text".to_string()),
                "ready".to_string(),
                Some(99)
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A NULL-version ready sibling is not a copy source — copying its
    /// text and stamping it current would lie about provenance; a
    /// current-version sibling is.
    #[test]
    fn sibling_copy_requires_current_version_sibling() {
        let (store, dir) = crafted("sibling-version");
        craft_row(&store, 1, 101, "ready", None);
        craft_row(&store, 2, 101, "pending", None);
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_text = 'legacy sibling text' WHERE mail_rowid = 1",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let mail_root = dir.join("mail-root");
        std::fs::create_dir_all(&mail_root).unwrap();

        body_backfill_tick(&store, &mail_root).unwrap();
        let (state, text): (String, Option<String>) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_state, body_text FROM messages WHERE mail_rowid = 2",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!((state.as_str(), text.as_deref()), ("unavailable", None));

        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'ready', body_text = 'current sibling text',
                           body_version = ?1
                     WHERE mail_rowid = 1",
                    [BODIES_DERIVATION_VERSION as i64],
                )
            })
            .unwrap()
            .unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending', body_text = NULL,
                           body_version = NULL
                     WHERE mail_rowid = 2",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        for _ in 0..3 {
            body_backfill_tick(&store, &mail_root).unwrap();
        }
        let (state, text, version): (String, Option<String>, Option<i64>) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT body_state, body_text, body_version FROM messages WHERE mail_rowid = 2",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (state.as_str(), text.as_deref(), version),
            (
                "ready",
                Some("current sibling text"),
                Some(BODIES_DERIVATION_VERSION as i64)
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Progress is version-aware: stale ready rows hold the slot in
    /// Running with processed = total − claimable, not Done.
    #[test]
    fn stale_ready_rows_drive_running_progress() {
        let (store, dir) = crafted("stale-progress");
        craft_row(
            &store,
            1,
            101,
            "ready",
            Some(BODIES_DERIVATION_VERSION as i64),
        );
        craft_row(
            &store,
            2,
            102,
            "ready",
            Some(BODIES_DERIVATION_VERSION as i64),
        );
        craft_row(&store, 3, 103, "ready", None);
        craft_row(&store, 4, 104, "ready", Some(0));

        let c = body_state_counts(&store).unwrap();
        assert_eq!((c.pending, c.ready, c.claimable), (0, 4, 2));
        assert_eq!(body_progress(&c), Some((JobPhase::Running, 2, 4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn sniff_row(h: &Harness, mail_rowid: i64) -> Option<SniffHeaders> {
        h.store
            .with_conn(|conn| {
                let row: Option<i64> = conn
                    .query_row(
                        "SELECT s.message_id FROM message_sniff_headers s
                          JOIN messages m ON m.message_id = s.message_id
                          WHERE m.mail_rowid = ?1",
                        [mail_rowid],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                Ok::<_, rusqlite::Error>(
                    row.map(|message_id| crate::store::filing::automated::load(conn, message_id)),
                )
            })
            .unwrap()
            .unwrap()
    }

    /// The body pass captures sniff headers from the same file read:
    /// a machine-sender `.emlx` lands as a populated
    /// message_sniff_headers row in the same tick as its body.
    #[test]
    fn body_pass_captures_sniff_headers() {
        let h = harness("body-sniff");
        write_emlx_raw(
            &h,
            1,
            1,
            "Return-Path: <mailer-daemon@relay.example.test>\n\
             From: Mailer Daemon <MAILER-DAEMON@relay.example.test>\n\
             Auto-Submitted: auto-generated\n\
             Precedence: bulk\n\
             Content-Type: multipart/report; report-type=delivery-status\n\
             \n\
             Delivery report prose.\n",
        );
        write_emlx(&h, 1, 2, "plain human body");
        tick(&h);

        let sniff = sniff_row(&h, 1).expect("capture landed with the body advance");
        assert_eq!(sniff.auto_submitted.as_deref(), Some("auto-generated"));
        assert_eq!(sniff.precedence.as_deref(), Some("bulk"));
        assert_eq!(
            sniff.content_type.as_deref(),
            Some("multipart/report; report-type=delivery-status")
        );
        assert_eq!(sniff.return_path_local.as_deref(), Some("mailer-daemon"));
        assert_eq!(sniff.from_local.as_deref(), Some("mailer-daemon"));
        // multipart/report carries no cleanable text part, so the body
        // outcome is terminal unavailable — the capture landed anyway,
        // because the file bytes were read.
        assert_eq!(body_state(&h, 1), "unavailable");

        let human = sniff_row(&h, 2).expect("from-local captured for the human row");
        assert_eq!(
            human.content_type.as_deref(),
            Some("text/plain; charset=utf-8")
        );
        cleanup(h);
    }

    /// No file read → no sniff row: missing-file rows keep the loader's
    /// sender fallback live instead of locking it out.
    #[test]
    fn fileless_rows_capture_no_sniff_row() {
        let h = harness("body-sniff-fileless");
        write_emlx(&h, 1, 1, "present");
        tick(&h);
        assert!(sniff_row(&h, 1).is_some());
        assert!(sniff_row(&h, 2).is_none(), "row 2 never had a file");
        assert!(sniff_row(&h, 4).is_none(), "deleted rows read no file");
        cleanup(h);
    }

    fn type_floor_pointer(h: &Harness, mail_rowid: i64) -> Option<(String, String)> {
        h.store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT c.category, c.source FROM classification_current c
                       JOIN messages m ON m.message_id = c.message_id
                      WHERE m.mail_rowid = ?1 AND c.kind = 'type'",
                    [mail_rowid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .unwrap()
            .unwrap()
    }

    /// The body pass stamps the deterministic type floor beside the
    /// sniff capture, in the same transaction as the body advance: a
    /// planted mailing-list message and a planted OTP message both
    /// land rules pointers in the same tick.
    #[test]
    fn body_pass_stamps_type_floor() {
        let h = harness("body-typefloor");
        write_emlx_raw(
            &h,
            1,
            1,
            "From: Northlight digests <news@digests.example.test>\n\
             To: ann@example.test\n\
             Subject: Weekly digest\n\
             List-Id: <news.digest.example.test>\n\
             \n\
             Digest body words.\n",
        );
        write_emlx_raw(
            &h,
            1,
            2,
            "From: Ledgerly <no-reply@ledgerly.example.test>\n\
             To: ann@example.test\n\
             Subject: Your verification code\n\
             \n\
             Your verification code is:\n\
             \n\
             ETJ7NKSX\n\
             \n\
             This code expires in 10 minutes.\n",
        );
        tick(&h);

        assert_eq!(
            type_floor_pointer(&h, 1),
            Some(("mailing-list".to_string(), "rules".to_string()))
        );
        assert_eq!(
            type_floor_pointer(&h, 2),
            Some(("verification-code".to_string(), "rules".to_string()))
        );
        assert_eq!(
            type_floor_pointer(&h, 3),
            None,
            "the sent row carries no floor signal"
        );
        cleanup(h);
    }

    /// The hook's None branch heals: a rules pointer whose signal
    /// disappeared does not survive the body pass that re-derived the
    /// message — history stays append-only.
    #[test]
    fn body_pass_clears_stale_rules_pointer() {
        let h = harness("body-typefloor-clear");
        write_emlx_raw(
            &h,
            1,
            1,
            "From: Northlight digests <news@digests.example.test>\n\
             To: ann@example.test\n\
             Subject: Weekly digest\n\
             List-Id: <news.digest.example.test>\n\
             \n\
             Digest body words.\n",
        );
        tick(&h);
        assert_eq!(
            type_floor_pointer(&h, 1),
            Some(("mailing-list".to_string(), "rules".to_string()))
        );

        // The file disappears and the row turns claimable again: the
        // re-derivation reads no file, captures no sniff, and no rule
        // fires — the stale pointer must go. The first tick only
        // rotates the cursor past the resting claim floor.
        std::fs::remove_file(emlx_dir(&h, 1).join("1.emlx")).unwrap();
        h.store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending', body_text = NULL,
                           body_version = NULL
                      WHERE mail_rowid = 1",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        tick(&h);
        tick(&h);

        assert_eq!(body_state(&h, 1), "unavailable");
        assert_eq!(
            type_floor_pointer(&h, 1),
            None,
            "the stale rules pointer is gone"
        );
        let history: i64 = h
            .store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM classifications c
                       JOIN messages m ON m.message_id = c.message_id
                      WHERE m.mail_rowid = 1 AND c.kind = 'type'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(history, 1, "the append-only history row stays");
        cleanup(h);
    }
}
