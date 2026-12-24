//! Executor stage of ask: runs a router decision against the mirrored
//! store as narrow, parameterized queries — the model fills parameters
//! of SQL we wrote; it never composes queries itself. Plain functions
//! on `&Connection` with caller-supplied time (ledger contract).
//! Nothing logs: queries and rows are message-derived data.

use rusqlite::{params_from_iter, types::Value, Connection};

use crate::ask::hybrid::{self, FusedCandidate};
use crate::ask::router::{Mailbox, RouterDecision};
use crate::ask::senders::{effective_sender_classes, SenderClassifier, SenderKind};
use crate::store::search::{map_hit, SearchHit, FTS_MATCH_SQL};
use crate::store::vec::{knn_search, KnnHit};

pub(crate) struct CountsSummary {
    pub(crate) total: i64,
    pub(crate) unread: i64,
}

/// One side of the address equation as resolved by the directory:
/// non-empty means the question named someone, and the values are the
/// addresses (or raw passthrough value) to filter by.
pub(crate) struct ContactScopes {
    pub(crate) senders: Vec<String>,
    pub(crate) recipients: Vec<String>,
}

/// FTS5 column-set spec for sender scopes: the address column or the
/// verbatim display-name column — a sender is whoever either one
/// names, and neither alone covers named organizations.
const SENDER_COLUMNS: &str = "{sender sender_name}";
/// Prompt-budget cap for conversation-shaped retrieval: the newest
/// conversation's tail, presented oldest-first.
pub(crate) const CONVERSATION_CAP: i64 = 20;

/// True when the decision has no terms and no contact scope: the
/// pure-filter listing path, where the card is sender-diverse.
pub(crate) fn is_listing_decision(decision: &RouterDecision, scopes: &ContactScopes) -> bool {
    match_query(decision, scopes).is_empty()
}

pub(crate) struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    /// Unique matches before the limit truncated the hit list — lets
    /// the grounding card say "(8 of 41 matches)" instead of lying
    /// with "(8 of 8)".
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
    let rows = if query.is_empty() {
        recent_rows(conn, cutoff, decision)?
    } else {
        hybrid_rows(conn, &query, cutoff, decision, scopes, query_vector)?
    };
    let unique = dedup_keep_best(rows);
    let total_matched = unique.len();
    if query.is_empty() {
        // Listing questions want breadth: one record per sender (the
        // sender's newest) so a day of automated mail cannot bury the
        // only human message out of the card.
        Ok(SearchOutcome {
            hits: diverse_take(conn, unique, now_unix, limit)?,
            total_matched,
        })
    } else {
        Ok(SearchOutcome {
            hits: unique.into_iter().take(limit as usize).collect(),
            total_matched,
        })
    }
}

/// The newest conversation involving the scoped contact, capped and
/// chronological. Unthreaded contacts (conversation_id 0/NULL), a
/// derivation wipe that emptied the thread, and unknown names all
/// fall back to the contact's own messages by date — conversation-
/// shaped either way.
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

/// Store-probe view of the scoped contact's newest conversation, for
/// the livecheck battery's conversation invariants: the conversation
/// id behind the retrieval, the deduped member count (uncapped), and
/// each member's (date_received, subject) in presentation order
/// (oldest→newest, capped at CONVERSATION_CAP like the retrieval
/// itself). None when no involving message is threaded. That is the
/// same condition under which the retrieval falls back to date-sorted
/// contact mail, which is not one conversation.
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
        // A term-scoped count question ("how many mention the
        // contract?") must scope the count, or the number is a lie.
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM messages_fts \
               WHERE messages_fts.rowid = messages.mail_rowid AND messages_fts MATCH ?)",
        );
        values.push(Value::Text(quoted_terms(&decision.terms)));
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

/// Terms as quoted FTS phrases with internal quotes doubled, so
/// router output can never inject FTS syntax.
fn quoted_terms(terms: &[String]) -> String {
    terms
        .iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Terms match any column; sender and recipient scopes are
/// column-filtered phrases so "from X" never matches X as a recipient
/// and vice versa. Multiple addresses for one name OR together inside
/// a group. Each value is quoted with internal quotes doubled, so
/// router output can never inject FTS syntax. Parts AND-join
/// explicitly: FTS5 rejects the implicit AND of a bare space after a
/// parenthesized group.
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

/// The scope-only half of the match query, no terms: sender and
/// recipient column groups. This is the scope exactly as the keyword
/// arm applies it — and verbatim what the vector arm must apply too,
/// so neither channel can widen the other's bounds.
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

/// Append `AND (… LIKE …)` for a non-empty scope: every value checks
/// every listed column, all OR-joined (`prefix` lets callers target
/// an aliased column).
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

/// Sender scopes in counts combine two arms: the address-substring
/// LIKE (partial addresses stay countable) and, per value, an FTS
/// column-group phrase with the same semantics the search door uses.
/// LIKE alone disagrees with search: it misses accent-folded names
/// and over-counts name fragments. The FTS phrase is accent-folded
/// and whole-token.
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

/// Addresses the user sends from: distinct senders inside sent
/// mailboxes. Derived from the data, so account aliases and secondary
/// addresses are covered without knowing the Mail configuration.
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
    // Search rows render newest-first, so the fetch window is
    // newest-first too — a rank-ordered window would let older
    // keyword-dense mail crowd the newest match out of the display
    // cap. bm25 still lives in each hit's rank field; the fusion
    // re-derives bm25 order from it.
    sql.push_str(&format!(
        " ORDER BY m.date_sent DESC, m.mail_rowid DESC LIMIT {}",
        hybrid::FTS_POOL
    ));
    query_hits(conn, &sql, values)
}

