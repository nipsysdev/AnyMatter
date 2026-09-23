//! Embedding backfill sweep: claim body-ready messages whose stored
//! chunks are missing or stale (older embedding version, older source
//! body, different model), embed their passages OUTSIDE the store
//! lock, and land vectors plus bookkeeping in one transaction — the
//! body_sync claim / process / write shape at a small-batch cadence.
//!
//! Staleness is per message: `message_embeddings` carries the
//! embedding version, the source body version, and the model hash of
//! every write, so a version bump, a body re-derivation, or a model
//! swap simply makes rows claimable again — no wipe. Rows stamped by
//! a newer build are never touched (the body_sync downgrade law).
//!
//! A message with no passages (empty subject and body) and a message
//! whose embed call fails both land chunk_count 0 at the current
//! stamp: terminal until one of the three staleness axes moves. The
//! two cases are indistinguishable in bookkeeping by design — neither
//! has vectors, and both re-embed on the next change.
//!
//! PRIVACY: log lines carry counts and the cursor id only — passage
//! text, subjects, and embedder error context never reach logs.

use rusqlite::{params, Connection, OptionalExtension};

use crate::embeddings::{passages_for_email, Embedder};
use crate::jobs::JobPhase;
use crate::store::schema::EMBEDDING_VERSION;
use crate::store::sync::SyncError;
use crate::store::vec::{
    embeddings_meta_get, embeddings_meta_set, upsert_embeddings_for_message_tx, EmbeddingsStamp,
};
use crate::store::Store;

pub(crate) const EMBEDDING_CURSOR_KEY: &str = "embedding_cursor";
const EMBEDDING_BATCH: i64 = 16;

/// What one tick did. `DimsMismatch` means the stored embeddings
/// stamp names a vector width this embedder cannot produce —
/// unrecoverable for now; callers log once and park rather than wipe
/// (a model swap is a deliberate future operation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmbeddingTick {
    Ran,
    Idle,
    DimsMismatch,
}

struct ClaimedRow {
    mail_rowid: i64,
    message_id: i64,
    conversation_id: i64,
    subject: Option<String>,
    body_text: String,
    body_version: i64,
}

/// What the work phase produced for one message, computed with no
/// store lock held. `EmptyPassages` and `Failed` both write the same
/// terminal shape (chunk_count 0).
enum SweepOutcome {
    Embedded(Vec<Vec<f32>>),
    EmptyPassages,
    Failed,
}

/// One bounded sweep step: claim, process outside the lock, write
/// guarded outcomes plus the cursor in a single transaction. An idle
/// store costs one existence probe — the claim scan is skipped while
/// nothing is claimable.
pub(crate) fn embedding_backfill_tick(
    store: &Store,
    embedder: &mut dyn Embedder,
    now_ms: u64,
) -> Result<EmbeddingTick, SyncError> {
    if store.ensure_open(now_ms).is_err() {
        return Ok(EmbeddingTick::Idle);
    }
    let stored_stamp = match store.with_conn(embeddings_meta_get) {
        Some(result) => result?,
        None => return Ok(EmbeddingTick::Idle),
    };
    if let Some(stamp) = &stored_stamp {
        if stamp.dims != embedder.dims() {
            return Ok(EmbeddingTick::DimsMismatch);
        }
    }
    let model_hash = embedder.model_hash().to_string();
    let claimable = match store.with_conn(|conn| claimable_exists(conn, &model_hash)) {
        Some(result) => result?,
        None => return Ok(EmbeddingTick::Idle),
    };
    // Nothing claimable: skip the scan and leave the cursor stale on
    // purpose — the empty-claim rotation inside claim_batch
    // self-corrects it within a tick of new work appearing.
    if !claimable {
        return Ok(EmbeddingTick::Idle);
    }
    let claimed = match store.with_conn(|conn| claim_batch(conn, &model_hash)) {
        Some(result) => result?,
        None => return Ok(EmbeddingTick::Idle),
    };
    if claimed.is_empty() {
        return Ok(EmbeddingTick::Idle);
    }
    let next_cursor = claimed.iter().map(|row| row.mail_rowid).min().unwrap();
    let processed = process_batch(claimed, embedder);
    let embedded = processed
        .iter()
        .filter(|(_, o)| matches!(o, SweepOutcome::Embedded(_)))
        .count();
    let skipped = processed
        .iter()
        .filter(|(_, o)| matches!(o, SweepOutcome::EmptyPassages))
        .count();
    let failed = processed
        .iter()
        .filter(|(_, o)| matches!(o, SweepOutcome::Failed))
        .count();
    store
        .with_conn(|conn| {
            write_outcomes(
                conn,
                &processed,
                &model_hash,
                stored_stamp.as_ref(),
                next_cursor,
                now_ms,
            )
        })
        .transpose()?;
    eprintln!(
        "[anymatter:store] embedding backfill (messages={} embedded={} skipped={} failed={} cursor={})",
        processed.len(),
        embedded,
        skipped,
        failed,
        next_cursor
    );
    Ok(EmbeddingTick::Ran)
}

