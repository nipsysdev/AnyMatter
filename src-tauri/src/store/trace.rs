use rusqlite::{params, Connection};

/// One stored ask trace, mirroring the ask_traces columns. JSON payloads are
/// pre-serialized text — the shapes live with the record type in the ask stage.
pub(crate) struct AskTraceRow {
    pub(crate) request_id: i64,
    pub(crate) created_at_unix_ms: i64,
    pub(crate) question: String,
    pub(crate) lang: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) outcome: Option<String>,
    pub(crate) router_json: String,
    pub(crate) candidates_json: String,
    pub(crate) empty_lanes_json: String,
    pub(crate) facts_json: String,
    pub(crate) dropped_rows: i64,
}

/// Keyed on request_id: a retried id replaces its earlier row instead of doubling.
pub(crate) fn insert_ask_trace(conn: &Connection, row: &AskTraceRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO ask_traces (
            request_id, created_at_unix_ms, question, lang, tool, outcome,
            router_json, candidates_json, empty_lanes_json, facts_json, dropped_rows
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            row.request_id,
            row.created_at_unix_ms,
            row.question,
            row.lang,
            row.tool,
            row.outcome,
            row.router_json,
            row.candidates_json,
            row.empty_lanes_json,
            row.facts_json,
            row.dropped_rows,
        ],
    )?;
    Ok(())
}
