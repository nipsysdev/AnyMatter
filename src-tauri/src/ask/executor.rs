//! Executor stage of ask: runs a router decision against the message store as narrow,
//! parameterized queries — the model fills parameters of SQL we wrote; it never composes queries
//! itself. Plain functions on `&Connection` with caller-supplied time (ledger contract). Nothing logs:
//! queries and rows are message-derived data.

use rusqlite::{params_from_iter, types::Value, Connection};

use crate::ask::hybrid::{self, FusedCandidate};
use crate::ask::router::{Mailbox, RouterDecision};
use crate::ask::senders::{effective_sender_classes, SenderClassifier, SenderKind};
use crate::ask::trace_record::{
    CandidateLane, FtsCandidate, KnnCandidate, LaneDiagnostics, RerankCandidate,
};
use crate::store::search::{
    dedup_keep_first, map_hit, SearchHit, FTS_MATCH_SQL, FTS_MATCH_SQL_NORMALIZED,
};
use crate::store::stem::stem_normalized;
use crate::store::vec::{knn_search, KnnHit};

// The lane side-channel out of the Search lane: search_decision records the diagnostics of the
// decision that actually produced the hits (each ladder rung overwrites the previous), and the
// ask wiring consumes them right after execute. Asks never overlap on one thread, so the cell
// can never leak across a concurrent retrieval.
thread_local! {
    static SEARCH_LANES: std::cell::RefCell<Option<LaneDiagnostics>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn take_search_lanes() -> LaneDiagnostics {
    SEARCH_LANES
        .with(|cell| cell.borrow_mut().take())
        .unwrap_or_default()
}

fn record_search_lanes(lanes: LaneDiagnostics) {
    SEARCH_LANES.with(|cell| *cell.borrow_mut() = Some(lanes));
}

/// above_cut marks the reranker entries whose message made the final displayed set; the rest are near-misses.
fn mark_displayed(lanes: &mut LaneDiagnostics, hits: &[SearchHit]) {
    let displayed: std::collections::HashSet<&str> =
        hits.iter().map(|hit| hit.message_id.as_str()).collect();
    for candidate in &mut lanes.reranker {
        candidate.above_cut = displayed.contains(candidate.message_id.as_str());
    }
}

/// No truncation: the whole union is fused for the diagnostics and CATCH_SIZE is cut at hydration.
const UNBOUNDED_CATCH: usize = usize::MAX;

pub(crate) struct CountsSummary {
    pub(crate) total: i64,
    pub(crate) unread: i64,
}

/// Non-empty means the question named someone; the values are the addresses (or raw passthrough
/// value) to filter by.
#[derive(Default)]
pub(crate) struct ContactScopes {
    pub(crate) senders: Vec<String>,
    pub(crate) recipients: Vec<String>,
}

/// The address column or the verbatim display-name column — a sender is whoever either one
/// names, and neither alone covers named organizations.
const SENDER_COLUMNS: &str = "{sender sender_name}";
/// Prompt-budget cap for conversation-shaped retrieval: the newest conversation's tail, presented oldest-first.
pub(crate) const CONVERSATION_CAP: i64 = 20;

/// True when the decision has no terms and no contact scope: the
/// pure-filter listing path, where the card is sender-diverse.
pub(crate) fn is_listing_decision(decision: &RouterDecision, scopes: &ContactScopes) -> bool {
    match_query(decision, scopes).is_empty()
}

pub(crate) struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    /// Unique matches before the limit truncated the hit list — lets the grounding card say "(8
    /// of 41 matches)" instead of lying.
    pub total_matched: usize,
}

pub(crate) fn search_decision(
    conn: &Connection,
    decision: &RouterDecision,
    scopes: &ContactScopes,
    now_unix: i64,
    limit: u32,
    query_vector: Option<&[f32]>,
) -> Result<SearchOutcome, rusqlite::Error> {
    let cutoff = since_cutoff(decision, now_unix);
    let query = match_query(decision, scopes);
    let (unique, mut lanes) = if query.is_empty() {
        let rows = recent_rows(conn, cutoff, decision)?;
        (dedup_keep_first(rows), LaneDiagnostics::default())
    } else {
        let (rows, lanes) = hybrid_rows(conn, &query, cutoff, decision, scopes, query_vector)?;
        (dedup_keep_first(rows), lanes)
    };
    let total_matched = unique.len();
    let hits = if query.is_empty() {
        // Listing questions want breadth: one record per sender (the sender's newest) so a day
        // of automated mail cannot bury the only human message.
        diverse_take(conn, unique, now_unix, limit)?
    } else {
        unique.into_iter().take(limit as usize).collect()
    };
    mark_displayed(&mut lanes, &hits);
    record_search_lanes(lanes);
    Ok(SearchOutcome {
        hits,
        total_matched,
    })
}