/// Cumulative embedding-state counts for progress reporting — the
/// honest source is the tables, not per-tick deltas. Universe is
/// body-ready messages with a known body version (the claim domain),
/// deduplicated on message_id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EmbeddingStateCounts {
    /// Body-ready messages with no bookkeeping row.
    pub(crate) pending: u64,
    /// Current-stamp rows with vectors stored.
    pub(crate) embedded: u64,
    /// Current-stamp rows with zero chunks: empty passages or a
    /// failed embed call — terminal until a staleness axis moves.
    pub(crate) skipped: u64,
    /// Bookkeeping exists but the claim predicate would take it again.
    pub(crate) stale: u64,
    /// Rows a newer build stamped: processed, never claimable.
    pub(crate) other: u64,
    /// Messages the claim predicate would take (pending plus stale).
    pub(crate) claimable: u64,
}

impl EmbeddingStateCounts {
    pub(crate) fn total(&self) -> u64 {
        self.pending + self.embedded + self.skipped + self.stale + self.other
    }

    /// Everything the current stamp is finished with.
    pub(crate) fn processed(&self) -> u64 {
        self.total() - self.claimable
    }
}

/// None when the store is closed — nothing honest to report.
pub(crate) fn embedding_state_counts(
    store: &Store,
    model_hash: &str,
) -> Option<EmbeddingStateCounts> {
    store
        .with_conn(|conn| count_states(conn, model_hash))
        .and_then(|r| r.ok())
}

/// Embedding-backfill slot decision from cumulative counts, the
/// body_progress law: remaining claimable work is Running, a drained
/// mirror is an idempotent Done, an empty mirror stays unsaid (the
/// slot keeps Idle instead of flashing Done 0/0).
pub(crate) fn embedding_progress(counts: &EmbeddingStateCounts) -> Option<(JobPhase, u64, u64)> {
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

fn count_states(conn: &Connection, model_hash: &str) -> Result<EmbeddingStateCounts, SyncError> {
    let mut counts = EmbeddingStateCounts::default();
    let sql = format!(
        "SELECT CASE
                 WHEN me.message_id IS NULL THEN 'pending'
                 WHEN me.embedding_version > {EMBEDDING_VERSION} THEN 'other'
                 WHEN me.embedding_version < {EMBEDDING_VERSION} THEN 'stale'
                 WHEN me.source_body_version < m.body_version
                      OR me.model_hash <> ?1 THEN 'stale'
                 WHEN me.chunk_count > 0 THEN 'embedded'
                 ELSE 'skipped'
               END AS bucket,
               COUNT(DISTINCT m.message_id)
          FROM messages m
          LEFT JOIN message_embeddings me ON me.message_id = m.message_id
         WHERE m.body_state = 'ready' AND m.body_version IS NOT NULL
         GROUP BY bucket"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![model_hash], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (bucket, n) = row?;
        let n = n.max(0) as u64;
        match bucket.as_str() {
            "pending" => {
                counts.pending += n;
                counts.claimable += n;
            }
            "stale" => {
                counts.stale += n;
                counts.claimable += n;
            }
            "embedded" => counts.embedded += n,
            "skipped" => counts.skipped += n,
            _ => counts.other += n,
        }
    }
    Ok(counts)
}

/// The one predicate, reused as the claim filter AND the write guard:
/// a body-ready message with a known body version whose stored set —
/// if any — was not written by this build's version at this model
/// hash over this body version. Newer-build stamps are untouchable
/// whatever their hash or body. The model hash is always bound
/// parameter ?1.
fn claimable(prefix: &str) -> String {
    format!(
        "({prefix}body_state = 'ready'
            AND {prefix}body_version IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM message_embeddings me
                              WHERE me.message_id = {prefix}message_id
                                AND (me.embedding_version > {EMBEDDING_VERSION}
                                  OR (me.embedding_version = {EMBEDDING_VERSION}
                                      AND me.source_body_version >= {prefix}body_version
                                      AND me.model_hash = ?1))))"
    )
}

