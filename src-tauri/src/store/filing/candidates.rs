//! Candidate matters for one claimable conversation: the lineage
//! matter (any member message already filed), FTS lookalikes, and
//! vector lookalikes (neighbors of the conversation's own stored
//! chunk embeddings), bounded and ordered for the assign-or-create
//! prompt. Lineage is ground truth and keeps slot 1; FTS and vector
//! entries are suggestions the model verifies — the vector source in
//! particular is suggestion-only by law: it never files anything by
//! itself and never displaces lineage or FTS entries.
//!
//! PRIVACY: every field except matter ids is message-derived (titles,
//! subject lines, addresses). Candidates feed the LLM prompt and
//! nothing else — this module never logs them, and callers must not.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

use crate::ask::hybrid::KNN_MAX_DISTANCE;
use crate::store::search::{fts_safe_query, search};
use crate::store::vec::{knn_search, message_chunk_vectors};

/// Combined cap; the lineage matter, when present, takes slot 1.
pub const MAX_CANDIDATES: usize = 5;
/// FTS hits considered before mapping to matters.
const FTS_HIT_LIMIT: u32 = 10;
/// Chunk rows considered per vector query. Own-conversation rows are
/// excluded after the scan, so k over-fetches past FTS's hit limit to
/// leave neighbor slots once they drop out.
const VECTOR_KNN_K: i64 = 16;
/// Cap on the conversation's own chunk vectors used as KNN queries,
/// consumed newest-member-first — bounds the brute-force KNN work a
/// tick may spend on this source.
const VECTOR_QUERY_VECTORS: usize = 8;
/// Query terms pulled from the starter, subject before body, keeping
/// the MATCH expression bounded on long bodies.
const MAX_QUERY_TERMS: usize = 12;
/// Characters of starter body carried in the snapshot.
const STARTER_EXCERPT_CHARS: usize = 1000;
const MAX_SUBJECTS: usize = 3;
const MAX_PARTICIPANTS: usize = 5;
/// Newest-message window scanned per matter for representative rows;
/// a matter's participant set and subjects are stable far below this.
const MATTER_SCAN_LIMIT: i64 = 500;

/// What the filing tick knows about one conversation when it builds
/// candidates: the member message ids plus the starter's visible
/// fields. The starter is the oldest member message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationSnapshot {
    pub conversation_id: i64,
    pub message_ids: Vec<i64>,
    pub starter_subject: Option<String>,
    pub starter_sender: Option<String>,
    pub starter_body_excerpt: String,
}

/// One candidate matter for the prompt. `subjects` (≤3) and
/// `participants` (≤5 addresses) are representative, deterministic
/// picks — never log this struct. `lineage` marks the ground-truth
/// source; `vector` marks the similarity-suggested source; neither
/// flag set means FTS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatterCandidate {
    pub matter_id: i64,
    pub title: String,
    pub lineage: bool,
    pub vector: bool,
    pub subjects: Vec<String>,
    pub participants: Vec<String>,
}

