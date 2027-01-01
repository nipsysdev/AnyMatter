use super::*;
use crate::ask::router::Action;

fn decision(terms: &[&str]) -> RouterDecision {
    RouterDecision {
        action: Action::Search,
        terms: terms.iter().map(|term| term.to_string()).collect(),
        ..RouterDecision::default()
    }
}

#[test]
fn the_keyword_only_path_records_its_lane_flags() {
    let (store, dir) = crate::store::testutil::crafted("ask-lanes-keyword");
    crate::store::testutil::ready_row(&store, 1, 601, "Voici la facture du mois.");
    store
        .with_conn(|conn| {
            let decision = decision(&["facture"]);
            let outcome =
                search_decision(conn, &decision, &ContactScopes::default(), 1_000, 10, None)
                    .unwrap();
            assert_eq!(outcome.hits.len(), 1);
            let lanes = take_search_lanes();
            assert_eq!(lanes.fts.len(), 1);
            assert_eq!(lanes.fts[0].message_id, "601");
            assert_eq!(lanes.fts[0].rank, 0);
            assert!(lanes.knn.is_empty());
            assert!(!lanes.vector_degraded);
            assert!(!lanes.conversation_thread);
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A wrong-dimension query vector fails the vec0 scan; the ask degrades to keyword rows.
#[test]
fn the_vector_failure_degrade_path_flags_vector_degraded() {
    let (store, dir) = crate::store::testutil::crafted("ask-lanes-degrade");
    crate::store::testutil::ready_row(&store, 1, 701, "Voici la facture du mois.");
    store
        .with_conn(|conn| {
            let decision = decision(&["facture"]);
            let outcome = search_decision(
                conn,
                &decision,
                &ContactScopes::default(),
                1_000,
                10,
                Some(&[0.5; 8]),
            )
            .unwrap();
            assert_eq!(outcome.hits.len(), 1, "keyword rows survive the degrade");
            let lanes = take_search_lanes();
            assert_eq!(lanes.fts.len(), 1);
            assert!(lanes.knn.is_empty());
            assert!(lanes.vector_degraded);
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn both_lane_hits_carry_fused_score_and_knn_distance() {
    let (store, dir) = crate::store::testutil::crafted("ask-lanes-both");
    crate::store::testutil::ready_row(&store, 1, 801, "Facture commune du mois.");
    crate::store::testutil::ready_row(&store, 2, 802, "Facture commune du trimestre.");
    let vector: Vec<f32> = vec![1.0; crate::store::schema::EMBEDDING_DIMS];
    let neighbor: Vec<f32> = vec![0.9; crate::store::schema::EMBEDDING_DIMS];
    store
        .with_conn(|conn| {
            for (message_id, vector_of) in [(801, &vector), (802, &neighbor)] {
                crate::store::vec::upsert_embeddings_for_message(
                    conn,
                    message_id,
                    0,
                    "model-hash",
                    1,
                    1,
                    std::slice::from_ref(vector_of),
                )
                .unwrap();
            }
            let decision = decision(&["facture"]);
            let outcome = search_decision(
                conn,
                &decision,
                &ContactScopes::default(),
                1_000,
                10,
                Some(&vector),
            )
            .unwrap();
            assert_eq!(outcome.hits.len(), 2);
            let lanes = take_search_lanes();
            assert_eq!(lanes.fts.len(), 2);
            let both = lanes
                .reranker
                .iter()
                .find(|candidate| candidate.message_id == "801")
                .expect("801 fused");
            assert_eq!(both.lane, CandidateLane::Both);
            assert!(both.fts_rank.is_some());
            assert_eq!(both.knn_rank, Some(0));
            assert!(both.score > 0.0);
            assert!(both.above_cut);
            let knn_801 = lanes
                .knn
                .iter()
                .find(|candidate| candidate.message_id == "801")
                .expect("801 in the knn arm");
            assert_eq!(knn_801.chunk_index, 0);
            assert!(
                knn_801.distance.abs() < 0.01,
                "the query is 801's own vector: {}",
                knn_801.distance
            );
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fts_arm_is_bounded_at_32() {
    let (store, dir) = crate::store::testutil::crafted("ask-lanes-bound");
    for i in 0..33 {
        crate::store::testutil::ready_row(
            &store,
            i + 1,
            900 + i,
            "La facture du mois est arrivée.",
        );
    }
    store
        .with_conn(|conn| {
            let decision = decision(&["facture"]);
            let outcome =
                search_decision(conn, &decision, &ContactScopes::default(), 1_000, 8, None)
                    .unwrap();
            // hybrid::FTS_POOL is the per-arm bound: 33 matches, 32 fetched.
            assert_eq!(outcome.total_matched, 32);
            assert_eq!(outcome.hits.len(), 8);
            assert_eq!(take_search_lanes().fts.len(), 32);
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Disjoint fts and knn candidate sets fuse past CATCH_SIZE: the unbounded fuse's first
/// CATCH_SIZE entries are the bounded fuse's output.
#[test]
fn the_unbounded_fuse_prefix_equals_the_bounded_fuse() {
    let fts: Vec<i64> = (0..20).collect();
    let knn: Vec<KnnHit> = (20..40)
        .map(|message_id| KnnHit {
            message_id,
            chunk_index: 0,
            distance: 0.1,
        })
        .collect();
    let unbounded = hybrid::fuse(&fts, &knn, UNBOUNDED_CATCH);
    let bounded = hybrid::fuse(&fts, &knn, hybrid::CATCH_SIZE);
    assert_eq!(unbounded.len(), 40);
    assert_eq!(bounded.len(), hybrid::CATCH_SIZE);
    let fields = |candidates: &[FusedCandidate]| {
        candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.message_id,
                    candidate.fts_rank,
                    candidate.knn_rank,
                    candidate.score,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(fields(&unbounded[..bounded.len()]), fields(&bounded));
}

#[test]
fn the_record_serializes_the_fixed_column_shapes() {
    use crate::ask::facts::{FactsLookup, Grain, ResolvedFact};
    use crate::ask::router_call::{unrouted_trace, ROUTE_UNDECIDED};
    use crate::ask::trace_record::{AskTraceRecord, CandidateLane, LaneDiagnostics};
    use crate::ask::{bare_form, outcome_label};

    let form = bare_form(
        crate::ask::form::Outcome::Answered,
        crate::ask::form::Lang::Fr,
    );
    let lookup = FactsLookup {
        found: Some(ResolvedFact {
            kind: "deadline".to_string(),
            value_date: Some("2026-03-06".to_string()),
            value_number: None,
            value: "March 6".to_string(),
            source_subject: Some("Facture".to_string()),
            source_date_unix_s: Some(700),
        }),
        grain: Grain::Person,
        newer_rejected: true,
    };
    let lanes = LaneDiagnostics {
        fts: vec![FtsCandidate {
            message_id: "1".to_string(),
            rank: 0,
            snippet: "s".to_string(),
        }],
        knn: vec![KnnCandidate {
            message_id: "1".to_string(),
            chunk_index: 0,
            rank: 0,
            distance: 0.1,
        }],
        reranker: vec![RerankCandidate {
            message_id: "1".to_string(),
            lane: CandidateLane::Both,
            fts_rank: Some(0),
            knn_rank: Some(0),
            score: 0.03,
            above_cut: true,
        }],
        vector_degraded: false,
        conversation_thread: false,
    };
    let record = AskTraceRecord::new(
        5,
        1_000,
        "why?",
        unrouted_trace("undecided", ROUTE_UNDECIDED),
        lanes,
        Some(&lookup),
        Some(&form),
    );
    let row = record.to_row().unwrap();
    assert_eq!(row.lang.as_deref(), Some("fr"));
    assert_eq!(row.outcome.as_deref(), Some(outcome_label(form.outcome)));
    let candidates: serde_json::Value = serde_json::from_str(&row.candidates_json).unwrap();
    assert_eq!(
        candidates["retriever"]["fts"][0],
        serde_json::json!({"message_id": "1", "rank": 0, "snippet": "s"})
    );
    assert_eq!(
        candidates["retriever"]["knn"][0],
        serde_json::json!({
            "message_id": "1", "chunk_index": 0, "rank": 0, "distance": 0.1
        })
    );
    assert_eq!(
        candidates["reranker"][0],
        serde_json::json!({
            "message_id": "1", "lane": "both", "fts_rank": 0, "knn_rank": 0,
            "score": 0.03, "above_cut": true
        })
    );
    let empty: serde_json::Value = serde_json::from_str(&row.empty_lanes_json).unwrap();
    assert_eq!(
        empty,
        serde_json::json!({
            "fts_empty": false, "knn_empty": false,
            "vector_degraded": false, "conversation_thread": false
        })
    );
    let facts: serde_json::Value = serde_json::from_str(&row.facts_json).unwrap();
    assert_eq!(
        facts["considered"][0],
        serde_json::json!({
            "kind": "deadline", "value": "March 6", "value_date": "2026-03-06",
            "source_subject": "Facture", "source_date_unix_s": 700, "won": true
        })
    );
    assert_eq!(facts["newer_rejected"], serde_json::json!(true));
    let router: serde_json::Value = serde_json::from_str(&row.router_json).unwrap();
    assert_eq!(router["provenance"], serde_json::json!("undecided"));
    assert_eq!(row.dropped_rows, 0);

    let empty_record = AskTraceRecord::new(
        6,
        1_000,
        "why?",
        unrouted_trace("unavailable", ROUTE_UNDECIDED),
        LaneDiagnostics::default(),
        None,
        None,
    );
    let row = empty_record.to_row().unwrap();
    let candidates: serde_json::Value = serde_json::from_str(&row.candidates_json).unwrap();
    assert_eq!(
        candidates,
        serde_json::json!({"retriever": {"fts": [], "knn": []}, "reranker": []})
    );
    let empty: serde_json::Value = serde_json::from_str(&row.empty_lanes_json).unwrap();
    assert_eq!(
        empty,
        serde_json::json!({
            "fts_empty": true, "knn_empty": true,
            "vector_degraded": false, "conversation_thread": false
        })
    );
    let facts: serde_json::Value = serde_json::from_str(&row.facts_json).unwrap();
    assert_eq!(
        facts,
        serde_json::json!({"considered": [], "newer_rejected": false})
    );
    assert_eq!((row.lang, row.tool, row.outcome), (None, None, None));
}