/// The newest conversation involving the scoped contact, capped and chronological. Unthreaded
/// contacts, a wipe that emptied the thread, and unknown names all fall back to the contact's
/// own messages by date — conversation-shaped either way.
pub(crate) fn conversation_hits(
    conn: &Connection,
    scopes: &ContactScopes,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let Some(conversation_id) = newest_conversation(conn, scopes)? else {
        return contact_messages_chronological(conn, scopes, None);
    };
    let hits = contact_messages_chronological(conn, scopes, Some(conversation_id))?;
    if hits.is_empty() {
        return contact_messages_chronological(conn, scopes, None);
    }
    Ok(hits)
}

/// Store-probe view of the scoped contact's newest conversation, for the livecheck battery's
/// conversation invariants: the conversation id behind the retrieval, the deduped member count
/// (uncapped), and each member's (date, subject) in presentation order. None exactly when the
/// retrieval falls back to date-sorted contact mail — not one conversation.
#[cfg(test)]
pub(crate) struct ConversationFacts {
    pub(crate) conversation_id: i64,
    pub(crate) member_count: usize,
    pub(crate) members: Vec<(i64, Option<String>)>,
}

#[cfg(test)]
pub(crate) fn conversation_facts(
    conn: &Connection,
    scopes: &ContactScopes,
) -> Result<Option<ConversationFacts>, rusqlite::Error> {
    let Some(conversation_id) = newest_conversation(conn, scopes)? else {
        return Ok(None);
    };
    let member_count = conn
        .query_row(
            "SELECT COUNT(*) FROM (
               SELECT m.message_id FROM messages m
                WHERE m.deleted = 0 AND m.message_id IN
                      (SELECT message_id FROM conversation_members WHERE conversation_id = ?1)
                GROUP BY m.message_id)",
            [conversation_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count as usize)?;
    let hits = contact_messages_chronological(conn, scopes, Some(conversation_id))?;
    if hits.is_empty() {
        return Ok(None);
    }
    Ok(Some(ConversationFacts {
        conversation_id,
        member_count,
        members: hits
            .into_iter()
            .map(|hit| (hit.date_received.unwrap_or_default(), hit.subject))
            .collect(),
    }))
}

pub(crate) fn counts(
    conn: &Connection,
    decision: &RouterDecision,
    scopes: &ContactScopes,
    now_unix: i64,
) -> Result<CountsSummary, rusqlite::Error> {
    let cutoff = since_cutoff(decision, now_unix);
    let mut sql = String::from(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN read = 0 THEN 1 ELSE 0 END), 0)
         FROM messages WHERE deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    if !decision.terms.is_empty() {
        // A match in either table counts — the number must see what the search arms see.
        sql.push_str(
            " AND (EXISTS (SELECT 1 FROM messages_fts \
               WHERE messages_fts.rowid = messages.mail_rowid AND messages_fts MATCH ?) \
               OR EXISTS (SELECT 1 FROM messages_fts_normalized \
               WHERE messages_fts_normalized.rowid = messages.mail_rowid AND messages_fts_normalized MATCH ?))",
        );
        values.push(Value::Text(quoted_terms(&decision.terms)));
        values.push(Value::Text(normalized_quoted_terms(&decision.terms)));
    }
    push_sender_scope(&mut sql, &mut values, &scopes.senders);
    push_or_like(
        &mut sql,
        &mut values,
        "",
        &scopes.recipients,
        &["recipients"],
    );
    if let Some(kind) = mailbox_kind(decision.mailbox) {
        sql.push_str(" AND mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE kind = ?)");
        values.push(Value::Text(kind.to_string()));
    }
    if let Some(cutoff) = cutoff {
        sql.push_str(" AND date_received >= ?");
        values.push(Value::Integer(cutoff));
    }
    conn.query_row(&sql, params_from_iter(values.iter()), |row| {
        Ok(CountsSummary {
            total: row.get(0)?,
            unread: row.get(1)?,
        })
    })
}

