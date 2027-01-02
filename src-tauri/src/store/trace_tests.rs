use rusqlite::params;

use super::{insert_ask_trace, read_ask_trace, recent_ask_traces, AskTraceRow};
use crate::store::testutil::crafted;

fn row(request_id: i64, created_at_unix_ms: i64, question: &str) -> AskTraceRow {
    AskTraceRow {
        request_id,
        created_at_unix_ms,
        question: question.to_string(),
        lang: Some("en".to_string()),
        tool: Some("search_mail".to_string()),
        outcome: Some("answered".to_string()),
        router_json: r#"{"action":"search_mail","terms":["alpha"]}"#.to_string(),
        candidates_json: r#"{"retriever":{"fts":[{"message_id":"1","rank":0,"snippet":"s"}],"knn":[]},"reranker":[]}"#.to_string(),
        empty_lanes_json: r#"{"fts_empty":false,"knn_empty":true,"vector_degraded":false,"conversation_thread":false}"#.to_string(),
        facts_json: r#"{"considered":[],"newer_rejected_fact":null}"#.to_string(),
        dropped_rows: 2,
    }
}

#[test]
fn read_returns_scalars_and_parsed_json() {
    let (store, dir) = crafted("trace-read");
    let trace_row = row(7, 1_000, "who owes me money");
    store
        .with_conn(|conn| insert_ask_trace(conn, &trace_row))
        .unwrap()
        .unwrap();

    let trace = store
        .with_conn(|conn| read_ask_trace(conn, 7))
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(trace.request_id, 7);
    assert_eq!(trace.created_at_unix_ms, 1_000);
    assert_eq!(trace.question, "who owes me money");
    assert_eq!(trace.lang.as_deref(), Some("en"));
    assert_eq!(trace.tool.as_deref(), Some("search_mail"));
    assert_eq!(trace.outcome.as_deref(), Some("answered"));
    assert_eq!(trace.dropped_rows, 2);
    assert_eq!(trace.router["action"], "search_mail");
    assert_eq!(trace.router["terms"][0], "alpha");
    assert_eq!(trace.candidates["retriever"]["fts"][0]["message_id"], "1");
    assert!(trace.candidates["retriever"]["knn"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(trace.empty_lanes["knn_empty"], true);
    assert_eq!(trace.facts["newer_rejected_fact"], serde_json::Value::Null);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_id_reads_none() {
    let (store, dir) = crafted("trace-read-miss");
    let trace = store
        .with_conn(|conn| read_ask_trace(conn, 999))
        .unwrap()
        .unwrap();
    assert!(trace.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn summaries_order_created_desc_then_request_id_desc() {
    let (store, dir) = crafted("trace-recent");
    for (request_id, created_at_unix_ms) in [(1, 100), (3, 200), (2, 200)] {
        let trace_row = row(request_id, created_at_unix_ms, "q");
        store
            .with_conn(|conn| insert_ask_trace(conn, &trace_row))
            .unwrap()
            .unwrap();
    }

    let summaries = store
        .with_conn(|conn| recent_ask_traces(conn, 10))
        .unwrap()
        .unwrap();

    let order: Vec<i64> = summaries.iter().map(|summary| summary.request_id).collect();
    assert_eq!(order, vec![3, 2, 1]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn summaries_respect_the_limit() {
    let (store, dir) = crafted("trace-limit");
    for request_id in 1..=3 {
        let trace_row = row(request_id, request_id, "q");
        store
            .with_conn(|conn| insert_ask_trace(conn, &trace_row))
            .unwrap()
            .unwrap();
    }

    let summaries = store
        .with_conn(|conn| recent_ask_traces(conn, 2))
        .unwrap()
        .unwrap();

    assert_eq!(summaries.len(), 2);
    let order: Vec<i64> = summaries.iter().map(|summary| summary.request_id).collect();
    assert_eq!(order, vec![3, 2]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn corrupt_json_column_fails_the_whole_row() {
    let (store, dir) = crafted("trace-corrupt");
    store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO ask_traces (
                    request_id, created_at_unix_ms, question,
                    router_json, candidates_json, empty_lanes_json, facts_json, dropped_rows
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![9, 100, "q", "{}", "not json", "{}", "{}", 0],
            )
        })
        .unwrap()
        .unwrap();

    assert!(matches!(
        store.with_conn(|conn| read_ask_trace(conn, 9)),
        Some(Err(rusqlite::Error::FromSqlConversionFailure(..)))
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}
