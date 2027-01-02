use crate::ask::answer_shapes::outcome_label;
use crate::ask::facts::FactsLookup;
use crate::ask::form::AnswerForm;
use crate::ask::router_call::RouterTrace;
use crate::store::trace::AskTraceRow;
use serde::Serialize;

/// Later surfaces read the serialized entry keys back.
/// Rank is each arm's own 0-based position as the arm feeds it, never a fused rank.
#[derive(Default)]
pub(crate) struct LaneDiagnostics {
    pub(crate) fts: Vec<FtsCandidate>,
    pub(crate) knn: Vec<KnnCandidate>,
    pub(crate) reranker: Vec<RerankCandidate>,
    pub(crate) vector_degraded: bool,
    pub(crate) conversation_thread: bool,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct FtsCandidate {
    pub(crate) message_id: String,
    pub(crate) rank: usize,
    pub(crate) snippet: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct KnnCandidate {
    pub(crate) message_id: String,
    pub(crate) chunk_index: i64,
    pub(crate) rank: usize,
    pub(crate) distance: f64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CandidateLane {
    Fts,
    Knn,
    Both,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct RerankCandidate {
    pub(crate) message_id: String,
    pub(crate) lane: CandidateLane,
    pub(crate) fts_rank: Option<usize>,
    pub(crate) knn_rank: Option<usize>,
    pub(crate) score: f64,
    pub(crate) above_cut: bool,
}

/// Nothing here changes ranking.
pub(crate) struct AskTraceRecord {
    request_id: u64,
    created_at_unix_ms: i64,
    question: String,
    lang: Option<String>,
    tool: Option<String>,
    outcome: Option<String>,
    router: RouterTrace,
    lanes: LaneDiagnostics,
    facts: Option<FactsLookup>,
    dropped_rows: u32,
}

impl AskTraceRecord {
    pub(crate) fn new(
        request_id: u64,
        created_at_unix_ms: i64,
        question: &str,
        router: RouterTrace,
        lanes: LaneDiagnostics,
        facts: Option<&FactsLookup>,
        form: Option<&AnswerForm>,
    ) -> Self {
        let (lang, tool, outcome, dropped_rows) = match form {
            Some(form) => (
                serde_json::to_value(form.lang)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string)),
                form.tool.clone(),
                Some(outcome_label(form.outcome).to_string()),
                form.dropped_rows,
            ),
            None => (None, None, None, 0),
        };
        Self {
            request_id,
            created_at_unix_ms,
            question: question.to_string(),
            lang,
            tool,
            outcome,
            router,
            lanes,
            facts: facts.cloned(),
            dropped_rows,
        }
    }

    pub(crate) fn to_row(&self) -> serde_json::Result<AskTraceRow> {
        let facts = match self.facts.as_ref() {
            Some(lookup) => serde_json::json!({
                "considered": lookup.found.as_ref().map(|fact| serde_json::json!({
                    "kind": fact.kind,
                    "value": fact.value,
                    "value_date": fact.value_date,
                    "source_subject": fact.source_subject,
                    "source_date_unix_s": fact.source_date_unix_s,
                    "won": true,
                }))
                .into_iter()
                .collect::<Vec<_>>(),
                "newer_rejected": lookup.newer_rejected_fact.is_some(),
                "newer_rejected_fact": lookup.newer_rejected_fact.as_ref().map(|rejected| serde_json::json!({
                    "value": rejected.value,
                    "value_date": rejected.value_date,
                    "valid_from_unix_ms": rejected.valid_from_unix_ms,
                    "status": rejected.status,
                    "source": rejected.source,
                })),
            }),
            None => serde_json::json!({
                "considered": [],
                "newer_rejected": false,
                "newer_rejected_fact": null,
            }),
        };
        let empty_lanes = serde_json::json!({
            "fts_empty": self.lanes.fts.is_empty(),
            "knn_empty": self.lanes.knn.is_empty(),
            "vector_degraded": self.lanes.vector_degraded,
            "conversation_thread": self.lanes.conversation_thread,
        });
        Ok(AskTraceRow {
            request_id: self.request_id as i64,
            created_at_unix_ms: self.created_at_unix_ms,
            question: self.question.clone(),
            lang: self.lang.clone(),
            tool: self.tool.clone(),
            outcome: self.outcome.clone(),
            router_json: serde_json::to_string(&self.router)?,
            candidates_json: serde_json::to_string(&serde_json::json!({
                "retriever": {"fts": self.lanes.fts, "knn": self.lanes.knn},
                "reranker": self.lanes.reranker,
            }))?,
            empty_lanes_json: serde_json::to_string(&empty_lanes)?,
            facts_json: serde_json::to_string(&facts)?,
            dropped_rows: i64::from(self.dropped_rows),
        })
    }
}