/// Terms as quoted FTS phrases with internal quotes doubled, so router output can never inject FTS syntax.
fn quoted_terms(terms: &[String]) -> String {
    terms
        .iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalized_quoted_terms(terms: &[String]) -> String {
    quoted_terms(
        &terms
            .iter()
            .map(|term| stem_normalized(term))
            .collect::<Vec<_>>(),
    )
}

/// Terms match any column; sender and recipient scopes are column-filtered phrases so "from X"
/// never matches X as a recipient and vice versa. Each value is quoted with internal quotes
/// doubled, so router output can never inject FTS syntax; parts AND-join explicitly (FTS5
/// rejects the implicit AND of a bare space after a parenthesized group).
fn match_query(decision: &RouterDecision, scopes: &ContactScopes) -> String {
    let mut parts: Vec<String> = Vec::new();
    let terms = quoted_terms(&decision.terms);
    if !terms.is_empty() {
        parts.push(terms);
    }
    if let Some(scope) = scope_match_query(scopes) {
        parts.push(scope);
    }
    parts.join(" AND ")
}

/// This is the scope exactly as the keyword arm applies it — and verbatim what the vector arm
/// must apply too, so neither channel can widen the other's bounds.
fn scope_match_query(scopes: &ContactScopes) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if !scopes.senders.is_empty() {
        parts.push(column_group(SENDER_COLUMNS, &scopes.senders));
    }
    if !scopes.recipients.is_empty() {
        parts.push(column_group("recipients", &scopes.recipients));
    }
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

fn column_group(columns: &str, values: &[String]) -> String {
    let phrases: Vec<String> = values
        .iter()
        .map(|v| format!("{} : \"{}\"", columns, v.replace('"', "\"\"")))
        .collect();
    if phrases.len() == 1 {
        phrases.into_iter().next().unwrap_or_default()
    } else {
        format!("({})", phrases.join(" OR "))
    }
}

fn mailbox_kind(mailbox: Mailbox) -> Option<&'static str> {
    match mailbox {
        Mailbox::Any => None,
        Mailbox::Inbox => Some("inbox"),
        Mailbox::Sent => Some("sent"),
    }
}

fn since_cutoff(decision: &RouterDecision, now_unix: i64) -> Option<i64> {
    decision
        .since_days
        .map(|days| now_unix - i64::from(days) * 86_400)
}

