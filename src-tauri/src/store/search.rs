//! bm25-ranked FTS search: the same message can sit in several mailboxes, so hits are deduped by
//! message id keeping the best rank; ids serialize as JSON strings — 63-bit ids lose precision
//! as JS numbers.

use rusqlite::{params, Connection, Row};
use serde::Serialize;

use crate::store::stem::stem_normalized;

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
    /// Sent-ness comes from the folder, not from matching a configured From address.
    pub sent: bool,
    pub rank: f64,
    pub snippet: String,
    /// Head of the cleaned body — the only body text non-MATCH paths
    /// (recency/filters) can carry, since FTS snippets need a match.
    pub body_excerpt: Option<String>,
    /// The sender's display name as the store recorded it; precedence for what to SHOW is the
    /// ask layer's: directory facts first, this column second, the bare address last.
    pub sender_display: Option<String>,
}

/// Collapses an ordered hit pool to one row per message id, first occurrence wins.
pub(crate) fn dedup_keep_first(hits: impl IntoIterator<Item = SearchHit>) -> Vec<SearchHit> {
    let mut seen = std::collections::HashSet::new();
    hits.into_iter()
        .filter(|hit| seen.insert(hit.message_id.clone()))
        .collect()
}

/// The hit SELECT, table-qualified so callers append filters, ordering, and LIMIT around it.
macro_rules! fts_match_sql {
    ($table:literal) => {
        concat!(
            "SELECT m.mail_rowid, m.message_id, m.subject, m.sender, m.summary, m.recipients, \
             m.date_received, COALESCE(mb.kind = 'sent', 0), snippet(",
            $table,
            ", -1, '', '', '…', 24), ",
            $table,
            ".rank AS rank, substr(m.body_text, 1, 300), m.sender_name FROM ",
            $table,
            " JOIN messages m ON m.mail_rowid = ",
            $table,
            ".rowid LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id WHERE ",
            $table,
            " MATCH ?1 AND m.deleted = 0"
        )
    };
}

pub(crate) const FTS_MATCH_SQL: &str = fts_match_sql!("messages_fts");
/// The twin of [`FTS_MATCH_SQL`] over the stemmed French twin table.
pub(crate) const FTS_MATCH_SQL_NORMALIZED: &str = fts_match_sql!("messages_fts_normalized");

pub(crate) fn search(
    conn: &Connection,
    raw_query: &str,
    limit: u32,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    if raw_query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let raw_hits = match query_hits(conn, FTS_MATCH_SQL, "messages_fts.rank", raw_query) {
        Ok(hits) => hits,
        Err(_) => query_hits(
            conn,
            FTS_MATCH_SQL,
            "messages_fts.rank",
            &fts_safe_query(raw_query),
        )?,
    };
    let normalized_query = fts_safe_query(&stem_normalized(raw_query));
    let twin_hits = if normalized_query.is_empty() {
        Vec::new()
    } else {
        query_hits(
            conn,
            FTS_MATCH_SQL_NORMALIZED,
            "messages_fts_normalized.rank",
            &normalized_query,
        )?
    };
    Ok(dedup_keep_first(raw_hits.into_iter().chain(twin_hits))
        .into_iter()
        .take(limit as usize)
        .collect())
}

/// The fetch window is fixed; `limit` only truncates further.
fn query_hits(
    conn: &Connection,
    match_sql: &str,
    rank_column: &str,
    query: &str,
) -> Result<Vec<SearchHit>, rusqlite::Error> {
    let sql = format!("{match_sql} ORDER BY {rank_column} LIMIT 200");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![query], map_hit)?;
    rows.collect()
}

/// The ask executor's recency path selects a literal NULL snippet and 0.0 rank, so one mapper
/// serves both paths.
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