fn claimable_exists(conn: &Connection, model_hash: &str) -> Result<bool, SyncError> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages m WHERE {})",
        claimable("m.")
    );
    conn.query_row(&sql, params![model_hash], |r| r.get(0))
}

/// Claim the rows below the rotating cursor, cursor semantics copied
/// from body_sync: 0 means start above the max; an empty claim jumps
/// above the max (rowids are never reused, so only newly arrived rows
/// remain). Duplicate mailbox rows of one message_id may claim
/// together — the work phase deduplicates and the write guard makes
/// the survivors no-ops.
fn claim_batch(conn: &Connection, model_hash: &str) -> Result<Vec<ClaimedRow>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let mut cursor = state_get(&tx, EMBEDDING_CURSOR_KEY)?;
    if cursor == 0 {
        cursor = next_after_max(&tx)?;
    }
    let sql = format!(
        "SELECT m.mail_rowid, m.message_id, COALESCE(m.conversation_id, 0),
                m.subject, m.body_text, m.body_version
           FROM messages m
          WHERE {} AND m.mail_rowid < ?2
          ORDER BY m.mail_rowid DESC
          LIMIT ?3",
        claimable("m.")
    );
    let rows = {
        let mut stmt = tx.prepare(&sql)?;
        let mapped: Vec<ClaimedRow> = stmt
            .query_map(params![model_hash, cursor, EMBEDDING_BATCH], |row| {
                Ok(ClaimedRow {
                    mail_rowid: row.get(0)?,
                    message_id: row.get(1)?,
                    conversation_id: row.get(2)?,
                    subject: row.get(3)?,
                    body_text: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    body_version: row.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        mapped
    };
    if rows.is_empty() {
        let fresh = next_after_max(&tx)?;
        if fresh != cursor {
            state_set(&tx, EMBEDDING_CURSOR_KEY, fresh)?;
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

/// Passage splitting and model inference happen here, outside the
/// store lock. Duplicate message_ids embed once — bookkeeping is
/// keyed on message_id, so the first row's write retires the rest.
fn process_batch(
    claimed: Vec<ClaimedRow>,
    embedder: &mut dyn Embedder,
) -> Vec<(ClaimedRow, SweepOutcome)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut processed = Vec::with_capacity(claimed.len());
    for row in claimed {
        if !seen.insert(row.message_id) {
            continue;
        }
        let passages = passages_for_email(row.subject.as_deref().unwrap_or(""), &row.body_text);
        let outcome = if passages.is_empty() {
            SweepOutcome::EmptyPassages
        } else {
            let refs: Vec<&str> = passages.iter().map(String::as_str).collect();
            match embedder.embed_passages(&refs) {
                Ok(vectors) => SweepOutcome::Embedded(vectors),
                Err(_) => SweepOutcome::Failed,
            }
        };
        processed.push((row, outcome));
    }
    processed
}

/// Guarded writes in one transaction. The guard is the claim
/// predicate re-checked per message, so a re-run after a crash (or a
/// racing write) is a no-op on already-decided rows, and a row
/// stamped by a newer build is never downgraded. The layer stamp is
/// written when the model identity changes, and the cursor lands in
/// the same transaction — it never advances past work that did not
/// commit.
fn write_outcomes(
    conn: &Connection,
    processed: &[(ClaimedRow, SweepOutcome)],
    model_hash: &str,
    stored_stamp: Option<&EmbeddingsStamp>,
    next_cursor: i64,
    now_ms: u64,
) -> Result<(), SyncError> {
    let tx = conn.unchecked_transaction()?;
    let now_unix = (now_ms / 1000) as i64;
    {
        let guard_sql = format!(
            "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.message_id = ?2 AND {})",
            claimable("m.")
        );
        let mut guard = tx.prepare(&guard_sql)?;
        for (row, outcome) in processed {
            let still_claimable: bool =
                guard.query_row(params![model_hash, row.message_id], |r| r.get(0))?;
            if !still_claimable {
                continue;
            }
            let vectors: &[Vec<f32>] = match outcome {
                SweepOutcome::Embedded(vectors) => vectors,
                SweepOutcome::EmptyPassages | SweepOutcome::Failed => &[],
            };
            upsert_embeddings_for_message_tx(
                &tx,
                row.message_id,
                row.conversation_id,
                model_hash,
                row.body_version,
                now_unix,
                vectors,
            )?;
        }
    }
    if stored_stamp.map(|s| s.model_hash.as_str()) != Some(model_hash) {
        embeddings_meta_set(&tx, model_hash)?;
    }
    state_set(&tx, EMBEDDING_CURSOR_KEY, next_cursor)?;
    tx.commit()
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
    use crate::embeddings::{EmbedError, FakeEmbedder};
    use crate::store::schema::EMBEDDING_DIMS;
    use crate::store::testutil::crafted;
    use crate::store::vec::{knn_search, META_EMBEDDINGS_STAMP};

    struct Rehashed<F: Embedder>(F, &'static str);

    impl<F: Embedder> Embedder for Rehashed<F> {
        fn dims(&self) -> usize {
            self.0.dims()
        }
        fn model_hash(&self) -> &str {
            self.1
        }
        fn embed_passages(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
            self.0.embed_passages(passages)
        }
        fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, EmbedError> {
            self.0.embed_query(query)
        }
    }

    struct Failing;

    impl Embedder for Failing {
        fn dims(&self) -> usize {
            EMBEDDING_DIMS
        }
        fn model_hash(&self) -> &str {
            "failing-384"
        }
        fn embed_passages(&mut self, _: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
            Err(EmbedError::new("injected failure"))
        }
        fn embed_query(&mut self, _: &str) -> Result<Vec<f32>, EmbedError> {
            Err(EmbedError::new("injected failure"))
        }
    }

    fn rehashed_fake(hash: &'static str) -> Rehashed<FakeEmbedder> {
        Rehashed(FakeEmbedder::new(), hash)
    }

    /// A body-ready, body-versioned message row with caller-chosen
    /// subject, body, and conversation.
    fn embed_row(
        store: &Store,
        rowid: i64,
        message_id: i64,
        subject: Option<&str>,
        body: &str,
        conversation_id: Option<i64>,
    ) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                        (mail_rowid, mailbox_id, message_id, conversation_id, subject,
                         body_text, body_state, body_version)
                     VALUES (?1, 1, ?2, ?3, ?4, ?5, 'ready', 1)",
                    params![rowid, message_id, conversation_id, subject, body],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn bookkeeping(store: &Store, message_id: i64) -> (i64, i64, String, i64) {
        store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT embedding_version, source_body_version, model_hash, chunk_count
                       FROM message_embeddings WHERE message_id = ?1",
                    [message_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn vector_rows(store: &Store) -> i64 {
        store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM message_vectors", [], |r| r.get(0))
            })
            .unwrap()
            .unwrap()
    }

    /// Enough ticks for any batch split plus the rotation ticks.
    fn drain(store: &Store, embedder: &mut dyn Embedder) {
        for _ in 0..25 {
            // An Err here fails the test: the sweep must never error
            // on a healthy store.
            embedding_backfill_tick(store, embedder, 10_000).unwrap();
        }
    }

    fn expected_chunks(subject: Option<&str>, body: &str) -> usize {
        passages_for_email(subject.unwrap_or(""), body).len()
    }

    fn long_body() -> String {
        (0..4_000).map(|i| format!("sentence-{i:05} ")).collect()
    }

    /// The full happy path: short, multi-chunk, threaded, and
    /// empty-passage messages; bookkeeping matches the chunker,
    /// vectors are searchable, unthreaded messages ride
    /// conversation_id 0, and the layer stamp records the model.
    #[test]
    fn sweep_roundtrip_with_fake_embedder() {
        let (store, dir) = crafted("embed-roundtrip");
        embed_row(
            &store,
            1,
            101,
            Some("Quarterly report"),
            "Numbers attached.",
            None,
        );
        embed_row(&store, 2, 102, Some("Big mail"), &long_body(), Some(7));
        embed_row(&store, 3, 103, None, "", None);

        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);

        assert_eq!(
            bookkeeping(&store, 101),
            (EMBEDDING_VERSION, 1, "fake-384".to_string(), 1)
        );
        let big_chunks = expected_chunks(Some("Big mail"), &long_body());
        assert!(big_chunks > 1, "the long body must split into passages");
        assert_eq!(
            bookkeeping(&store, 102),
            (
                EMBEDDING_VERSION,
                1,
                "fake-384".to_string(),
                big_chunks as i64
            )
        );
        assert_eq!(
            bookkeeping(&store, 103),
            (EMBEDDING_VERSION, 1, "fake-384".to_string(), 0),
            "empty subject and body embed zero chunks, terminally"
        );
        assert_eq!(vector_rows(&store), (1 + big_chunks) as i64);

        let stamp = store
            .with_conn(embeddings_meta_get)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(stamp.model_hash, "fake-384");
        assert_eq!(stamp.dims, EMBEDDING_DIMS);

        let query = fake.embed_query("quarterly").unwrap();
        let hits = knn_search_conn(&store, &query, 50, None);
        assert_eq!(hits.len() as i64, (1 + big_chunks) as i64);
        let hit_ids: std::collections::BTreeSet<i64> = hits.iter().map(|h| h.message_id).collect();
        assert_eq!(hit_ids, std::collections::BTreeSet::from([101, 102]));

        let threaded = knn_search_conn(&store, &query, 50, Some(7));
        assert!(threaded.iter().all(|h| h.message_id == 102));
        let unthreaded = knn_search_conn(&store, &query, 50, Some(0));
        assert!(unthreaded.iter().all(|h| h.message_id == 101));

        let counts = embedding_state_counts(&store, "fake-384").unwrap();
        assert_eq!(
            (
                counts.pending,
                counts.embedded,
                counts.skipped,
                counts.stale,
                counts.claimable
            ),
            (0, 2, 1, 0, 0)
        );
        assert_eq!(embedding_progress(&counts), Some((JobPhase::Done, 3, 3)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn knn_search_conn(
        store: &Store,
        query: &[f32],
        k: i64,
        conversation_id: Option<i64>,
    ) -> Vec<crate::store::vec::KnnHit> {
        store
            .with_conn(|conn| knn_search(conn, query, k, conversation_id))
            .unwrap()
            .unwrap()
    }

    fn stamp_row(
        store: &Store,
        message_id: i64,
        embedding_version: i64,
        source_body_version: i64,
        model_hash: &str,
        chunk_count: i64,
    ) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_embeddings
                        (message_id, embedding_version, source_body_version, model_hash,
                         chunk_count, updated_unix)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                    params![
                        message_id,
                        embedding_version,
                        source_body_version,
                        model_hash,
                        chunk_count
                    ],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// The claim predicate, row by row: fresh claims; current
    /// version+hash+body does not; a body bump, a hash change, or an
    /// older version re-claims; a newer-build stamp and a terminal
    /// zero-chunk row never re-claim at the same version; non-ready
    /// bodies and unknown body versions are outside the domain.
    #[test]
    fn claim_predicate_table() {
        let (store, dir) = crafted("embed-claim-predicate");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        embed_row(&store, 2, 102, Some("s"), "b", None);
        embed_row(&store, 3, 103, Some("s"), "b", None);
        embed_row(&store, 4, 104, Some("s"), "b", None);
        embed_row(&store, 5, 105, Some("s"), "b", None);
        embed_row(&store, 6, 106, Some("s"), "b", None);
        embed_row(&store, 7, 107, Some("s"), "b", None);
        embed_row(&store, 8, 108, Some("s"), "b", None);
        embed_row(&store, 9, 109, Some("s"), "b", None);

        stamp_row(&store, 102, EMBEDDING_VERSION, 1, "fake-384", 1);
        // Body re-derived past the embedded source.
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_version = 2 WHERE mail_rowid = 3",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        stamp_row(&store, 103, EMBEDDING_VERSION, 1, "fake-384", 1);
        stamp_row(&store, 104, EMBEDDING_VERSION, 1, "other-model", 1);
        stamp_row(&store, 105, 0, 1, "fake-384", 1);
        stamp_row(&store, 106, EMBEDDING_VERSION + 1, 1, "whatever", 1);
        stamp_row(&store, 107, EMBEDDING_VERSION, 1, "fake-384", 0);
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending' WHERE mail_rowid = 8",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_version = NULL WHERE mail_rowid = 9",
                    [],
                )
            })
            .unwrap()
            .unwrap();

        let claimed = store
            .with_conn(|conn| claim_batch(conn, "fake-384"))
            .unwrap()
            .unwrap();
        let mut ids: Vec<i64> = claimed.iter().map(|row| row.mail_rowid).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 3, 4, 5]);

        let counts = embedding_state_counts(&store, "fake-384").unwrap();
        assert_eq!(
            (
                counts.pending,
                counts.embedded,
                counts.skipped,
                counts.stale,
                counts.other,
                counts.claimable
            ),
            (1, 1, 1, 3, 1, 4)
        );
        assert_eq!(embedding_progress(&counts), Some((JobPhase::Running, 3, 7)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A body re-derivation re-embeds and replaces chunks wholesale:
    /// no orphaned vec0 rows, bookkeeping tracks the new source
    /// version.
    #[test]
    fn stale_after_body_rederive_replaces_chunks() {
        let (store, dir) = crafted("embed-body-rederive");
        embed_row(&store, 1, 101, Some("Draft"), "first body text", None);
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);
        let before = vector_rows(&store);
        assert!(before > 0);

        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_text = 'second quite different body text',
                            body_version = 2 WHERE mail_rowid = 1",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        drain(&store, &mut fake);

        assert_eq!(bookkeeping(&store, 101).1, 2);
        assert_eq!(
            vector_rows(&store),
            before,
            "re-embed replaces, never orphans"
        );
        let counts = embedding_state_counts(&store, "fake-384").unwrap();
        assert_eq!(counts.claimable, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A failing embed call lands the terminal zero-chunk shape at
    /// the current stamp: never re-claimed at the same version, and
    /// re-claimed the moment a staleness axis moves (body bump shown
    /// here; version and hash moves are the same predicate).
    #[test]
    fn embed_failure_is_terminal_until_a_staleness_axis_moves() {
        let (store, dir) = crafted("embed-failure");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        let mut failing = Failing;
        embedding_backfill_tick(&store, &mut failing, 10_000).unwrap();

        assert_eq!(
            bookkeeping(&store, 101),
            (EMBEDDING_VERSION, 1, "failing-384".to_string(), 0)
        );
        assert_eq!(vector_rows(&store), 0);
        embedding_backfill_tick(&store, &mut failing, 11_000).unwrap();
        assert_eq!(
            vector_rows(&store),
            0,
            "terminal at the same version: no retry"
        );

        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_text = 'fixed body', body_version = 2
                      WHERE mail_rowid = 1",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);
        assert_eq!(bookkeeping(&store, 101).3, 1);
        assert_eq!(vector_rows(&store), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A model change re-embeds everything at the new hash and the
    /// layer stamp follows.
    #[test]
    fn model_hash_change_reembeds_and_restamps() {
        let (store, dir) = crafted("embed-hash-change");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);
        assert_eq!(bookkeeping(&store, 101).2, "fake-384");

        let mut other = rehashed_fake("other-384");
        drain(&store, &mut other);
        assert_eq!(bookkeeping(&store, 101).2, "other-384");
        let stamp = store
            .with_conn(embeddings_meta_get)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(stamp.model_hash, "other-384");
        assert_eq!(stamp.dims, EMBEDDING_DIMS);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stored stamp naming other dims parks the sweep without
    /// touching a single row: loud, not destructive.
    #[test]
    fn dims_mismatch_parks_without_writing() {
        let (store, dir) = crafted("embed-dims-mismatch");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE meta SET v = ?1 WHERE k = ?2",
                    params![
                        serde_json::json!({"model_hash": "fake-384", "dims": 512}).to_string(),
                        META_EMBEDDINGS_STAMP
                    ],
                )
            })
            .unwrap()
            .unwrap();
        embed_row(&store, 2, 102, Some("s2"), "b2", None);

        assert_eq!(
            embedding_backfill_tick(&store, &mut fake, 12_000).unwrap(),
            EmbeddingTick::DimsMismatch
        );
        assert!(
            store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM message_embeddings WHERE message_id = 102",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .unwrap()
                .unwrap()
                == 0
        );
        assert_eq!(
            bookkeeping(&store, 101).2,
            "fake-384",
            "existing rows untouched"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The write guard is the claim predicate: a row decided by a
    /// newer build between claim and write is never downgraded.
    #[test]
    fn write_guard_never_downgrades_newer_stamps() {
        let (store, dir) = crafted("embed-write-guard");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        embed_row(&store, 2, 102, Some("s"), "b", None);
        let claimed = store
            .with_conn(|conn| claim_batch(conn, "fake-384"))
            .unwrap()
            .unwrap();
        assert_eq!(claimed.len(), 2);
        stamp_row(&store, 102, EMBEDDING_VERSION + 1, 1, "future", 9);

        let processed: Vec<(ClaimedRow, SweepOutcome)> = claimed
            .into_iter()
            .map(|row| (row, SweepOutcome::EmptyPassages))
            .collect();
        store
            .with_conn(|conn| write_outcomes(conn, &processed, "fake-384", None, 1, 13_000))
            .unwrap()
            .unwrap();

        assert_eq!(
            bookkeeping(&store, 102),
            (EMBEDDING_VERSION + 1, 1, "future".to_string(), 9),
            "the newer-stamped row must survive the smuggled write"
        );
        assert_eq!(bookkeeping(&store, 101).0, EMBEDDING_VERSION);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Duplicate mailbox rows of one message embed once: the first
    /// row's write retires its twin through the message_id-keyed
    /// bookkeeping, and the cursor still advances past both.
    #[test]
    fn duplicate_mailbox_rows_embed_once() {
        let (store, dir) = crafted("embed-duplicates");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        embed_row(&store, 2, 101, Some("s"), "b", None);
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);

        assert_eq!(
            store
                .with_conn(|conn| conn.query_row(
                    "SELECT COUNT(*) FROM message_embeddings WHERE message_id = 101",
                    [],
                    |r| r.get::<_, i64>(0),
                ))
                .unwrap()
                .unwrap(),
            1
        );
        assert_eq!(vector_rows(&store), 1);
        let counts = embedding_state_counts(&store, "fake-384").unwrap();
        assert_eq!((counts.embedded, counts.total()), (1, 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The cursor rests at the last claim's floor on idle ticks, and
    /// a message arriving later is still claimed (rotation
    /// self-corrects within a tick of new work appearing).
    #[test]
    fn late_arriving_message_is_swept() {
        let (store, dir) = crafted("embed-late");
        embed_row(&store, 1, 101, Some("s"), "b", None);
        let mut fake = FakeEmbedder::new();
        drain(&store, &mut fake);
        let cursor = store
            .with_conn(|conn| state_get(conn, EMBEDDING_CURSOR_KEY))
            .unwrap()
            .unwrap();
        assert_eq!(cursor, 1);

        embed_row(&store, 5, 105, Some("late"), "late body", None);
        // The first tick after the insert may come back empty (it only
        // rotates the cursor above the new max); draining covers the
        // rotation plus the claim that follows.
        drain(&store, &mut fake);
        assert_eq!(bookkeeping(&store, 105).3, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An empty universe keeps the jobs slot Idle: progress is None.
    #[test]
    fn empty_store_reports_no_progress() {
        let (store, dir) = crafted("embed-empty");
        assert!(
            store
                .with_conn(|conn| count_states(conn, "fake-384"))
                .unwrap()
                .unwrap()
                == EmbeddingStateCounts::default()
        );
        assert_eq!(embedding_progress(&EmbeddingStateCounts::default()), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