/// Substring sender/recipient match; LIKE wildcards are escaped.
fn like_pattern(value: &str) -> String {
    format!(
        "%{}%",
        value
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

/// Every value checks every listed column, all OR-joined (`prefix` lets callers target an aliased column).
fn push_or_like(
    sql: &mut String,
    values: &mut Vec<Value>,
    prefix: &str,
    scope: &[String],
    columns: &[&str],
) {
    if scope.is_empty() {
        return;
    }
    let mut comparisons: Vec<String> = Vec::new();
    for value in scope {
        for column in columns {
            values.push(Value::Text(like_pattern(value)));
            comparisons.push(format!("{prefix}{column} LIKE ? ESCAPE '\\'"));
        }
    }
    sql.push_str(&format!(" AND ({})", comparisons.join(" OR ")));
}

/// Sender scopes in counts combine two arms: the address-substring LIKE (partial addresses stay
/// countable) and, per value, an FTS column-group phrase with the same semantics the search door
/// uses — LIKE alone misses accent-folded names and over-counts name fragments.
fn push_sender_scope(sql: &mut String, values: &mut Vec<Value>, senders: &[String]) {
    if senders.is_empty() {
        return;
    }
    let mut comparisons: Vec<String> = Vec::new();
    for value in senders {
        values.push(Value::Text(like_pattern(value)));
        comparisons.push("sender LIKE ? ESCAPE '\\'".to_string());
        values.push(Value::Text(column_group(
            SENDER_COLUMNS,
            std::slice::from_ref(value),
        )));
        comparisons.push(
            "EXISTS (SELECT 1 FROM messages_fts \
               WHERE messages_fts.rowid = messages.mail_rowid AND messages_fts MATCH ?)"
                .to_string(),
        );
    }
    sql.push_str(&format!(" AND ({})", comparisons.join(" OR ")));
}

/// Distinct senders inside sent mailboxes, derived from the data — account aliases and secondary
/// addresses covered without knowing any configuration.
pub(crate) fn own_addresses(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT m.sender FROM messages m
         JOIN mailboxes b ON b.mail_rowid = m.mailbox_id
         WHERE b.kind = 'sent' AND m.sender IS NOT NULL AND m.sender != ''
         ORDER BY m.sender LIMIT 5",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.collect()
}

fn fts_rows(
    conn: &Connection,
    query: &str,
    cutoff: Option<i64>,
    decision: &RouterDecision,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut sql = String::from(FTS_MATCH_SQL);
    let mut values = vec![Value::Text(query.to_string())];
    append_filters(&mut sql, &mut values, decision, cutoff);
    // The fetch window is newest-first like the rendering — a rank-ordered window would let
    // older keyword-dense mail crowd the newest match out of the display cap; the fusion
    // re-derives bm25 order from the rank field.
    sql.push_str(&format!(
        " ORDER BY m.date_sent DESC, m.mail_rowid DESC LIMIT {}",
        hybrid::FTS_POOL
    ));
    query_hits(conn, &sql, values)
}

/// The keyword arm exactly as the keyword-only path ran it, fused with the vector arm when a
/// query vector is staged; any vector-side failure degrades to the keyword rows — the ask never
/// fails because of hybrid search.
fn hybrid_rows(
    conn: &Connection,
    query: &str,
    cutoff: Option<i64>,
    decision: &RouterDecision,
    scopes: &ContactScopes,
    query_vector: Option<&[f32]>,
) -> Result<(Vec<SearchHit>, LaneDiagnostics), rusqlite::Error> {
    let raw = fts_rows(conn, query, cutoff, decision)?;
    let twin = twin_rows(conn, decision, scopes, cutoff)?;
    let keyword = merge_keyword_pool(raw, twin);
    let fts_candidates: Vec<FtsCandidate> = keyword
        .iter()
        .enumerate()
        .map(|(rank, hit)| FtsCandidate {
            message_id: hit.message_id.clone(),
            rank,
            snippet: hit.snippet.clone(),
        })
        .collect();
    let Some(query_vector) = query_vector else {
        return Ok((
            keyword,
            LaneDiagnostics {
                fts: fts_candidates,
                ..LaneDiagnostics::default()
            },
        ));
    };
    match fused_rows(conn, &keyword, query_vector, cutoff, decision, scopes) {
        Ok((rows, lanes)) => Ok((
            rows,
            LaneDiagnostics {
                fts: fts_candidates,
                ..lanes
            },
        )),
        Err(_) => {
            eprintln!("[anymatter:ask] hybrid vector arm failed (code=ask-knn); keyword-only");
            Ok((
                keyword,
                LaneDiagnostics {
                    fts: fts_candidates,
                    vector_degraded: true,
                    ..LaneDiagnostics::default()
                },
            ))
        }
    }
}

/// Ranks from two bm25 tables do not compare: each arm sorts in its own order, raw first.
fn merge_keyword_pool(mut raw: Vec<SearchHit>, mut twin: Vec<SearchHit>) -> Vec<SearchHit> {
    // Stable sorts: equal ranks keep the newest-first fetch order; the unstable variant would change it.
    raw.sort_by(|a, b| a.rank.total_cmp(&b.rank));
    twin.sort_by(|a, b| a.rank.total_cmp(&b.rank));
    dedup_keep_first(raw.into_iter().chain(twin))
}

/// The twin table has no sender-address or recipients columns, so the contact scope reuses the
/// raw-table EXISTS phrase the vector arm applies — one scope predicate across all three channels.
fn twin_rows(
    conn: &Connection,
    decision: &RouterDecision,
    scopes: &ContactScopes,
    cutoff: Option<i64>,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let query = normalized_quoted_terms(&decision.terms);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(FTS_MATCH_SQL_NORMALIZED);
    let mut values = vec![Value::Text(query)];
    if let Some(scope) = scope_match_query(scopes) {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM messages_fts \
               WHERE messages_fts.rowid = m.mail_rowid AND messages_fts MATCH ?)",
        );
        values.push(Value::Text(scope));
    }
    append_filters(&mut sql, &mut values, decision, cutoff);
    sql.push_str(&format!(
        " ORDER BY m.date_sent DESC, m.mail_rowid DESC LIMIT {}",
        hybrid::FTS_POOL
    ));
    query_hits(conn, &sql, values)
}

