//! Executor stage of ask: runs a router decision against the mirrored
//! store as narrow, parameterized queries — the model fills parameters
//! of SQL we wrote; it never composes queries itself. Plain functions
//! on `&Connection` with caller-supplied time (ledger contract).
//! Nothing logs: queries and rows are message-derived data.

use rusqlite::{params_from_iter, types::Value, Connection, Row};

use crate::ask::router::RouterDecision;
use crate::store::search::SearchHit;

pub(crate) struct CountsSummary {
    pub(crate) total: i64,
    pub(crate) unread: i64,
}

/// Fetch window shared by both search paths; `limit` only truncates
/// further after dedup.
const FETCH: i64 = 32;

pub(crate) fn search_decision(
    conn: &Connection,
    decision: &RouterDecision,
    now_unix: i64,
    limit: u32,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let cutoff = since_cutoff(decision, now_unix);
    let query = match_query(decision);
    let rows = if query.is_empty() {
        recent_rows(conn, cutoff, decision.unread_only)?
    } else {
        fts_rows(conn, &query, cutoff, decision.unread_only)?
    };
    Ok(dedup_take(rows, limit))
}

pub(crate) fn counts(
    conn: &Connection,
    decision: &RouterDecision,
    now_unix: i64,
) -> Result<CountsSummary, rusqlite::Error> {
    let cutoff = since_cutoff(decision, now_unix);
    let mut sql = String::from(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN read = 0 THEN 1 ELSE 0 END), 0)
         FROM messages WHERE deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    if let Some(sender) = &decision.sender {
        sql.push_str(" AND sender LIKE ? ESCAPE '\\'");
        values.push(Value::Text(like_pattern(sender)));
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

/// Terms and sender become one implicit-AND MATCH expression: each is
/// quoted as a phrase with internal quotes doubled, so router output
/// can never inject FTS syntax.
fn match_query(decision: &RouterDecision) -> String {
    decision
        .terms
        .iter()
        .chain(decision.sender.iter())
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn since_cutoff(decision: &RouterDecision, now_unix: i64) -> Option<i64> {
    decision
        .since_days
        .map(|days| now_unix - i64::from(days) * 86_400)
}

/// Substring sender match; LIKE wildcards in the sender are escaped.
fn like_pattern(sender: &str) -> String {
    format!(
        "%{}%",
        sender
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

fn fts_rows(
    conn: &Connection,
    query: &str,
    cutoff: Option<i64>,
    unread_only: bool,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut sql = String::from(
        "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.date_received,
                snippet(messages_fts, 1, '', '', '…', 16),
                bm25(messages_fts, 10.0, 3.0, 6.0) AS rank
         FROM messages_fts JOIN messages m ON m.mail_rowid = messages_fts.rowid
         WHERE messages_fts MATCH ? AND m.deleted = 0",
    );
    let mut values = vec![Value::Text(query.to_string())];
    append_filters(&mut sql, &mut values, cutoff, unread_only);
    sql.push_str(&format!(" ORDER BY rank LIMIT {FETCH}"));
    query_hits(conn, &sql, values)
}

/// No terms and no sender: the decision is pure filters, so relevance
/// ordering is impossible — recency stands in. NULL/0.0 placeholders
/// keep one row mapper for both paths.
fn recent_rows(
    conn: &Connection,
    cutoff: Option<i64>,
    unread_only: bool,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut sql = String::from(
        "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary,
                m.date_received, NULL, 0.0
         FROM messages m WHERE m.deleted = 0",
    );
    let mut values: Vec<Value> = Vec::new();
    append_filters(&mut sql, &mut values, cutoff, unread_only);
    sql.push_str(&format!(" ORDER BY m.date_received DESC LIMIT {FETCH}"));
    query_hits(conn, &sql, values)
}

fn append_filters(
    sql: &mut String,
    values: &mut Vec<Value>,
    cutoff: Option<i64>,
    unread_only: bool,
) {
    if let Some(cutoff) = cutoff {
        sql.push_str(" AND m.date_received >= ?");
        values.push(Value::Integer(cutoff));
    }
    if unread_only {
        sql.push_str(" AND m.read = 0");
    }
}

fn query_hits(
    conn: &Connection,
    sql: &str,
    values: Vec<Value>,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), hit)?;
    rows.collect()
}

fn hit(row: &Row<'_>) -> rusqlite::Result<SearchHit> {
    Ok(SearchHit {
        mail_rowid: row.get::<_, i64>(0)?.to_string(),
        message_id: row.get::<_, i64>(1)?.to_string(),
        subject: row.get(2)?,
        sender: row.get(3)?,
        summary: row.get(4)?,
        date_received: row.get(5)?,
        // NULL when the snippet column (summary) is NULL — the row may
        // have matched through subject or sender instead.
        snippet: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        rank: row.get(7)?,
    })
}

fn dedup_take(rows: Vec<SearchHit>, limit: u32) -> Vec<SearchHit> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|hit| seen.insert(hit.message_id.clone()))
        .take(limit as usize)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::router::Action;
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
            since_days,
            unread_only,
        }
    }

    fn ids(hits: &[SearchHit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.message_id.as_str()).collect()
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
        let hits = search_decision(
            &h.conn,
            &decision(&["quarterly"], None, None, false),
            NOW,
            10,
        )
        .unwrap();
        assert_eq!(ids(&hits), vec!["1003", "1001"]);
        assert!(hits[0].rank < hits[1].rank);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn sender_phrase_matches_sender_column_only() {
        let h = synced();
        let hits = search_decision(
            &h.conn,
            &decision(&[], Some("b@example.test"), None, false),
            NOW,
            10,
        )
        .unwrap();
        // 1004 shares the sender but is soft-deleted.
        assert_eq!(ids(&hits), vec!["1003"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn since_days_window_narrows_results() {
        let h = synced();
        let hits = search_decision(
            &h.conn,
            &decision(&["quarterly"], None, Some(1), false),
            NOW,
            10,
        )
        .unwrap();
        // 1001 (1740000100) falls before the cutoff; 1003 (1740000500) rides the edge.
        assert_eq!(ids(&hits), vec!["1003"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn unread_only_returns_recent_unread_first() {
        let h = synced();
        let hits = search_decision(&h.conn, &decision(&[], None, None, true), NOW, 10).unwrap();
        // 1002 is read; newest-first order for the rest.
        assert_eq!(ids(&hits), vec!["1003", "1001"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn filter_only_path_returns_all_recent_first() {
        let h = synced();
        let hits = search_decision(&h.conn, &decision(&[], None, None, false), NOW, 10).unwrap();
        assert_eq!(ids(&hits), vec!["1003", "1002", "1001"]);
        assert!(hits
            .iter()
            .all(|hit| hit.rank == 0.0 && hit.snippet.is_empty()));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn limit_truncates_results() {
        let h = synced();
        let hits = search_decision(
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
        let hits = search_decision(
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
        let c = counts(&h.conn, &RouterDecision::default(), NOW).unwrap();
        assert_eq!((c.total, c.unread), (3, 2));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_sender_substring_and_exact() {
        let h = synced();
        let exact = counts(
            &h.conn,
            &decision(&[], Some("a@example.test"), None, false),
            NOW,
        )
        .unwrap();
        assert_eq!((exact.total, exact.unread), (1, 0));
        let substring = counts(&h.conn, &decision(&[], Some("example"), None, false), NOW).unwrap();
        assert_eq!((substring.total, substring.unread), (2, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn counts_with_date_window() {
        let h = synced();
        let c = counts(&h.conn, &decision(&[], None, Some(1), false), NOW).unwrap();
        assert_eq!((c.total, c.unread), (1, 1));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    }

    #[test]
    fn match_query_quotes_phrases_and_doubles_quotes() {
        let d = decision(&["say \"hi\"", "now"], Some("Sarah Smith"), None, false);
        assert_eq!(
            match_query(&d),
            "\"say \"\"hi\"\"\" \"now\" \"Sarah Smith\""
        );
        assert_eq!(match_query(&RouterDecision::default()), "");
    }
}