/// Load a conversation's snapshot, or `None` when it has no live
/// messages. Works for every conversation id space: mirrored,
/// negative unthreaded singletons, and the import band.
pub fn conversation_snapshot(
    conn: &Connection,
    conversation_id: i64,
) -> rusqlite::Result<Option<ConversationSnapshot>> {
    let mut stmt = conn.prepare(
        "SELECT message_id, subject, sender, substr(body_text, 1, ?2),
                COALESCE(date_sent, date_received, 0)
         FROM messages
         WHERE conversation_id = ?1 AND deleted = 0
         ORDER BY COALESCE(date_sent, date_received, 0) ASC, message_id ASC",
    )?;
    let mut rows = stmt.query(params![conversation_id, STARTER_EXCERPT_CHARS as i64])?;
    let mut message_ids = Vec::new();
    let mut starter: Option<(Option<String>, Option<String>, Option<String>)> = None;
    while let Some(row) = rows.next()? {
        message_ids.push(row.get(0)?);
        if starter.is_none() {
            starter = Some((row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    Ok(starter.map(|(subject, sender, body)| ConversationSnapshot {
        conversation_id,
        message_ids,
        starter_subject: subject,
        starter_sender: sender,
        starter_body_excerpt: body.unwrap_or_default(),
    }))
}

/// Candidate matters for the snapshot's conversation: lineage first,
/// then FTS-derived matters by hit frequency, newest hit date, and
/// matter id, then vector-derived matters filling whatever slots
/// remain. Capped at [`MAX_CANDIDATES`].
///
/// A matter is eligible only when its derived status is not 'closed':
/// that column is exactly what rebuild_kb replays (user pin
/// included), and a closed matter should not accumulate new
/// conversations — the model may still create a fresh one.
///
/// The vector source degrades, never fails: a conversation with no
/// stored embeddings (not yet backfilled) yields no vector
/// candidates, and any storage error in that source alone is
/// swallowed (fixed log code) — the lineage and FTS sources still
/// answer.
pub fn candidates(
    conn: &Connection,
    snapshot: &ConversationSnapshot,
) -> rusqlite::Result<Vec<MatterCandidate>> {
    let lineage = lineage_matter(conn, &snapshot.message_ids)?;
    let mut list: Vec<MatterCandidate> = Vec::with_capacity(MAX_CANDIDATES);
    if let Some(matter_id) = lineage {
        list.push(matter_candidate(conn, matter_id, true, false)?);
    }
    for matter_id in fts_matters(conn, snapshot, lineage)? {
        if list.len() >= MAX_CANDIDATES {
            break;
        }
        list.push(matter_candidate(conn, matter_id, false, false)?);
    }
    if list.len() < MAX_CANDIDATES {
        let already: HashSet<i64> = list.iter().map(|c| c.matter_id).collect();
        for matter_id in vector_matters(conn, snapshot, &already) {
            if list.len() >= MAX_CANDIDATES {
                break;
            }
            list.push(matter_candidate(conn, matter_id, false, true)?);
        }
    }
    Ok(list)
}

/// The matter covering the most filed member messages; ties go to the
/// most recent filing, then the smaller matter id. The thread-unit
/// law keeps this to one matter in the normal case.
fn lineage_matter(conn: &Connection, message_ids: &[i64]) -> rusqlite::Result<Option<i64>> {
    if message_ids.is_empty() {
        return Ok(None);
    }
    let placeholders = vec!["?"; message_ids.len()].join(",");
    let sql = format!(
        "SELECT mf.matter_id
         FROM message_filings mf JOIN matters ma ON ma.entity_id = mf.matter_id
         WHERE mf.state = 'filed' AND mf.matter_id IS NOT NULL AND ma.status != 'closed'
           AND mf.message_id IN ({placeholders})
         GROUP BY mf.matter_id
         ORDER BY COUNT(*) DESC, MAX(mf.updated_ms) DESC, mf.matter_id ASC
         LIMIT 1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(message_ids.iter().copied()))?;
    rows.next()?.map(|row| row.get::<_, i64>(0)).transpose()
}

/// FTS-derived matters, most-hit first. The conversation's own
/// messages, unfiled hits, the lineage matter, and closed matters
/// never contribute.
fn fts_matters(
    conn: &Connection,
    snapshot: &ConversationSnapshot,
    lineage: Option<i64>,
) -> rusqlite::Result<Vec<i64>> {
    let query = build_query(
        snapshot.starter_subject.as_deref(),
        &snapshot.starter_body_excerpt,
    );
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let hits = search(conn, &query, FTS_HIT_LIMIT)?;
    let own: HashSet<i64> = snapshot.message_ids.iter().copied().collect();
    let mut stat: HashMap<i64, (u64, i64)> = HashMap::new();
    let mut lookup = conn.prepare(
        "SELECT mf.matter_id
         FROM message_filings mf JOIN matters ma ON ma.entity_id = mf.matter_id
         WHERE mf.message_id = ?1 AND mf.state = 'filed'
           AND mf.matter_id IS NOT NULL AND ma.status != 'closed'",
    )?;
    for hit in &hits {
        let Ok(message_id) = hit.message_id.parse::<i64>() else {
            continue;
        };
        if own.contains(&message_id) {
            continue;
        }
        let Some(matter_id) = lookup
            .query_row(params![message_id], |row| row.get::<_, i64>(0))
            .optional()?
        else {
            continue;
        };
        if Some(matter_id) == lineage {
            continue;
        }
        let entry = stat.entry(matter_id).or_insert((0, i64::MIN));
        entry.0 += 1;
        entry.1 = entry.1.max(hit.date_received.unwrap_or(i64::MIN));
    }
    let mut ordered: Vec<(i64, (u64, i64))> = stat.into_iter().collect();
    ordered.sort_by(|a, b| {
        b.1 .0
            .cmp(&a.1 .0)
            .then_with(|| b.1 .1.cmp(&a.1 .1))
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(ordered
        .into_iter()
        .map(|(matter_id, _)| matter_id)
        .collect())
}

/// Vector-derived matters, filling whatever candidate slots lineage
/// and FTS left open. The conversation's own stored chunk embeddings
/// are the KNN queries (no query-embedder runs in the filing path):
/// each query takes the nearest chunk rows, drops the conversation's
/// own messages — the querying message itself included — and every
/// hit beyond the ask stage's cosine-distance admission gate, and a
/// surviving neighbor's filed, open matter surfaces here. Suggestion
/// only: ordered by how many queries found the matter, then nearest
/// distance, then matter id; matters already in the list never
/// repeat.
///
/// Degrade, never fail: a conversation with no stored vectors (not
/// yet backfilled) or any storage error in this source alone yields
/// an empty list with a fixed log code — the pipeline never errors
/// because of it.
fn vector_matters(
    conn: &Connection,
    snapshot: &ConversationSnapshot,
    already: &HashSet<i64>,
) -> Vec<i64> {
    match vector_matters_try(conn, snapshot, already) {
        Ok(matters) => matters,
        Err(_) => {
            eprintln!("[anymatter:filing] vector source degraded (code=filing-knn)");
            Vec::new()
        }
    }
}

fn vector_matters_try(
    conn: &Connection,
    snapshot: &ConversationSnapshot,
    already: &HashSet<i64>,
) -> rusqlite::Result<Vec<i64>> {
    let own: HashSet<i64> = snapshot.message_ids.iter().copied().collect();
    // Members are date-ascending with mailbox multiplicity — dedup,
    // then query newest-member-first: the newest members are the new
    // content a claim is deciding about.
    let mut members = snapshot.message_ids.clone();
    members.dedup();
    members.reverse();
    if members.is_empty() {
        return Ok(Vec::new());
    }
    // The bookkeeping row is the cheap "has embeddings" probe (indexed
    // primary key); reading chunk vectors is a vec0 full scan, so
    // members without rows must not pay for one.
    let placeholders = vec!["?"; members.len()].join(",");
    let embedded: HashSet<i64> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT message_id FROM message_embeddings WHERE message_id IN ({placeholders})"
        ))?;
        let rows = stmt.query_map(params_from_iter(members.iter().copied()), |row| {
            row.get::<_, i64>(0)
        })?;
        rows.collect::<Result<HashSet<_>, _>>()?
    };

    let mut queries: Vec<Vec<f32>> = Vec::with_capacity(VECTOR_QUERY_VECTORS);
    for &message_id in &members {
        if queries.len() >= VECTOR_QUERY_VECTORS {
            break;
        }
        if !embedded.contains(&message_id) {
            continue;
        }
        for vector in message_chunk_vectors(conn, message_id)? {
            if queries.len() >= VECTOR_QUERY_VECTORS {
                break;
            }
            queries.push(vector);
        }
    }
    if queries.is_empty() {
        return Ok(Vec::new());
    }

    let mut stat: HashMap<i64, (u64, f32)> = HashMap::new();
    {
        let mut lookup = conn.prepare(
            "SELECT mf.matter_id
             FROM message_filings mf JOIN matters ma ON ma.entity_id = mf.matter_id
             WHERE mf.message_id = ?1 AND mf.state = 'filed'
               AND mf.matter_id IS NOT NULL AND ma.status != 'closed'",
        )?;
        for vector in &queries {
            // Collapse chunk hits to the best distance per neighbor
            // message — the same per-message collapse the ask stage's
            // fusion applies — so one message's many chunks cannot
            // stuff the count.
            let mut nearest: BTreeMap<i64, f32> = BTreeMap::new();
            for hit in knn_search(conn, vector, VECTOR_KNN_K, None)? {
                if own.contains(&hit.message_id) {
                    continue;
                }
                if hit.distance > KNN_MAX_DISTANCE {
                    continue;
                }
                nearest
                    .entry(hit.message_id)
                    .and_modify(|distance| *distance = distance.min(hit.distance))
                    .or_insert(hit.distance);
            }
            for (message_id, distance) in nearest {
                let Some(matter_id) = lookup
                    .query_row(params![message_id], |row| row.get::<_, i64>(0))
                    .optional()?
                else {
                    continue;
                };
                if already.contains(&matter_id) {
                    continue;
                }
                let entry = stat.entry(matter_id).or_insert((0, f32::INFINITY));
                entry.0 += 1;
                entry.1 = entry.1.min(distance);
            }
        }
    }
    let mut ordered: Vec<(i64, (u64, f32))> = stat.into_iter().collect();
    ordered.sort_by(|a, b| {
        b.1 .0
            .cmp(&a.1 .0)
            .then_with(|| a.1 .1.total_cmp(&b.1 .1))
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(ordered
        .into_iter()
        .map(|(matter_id, _)| matter_id)
        .collect())
}

/// Subject terms first, then body terms, deduped case-insensitively
/// and capped. Every term becomes a quoted phrase via the
/// [`fts_safe_query`] rule — address-like terms must never reach
/// MATCH unquoted — and the phrases OR-join so recall survives long
/// bodies; ranking stays bm25's job.
fn build_query(subject: Option<&str>, body: &str) -> String {
    let mut seen = HashSet::new();
    let mut terms: Vec<&str> = Vec::new();
    for term in subject
        .into_iter()
        .flat_map(|s| s.split_whitespace())
        .chain(body.split_whitespace())
    {
        if terms.len() >= MAX_QUERY_TERMS {
            break;
        }
        if seen.insert(term.to_lowercase()) {
            terms.push(term);
        }
    }
    if terms.is_empty() {
        return String::new();
    }
    fts_safe_query(&terms.join(" "))
        .split(' ')
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Matter id → prompt candidate: the ledger title plus representative
/// subjects and participant addresses counted over the matter's
/// newest member messages (each address counts once per message).
/// Members resolve through the conversation-key law — an unthreaded
/// message matches its matter under `-ABS(message_id)` — so
/// singleton-filed matters contribute rows too; a plain
/// `m.conversation_id` join would drop their NULL-conversation rows.
/// The provenance flags (`lineage`, `vector`) are the caller's to
/// set per source.
fn matter_candidate(
    conn: &Connection,
    matter_id: i64,
    lineage: bool,
    vector: bool,
) -> rusqlite::Result<MatterCandidate> {
    let title: String = conn.query_row(
        "SELECT name FROM matters WHERE entity_id = ?1",
        params![matter_id],
        |row| row.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT m.subject, m.sender, m.recipients
         FROM messages m
         JOIN matter_members mm
           ON mm.conversation_id = CASE WHEN m.conversation_id IS NULL OR m.conversation_id <= 0
                                        THEN -ABS(m.message_id)
                                        ELSE m.conversation_id END
         WHERE mm.matter_entity_id = ?1 AND m.deleted = 0
         ORDER BY COALESCE(m.date_sent, m.date_received, 0) DESC, m.mail_rowid DESC
         LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![matter_id, MATTER_SCAN_LIMIT])?;
    let mut subject_counts: HashMap<String, u64> = HashMap::new();
    let mut participant_counts: HashMap<String, u64> = HashMap::new();
    while let Some(row) = rows.next()? {
        if let Some(subject) = row
            .get::<_, Option<String>>(0)?
            .filter(|subject| !subject.is_empty())
        {
            *subject_counts.entry(subject).or_insert(0) += 1;
        }
        let mut addresses = HashSet::new();
        if let Some(sender) = row
            .get::<_, Option<String>>(1)?
            .filter(|sender| !sender.is_empty())
        {
            addresses.insert(sender);
        }
        if let Some(recipients) = row.get::<_, Option<String>>(2)? {
            addresses.extend(recipients.split_whitespace().map(str::to_string));
        }
        for address in addresses {
            *participant_counts.entry(address).or_insert(0) += 1;
        }
    }
    Ok(MatterCandidate {
        matter_id,
        title,
        lineage,
        vector,
        subjects: top_n(subject_counts, MAX_SUBJECTS),
        participants: top_n(participant_counts, MAX_PARTICIPANTS),
    })
}

/// Most frequent values first, lexicographic order breaking ties, so
/// the same store always yields the same representative rows.
fn top_n(counts: HashMap<String, u64>, n: usize) -> Vec<String> {
    let mut entries: Vec<(String, u64)> = counts.into_iter().collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries
        .into_iter()
        .take(n)
        .map(|(value, _)| value)
        .collect()
}

#[cfg(test)]
mod tests {
    use rusqlite::{params, Connection};

    use crate::embeddings::{Embedder, FakeEmbedder};
    use crate::store::kb::matters::{create_matter, file_matter, set_matter_status, KbSource};
    use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
    use crate::store::testutil::crafted;
    use crate::store::vec::upsert_embeddings_for_message;

    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn insert_msg(
        conn: &Connection,
        rowid: i64,
        message_id: i64,
        conversation: i64,
        subject: &str,
        sender: &str,
        recipients: &str,
        body: &str,
        date_sent: i64,
    ) {
        conn.execute(
            "INSERT INTO messages
               (mail_rowid, mailbox_id, message_id, conversation_id, subject, sender,
                recipients, body_text, body_state, body_version, date_sent, date_received)
             VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, 'ready', 1, ?8, ?8)",
            params![
                rowid,
                message_id,
                conversation,
                subject,
                sender,
                recipients,
                body,
                date_sent
            ],
        )
        .unwrap();
    }

    fn mark_filed(conn: &Connection, message_id: i64, matter_id: i64, updated_ms: i64) {
        conn.execute(
            "INSERT INTO message_filings
                (message_id, state, filing_version, matter_id, updated_ms)
             VALUES (?1, 'filed', 1, ?2, ?3)",
            params![message_id, matter_id, updated_ms],
        )
        .unwrap();
    }

    #[test]
    fn lineage_outranks_fts_frequency() {
        let (store, dir) = crafted("cand-lineage");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    101,
                    7,
                    "Harborview loft lease",
                    "landlord@harborview.test",
                    "me@x.test",
                    "lease terms and deposit for the harborview loft",
                    1_000,
                );
                insert_msg(
                    conn,
                    2,
                    102,
                    7,
                    "Re: Harborview loft lease",
                    "landlord@harborview.test",
                    "me@x.test",
                    "deposit receipt harborview",
                    1_100,
                );
                let lineage_matter =
                    create_matter(conn, "Harborview lease", "", 10_000, KbSource::User).unwrap();
                file_matter(conn, lineage_matter, 7, 10_050, KbSource::Model).unwrap();
                mark_filed(conn, 101, lineage_matter, 10_050);

                let fts_matter =
                    create_matter(conn, "Loft renovation", "", 11_000, KbSource::User).unwrap();
                for i in 0..3 {
                    let conversation = 8 + i;
                    file_matter(conn, fts_matter, conversation, 11_050, KbSource::Model).unwrap();
                    insert_msg(
                        conn,
                        10 + i,
                        200 + i,
                        conversation,
                        "Harborview loft renovation quote",
                        "crew@build.test",
                        "me@x.test",
                        "quote for the harborview loft renovation",
                        2_000 + i,
                    );
                    mark_filed(conn, 200 + i, fts_matter, 11_050);
                }

                let snapshot = conversation_snapshot(conn, 7).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 2, "one lineage + one FTS matter");
                assert_eq!(got[0].matter_id, lineage_matter);
                assert!(got[0].lineage);
                assert_eq!(got[0].title, "Harborview lease");
                assert_eq!(got[1].matter_id, fts_matter);
                assert!(!got[1].lineage);
                assert!(got[0].subjects.len() <= MAX_SUBJECTS);
                assert!(got[0].participants.len() <= MAX_PARTICIPANTS);
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fts_orders_by_frequency_then_recency_and_caps_at_five() {
        let (store, dir) = crafted("cand-ordering");
        store
            .with_conn(|conn| {
                // The starter matches the shared phrase only in its
                // body, so the ten subject-matching matter messages
                // fill the whole FTS hit window.
                insert_msg(
                    conn,
                    1,
                    301,
                    30,
                    "Solstice update",
                    "news@z.test",
                    "me@x.test",
                    "meridian contract draft attached",
                    100,
                );
                let spec = [
                    (3usize, &[8000i64, 7500, 7000][..]),
                    (2, &[5000, 4000][..]),
                    (2, &[6000, 5500][..]),
                    (1, &[7000][..]),
                    (1, &[6500][..]),
                    (1, &[4000][..]),
                ];
                let mut ids = Vec::new();
                let mut rowid = 10;
                let mut message_id = 400;
                for (matter_index, (hits, dates)) in spec.into_iter().enumerate() {
                    let matter =
                        create_matter(conn, "Meridian", "", 30_000, KbSource::User).unwrap();
                    ids.push(matter);
                    let conversation = 31 + matter_index as i64;
                    file_matter(conn, matter, conversation, 30_050, KbSource::Model).unwrap();
                    for date in dates.iter().take(hits) {
                        insert_msg(
                            conn,
                            rowid,
                            message_id,
                            conversation,
                            "Meridian contract draft",
                            "legal@meridian.test",
                            "me@x.test",
                            "meridian contract draft",
                            *date,
                        );
                        mark_filed(conn, message_id, matter, 30_050);
                        rowid += 1;
                        message_id += 1;
                    }
                }

                let snapshot = conversation_snapshot(conn, 30).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                // Frequency first (3 > 2 > 1), recency inside a
                // frequency group, matter id as the last tiebreak;
                // the sixth, oldest single-hit matter falls off the
                // cap. Each matter is listed exactly once.
                assert_eq!(
                    got.iter().map(|c| c.matter_id).collect::<Vec<_>>(),
                    vec![ids[0], ids[2], ids[1], ids[3], ids[4]]
                );
                assert!(got.iter().all(|c| !c.lineage));
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closed_matters_are_excluded_from_lineage_and_fts() {
        let (store, dir) = crafted("cand-closed");
        store
            .with_conn(|conn| {
                let matter = create_matter(conn, "Aurora", "", 20_000, KbSource::User).unwrap();
                for (rowid, message_id, conversation, date) in
                    [(1, 401, 20, 1_000), (2, 402, 21, 1_100)]
                {
                    insert_msg(
                        conn,
                        rowid,
                        message_id,
                        conversation,
                        "Aurora site notice",
                        "ops@aurora.test",
                        "me@x.test",
                        "aurora site visit plan",
                        date,
                    );
                    file_matter(conn, matter, conversation, 20_050, KbSource::Model).unwrap();
                    mark_filed(conn, message_id, matter, 20_050);
                }
                set_matter_status(conn, matter, "closed", 20_100, KbSource::User).unwrap();

                let snapshot = conversation_snapshot(conn, 20).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert!(
                    got.is_empty(),
                    "a closed matter is neither lineage nor FTS candidate"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn own_messages_and_unfiled_hits_contribute_nothing() {
        let (store, dir) = crafted("cand-own");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    501,
                    40,
                    "Solstice Bay invoice",
                    "billing@bay.test",
                    "me@x.test",
                    "invoice for june stay",
                    1_000,
                );
                insert_msg(
                    conn,
                    2,
                    502,
                    40,
                    "Re: Solstice Bay invoice",
                    "billing@bay.test",
                    "me@x.test",
                    "paid invoice",
                    1_100,
                );
                let matter =
                    create_matter(conn, "Solstice Bay stay", "", 21_000, KbSource::User).unwrap();
                file_matter(conn, matter, 40, 21_050, KbSource::Model).unwrap();
                mark_filed(conn, 501, matter, 21_050);
                // Same-subject lookalike in another conversation, but
                // never filed: it maps to no matter and must drop.
                insert_msg(
                    conn,
                    3,
                    503,
                    41,
                    "Solstice Bay invoice",
                    "billing@bay.test",
                    "me@x.test",
                    "invoice for june stay",
                    1_200,
                );

                let snapshot = conversation_snapshot(conn, 40).unwrap().unwrap();
                assert_eq!(
                    snapshot.starter_subject.as_deref(),
                    Some("Solstice Bay invoice"),
                    "the oldest member is the starter"
                );
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 1);
                assert_eq!(got[0].matter_id, matter);
                assert!(got[0].lineage);
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A message whose stored vector is near a filed message's vector
    /// surfaces that message's matter as a candidate marked
    /// vector-sourced — with disjoint vocabulary, so only the vector
    /// arm can find it — and nothing files: this module only
    /// suggests.
    #[test]
    fn vector_neighbor_surfaces_its_matter_as_a_suggestion() {
        let (store, dir) = crafted("cand-vector");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    101,
                    7,
                    "Cove tide tables",
                    "harbormaster@zephyr.test",
                    "me@x.test",
                    "spring tide tables cove",
                    1_000,
                );
                insert_msg(
                    conn,
                    2,
                    201,
                    8,
                    "Moorhead deed",
                    "notary@moorhead.test",
                    "me@x.test",
                    "moorhead purchase deed completion",
                    2_000,
                );
                let matter =
                    create_matter(conn, "Quiet mooring", "", 12_000, KbSource::User).unwrap();
                file_matter(conn, matter, 8, 12_050, KbSource::Model).unwrap();
                mark_filed(conn, 201, matter, 12_050);

                let mut fake = FakeEmbedder::new();
                fake.make_similar(
                    "spring tide tables cove",
                    "moorhead purchase deed completion",
                );
                let near = fake
                    .embed_passages(&["spring tide tables cove"])
                    .unwrap()
                    .remove(0);
                let filed = fake
                    .embed_passages(&["moorhead purchase deed completion"])
                    .unwrap()
                    .remove(0);
                upsert_embeddings_for_message(conn, 101, 7, fake.model_hash(), 1, 5_000, &[near])
                    .unwrap();
                upsert_embeddings_for_message(conn, 201, 8, fake.model_hash(), 1, 5_000, &[filed])
                    .unwrap();

                let snapshot = conversation_snapshot(conn, 7).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(
                    got.len(),
                    1,
                    "disjoint vocabulary: only the vector arm finds it"
                );
                assert_eq!(got[0].matter_id, matter);
                assert!(!got[0].lineage);
                assert!(got[0].vector);

                let filings: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM message_filings WHERE message_id = 101",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(filings, 0, "a vector candidate never files by itself");
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A conversation with no stored embeddings (not yet backfilled)
    /// yields no vector candidates and no error — even when other
    /// messages carry vectors, only the conversation's OWN vectors
    /// ever become queries.
    #[test]
    fn unbackfilled_conversation_yields_no_vector_candidates() {
        let (store, dir) = crafted("cand-vector-none");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    301,
                    9,
                    "Ferry timetable",
                    "crew@ferry.test",
                    "me@x.test",
                    "morning ferry crossing schedule",
                    1_000,
                );
                insert_msg(
                    conn,
                    2,
                    302,
                    10,
                    "Anchorage",
                    "harbor@quiet.test",
                    "me@x.test",
                    "anchorage buoy rental",
                    2_000,
                );
                let matter =
                    create_matter(conn, "Anchorage berth", "", 13_000, KbSource::User).unwrap();
                file_matter(conn, matter, 10, 13_050, KbSource::Model).unwrap();
                mark_filed(conn, 302, matter, 13_050);
                let mut fake = FakeEmbedder::new();
                let vector = fake
                    .embed_passages(&["anchorage buoy rental"])
                    .unwrap()
                    .remove(0);
                upsert_embeddings_for_message(
                    conn,
                    302,
                    10,
                    fake.model_hash(),
                    1,
                    5_000,
                    &[vector],
                )
                .unwrap();

                let snapshot = conversation_snapshot(conn, 9).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert!(
                    got.is_empty(),
                    "no own vectors, no shared vocabulary: no candidates, no error"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Vector suggestions fill only the slots lineage and FTS leave
    /// open: with a lineage matter and an FTS matter present, the
    /// vector-derived matter comes last — never ahead of lineage —
    /// and each source keeps its own provenance flag.
    #[test]
    fn vector_suggestions_fill_remaining_slots_after_lineage_and_fts() {
        let (store, dir) = crafted("cand-vector-order");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    101,
                    7,
                    "Harborview loft lease",
                    "landlord@harborview.test",
                    "me@x.test",
                    "lease deposit harborview loft",
                    1_000,
                );
                let lineage_matter =
                    create_matter(conn, "Harborview lease", "", 10_000, KbSource::User).unwrap();
                file_matter(conn, lineage_matter, 7, 10_050, KbSource::Model).unwrap();
                mark_filed(conn, 101, lineage_matter, 10_050);

                let fts_matter =
                    create_matter(conn, "Loft renovation", "", 11_000, KbSource::User).unwrap();
                file_matter(conn, fts_matter, 8, 11_050, KbSource::Model).unwrap();
                insert_msg(
                    conn,
                    2,
                    201,
                    8,
                    "Harborview loft renovation quote",
                    "crew@build.test",
                    "me@x.test",
                    "quote harborview loft renovation",
                    2_000,
                );
                mark_filed(conn, 201, fts_matter, 11_050);

                let vector_matter =
                    create_matter(conn, "Quiet mooring", "", 12_000, KbSource::User).unwrap();
                file_matter(conn, vector_matter, 9, 12_050, KbSource::Model).unwrap();
                insert_msg(
                    conn,
                    3,
                    301,
                    9,
                    "Quiet mooring",
                    "harbor@quiet.test",
                    "me@x.test",
                    "mooring berth winter arrangement",
                    3_000,
                );
                mark_filed(conn, 301, vector_matter, 12_050);

                let mut fake = FakeEmbedder::new();
                fake.make_similar(
                    "lease deposit harborview loft",
                    "mooring berth winter arrangement",
                );
                let near = fake
                    .embed_passages(&["lease deposit harborview loft"])
                    .unwrap()
                    .remove(0);
                let filed = fake
                    .embed_passages(&["mooring berth winter arrangement"])
                    .unwrap()
                    .remove(0);
                upsert_embeddings_for_message(conn, 101, 7, fake.model_hash(), 1, 5_000, &[near])
                    .unwrap();
                upsert_embeddings_for_message(conn, 301, 9, fake.model_hash(), 1, 5_000, &[filed])
                    .unwrap();

                let snapshot = conversation_snapshot(conn, 7).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 3);
                assert_eq!(got[0].matter_id, lineage_matter);
                assert!(got[0].lineage);
                assert!(!got[0].vector);
                assert_eq!(got[1].matter_id, fts_matter);
                assert!(!got[1].lineage);
                assert!(!got[1].vector, "the FTS source keeps its own shape");
                assert_eq!(got[2].matter_id, vector_matter);
                assert!(!got[2].lineage);
                assert!(got[2].vector, "vector never displaces lineage or FTS");
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A NULL-conversation singleton filed under its negative key still
    /// contributes representative rows: a later conversation's FTS
    /// candidate for that matter carries the singleton's subject and
    /// participants instead of empty lists.
    #[test]
    fn singleton_filed_matters_contribute_representative_rows() {
        let (store, dir) = crafted("cand-singleton");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, conversation_id, subject, sender,
                        recipients, body_text, body_state, body_version, date_sent, date_received)
                     VALUES (1, 1, 501, NULL, 'Zephyr canyon permit', 'ranger@zephyr.test',
                             'me@x.test', 'canyon permit application attached', 'ready', 1, 1000, 1000)",
                    [],
                )
                .unwrap();
                let matter =
                    create_matter(conn, "Zephyr paperwork", "", 24_000, KbSource::User).unwrap();
                file_matter(conn, matter, -501, 24_050, KbSource::Model).unwrap();
                mark_filed(conn, 501, matter, 24_050);

                insert_msg(
                    conn,
                    2,
                    601,
                    70,
                    "Zephyr canyon permit question",
                    "hiker@zephyr.test",
                    "me@x.test",
                    "asking about the canyon permit",
                    2_000,
                );
                let snapshot = conversation_snapshot(conn, 70).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 1);
                assert_eq!(got[0].matter_id, matter);
                assert!(!got[0].lineage);
                assert_eq!(
                    got[0].subjects,
                    vec!["Zephyr canyon permit".to_string()],
                    "the singleton's subject represents the matter"
                );
                assert_eq!(
                    got[0].participants,
                    vec!["me@x.test".to_string(), "ranger@zephyr.test".to_string()],
                    "the singleton's addresses represent the matter"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn address_terms_stay_quoted_phrases() {
        let (store, dir) = crafted("cand-address");
        store
            .with_conn(|conn| {
                insert_msg(
                    conn,
                    1,
                    601,
                    60,
                    "Statements from billing@meridian.example",
                    "billing@meridian.example",
                    "me@x.test",
                    "your monthly statement",
                    1_000,
                );
                let matter =
                    create_matter(conn, "Meridian billing", "", 22_000, KbSource::User).unwrap();
                file_matter(conn, matter, 61, 22_050, KbSource::Model).unwrap();
                insert_msg(
                    conn,
                    2,
                    602,
                    61,
                    "September statement",
                    "billing@meridian.example",
                    "me@x.test",
                    "your monthly statement ready",
                    1_200,
                );
                mark_filed(conn, 602, matter, 22_050);

                let snapshot = conversation_snapshot(conn, 60).unwrap().unwrap();
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 1, "the address term matched, not errored");
                assert_eq!(got[0].matter_id, matter);
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_store_yields_no_candidates() {
        let (store, dir) = crafted("cand-empty");
        store
            .with_conn(|conn| {
                assert!(conversation_snapshot(conn, 99).unwrap().is_none());
                let snapshot = ConversationSnapshot {
                    conversation_id: 99,
                    message_ids: vec![9_901],
                    starter_subject: Some("anything".to_string()),
                    starter_sender: Some("a@b.test".to_string()),
                    starter_body_excerpt: "nothing here".to_string(),
                };
                assert!(candidates(conn, &snapshot).unwrap().is_empty());
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_band_conversations_flow_the_same_path() {
        let (store, dir) = crafted("cand-import");
        store
            .with_conn(|conn| {
                let conversation = IMPORT_CONVERSATION_BAND_BASE + 5;
                insert_msg(
                    conn,
                    1,
                    701,
                    conversation,
                    "Visa renewal documents",
                    "immigration@firm.test",
                    "me@x.test",
                    "passport scan attached",
                    1_000,
                );
                insert_msg(
                    conn,
                    2,
                    702,
                    conversation,
                    "Re: Visa renewal documents",
                    "immigration@firm.test",
                    "me@x.test",
                    "received thanks",
                    1_200,
                );
                let matter =
                    create_matter(conn, "Visa renewal", "", 23_000, KbSource::User).unwrap();
                file_matter(conn, matter, conversation, 23_050, KbSource::Model).unwrap();
                mark_filed(conn, 701, matter, 23_050);

                let snapshot = conversation_snapshot(conn, conversation)
                    .unwrap()
                    .expect("import-band rows are ordinary rows");
                assert_eq!(snapshot.message_ids, vec![701, 702]);
                let got = candidates(conn, &snapshot).unwrap();
                assert_eq!(got.len(), 1);
                assert_eq!(got[0].matter_id, matter);
                assert!(got[0].lineage);

                insert_msg(
                    conn,
                    3,
                    703,
                    -5,
                    "Unthreaded singleton",
                    "who@x.test",
                    "me@x.test",
                    "standalone",
                    1_300,
                );
                assert!(conversation_snapshot(conn, -5).unwrap().is_some());
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_query_orders_dedups_and_caps_terms() {
        assert_eq!(build_query(None, ""), "");
        assert_eq!(
            build_query(Some("Hello"), "hello world"),
            "\"Hello\" OR \"world\"",
            "case-insensitive dedup keeps the first casing"
        );
        assert_eq!(
            build_query(Some("billing@meridian.example reports"), "see attached"),
            "\"billing@meridian.example\" OR \"reports\" OR \"see\" OR \"attached\"",
            "address-like terms are quoted phrases"
        );
        let body = "b01 b02 b03 b04 b05 b06 b07 b08 b09 b10 b11 b12 b13";
        let query = build_query(Some("one two"), body);
        assert_eq!(
            query,
            "\"one\" OR \"two\" OR \"b01\" OR \"b02\" OR \"b03\" OR \"b04\" OR \"b05\" \
             OR \"b06\" OR \"b07\" OR \"b08\" OR \"b09\" OR \"b10\"",
            "subject terms lead and the cap holds at 12 terms"
        );
    }
}