/// Fuse both channels and hydrate newest-first. Keyword-matched ids keep their snippet and bm25
/// rank; vector-only ids carry the recent-path placeholders (empty snippet, 0.0 rank) with a
/// real body excerpt.
fn fused_rows(
    conn: &Connection,
    keyword: &[SearchHit],
    query_vector: &[f32],
    cutoff: Option<i64>,
    decision: &RouterDecision,
    scopes: &ContactScopes,
) -> Result<(Vec<SearchHit>, LaneDiagnostics), rusqlite::Error> {
    // Keyword ids arrive in merged arm order — raw ranks first, copy-only hits behind; the
    // integer parse is exact because the column holds integers.
    let fts_ids = keyword
        .iter()
        .map(|hit| hit.message_id.parse::<i64>().ok())
        .collect::<Option<Vec<i64>>>()
        .ok_or(rusqlite::Error::InvalidQuery)?;

    let knn_hits = knn_search(conn, query_vector, hybrid::KNN_K, None)?;
    let in_scope = scoped_knn_ids(conn, &knn_hits, cutoff, decision, scopes)?;
    let knn_in_scope: Vec<KnnHit> = knn_hits
        .into_iter()
        .filter(|hit| in_scope.contains(&hit.message_id))
        .filter(|hit| hit.distance <= hybrid::KNN_MAX_DISTANCE)
        .collect();

    // The full fused list feeds the diagnostics; hydration takes the first CATCH_SIZE.
    let fused = hybrid::fuse(&fts_ids, &knn_in_scope, UNBOUNDED_CATCH);
    let catch_len = fused.len().min(hybrid::CATCH_SIZE);
    let mut rows = hydrate_catch(conn, &fused[..catch_len], cutoff, decision)?;
    let keyword_row: std::collections::HashMap<&str, (&str, f64)> = keyword
        .iter()
        .map(|hit| (hit.message_id.as_str(), (hit.snippet.as_str(), hit.rank)))
        .collect();
    for row in &mut rows {
        if let Some((snippet, rank)) = keyword_row.get(row.message_id.as_str()) {
            row.snippet = (*snippet).to_string();
            row.rank = *rank;
        }
    }
    let knn_candidates: Vec<KnnCandidate> = knn_in_scope
        .iter()
        .enumerate()
        .map(|(rank, hit)| KnnCandidate {
            message_id: hit.message_id.to_string(),
            chunk_index: hit.chunk_index,
            rank,
            distance: f64::from(hit.distance),
        })
        .collect();
    let reranker: Vec<RerankCandidate> = fused
        .iter()
        .filter_map(|candidate| {
            let lane = match (candidate.fts_rank, candidate.knn_rank) {
                (Some(_), Some(_)) => CandidateLane::Both,
                (Some(_), None) => CandidateLane::Fts,
                (None, Some(_)) => CandidateLane::Knn,
                (None, None) => return None,
            };
            Some(RerankCandidate {
                message_id: candidate.message_id.to_string(),
                lane,
                fts_rank: candidate.fts_rank,
                knn_rank: candidate.knn_rank,
                score: candidate.score,
                above_cut: false,
            })
        })
        .collect();
    let lanes = LaneDiagnostics {
        knn: knn_candidates,
        reranker,
        ..LaneDiagnostics::default()
    };
    Ok((rows, lanes))
}

/// KNN message ids that survive the SAME predicates the keyword arm applies — deleted = 0, the
/// scope phrases, and the decision filters. Scope discipline keeps the vector channel inside the
/// question's bounds.
fn scoped_knn_ids(
    conn: &Connection,
    knn_hits: &[KnnHit],
    cutoff: Option<i64>,
    decision: &RouterDecision,
    scopes: &ContactScopes,
) -> Result<std::collections::HashSet<i64>, rusqlite::Error> {
    if knn_hits.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut sql = String::from("SELECT m.message_id FROM messages m WHERE m.deleted = 0");
    let mut values: Vec<Value> = Vec::new();
    let ids: Vec<i64> = knn_hits.iter().map(|hit| hit.message_id).collect();
    push_message_id_in(&mut sql, &mut values, &ids);
    if let Some(scope) = scope_match_query(scopes) {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM messages_fts \
               WHERE messages_fts.rowid = m.mail_rowid AND messages_fts MATCH ?)",
        );
        values.push(Value::Text(scope));
    }
    append_filters(&mut sql, &mut values, decision, cutoff);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), |row| row.get::<_, i64>(0))?;
    rows.collect()
}

