//! bm25-ranked FTS search over the mirrored messages. The same
//! message can sit in several mailboxes, so hits are deduped by
//! message id keeping the best (lowest) rank. Ids serialize as JSON
//! strings — message ids are 63-bit and lose precision as JS numbers.

use rusqlite::{params, Connection};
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
}

/// Column weights follow the vtable order (subject, summary, sender,
/// recipients): a subject match outranks a sender or recipient match,
/// which outranks a summary match. The fetch window is fixed; `limit`
/// only truncates further.
const SEARCH_SQL: &str = "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.recipients, m.date_received,
                COALESCE(mb.kind = 'sent', 0),
                snippet(messages_fts, 1, '', '', '…', 16),
                bm25(messages_fts, 10.0, 3.0, 6.0, 6.0) AS rank
         FROM messages_fts JOIN messages m ON m.mail_rowid = messages_fts.rowid
         LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
         WHERE messages_fts MATCH ?1 AND m.deleted = 0
         ORDER BY rank
         LIMIT 200";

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

fn query_hits(conn: &Connection, query: &str) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut stmt = conn.prepare(SEARCH_SQL)?;
    let rows = stmt.query_map(params![query], |row| {
        Ok(SearchHit {
            mail_rowid: row.get::<_, i64>(0)?.to_string(),
            message_id: row.get::<_, i64>(1)?.to_string(),
            subject: row.get(2)?,
            sender: row.get(3)?,
            summary: row.get(4)?,
            recipients: row.get(5)?,
            date_received: row.get(6)?,
            sent: row.get(7)?,
            // NULL when the snippet column (summary) is NULL — the row
            // may have matched through subject or sender instead.
            snippet: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
            rank: row.get(9)?,
        })
    })?;
    rows.collect()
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
    use crate::store::sync::sync_with;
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
    fn sender_only_match_returns_expected_hits_and_null_summary_snippet() {
        let h = synced();
        let hits = search(&h.conn, "example", 50).unwrap();
        let mut ids: Vec<&str> = hits.iter().map(|hit| hit.message_id.as_str()).collect();
        ids.sort_unstable();
        // Rows 2 and 3 carry @example.test senders, row 1 an
        // @example.test recipient; row 4 does both but is soft-deleted.
        assert_eq!(ids, vec!["1001", "1002", "1003"]);
        // The snippet column is summary: a NULL summary degrades to "".
        assert!(hits.iter().any(|hit| hit.snippet.is_empty()));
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