/// Every whitespace-separated term becomes a quoted phrase with internal double quotes doubled —
/// the MATCH expression cannot fail to parse.
pub(crate) fn fts_safe_query(raw: &str) -> String {
    raw.split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::normalize::normalize_search_text;
    use crate::store::testutil::crafted;

    fn insert_row(
        conn: &Connection,
        rowid: i64,
        message_id: i64,
        subject: &str,
        body: &str,
        sender_name: &str,
        french_twins: bool,
    ) {
        let twin = |text: &str| {
            if french_twins {
                stem_normalized(text)
            } else {
                normalize_search_text(text)
            }
        };
        conn.execute(
            "INSERT INTO messages
               (mail_rowid, mailbox_id, message_id, sender, subject, body_text,
                body_state, body_version, sender_name,
                subject_normalized, body_text_normalized, sender_name_normalized)
             VALUES (?1, 1, ?2, 'someone@example.test', ?3, ?4, 'ready', 1, ?5, ?6, ?7, ?8)",
            params![
                rowid,
                message_id,
                subject,
                body,
                sender_name,
                twin(subject),
                twin(body),
                twin(sender_name)
            ],
        )
        .unwrap();
    }

    fn search_hits(conn: &Connection, query: &str) -> Vec<String> {
        search(conn, query, 10)
            .unwrap()
            .into_iter()
            .map(|hit| hit.message_id)
            .collect()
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
    fn a_french_inflected_query_finds_the_mail_through_the_twin_arm() {
        let (store, dir) = crafted("search-french-inflection");
        store
            .with_conn(|conn| {
                insert_row(
                    conn,
                    1,
                    101,
                    "Facture du mois",
                    "Voici la facture du mois de mars.",
                    "Camille Four",
                    true,
                );
                let hits = search_hits(conn, "factures");
                assert_eq!(
                    hits,
                    vec!["101".to_string()],
                    "the plural query lands on the singular raw text via the stemmed twin"
                );
                let raw_arm = query_hits(
                    conn,
                    FTS_MATCH_SQL,
                    "messages_fts.rank",
                    &fts_safe_query("factures"),
                )
                .unwrap();
                assert!(
                    raw_arm.is_empty(),
                    "the raw arm alone misses, so the hit is twin-only"
                );
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_english_corpus_returns_the_raw_arm_list_with_no_twin_additions() {
        let (store, dir) = crafted("search-english-unchanged");
        store
            .with_conn(|conn| {
                insert_row(
                    conn,
                    1,
                    201,
                    "Quarterly check",
                    "The quarterly budget.",
                    "Ann One",
                    false,
                );
                insert_row(
                    conn,
                    2,
                    202,
                    "Re: Quarterly check",
                    "Reply about invoices.",
                    "Bob Two",
                    false,
                );
                for query in ["quarterly", "invoices"] {
                    let merged = search_hits(conn, query);
                    let raw_arm = query_hits(
                        conn,
                        FTS_MATCH_SQL,
                        "messages_fts.rank",
                        &fts_safe_query(query),
                    )
                    .unwrap()
                    .into_iter()
                    .map(|hit| hit.message_id)
                    .collect::<Vec<_>>();
                    assert_eq!(
                        merged, raw_arm,
                        "query {query:?}: the twin arm adds nothing to an English corpus"
                    );
                }
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn twin_only_hits_append_after_raw_hits_and_never_displace_them() {
        let (store, dir) = crafted("search-merge-order");
        store
            .with_conn(|conn| {
                insert_row(
                    conn,
                    1,
                    301,
                    "Factures du trimestre",
                    "Voici les factures du trimestre.",
                    "Camille Four",
                    true,
                );
                insert_row(
                    conn,
                    2,
                    302,
                    "Facture finale",
                    "Voici la facture finale.",
                    "Camille Four",
                    true,
                );
                insert_row(
                    conn,
                    3,
                    303,
                    "Une facture ancienne",
                    "La facture ancienne est payee.",
                    "Camille Four",
                    true,
                );
                let ids = search_hits(conn, "factures");
                assert_eq!(
                    ids.first(),
                    Some(&"301".to_string()),
                    "the raw hit keeps its slot"
                );
                let mut twin_hits = query_hits(
                    conn,
                    FTS_MATCH_SQL_NORMALIZED,
                    "messages_fts_normalized.rank",
                    &fts_safe_query(&stem_normalized("factures")),
                )
                .unwrap();
                twin_hits.retain(|hit| hit.message_id != "301");
                assert_eq!(twin_hits.len(), 2, "two twin-only hits");
                assert_ne!(twin_hits[0].rank, twin_hits[1].rank, "distinct twin ranks");
                let twin_ids: Vec<String> =
                    twin_hits.iter().map(|hit| hit.message_id.clone()).collect();
                assert_eq!(
                    &ids[1..],
                    &twin_ids[..],
                    "the appended hits follow twin rank order"
                );
                let truncated = search(conn, "factures", 1).unwrap();
                assert_eq!(truncated[0].message_id, "301", "limit truncates raw-first");
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