/// The term path: the keyword arm exactly as the keyword-only path ran
/// it, fused with the vector arm when a query vector is staged. The
/// fused catch hydrates newest-first; any vector-side failure degrades
/// to the keyword rows — the ask never fails because of hybrid search.
fn hybrid_rows(
    conn: &Connection,
    query: &str,
    cutoff: Option<i64>,
    decision: &RouterDecision,
    scopes: &ContactScopes,
    query_vector: Option<&[f32]>,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let keyword = fts_rows(conn, query, cutoff, decision)?;
    let Some(query_vector) = query_vector else {
        return Ok(keyword);
    };
    match fused_rows(conn, &keyword, query_vector, cutoff, decision, scopes) {
        Ok(rows) => Ok(rows),
        Err(_) => {
            eprintln!("[anymatter:ask] hybrid vector arm failed (code=ask-knn); keyword-only");
            Ok(keyword)
        }
    }
}

/// Fuse both channels into the candidate catch and hydrate it
/// newest-first (date_sent DESC, mail_rowid tiebreak). Keyword-matched
/// ids keep their snippet and bm25 rank; vector-only ids carry the
/// recent-path placeholders (empty snippet, 0.0 rank) with a real body
/// excerpt.
fn fused_rows(
    conn: &Connection,
    keyword: &[SearchHit],
    query_vector: &[f32],
    cutoff: Option<i64>,
    decision: &RouterDecision,
    scopes: &ContactScopes,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    // Keyword ids in bm25 order: mailbox multiplicity collapses to the
    // best rank first. Ids serialize as strings for JS; the parse is
    // exact because the column holds integers.
    let mut best_per_id: Vec<&SearchHit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for hit in keyword {
        if seen.insert(hit.message_id.clone()) {
            best_per_id.push(hit);
        }
    }
    best_per_id.sort_by(|a, b| a.rank.total_cmp(&b.rank));
    let fts_ids = best_per_id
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

    let catch = hybrid::fuse(&fts_ids, &knn_in_scope, hybrid::CATCH_SIZE);
    let mut rows = hydrate_catch(conn, &catch, cutoff, decision)?;
    let keyword_row: std::collections::HashMap<&str, (&str, f64)> = best_per_id
        .iter()
        .map(|hit| (hit.message_id.as_str(), (hit.snippet.as_str(), hit.rank)))
        .collect();
    for row in &mut rows {
        if let Some((snippet, rank)) = keyword_row.get(row.message_id.as_str()) {
            row.snippet = (*snippet).to_string();
            row.rank = *rank;
        }
    }
    Ok(rows)
}

/// Knn message ids that survive the SAME predicates the keyword arm
/// applies: deleted = 0, the sender/recipient scope phrases (the
/// scope's own FTS column-group semantics, not a LIKE approximation),
/// and the decision filters. Scope discipline keeps the vector
/// channel inside the question's bounds.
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

/// The catch as display rows, newest-first with the recent-path column
/// shape. Ids arrive pre-filtered from their arms; the filters reapply
/// as a guard, so hydration can never widen the catch.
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

/// No terms, sender, or recipient: the decision is pure filters, so
/// relevance ordering is impossible — recency stands in, scoped to the
/// hinted mailbox. NULL/0.0 placeholders keep one row mapper for both
/// paths; the body excerpt is real so filter-only questions can still
/// ground in content. Listing questions diversify by sender afterward,
/// so the fetch is deep enough that distinct senders from across the
/// whole window — not just the newest day of mail — compete for the
/// card slots.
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

/// Newest conversation (by its newest involving message) for the
/// scoped contact on either side of the exchange. The 0 sentinel and
/// NULL are unthreaded rows, not conversations.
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

/// Messages involving any contact value on either side of the
/// exchange — a conversation with someone spans mail from them and to
/// them, so every scoped value (sender- or recipient-named) checks the
/// sender address, the sender display name, and the recipient list.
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

/// The conversation's member messages (or, with no conversation, the
/// contact's own messages): newest CONVERSATION_CAP after collapsing
/// mailbox multiplicity, then reversed into chronological
/// presentation order. The sent copy of a duplicated message wins,
/// so You-perspective rendering stays correct.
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

fn dedup_keep_best(rows: Vec<SearchHit>) -> Vec<SearchHit> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|hit| seen.insert(hit.message_id.clone()))
        .collect()
}

