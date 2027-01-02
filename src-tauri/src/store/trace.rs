use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

/// The JSON payloads are pre-serialized shapes from the ask stage.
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

/// A colliding request_id fails the insert and the older row stays.
pub(crate) fn insert_ask_trace(conn: &Connection, row: &AskTraceRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO ask_traces (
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

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AskTraceRead {
    pub(crate) request_id: i64,
    pub(crate) created_at_unix_ms: i64,
    pub(crate) question: String,
    pub(crate) lang: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) outcome: Option<String>,
    pub(crate) dropped_rows: i64,
    pub(crate) router: Value,
    pub(crate) candidates: Value,
    pub(crate) empty_lanes: Value,
    pub(crate) facts: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AskTraceSummary {
    pub(crate) request_id: i64,
    pub(crate) created_at_unix_ms: i64,
    pub(crate) question: String,
    pub(crate) lang: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) outcome: Option<String>,
}

// A corrupt JSON column fails the whole row.
// The panel must never read a half-trace.
fn parsed_json_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Value> {
    let raw: String = row.get(index)?;
    serde_json::from_str(&raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

pub(crate) fn read_ask_trace(
    conn: &Connection,
    request_id: i64,
) -> rusqlite::Result<Option<AskTraceRead>> {
    conn.query_row(
        "SELECT request_id, created_at_unix_ms, question, lang, tool, outcome,
                router_json, candidates_json, empty_lanes_json, facts_json, dropped_rows
         FROM ask_traces WHERE request_id = ?1",
        [request_id],
        |row| {
            Ok(AskTraceRead {
                request_id: row.get(0)?,
                created_at_unix_ms: row.get(1)?,
                question: row.get(2)?,
                lang: row.get(3)?,
                tool: row.get(4)?,
                outcome: row.get(5)?,
                router: parsed_json_column(row, 6)?,
                candidates: parsed_json_column(row, 7)?,
                empty_lanes: parsed_json_column(row, 8)?,
                facts: parsed_json_column(row, 9)?,
                dropped_rows: row.get(10)?,
            })
        },
    )
    .optional()
}

pub(crate) fn recent_ask_traces(
    conn: &Connection,
    limit: i64,
) -> rusqlite::Result<Vec<AskTraceSummary>> {
    let mut stmt = conn.prepare(
        "SELECT request_id, created_at_unix_ms, question, lang, tool, outcome
         FROM ask_traces
         ORDER BY created_at_unix_ms DESC, request_id DESC
         LIMIT ?1",
    )?;
    let summaries = stmt.query_map([limit], |row| {
        Ok(AskTraceSummary {
            request_id: row.get(0)?,
            created_at_unix_ms: row.get(1)?,
            question: row.get(2)?,
            lang: row.get(3)?,
            tool: row.get(4)?,
            outcome: row.get(5)?,
        })
    })?;
    summaries.collect()
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
