//! bm25-ranked FTS search over the mirrored messages. The same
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
    /// The sender's display name as the mirror stored it (the address
    /// book comment). Precedence for what to SHOW is the ask layer's:
    /// directory facts first, this column second, the bare address
    /// last.
    pub sender_display: Option<String>,
}

/// Shared core of both FTS consumers — store search and the ask
/// executor: the hit columns, the mirror join, and the MATCH term.
/// Column weights live in the table's persistent rank config (subject
/// 10, sender/sender_name/recipients 6, summary 3, body 1), so the
/// rank value is the `messages_fts.rank` hidden column; snippet(-1)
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
    use crate::ingest::fixture;
    use crate::store::schema;
    use crate::store::test_support::sync_with;
    use crate::store::testutil::scratch;

    struct Harness {
        dir: std::path::PathBuf,
        conn: Connection,
        fix: fixture::Fixture,
    }

    fn synced() -> Harness {
        let dir = scratch("search");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        Harness { dir, conn, fix }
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
    fn subject_match_outranks_summary_match_and_deleted_is_excluded() {
        let h = synced();
        let hits = search(&h.conn, "quarterly", 50).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].message_id, "1003");
        assert_eq!(hits[1].message_id, "1001");
        assert!(hits[0].rank < hits[1].rank);
        assert!(!hits[1].snippet.is_empty());
        assert!(hits[1].snippet.to_lowercase().contains("quarterly"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn limit_truncates_results() {
        let h = synced();
        assert_eq!(search(&h.conn, "quarterly", 1).unwrap().len(), 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn duplicate_message_ids_collapse_to_one_hit() {
        let h = synced();
        insert_mail_duplicate(&h);
        let hits = search(&h.conn, "quarterly", 50).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits.iter().filter(|hit| hit.message_id == "1003").count(),
            1
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn sender_only_match_snippets_the_matched_column() {
        let h = synced();
        let hits = search(&h.conn, "example", 50).unwrap();
        let mut ids: Vec<&str> = hits.iter().map(|hit| hit.message_id.as_str()).collect();
        ids.sort_unstable();
        // Rows 2 and 3 carry @example.test senders, row 1 an
        // @example.test recipient; row 4 does both but is soft-deleted.
        assert_eq!(ids, vec!["1001", "1002", "1003"]);
        // snippet(-1) auto-selects the best-matching column, so a
        // sender- or recipient-only hit still yields usable text.
        assert!(hits
            .iter()
            .all(|hit| hit.snippet.to_lowercase().contains("example")));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Any UPDATE on messages fires the au trigger, reindexing the row
    /// into FTS — the direct-set body stands in for a backfill write.
    fn set_body(h: &Harness, mail_rowid: i64, body: &str) {
        h.conn
            .execute(
                "UPDATE messages SET body_text = ?1, body_state = 'ready'
                 WHERE mail_rowid = ?2",
                params![body, mail_rowid],
            )
            .unwrap();
    }

    #[test]
    fn body_only_term_matches_and_snippets_body_text() {
        let h = synced();
        set_body(&h, 2, "the xenonflax quokka digest landed today");
        let hits = search(&h.conn, "xenonflax", 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "1002");
        let snippet = hits[0].snippet.to_lowercase();
        assert!(snippet.contains("xenonflax"));
        // "quokka" exists only in the body — the snippet's text
        // provably comes from body_text, not subject or summary.
        assert!(snippet.contains("quokka"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn subject_hit_outranks_body_only_hit() {
        let h = synced();
        set_body(&h, 2, "a quarterly note buried in the body only");
        let hits = search(&h.conn, "quarterly", 50).unwrap();
        // The persistent rank config weights subject (10) above
        // summary (3) above body (1), so 1003 and 1001 keep beating
        // the body-only hit.
        let ids: Vec<&str> = hits.iter().map(|hit| hit.message_id.as_str()).collect();
        assert_eq!(ids, vec!["1003", "1001", "1002"]);
        assert!(hits[0].rank < hits[2].rank);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn empty_query_returns_no_hits() {
        let h = synced();
        assert!(search(&h.conn, "   ", 50).unwrap().is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The main search box queries all columns, so a sender known only
    /// by display name surfaces through sender_name.
    #[test]
    fn unscoped_search_finds_sender_display_name() {
        let h = synced();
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
                "INSERT INTO addresses (address, comment)
                 VALUES ('info@northlightstudio.example', 'Northlight Studio')",
                [],
            )
            .unwrap();
        let sender: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = 'info@northlightstudio.example'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, sender, subject, summary,
                    date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                 VALUES (3001, 3001, ?1, ?2, NULL, 1740001200, 1740001300, 1, 0, 0, 0, 0, 512)",
                params![sender, subject],
            )
            .unwrap();
        drop(writer);
        sync_with(&h.conn, &h.fix.db, 100, 100).unwrap();

        let hits = search(&h.conn, "Northlight", 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "3001");
        assert!(hits[0].snippet.contains("Northlight"));
        assert_eq!(hits[0].sender_display.as_deref(), Some("Northlight Studio"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn broken_match_syntax_falls_back_to_safe_query() {
        let h = synced();
        let hits = search(&h.conn, "re:(hello", 50).unwrap();
        assert!(hits.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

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

    #[test]
    fn search_hit_json_keeps_ids_as_strings() {
        let h = synced();
        let hits = search(&h.conn, "quarterly", 50).unwrap();
        let value = serde_json::to_value(&hits[0]).unwrap();
        assert!(value["messageId"].is_string());
        assert!(value["mailRowid"].is_string());
        assert!(value["rank"].is_number());
        assert!(value["snippet"].is_string());
        assert!(value.get("dateReceived").is_some());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }
}