/// Newest-first rows collapsed to one per sender, PEOPLE FIRST: every
/// person sender in the window claims a slot before automated senders
/// fill the rest, so a day of machine mail cannot bury the humans out
/// of a listing card. People and automated are separated by the
/// shared classification cascade — the same facts > address >
/// cadence law the sender rollup uses.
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
    use crate::embeddings::{Embedder, FakeEmbedder};
    use crate::ingest::fixture;
    use crate::store::schema;
    use crate::store::test_support::sync_with;
    use crate::store::testutil::scratch;
    use crate::store::vec::upsert_embeddings_for_message;

    struct Harness {
        dir: std::path::PathBuf,
        conn: Connection,
        fix: fixture::Fixture,
    }

    fn synced() -> Harness {
        let dir = scratch("ask-executor");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        Harness { dir, conn, fix }
    }

    /// One day after the newest live message (1740000500): a 1-day
    /// window keeps exactly that message.
    const NOW: i64 = 1_740_086_900;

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

    /// Test scopes bypass the directory: raw router values pass
    /// through verbatim, mirroring unresolved names.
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

    fn ids(hits: &[SearchHit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.message_id.as_str()).collect()
    }

    fn search_decision_scoped(
        conn: &Connection,
        decision: &RouterDecision,
        now_unix: i64,
        limit: u32,
    ) -> Result<Vec<SearchHit>, rusqlite::Error> {
        Ok(search_decision(conn, decision, &scopes(decision), now_unix, limit, None)?.hits)
    }

    fn counts_scoped(
        conn: &Connection,
        decision: &RouterDecision,
        now_unix: i64,
    ) -> Result<CountsSummary, rusqlite::Error> {
        counts(conn, decision, &scopes(decision), now_unix)
    }

    /// The same message_id appears twice in the mirror: once in the
    /// sent mailbox, once in the inbox (Gmail-label multiplicity).
    fn insert_mail_duplicate(h: &Harness) {
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, subject, date_sent, date_received,
                    mailbox, flags, read, flagged, deleted, size, conversation_id)
                 VALUES (1003, 2003, 2, 1740000400, 1740000500, 1, 0, 0, 0, 0, 4096, 2)",
                [],
            )
            .unwrap();
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();
    }

    #[test]
    fn term_search_ranks_subject_above_summary() {
        let h = synced();
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        // Display order is newest-first; relevance lives in rank alone.
        assert_eq!(ids(&hits), vec!["1003", "1001"]);
        let rank_of = |mid: &str| hits.iter().find(|hit| hit.message_id == mid).unwrap().rank;
        assert!(rank_of("1003") < rank_of("1001"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn sender_phrase_matches_sender_columns_only() {
        let h = synced();
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&[], Some("b@example.test"), None, false),
            NOW,
            10,
        )
        .unwrap();
        // 1004 shares the sender but is soft-deleted.
        assert_eq!(ids(&hits), vec!["1003"]);

        // The sender's display name lives only in sender_name — the
        // scope must reach it the same way.
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&[], Some("Rollo Dupont"), None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&hits), vec!["1003"]);

        // Precision: a sender-scoped phrase never matches through the
        // subject or summary columns.
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&[], Some("quarterly"), None, false),
            NOW,
            10,
        )
        .unwrap();
        assert!(hits.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn since_days_window_narrows_results() {
        let h = synced();
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, Some(1), false),
            NOW,
            10,
        )
        .unwrap();
        // 1001 (1740000100) falls before the cutoff.
        // 1003 (1740000500) rides the edge.
        assert_eq!(ids(&hits), vec!["1003"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn unread_only_returns_recent_unread_first() {
        let h = synced();
        let hits =
            search_decision_scoped(&h.conn, &decision(&[], None, None, true), NOW, 10).unwrap();
        // 1002 is read; newest-first order for the rest.
        assert_eq!(ids(&hits), vec!["1003", "1001"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn filter_only_path_returns_all_recent_first() {
        let h = synced();
        let hits =
            search_decision_scoped(&h.conn, &decision(&[], None, None, false), NOW, 10).unwrap();
        assert_eq!(ids(&hits), vec!["1003", "1002", "1001"]);
        assert!(hits
            .iter()
            .all(|hit| hit.rank == 0.0 && hit.snippet.is_empty()));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn filter_only_path_carries_body_excerpt() {
        let h = synced();
        h.conn
            .execute(
                "UPDATE messages SET body_text = 'the cleaned body of the newest message',
                        body_state = 'ready' WHERE message_id = 1003",
                [],
            )
            .unwrap();
        let hits =
            search_decision_scoped(&h.conn, &decision(&[], None, None, false), NOW, 10).unwrap();
        assert_eq!(
            hits[0].body_excerpt.as_deref(),
            Some("the cleaned body of the newest message")
        );
        assert_eq!(hits[1].body_excerpt, None);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The listing partition runs the shared classification cascade,
    /// not the address heuristic alone: a high-volume no-reply sender
    /// whose address reads human demotes behind the people even when
    /// its newest mail outranks theirs.
    #[test]
    fn listing_partition_uses_the_shared_cascade() {
        let h = synced();
        for i in 0..12 {
            h.conn
                .execute(
                    "INSERT INTO messages
                       (mailbox_id, message_id, sender, subject,
                        date_sent, date_received, read, flagged, deleted)
                     VALUES (1, ?1, 'chatty@brand.example', 'offer', ?2, ?2, 0, 0, 0)",
                    rusqlite::params![20_000 + i, NOW - 10 - i],
                )
                .unwrap();
        }
        h.conn
            .execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, subject,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES (1, 20020, 'friend@humans.example', 'lunch', ?1, ?1, 0, 0, 0)",
                rusqlite::params![NOW - 50],
            )
            .unwrap();
        let hits =
            search_decision_scoped(&h.conn, &decision(&[], None, None, false), NOW, 20).unwrap();
        let position = |mid: &str| hits.iter().position(|hit| hit.message_id == mid);
        assert!(
            position("20020").unwrap() < position("20000").unwrap(),
            "the cadence-classified sender sits behind the person despite newer mail"
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn limit_truncates_results() {
        let h = synced();
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            1,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn duplicate_message_ids_collapse_to_one_hit() {
        let h = synced();
        insert_mail_duplicate(&h);
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits.iter().filter(|hit| hit.message_id == "1003").count(),
            1
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_over_whole_mirror() {
        let h = synced();
        let c = counts_scoped(&h.conn, &RouterDecision::default(), NOW).unwrap();
        assert_eq!((c.total, c.unread), (3, 2));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_sender_substring_and_exact() {
        let h = synced();
        let exact = counts_scoped(
            &h.conn,
            &decision(&[], Some("a@example.test"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((exact.total, exact.unread), (1, 0));
        let substring =
            counts_scoped(&h.conn, &decision(&[], Some("example"), None, false), NOW).unwrap();
        assert_eq!((substring.total, substring.unread), (2, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// An organization sender whose display name exists only in
    /// sender_name, never in the subject, summary, or body.
    /// The shape sender-name search exists for.
    fn insert_named_sender_message(h: &Harness, address: &str, name: &str, mid: i64) {
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO subjects (subject) VALUES ('Brand asset delivery')",
                [],
            )
            .unwrap();
        let subject: i64 = writer
            .query_row(
                "SELECT ROWID FROM subjects WHERE subject = 'Brand asset delivery'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO addresses (address, comment) VALUES (?1, ?2)",
                rusqlite::params![address, name],
            )
            .unwrap();
        let sender: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = ?1 AND comment = ?2",
                rusqlite::params![address, name],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, sender, subject, summary,
                    date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                 VALUES (?1, ?1, ?2, ?3, NULL, 1740001200, 1740001300, 1, 0, 0, 0, 0, 512)",
                rusqlite::params![mid, sender, subject],
            )
            .unwrap();
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();
    }

    fn insert_org_message(h: &Harness) {
        insert_named_sender_message(
            h,
            "info@northlightstudio.example",
            "Northlight Studio",
            3001,
        );
    }

    #[test]
    fn sender_name_scope_matches_whole_words_in_order() {
        let h = synced();
        insert_org_message(&h);
        let find = |sender: &str| {
            search_decision_scoped(&h.conn, &decision(&[], Some(sender), None, false), NOW, 10)
                .unwrap()
        };
        // The full name is an exact adjacent phrase; a single word of
        // a multi-word name matches alone.
        assert_eq!(ids(&find("Northlight Studio")), vec!["3001"]);
        assert_eq!(ids(&find("Northlight")), vec!["3001"]);
        assert_eq!(ids(&find("Studio")), vec!["3001"]);
        // Reordered words and near-miss fragments never match.
        assert!(find("Studio Northlight").is_empty());
        assert!(find("Northlight Studios").is_empty());
        assert!(find("orthlight").is_empty());
        // Address-scoped precision is unchanged.
        assert_eq!(ids(&find("info@northlightstudio.example")), vec!["3001"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A name mentioned only inside message content must never answer
    /// a sender-scoped question: senders are who the mail is from, not
    /// who the text talks about.
    #[test]
    fn sender_scope_ignores_body_only_name_mentions() {
        let h = synced();
        h.conn
            .execute(
                "UPDATE messages SET body_text = 'guest column by Jean Perron',
                        body_state = 'ready' WHERE message_id = 1002",
                [],
            )
            .unwrap();
        // The mention is indexed and term search finds it...
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["Jean", "Perron"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&hits), vec!["1002"]);
        // ...but a sender scope over the same name stays empty.
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&[], Some("Jean Perron"), None, false),
            NOW,
            10,
        )
        .unwrap();
        assert!(hits.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_sender_name_scope_counts_the_named_sender() {
        let h = synced();
        insert_org_message(&h);
        let by_name = counts_scoped(
            &h.conn,
            &decision(&[], Some("Northlight Studio"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((by_name.total, by_name.unread), (1, 1));
        let by_address = counts_scoped(
            &h.conn,
            &decision(&[], Some("info@northlightstudio.example"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((by_address.total, by_address.unread), (1, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Accent folding must agree between the doors: FTS folds
    /// diacritics, so an accentless query for "Halcyon Café" counts
    /// and finds the message alike.
    #[test]
    fn counts_sender_name_folds_accents_like_search() {
        let h = synced();
        insert_named_sender_message(&h, "hello@halcyon.example", "Halcyon Café", 3101);
        let c = counts_scoped(
            &h.conn,
            &decision(&[], Some("Halcyon Cafe"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((c.total, c.unread), (1, 1));
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&[], Some("Halcyon Cafe"), None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&hits), vec!["3101"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A name fragment counts nothing on either arm: FTS phrases are
    /// whole-token, and the address here carries no such substring.
    #[test]
    fn counts_sender_scope_rejects_name_fragments() {
        let h = synced();
        insert_named_sender_message(&h, "design@brandco.example", "Northlight Studio", 3102);
        let c =
            counts_scoped(&h.conn, &decision(&[], Some("orthlight"), None, false), NOW).unwrap();
        assert_eq!((c.total, c.unread), (0, 0));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A single word of a multi-word name counts the sender, agreeing
    /// with the search door's whole-word phrase semantics.
    #[test]
    fn counts_sender_scope_counts_single_word_of_name() {
        let h = synced();
        insert_org_message(&h);
        let c = counts_scoped(
            &h.conn,
            &decision(&[], Some("Northlight"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((c.total, c.unread), (1, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_with_date_window() {
        let h = synced();
        let c = counts_scoped(&h.conn, &decision(&[], None, Some(1), false), NOW).unwrap();
        assert_eq!((c.total, c.unread), (1, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// "What did I send" with no further text: filter-only path scoped
    /// to the sent mailbox.
    #[test]
    fn sent_mailbox_scoping_limits_recent_path() {
        let h = synced();
        let d = RouterDecision {
            mailbox: Mailbox::Sent,
            ..decision(&[], None, None, false)
        };
        let hits = search_decision_scoped(&h.conn, &d, NOW, 10).unwrap();
        assert_eq!(ids(&hits), vec!["1003"]);
        assert!(hits.iter().all(|hit| hit.sent));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn own_addresses_derived_from_sent_mailbox_senders() {
        let h = synced();
        assert_eq!(
            own_addresses(&h.conn).unwrap(),
            vec!["b@example.test".to_string()]
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn to_filter_matches_recipients_through_fts() {
        let h = synced();
        // The sent message to a@example.test — 1001 also carries the
        // recipient but lives in the inbox.
        let d = RouterDecision {
            to: Some("a@example.test".to_string()),
            mailbox: Mailbox::Sent,
            ..decision(&[], None, None, false)
        };
        let hits = search_decision_scoped(&h.conn, &d, NOW, 10).unwrap();
        assert_eq!(ids(&hits), vec!["1003"]);
        assert_eq!(hits[0].recipients.as_deref(), Some("a@example.test"));

        // Without the mailbox hint both recipient matches surface.
        let d = RouterDecision {
            to: Some("a@example.test".to_string()),
            ..decision(&[], None, None, false)
        };
        let hits = search_decision_scoped(&h.conn, &d, NOW, 10).unwrap();
        let mut found = ids(&hits).to_vec();
        found.sort_unstable();
        assert_eq!(found, vec!["1001", "1003"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_with_mailbox_and_to_filters() {
        let h = synced();
        let sent = RouterDecision {
            mailbox: Mailbox::Sent,
            ..decision(&[], None, None, false)
        };
        let c = counts_scoped(&h.conn, &sent, NOW).unwrap();
        assert_eq!((c.total, c.unread), (1, 1));

        let to = RouterDecision {
            to: Some("a@example.test".to_string()),
            ..decision(&[], None, None, false)
        };
        let c = counts_scoped(&h.conn, &to, NOW).unwrap();
        assert_eq!((c.total, c.unread), (2, 2));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn filter_only_listing_covers_every_sender_once() {
        let h = synced();
        // A burst from one sender must not bury the others: each
        // sender's newest appears, older same-sender copies drop.
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO addresses (address, comment) VALUES ('spam@x.test', '')",
                [],
            )
            .unwrap();
        let spam: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address='spam@x.test'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        for (mid, sent, received) in [
            (3001, 1740002000, 1740002100),
            (3002, 1740001900, 1740002000),
        ] {
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, sender, subject, summary,
                        date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                     VALUES (?1, ?1, ?2, 1, NULL, ?3, ?4, 1, 0, 0, 0, 0, 512)",
                    rusqlite::params![mid, spam, sent, received],
                )
                .unwrap();
        }
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();

        let hits =
            search_decision_scoped(&h.conn, &decision(&[], None, None, false), NOW, 3).unwrap();
        // Newest-first across senders, one record each: spam's newest
        // (3001), then b@'s 1003, then a@'s 1002.
        assert_eq!(ids(&hits), vec!["3001", "1003", "1002"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_with_terms_scopes_via_fts() {
        let h = synced();
        // "how many emails mention quarterly" must not answer with the
        // whole-mirror count.
        let c = counts_scoped(&h.conn, &decision(&["quarterly"], None, None, false), NOW).unwrap();
        assert_eq!((c.total, c.unread), (2, 2));
        let c = counts_scoped(&h.conn, &decision(&["lunch"], None, None, false), NOW).unwrap();
        assert_eq!((c.total, c.unread), (1, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn total_matched_counts_unique_matches_before_limit() {
        let h = synced();
        let d = decision(&["quarterly"], None, None, false);
        let out = search_decision(&h.conn, &d, &scope(&[], &[]), NOW, 10, None).unwrap();
        assert_eq!(out.total_matched, 2);
        assert_eq!(out.hits.len(), 2);
        let out = search_decision(&h.conn, &d, &scope(&[], &[]), NOW, 1, None).unwrap();
        assert_eq!(out.total_matched, 2);
        assert_eq!(out.hits.len(), 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    }

    /// Newer fixture rows for conversation shaping: 1005 from
    /// a@example.test inside conversation 1, member row included.
    fn insert_conv_message(h: &Harness) {
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, sender, subject, date_sent, date_received,
                    mailbox, flags, read, flagged, deleted, size, conversation_id)
                 VALUES (1005, 2005, 1, 1, 1740000800, 1740000900, 1, 0, 0, 0, 0, 2048, 1)",
                [],
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO conversation_id_message_id (conversation_id, message_id, date_sent)
                 VALUES (1, 1005, 1740000800)",
                [],
            )
            .unwrap();
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();
    }

    /// A two-message thread (conversation 3) with the named org sender
    /// on one side and a fixture address on the other.
    fn insert_named_thread(h: &Harness) {
        let writer = Connection::open(&h.fix.db).unwrap();
        let sender: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = 'info@northlightstudio.example'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO conversations (flags, sync_key) VALUES (0, 'c3')",
                [],
            )
            .unwrap();
        for (mid, sender_row, sent, received) in [
            (3101, sender, 1740001500, 1740001600),
            (3102, 1, 1740001700, 1740001800),
        ] {
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, sender, subject, date_sent, date_received,
                        mailbox, flags, read, flagged, deleted, size, conversation_id)
                     VALUES (?1, ?1, ?2, 1, ?3, ?4, 1, 0, 0, 0, 0, 2048, 3)",
                    rusqlite::params![mid, sender_row, sent, received],
                )
                .unwrap();
            writer
                .execute(
                    "INSERT INTO conversation_id_message_id (conversation_id, message_id, date_sent)
                     VALUES (3, ?1, ?2)",
                    rusqlite::params![mid, sent],
                )
                .unwrap();
        }
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();
    }

    /// An unthreaded contact message: conversation_id 0 is a sentinel,
    /// not a conversation.
    fn insert_unthreaded_message(h: &Harness) {
        let writer = Connection::open(&h.fix.db).unwrap();
        writer
            .execute(
                "INSERT INTO addresses (address, comment) VALUES ('zz@example.test', '')",
                [],
            )
            .unwrap();
        let rowid: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = 'zz@example.test'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, sender, subject, date_sent, date_received,
                    mailbox, flags, read, flagged, deleted, size, conversation_id)
                 VALUES (1006, 2006, ?1, 1, 1740001000, 1740001100, 1, 0, 0, 0, 0, 2048, 0)",
                [rowid],
            )
            .unwrap();
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();
    }

    fn scope(senders: &[&str], recipients: &[&str]) -> ContactScopes {
        ContactScopes {
            senders: senders.iter().map(|s| s.to_string()).collect(),
            recipients: recipients.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn search_rows_order_newest_first_with_or_without_order() {
        let h = synced();
        set_body(&h, 2, "a quarterly note buried in the body only");
        let default = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&default), vec!["1003", "1002", "1001"]);

        let recency = RouterDecision {
            order: Some(crate::ask::router::Order::Recent),
            ..decision(&["quarterly"], None, None, false)
        };
        let ordered = search_decision_scoped(&h.conn, &recency, NOW, 10).unwrap();
        assert_eq!(ids(&ordered), vec!["1003", "1002", "1001"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The newest matching email must render as a top row under
    /// default routing even when an older, keyword-dense match has the
    /// better bm25 rank — and must survive a display cap that
    /// rank-ordered fetching would have filled with the older mail.
    #[test]
    fn default_order_keeps_newest_short_match_above_old_dense_match() {
        let h = synced();
        set_body(&h, 1, "quarterly quarterly quarterly quarterly quarterly");
        set_body(&h, 2, "one quarterly mention");
        let hits = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&hits), vec!["1003", "1002", "1001"]);
        let rank_of = |mid: &str| hits.iter().find(|hit| hit.message_id == mid).unwrap().rank;
        assert!(
            rank_of("1002") > rank_of("1001"),
            "display is newest-first while rank still prefers the dense older match"
        );

        let capped = search_decision_scoped(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            2,
        )
        .unwrap();
        assert_eq!(ids(&capped), vec!["1003", "1002"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    fn set_body(h: &Harness, mail_rowid: i64, body: &str) {
        h.conn
            .execute(
                "UPDATE messages SET body_text = ?1, body_state = 'ready' WHERE mail_rowid = ?2",
                rusqlite::params![body, mail_rowid],
            )
            .unwrap();
    }

    #[test]
    fn conversation_hits_return_newest_thread_chronological() {
        let h = synced();
        insert_conv_message(&h);
        // a@ involves conversations 1 (sender of 1002/1005, recipient
        // of 1001) and 2 (recipient of 1003). The newest involving
        // message (1005) picks thread 1.
        let hits = conversation_hits(&h.conn, &scope(&["a@example.test"], &[])).unwrap();
        assert_eq!(ids(&hits), vec!["1001", "1002", "1005"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversation_hits_dedup_multiplicity_preferring_sent_copy() {
        let h = synced();
        insert_mail_duplicate(&h);
        let hits = conversation_hits(&h.conn, &scope(&["b@example.test"], &[])).unwrap();
        assert_eq!(ids(&hits), vec!["1003"]);
        assert!(hits[0].sent);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A display-name scope reaches the conversation door too: the
    /// thread is found through sender_name involvement, not an
    /// address.
    #[test]
    fn conversation_hits_scope_by_display_name_finds_thread() {
        let h = synced();
        insert_org_message(&h);
        insert_named_thread(&h);
        let hits = conversation_hits(&h.conn, &scope(&["Northlight Studio"], &[])).unwrap();
        assert_eq!(ids(&hits), vec!["3101", "3102"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversation_hits_fall_back_when_contact_unthreaded() {
        let h = synced();
        insert_unthreaded_message(&h);
        let hits = conversation_hits(&h.conn, &scope(&["zz@example.test"], &[])).unwrap();
        assert_eq!(ids(&hits), vec!["1006"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversation_hits_fall_back_when_members_drained() {
        let h = synced();
        insert_conv_message(&h);
        // a@'s newest involving message (1005) picks thread 1. The
        // thread rows then vanish (derivation wipe shape) while the
        // messages stay. Retrieval falls back to the contact's own
        // messages by date, still conversation-shaped. The member path
        // would have returned 1001/1002/1005 without 1003.
        h.conn
            .execute(
                "DELETE FROM conversation_members WHERE conversation_id = 1",
                [],
            )
            .unwrap();
        let hits = conversation_hits(&h.conn, &scope(&["a@example.test"], &[])).unwrap();
        assert_eq!(ids(&hits), vec!["1001", "1002", "1003", "1005"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversation_hits_without_a_contact_are_empty() {
        let h = synced();
        assert!(conversation_hits(&h.conn, &scope(&[], &[]))
            .unwrap()
            .is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn ambiguous_sender_scope_ors_senders_together() {
        let h = synced();
        let d = decision(&[], None, None, false);
        let scoped = ContactScopes {
            senders: vec!["a@example.test".to_string(), "b@example.test".to_string()],
            recipients: Vec::new(),
        };
        // A multi-address scope rides the FTS path, so ordering is
        // bm25's — assert membership, not rank.
        let hits = search_decision(&h.conn, &d, &scoped, NOW, 10, None)
            .unwrap()
            .hits;
        let mut found = ids(&hits).to_vec();
        found.sort_unstable();
        assert_eq!(found, vec!["1002", "1003"]);

        let c = counts(&h.conn, &d, &scoped, NOW).unwrap();
        assert_eq!((c.total, c.unread), (2, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Free terms composed with a multi-value sender group: the
    /// query must parse and each value must reach its own door — one
    /// an address, one a display name — returning both senders'
    /// messages.
    #[test]
    fn multi_value_sender_scope_with_terms_returns_both_senders() {
        let h = synced();
        insert_org_message(&h);
        let mirror_id = |mid: i64| {
            h.conn
                .query_row(
                    "SELECT mail_rowid FROM messages WHERE message_id = ?1",
                    [mid],
                    |r| r.get(0),
                )
                .unwrap()
        };
        set_body(&h, mirror_id(1002), "invoice attached");
        set_body(&h, mirror_id(3001), "invoice attached");
        let d = decision(&["invoice"], None, None, false);
        let scoped = ContactScopes {
            senders: vec![
                "a@example.test".to_string(),
                "Northlight Studio".to_string(),
            ],
            recipients: Vec::new(),
        };
        let hits = search_decision(&h.conn, &d, &scoped, NOW, 10, None)
            .unwrap()
            .hits;
        let mut found = ids(&hits).to_vec();
        found.sort_unstable();
        assert_eq!(found, vec!["1002", "3001"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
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

    // ---- hybrid fusion ----

    /// A mirror message outside the fixture, dated explicitly —
    /// vector-arm tests control both sender scope and recency. The
    /// follow-up UPDATE rides the au trigger so the row is fully
    /// indexed for the scope phrases the vector arm re-applies.
    fn insert_message(
        h: &Harness,
        message_id: i64,
        sender: &str,
        subject: &str,
        body: &str,
        date_sent: i64,
        date_received: i64,
    ) {
        h.conn
            .execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, subject, body_text, body_state,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES (1, ?1, ?2, ?3, ?4, 'ready', ?5, ?6, 0, 0, 0)",
                rusqlite::params![message_id, sender, subject, body, date_sent, date_received],
            )
            .unwrap();
    }

    /// Pin `passage` near `query` in the fake's vector space and land
    /// the passage's vector for the message; the caller embeds the
    /// query itself.
    fn seed_embedding(
        fake: &mut FakeEmbedder,
        h: &Harness,
        message_id: i64,
        passage: &str,
        query: &str,
    ) {
        fake.make_similar(passage, query);
        let vector = fake.embed_passages(&[passage]).unwrap().remove(0);
        upsert_embeddings_for_message(&h.conn, message_id, 0, fake.model_hash(), 1, 1, &[vector])
            .unwrap();
    }

    /// A message whose words never match the keyword arm still enters
    /// the catch when its vector lands near the query — with the
    /// recent-path placeholders: no FTS snippet, rank 0.0, real body
    /// excerpt.
    #[test]
    fn vector_only_match_enters_the_catch_on_a_keyword_miss() {
        let h = synced();
        insert_message(
            &h,
            2100,
            "walker@example.test",
            "walk notes",
            "gentle breezes over the moor",
            1_740_003_000,
            1_740_003_000,
        );
        let mut fake = FakeEmbedder::new();
        seed_embedding(
            &mut fake,
            &h,
            2100,
            "gentle breezes over the moor",
            "zephyr",
        );
        let query_vector = fake.embed_query("zephyr").unwrap();

        let d = decision(&["zephyr"], None, None, false);
        let keyword = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, None).unwrap();
        assert!(
            keyword.hits.is_empty(),
            "keyword-only is an honest no-match"
        );

        let fused = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector))
            .unwrap()
            .hits;
        assert_eq!(ids(&fused), vec!["2100"]);
        assert_eq!(fused[0].snippet, "");
        assert_eq!(fused[0].rank, 0.0);
        assert_eq!(
            fused[0].body_excerpt.as_deref(),
            Some("gentle breezes over the moor")
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The blend changes which messages are found, never the display
    /// order: fused candidates render newest-first, and keyword-matched
    /// rows keep their exact bm25 rank and snippet.
    #[test]
    fn fused_display_stays_newest_first_and_keeps_keyword_rank() {
        let h = synced();
        insert_message(
            &h,
            2050,
            "fog@example.test",
            "harbor notes",
            "sea fog rolling in",
            1_740_002_000,
            1_740_002_000,
        );
        insert_message(
            &h,
            2100,
            "walker@example.test",
            "walk notes",
            "gentle breezes over the moor",
            1_740_003_000,
            1_740_003_000,
        );
        let mut fake = FakeEmbedder::new();
        seed_embedding(&mut fake, &h, 2050, "sea fog rolling in", "quarterly");
        seed_embedding(
            &mut fake,
            &h,
            2100,
            "gentle breezes over the moor",
            "quarterly",
        );
        let query_vector = fake.embed_query("quarterly").unwrap();

        let d = decision(&["quarterly"], None, None, false);
        let keyword = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, None)
            .unwrap()
            .hits;
        assert_eq!(ids(&keyword), vec!["1003", "1001"]);

        let fused = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector))
            .unwrap()
            .hits;
        assert_eq!(ids(&fused), vec!["2100", "2050", "1003", "1001"]);

        fn row_of<'a>(hits: &'a [SearchHit], mid: &str) -> &'a SearchHit {
            hits.iter().find(|hit| hit.message_id == mid).unwrap()
        }
        for mid in ["1003", "1001"] {
            assert_eq!(row_of(&fused, mid).rank, row_of(&keyword, mid).rank);
            assert_eq!(row_of(&fused, mid).snippet, row_of(&keyword, mid).snippet);
        }
        for mid in ["2100", "2050"] {
            assert_eq!(row_of(&fused, mid).rank, 0.0);
            assert_eq!(row_of(&fused, mid).snippet, "");
        }
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Scope discipline: the vector arm applies the same sender scope
    /// as the keyword arm — an out-of-scope vector hit is excluded, an
    /// in-scope one surfaces, and a scope matching nothing stays the
    /// honest empty result.
    #[test]
    fn scoped_search_excludes_out_of_scope_vector_hits() {
        let h = synced();
        insert_message(
            &h,
            2100,
            "outsider@example.test",
            "moor walk",
            "gentle breezes over the moor",
            1_740_003_000,
            1_740_003_000,
        );
        insert_message(
            &h,
            2101,
            "a@example.test",
            "harbor walk",
            "sea fog rolling in",
            1_740_003_100,
            1_740_003_100,
        );
        let mut fake = FakeEmbedder::new();
        seed_embedding(
            &mut fake,
            &h,
            2100,
            "gentle breezes over the moor",
            "zephyr",
        );
        seed_embedding(&mut fake, &h, 2101, "sea fog rolling in", "zephyr");
        let query_vector = fake.embed_query("zephyr").unwrap();

        let d = decision(&["zephyr"], Some("a@example.test"), None, false);
        let hits = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector))
            .unwrap()
            .hits;
        assert_eq!(ids(&hits), vec!["2101"]);

        let d = decision(&["zephyr"], Some("nobody@example.test"), None, false);
        let out = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector)).unwrap();
        assert!(out.hits.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The decision filters bind the vector arm too: a date window that
    /// excludes the only vector match yields the honest empty result.
    #[test]
    fn date_window_filters_the_vector_arm_too() {
        let h = synced();
        insert_message(
            &h,
            2100,
            "walker@example.test",
            "walk notes",
            "gentle breezes over the moor",
            1_740_000_400,
            1_740_000_400,
        );
        let mut fake = FakeEmbedder::new();
        seed_embedding(
            &mut fake,
            &h,
            2100,
            "gentle breezes over the moor",
            "zephyr",
        );
        let query_vector = fake.embed_query("zephyr").unwrap();

        // NOW - 86_400 = 1_740_000_500: 2100's 1_740_000_400 misses it.
        let d = decision(&["zephyr"], None, Some(1), false);
        let out = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector)).unwrap();
        assert!(out.hits.is_empty());

        let d = decision(&["zephyr"], None, None, false);
        let hits = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&query_vector))
            .unwrap()
            .hits;
        assert_eq!(ids(&hits), vec!["2100"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A query matching nothing in either channel keeps the honest
    /// no-match path — embeddings exist, but none near this query.
    #[test]
    fn query_matching_nothing_in_either_channel_stays_empty() {
        let h = synced();
        insert_message(
            &h,
            2100,
            "walker@example.test",
            "walk notes",
            "gentle breezes over the moor",
            1_740_003_000,
            1_740_003_000,
        );
        let mut fake = FakeEmbedder::new();
        seed_embedding(
            &mut fake,
            &h,
            2100,
            "gentle breezes over the moor",
            "zephyr",
        );
        let unrelated = fake.embed_query("unrelated").unwrap();

        let d = decision(&["unrelated"], None, None, false);
        let out = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&unrelated)).unwrap();
        assert_eq!(out.total_matched, 0);
        assert!(out.hits.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// An empty embeddings table (or any vector failure) degrades to
    /// the keyword path exactly: same rows, ranks, and snippets.
    #[test]
    fn vector_arm_with_no_embeddings_matches_fts_only_exactly() {
        let h = synced();
        let d = decision(&["quarterly"], None, None, false);
        let keyword = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, None).unwrap();

        let vector = vec![0.1; crate::store::schema::EMBEDDING_DIMS];
        let fused = search_decision(&h.conn, &d, &scopes(&d), NOW, 10, Some(&vector)).unwrap();
        assert_eq!(ids(&fused.hits), ids(&keyword.hits));
        for (fused_hit, keyword_hit) in fused.hits.iter().zip(keyword.hits.iter()) {
            assert_eq!(fused_hit.rank, keyword_hit.rank);
            assert_eq!(fused_hit.snippet, keyword_hit.snippet);
        }
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }
}
