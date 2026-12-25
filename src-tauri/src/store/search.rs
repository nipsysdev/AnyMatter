//! bm25-ranked FTS search over the stored messages. The same
//! message can sit in several mailboxes, so hits are deduped by
//! message id keeping the best (lowest) rank. Ids serialize as JSON
//! strings — message ids are 63-bit and lose precision as JS numbers.

use rusqlite::{params, Connection, Row};
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub message_id: String,
    pub mail_rowid: String,
    pub subject: Option<String>,
    pub sender: Option<String>,
    pub summary: Option<String>,
    pub recipients: Option<String>,
    pub date_received: Option<i64>,
    /// True when the message lives in a sent mailbox — sent-ness comes
    /// from the folder, not from matching a configured From address
    /// (accounts with aliases send from several).
    pub sent: bool,
    pub rank: f64,
    pub snippet: String,
    /// Head of the cleaned body — the only body text non-MATCH paths
    /// (recency/filters) can carry, since FTS snippets need a match.
    pub body_excerpt: Option<String>,
    /// The sender's display name as the store recorded it (the address
    /// book comment). Precedence for what to SHOW is the ask layer's:
    /// directory facts first, this column second, the bare address
    /// last.
    pub sender_display: Option<String>,
}

/// Shared core of both FTS consumers (store search, ask executor):
/// the hit columns, the join to messages, and the MATCH term. Column
/// weights live in the table's persistent rank config (subject 10,
/// sender/sender_name/recipients 6, summary 3, body 1), so the rank
/// value is the `messages_fts.rank` hidden column. snippet(-1)
/// auto-selects the best-matching column. Both stay table-qualified
/// because callers append filters, ordering, and LIMIT around the
/// join.
pub(crate) const FTS_MATCH_SQL: &str =
    "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.recipients, m.date_received,
                COALESCE(mb.kind = 'sent', 0),
                snippet(messages_fts, -1, '', '', '…', 24),
                messages_fts.rank AS rank,
                substr(m.body_text, 1, 300),
                m.sender_name
         FROM messages_fts JOIN messages m ON m.mail_rowid = messages_fts.rowid
         LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
         WHERE messages_fts MATCH ?1 AND m.deleted = 0";

pub(crate) fn search(
    conn: &Connection,
    raw_query: &str,
    limit: u32,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    if raw_query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let rows = match query_hits(conn, raw_query) {
        Ok(rows) => rows,
        Err(_) => query_hits(conn, &fts_safe_query(raw_query))?,
    };
    let mut seen = std::collections::HashSet::new();
    Ok(rows
        .into_iter()
        .filter(|hit| seen.insert(hit.message_id.clone()))
        .take(limit as usize)
        .collect())
}

/// The fetch window is fixed; `limit` only truncates further.
fn query_hits(conn: &Connection, query: &str) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let sql = format!("{FTS_MATCH_SQL} ORDER BY messages_fts.rank LIMIT 200");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![query], map_hit)?;
    rows.collect()
}

/// Maps the shared FTS column list onto a hit. The ask executor's
/// recency path selects a literal NULL snippet and 0.0 rank, so one
/// mapper serves both paths.
pub(crate) fn map_hit(row: &Row<'_>) -> rusqlite::Result<SearchHit> {
    Ok(SearchHit {
        mail_rowid: row.get::<_, i64>(0)?.to_string(),
        message_id: row.get::<_, i64>(1)?.to_string(),
        subject: row.get(2)?,
        sender: row.get(3)?,
        summary: row.get(4)?,
        recipients: row.get(5)?,
        date_received: row.get(6)?,
        sent: row.get(7)?,
        snippet: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
        rank: row.get(9)?,
        body_excerpt: row.get(10)?,
        sender_display: row.get(11)?,
    })
}

/// Rebuild a MATCH expression that cannot fail to parse: every
/// whitespace-separated term becomes a quoted phrase with internal
/// double quotes doubled.
pub(crate) fn fts_safe_query(raw: &str) -> String {
    raw.split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_safe_query_quotes_terms_and_doubles_quotes() {
        assert_eq!(fts_safe_query("hello world"), "\"hello\" \"world\"");
        assert_eq!(fts_safe_query("re:(hello"), "\"re:(hello\"");
        assert_eq!(
            fts_safe_query("say \"hi\" now"),
            "\"say\" \"\"\"hi\"\"\" \"now\""
        );
        assert_eq!(fts_safe_query("  "), "");
    }
}
