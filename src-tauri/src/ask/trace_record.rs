use crate::ask::answer_shapes::outcome_label;
use crate::ask::facts::FactsLookup;
use crate::ask::form::AnswerForm;
use crate::ask::router_call::RouterTrace;
use crate::store::trace::AskTraceRow;

/// Lane diagnostics for one executed search: both arms' scored candidates and the fused list,
/// serialized into the candidates_json column. Entry field names are the recorded contract —
/// later surfaces read them back; `rank` is each arm's own 0-based position as the code feeds it.
#[derive(Default)]
pub(crate) struct LaneDiagnostics {
    pub(crate) fts: Vec<serde_json::Value>,
    pub(crate) knn: Vec<serde_json::Value>,
    pub(crate) reranker: Vec<serde_json::Value>,
    pub(crate) vector_degraded: bool,
}

/// One ask's full retrieval chain, assembled after the answer is decided and written to the
/// store as derived data. Nothing here changes ranking; the record only observes it.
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
                "newer_rejected": lookup.newer_rejected,
            }),
            None => serde_json::json!({"considered": [], "newer_rejected": false}),
        };
        let empty_lanes = serde_json::json!({
            "fts_empty": self.lanes.fts.is_empty(),
            "knn_empty": self.lanes.knn.is_empty(),
            "vector_degraded": self.lanes.vector_degraded,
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