/// Ids arrive pre-filtered from their arms; the filters reapply as a guard, so hydration can
/// never widen the catch.
fn hydrate_catch(
    conn: &Connection,
    catch: &[FusedCandidate],
    cutoff: Option<i64>,
    decision: &RouterDecision,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    if catch.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.recipients, m.date_received,
                COALESCE(mb.kind = 'sent', 0),
                NULL, 0.0, substr(m.body_text, 1, 300), m.sender_name
         FROM messages m LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
         WHERE m.deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    let ids: Vec<i64> = catch.iter().map(|candidate| candidate.message_id).collect();
    push_message_id_in(&mut sql, &mut values, &ids);
    append_filters(&mut sql, &mut values, decision, cutoff);
    sql.push_str(" ORDER BY m.date_sent DESC, m.mail_rowid DESC");
    query_hits(conn, &sql, values)
}

fn push_message_id_in(sql: &mut String, values: &mut Vec<Value>, ids: &[i64]) {
    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    sql.push_str(&format!(" AND m.message_id IN ({placeholders})"));
    values.extend(ids.iter().copied().map(Value::Integer));
}

/// The decision is pure filters, so relevance ordering is impossible — recency stands in, scoped to the hinted
/// mailbox; NULL/0.0 placeholders keep one row mapper for both paths, and the body excerpt is real so
/// filter-only questions can still ground in content. Listing questions diversify by sender afterward, so the
/// fetch is deep enough that distinct senders across the whole window compete for the card slots.
fn recent_rows(
    conn: &Connection,
    cutoff: Option<i64>,
    decision: &RouterDecision,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut sql = String::from(
        "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.recipients, m.date_received,
                COALESCE(mb.kind = 'sent', 0),
                NULL, 0.0, substr(m.body_text, 1, 300), m.sender_name
         FROM messages m LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
         WHERE m.deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    append_filters(&mut sql, &mut values, decision, cutoff);
    // Sender scopes only ever arrive with a non-empty match query (see
    // match_query), so this path filters recipients alone.
    let fetch = 512;
    sql.push_str(&format!(" ORDER BY m.date_received DESC LIMIT {fetch}"));
    query_hits(conn, &sql, values)
}

/// The 0 sentinel and NULL are unthreaded rows, not conversations.
fn newest_conversation(
    conn: &Connection,
    scopes: &ContactScopes,
) -> Result<Option<i64>, rusqlite::Error> {
    let mut sql = String::from(
        "SELECT m.conversation_id FROM messages m
          WHERE m.deleted = 0 AND m.conversation_id IS NOT NULL AND m.conversation_id > 0",
    );
    let mut values: Vec<Value> = Vec::new();
    let Some(filter) = involvement_filter(&mut values, scopes) else {
        return Ok(None);
    };
    sql.push_str(&format!(" AND {filter} ORDER BY m.date_sent DESC LIMIT 1"));
    conn.query_row(&sql, params_from_iter(values.iter()), |row| row.get(0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
}

/// A conversation with someone spans mail from them and to them, so every scoped value checks
/// the sender address, the sender display name, and the recipient list.
fn involvement_filter(values: &mut Vec<Value>, scopes: &ContactScopes) -> Option<String> {
    let contacts: Vec<&String> = scopes
        .senders
        .iter()
        .chain(scopes.recipients.iter())
        .collect();
    let mut comparisons: Vec<String> = Vec::new();
    for value in contacts {
        for column in ["sender", "sender_name", "recipients"] {
            values.push(Value::Text(like_pattern(value)));
            comparisons.push(format!("m.{column} LIKE ? ESCAPE '\\'"));
        }
    }
    (!comparisons.is_empty()).then(|| comparisons.join(" OR "))
}

/// Newest CONVERSATION_CAP after collapsing mailbox multiplicity, then reversed into
/// chronological presentation order; the sent copy of a duplicated message wins, so
/// You-perspective rendering stays correct.
fn contact_messages_chronological(
    conn: &Connection,
    scopes: &ContactScopes,
    conversation_id: Option<i64>,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut sql = String::from(
        "SELECT mail_rowid, message_id, subject, sender, summary, recipients,
                date_received, sent, snippet, rank, body_excerpt, sender_name FROM (
          SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                 m.recipients, m.date_received,
                 COALESCE(mb.kind = 'sent', 0) AS sent,
                 NULL AS snippet, 0.0 AS rank,
                 substr(m.body_text, 1, 300) AS body_excerpt,
                 m.sender_name AS sender_name,
                 ROW_NUMBER() OVER (
                   PARTITION BY m.message_id
                   ORDER BY COALESCE(mb.kind = 'sent', 0) DESC, m.mail_rowid DESC) AS rn,
                 m.date_sent AS ds
            FROM messages m
            LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
           WHERE m.deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    if let Some(conversation_id) = conversation_id {
        sql.push_str(" AND m.message_id IN (SELECT message_id FROM conversation_members WHERE conversation_id = ?)");
        values.push(Value::Integer(conversation_id));
    } else {
        let Some(filter) = involvement_filter(&mut values, scopes) else {
            return Ok(Vec::new());
        };
        sql.push_str(&format!(" AND ({filter})"));
    }
    sql.push_str(&format!(
        ") WHERE rn = 1 ORDER BY ds DESC LIMIT {CONVERSATION_CAP}"
    ));
    let mut hits = query_hits(conn, &sql, values)?;
    hits.reverse();
    Ok(hits)
}

fn append_filters(
    sql: &mut String,
    values: &mut Vec<Value>,
    decision: &RouterDecision,
    cutoff: Option<i64>,
) {
    if let Some(cutoff) = cutoff {
        sql.push_str(" AND m.date_received >= ?");
        values.push(Value::Integer(cutoff));
    }
    if decision.unread_only {
        sql.push_str(" AND m.read = 0");
    }
    if let Some(kind) = mailbox_kind(decision.mailbox) {
        sql.push_str(" AND m.mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE kind = ?)");
        values.push(Value::Text(kind.to_string()));
    }
}

fn query_hits(
    conn: &Connection,
    sql: &str,
    values: Vec<Value>,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), map_hit)?;
    rows.collect()
}

/// Newest-first rows collapsed to one per sender, PEOPLE FIRST: every person sender in the
/// window claims a slot before automated senders fill the rest, so a day of machine mail cannot
/// bury the humans out of a listing card; separated by the shared classification cascade.
fn diverse_take(
    conn: &Connection,
    rows: Vec<SearchHit>,
    now_unix: i64,
    limit: u32,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut seen = std::collections::HashSet::new();
    let mut per_sender: Vec<SearchHit> = Vec::new();
    let mut ids_newest_first: std::collections::HashMap<String, Vec<i64>> =
        std::collections::HashMap::new();
    for hit in rows {
        if !seen.insert(hit.message_id.clone()) {
            continue;
        }
        let sender = hit.sender.clone().unwrap_or_default();
        if let Ok(id) = hit.message_id.parse::<i64>() {
            ids_newest_first.entry(sender.clone()).or_default().push(id);
        }
        if seen.insert(format!("s:{sender}")) {
            per_sender.push(hit);
        }
    }
    let facts = effective_sender_classes(conn)?;
    let mut classifier = SenderClassifier::new(conn, &facts, now_unix * 1000)?;
    let (people, automated): (Vec<SearchHit>, Vec<SearchHit>) =
        per_sender.into_iter().partition(|hit| {
            let sender = hit.sender.as_deref().unwrap_or_default();
            let ids = ids_newest_first
                .get(sender)
                .map(Vec::as_slice)
                .unwrap_or_default();
            classifier.kind(sender, ids) == SenderKind::Human
        });
    Ok(people
        .into_iter()
        .chain(automated)
        .take(limit as usize)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::router::Action;

    fn decision(
        terms: &[&str],
        sender: Option<&str>,
        since_days: Option<u32>,
        unread_only: bool,
    ) -> RouterDecision {
        RouterDecision {
            action: Action::Search,
            terms: terms.iter().map(|t| t.to_string()).collect(),
            sender: sender.map(str::to_string),
            to: None,
            mailbox: Mailbox::Any,
            since_days,
            unread_only,
            order: None,
            conversation: false,
            kind: None,
            subject: None,
            version: None,
            lang: None,
        }
    }

    /// Test scopes bypass the directory: raw router values pass through verbatim, mirroring unresolved names.
    fn scopes(decision: &RouterDecision) -> ContactScopes {
        ContactScopes {
            senders: decision
                .sender
                .as_deref()
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            recipients: decision
                .to
                .as_deref()
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
        }
    }

    #[test]
    fn the_twin_arm_feeds_the_keyword_pool_and_the_count_guard() {
        let (store, dir) = crate::store::testutil::crafted("ask-twin-pool");
        crate::store::testutil::ready_row(&store, 1, 401, "Voici la facture du mois de mars.");
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET subject = 'Facture du mois', sender_name = 'Camille Four',
                            subject_normalized = ?1, body_text_normalized = ?2, sender_name_normalized = ?3",
                    rusqlite::params![
                        stem_normalized("Facture du mois"),
                        stem_normalized("Voici la facture du mois de mars."),
                        stem_normalized("Camille Four")
                    ],
                )
                .unwrap();

                let decision = decision(&["factures"], None, None, false);
                let raw_arm = fts_rows(conn, &quoted_terms(&decision.terms), None, &decision).unwrap();
                assert!(
                    raw_arm.is_empty(),
                    "the raw surface form is absent, so the hit is twin-only"
                );
                let outcome =
                    search_decision(conn, &decision, &scopes(&decision), 1_000, 10, None).unwrap();
                assert_eq!(
                    outcome
                        .hits
                        .iter()
                        .map(|hit| hit.message_id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["401"],
                    "the twin-only French hit reaches the keyword pool"
                );
                assert_eq!(outcome.total_matched, 1);
                let summary = counts(conn, &decision, &scopes(&decision), 1_000).unwrap();
                assert_eq!(summary.total, 1, "the count guard counts the twin hit");
                assert_eq!(summary.unread, 1);
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn twin_only_hits_enter_fusion_behind_every_raw_hit() {
        let (store, dir) = crate::store::testutil::crafted("ask-fused-order");
        crate::store::testutil::ready_row(&store, 1, 501, "Voici les factures du trimestre.");
        crate::store::testutil::ready_row(&store, 2, 502, "Les factures sont payees.");
        crate::store::testutil::ready_row(&store, 3, 503, "Voici la facture finale.");
        store
            .with_conn(|conn| {
                // A one-token twin document holds the best bm25 rank, so the rank
                // precondition below holds by construction.
                conn.execute(
                    "UPDATE messages SET body_text_normalized = ?1 WHERE message_id = 503",
                    rusqlite::params![stem_normalized("Facture.")],
                )
                .unwrap();
                let decision = decision(&["factures"], None, None, false);
                let raw = fts_rows(conn, &quoted_terms(&decision.terms), None, &decision).unwrap();
                assert_eq!(raw.len(), 2, "two raw hits");
                let twin = twin_rows(conn, &decision, &scopes(&decision), None).unwrap();
                assert_eq!(twin.len(), 1, "only the twin arm finds it");
                assert_eq!(twin[0].message_id, "503");
                assert!(
                    raw.iter().all(|hit| twin[0].rank < hit.rank),
                    "fixture drift: twin rank {} must beat every raw rank",
                    twin[0].rank
                );
                let mut expected: Vec<String> =
                    raw.iter().map(|hit| hit.message_id.clone()).collect();
                expected.push("503".to_string());
                let pool = merge_keyword_pool(raw, twin);
                assert_eq!(
                    pool.iter()
                        .map(|hit| hit.message_id.clone())
                        .collect::<Vec<_>>(),
                    expected,
                    "raw ids first in raw-rank order, the twin-only id behind"
                );
                let ids: Vec<i64> = expected
                    .iter()
                    .map(|id| id.parse::<i64>().unwrap())
                    .collect();
                let fused = hybrid::fuse(&ids, &[], hybrid::CATCH_SIZE);
                assert_eq!(
                    fused
                        .iter()
                        .find(|candidate| candidate.message_id == 503)
                        .expect("the twin-only id survives fusion")
                        .fts_rank,
                    Some(ids.len() - 1),
                    "the twin-only id holds the highest keyword rank in fusion"
                );
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    }

    #[test]
    fn match_query_groups_ambiguous_scopes_with_or() {
        let d = decision(&["house"], None, None, false);
        let scoped = ContactScopes {
            senders: vec!["rollo@x.test".to_string(), "roch2@x.test".to_string()],
            recipients: vec!["info@zorbia.example".to_string()],
        };
        assert_eq!(
            match_query(&d, &scoped),
            "\"house\" AND ({sender sender_name} : \"rollo@x.test\" OR {sender sender_name} : \"roch2@x.test\") AND recipients : \"info@zorbia.example\""
        );
    }

    #[test]
    fn match_query_quotes_phrases_and_column_filters() {
        let d = RouterDecision {
            to: Some("Sarah Smith".to_string()),
            ..decision(&["say \"hi\"", "now"], Some("Bob"), None, false)
        };
        assert_eq!(
            match_query(&d, &scopes(&d)),
            "\"say \"\"hi\"\"\" \"now\" AND {sender sender_name} : \"Bob\" AND recipients : \"Sarah Smith\""
        );
        assert_eq!(
            match_query(
                &RouterDecision::default(),
                &scopes(&RouterDecision::default())
            ),
            ""
        );
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod lane_tests;
