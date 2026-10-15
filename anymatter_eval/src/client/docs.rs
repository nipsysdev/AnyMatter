//! Client-side mirrors of anymatter-cli's tool result documents.
//! `#[serde(default)]` on every struct: the CLI's evolution policy is
//! additive fields at a fixed `schema_version`, so unknown or new
//! fields must decode instead of breaking the eval client.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Versions {
    pub extraction_version: u64,
    pub layer0_version: u64,
    pub bodies_derivation_version: u64,
    pub mirror_derivation_version: u64,
    /// Stamp of the typed-facts sweep; payloads from CLI builds
    /// before the field decode with 0.
    pub typed_facts: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreHealth {
    pub active: bool,
    pub messages: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelHealth {
    pub configured: bool,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub healthy: bool,
    pub warming: bool,
}

/// HealthDoc has no `ready` field: readiness is
/// `configured && !warming && healthy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HealthDoc {
    pub schema_version: u32,
    pub store: StoreHealth,
    pub model: ModelHealth,
    pub versions: Versions,
}

impl HealthDoc {
    pub fn ready(&self) -> bool {
        self.model.configured && !self.model.warming && self.model.healthy
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestDoc {
    pub schema_version: u32,
    pub messages: u64,
    pub conversations: u64,
    pub bodies_ready: u64,
    pub bodies_unavailable: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartedDoc {
    pub schema_version: u32,
    pub started: bool,
}

/// seed_sender_facts result: resolved/unknown counts plus the
/// unresolved Message-IDs (a harness mismatch to surface, not a
/// failure).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeedDoc {
    pub schema_version: u32,
    pub resolved: u64,
    pub unknown: u64,
    pub unknown_mids: Vec<String>,
}

/// Filing-stage counts; JSON from CLI builds before the stage decodes
/// with zeros. `tags_only` records gate declines — without it, stored
/// run records cannot prove how many conversations the gate turned
/// away.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineFilingDoc {
    pub filed: u64,
    pub tags_only: u64,
    pub pending: u64,
    pub failed: u64,
}

/// Embeddings-stage counts; `skipped_no_model` records a graceful
/// no-model no-op so stored records can prove whether the semantic
/// layer ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineEmbeddingsDoc {
    pub embedded: u64,
    pub skipped_no_model: bool,
    pub elapsed_ms: u64,
}

/// Progress of the current drain phase: done against the live
/// denominator, the whole-phase-average rate over active time
/// (ask-priority pause windows excluded), wall-clock elapsed
/// (pauses included), and an eta that stays null through the
/// warm-up window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineProgressDoc {
    pub done: u64,
    pub total: u64,
    pub rate_per_sec: f64,
    /// Additive: wall-clock milliseconds since the current phase
    /// began, ask-priority pause windows included — only the rate
    /// uses active time. JSON from CLI builds before the field
    /// decodes with 0.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Null until the CLI's warm-up window passes.
    pub eta_ms: Option<u64>,
}

/// The last email whose extraction completed, mirrored live onto the
/// run card and replaced each time the next email's facts land.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastEmailDoc {
    pub sender: String,
    pub subject: String,
}

/// One row of the live fact tail: the facts the pipeline has landed,
/// oldest to newest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FactTailDoc {
    pub kind: String,
    pub subject: String,
    pub predicate: String,
    pub value: String,
}

/// PipelineStatusDoc arrives FLATTENED: the pipeline state machine's
/// fields sit next to schema_version/versions. Terminal ⟺ `!running`;
/// success ⟺ `idle_done && last_error.is_none()`. `filing`,
/// `embeddings`, `phase`, `progress`, and the live-fact mirrors are
/// additive: JSON from CLI builds before each field decodes with
/// defaults (zeros / null).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PipelineStatusDoc {
    pub schema_version: u32,
    pub versions: Versions,
    pub running: bool,
    pub processed: u64,
    pub extracted: u64,
    pub terminal_failed: u64,
    pub retryable: u64,
    pub idle_done: bool,
    pub last_error: Option<String>,
    pub filing: PipelineFilingDoc,
    pub embeddings: PipelineEmbeddingsDoc,
    /// Raw phase name ("extracting" | "filing" | "embedding"): a
    /// future CLI phase must decode, not break the client.
    pub phase: Option<String>,
    pub progress: Option<PipelineProgressDoc>,
    /// Live-fact mirrors the runner tees onto the run card: the last
    /// completed email with its facts, the matter last filed into
    /// with the subjects it received, and the run-long counters the
    /// GUI renders as its count badges. JSON from CLI builds before
    /// each field decodes with None / an empty vec / 0.
    pub last_email: Option<LastEmailDoc>,
    pub email_facts: Vec<FactTailDoc>,
    pub facts_total: u64,
    pub last_matter: Option<String>,
    pub matter_emails: Vec<String>,
    pub filings_total: u64,
}

impl PipelineStatusDoc {
    pub fn succeeded(&self) -> bool {
        !self.running && self.idle_done && self.last_error.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClassificationLabel {
    pub category: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageLabel {
    pub rfc_message_id: Option<String>,
    pub message_id: i64,
    pub mail_rowid: i64,
    pub conversation_id: Option<i64>,
    pub origin: String,
    pub subject: Option<String>,
    pub sender: Option<String>,
    pub date_sent: Option<i64>,
    pub body_state: String,
    pub extraction_state: Option<String>,
    pub fail_reason: Option<String>,
    pub classification: Option<ClassificationLabel>,
    /// Additive gesture-kind label; payloads from CLI builds before
    /// the field decode with None.
    pub gesture: Option<ClassificationLabel>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConversationLabel {
    pub conversation_id: i64,
    pub message_count: i64,
    pub last_date_sent: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FactLabel {
    pub kind: String,
    pub subject: String,
    pub predicate: String,
    pub value: String,
    pub status: String,
    pub source: String,
    pub model_id: Option<String>,
    pub extraction_version: i64,
    pub message_id: Option<i64>,
    pub evidence: Option<serde_json::Value>,
    pub created_at_unix_ms: i64,
    /// Additive typed payloads (deadline → ISO date, amount →
    /// canonical decimal text); payloads from CLI builds before the
    /// fields decode with None.
    pub value_date: Option<String>,
    pub value_number: Option<String>,
}

/// One KB person-book entry, mirrored for evidence preservation (the
/// resolver's scoring arrives with the person book; records carry the
/// payload regardless).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersonLabel {
    pub entity_id: i64,
    pub person_type: String,
    pub display_name: String,
    pub addresses: Vec<String>,
}

/// One KB matter with its member conversations. `conversation_ids`
/// match `MessageLabel.conversation_id` for threaded conversations;
/// unthreaded singletons file under the pipeline's `-|message_id|`
/// key, which resolves to either id space (imports are negative,
/// mirrored ids positive).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatterLabel {
    pub entity_id: i64,
    pub name: String,
    pub status: String,
    pub conversation_ids: Vec<i64>,
}

/// One governed occasion tag, mirrored for evidence preservation
/// (occasion scoring arrives later; records carry the payload
/// regardless).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OccasionTagMirror {
    pub id: i64,
    pub name: String,
    pub origin: String,
}

/// One matter ↔ occasion-tag assignment row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatterOccasionMirror {
    pub matter_entity_id: i64,
    pub occasion_tag_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OccasionsMirror {
    pub tags: Vec<OccasionTagMirror>,
    pub assignments: Vec<MatterOccasionMirror>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LabelsDoc {
    pub schema_version: u32,
    pub versions: Versions,
    pub messages: Vec<MessageLabel>,
    pub conversations: Vec<ConversationLabel>,
    pub facts: Vec<FactLabel>,
    /// Additive KB sections. `None` means the CLI payload predates the
    /// field (missing evidence, the card's dash); an empty vec is a
    /// real "the pipeline produced none" result.
    pub persons: Option<Vec<PersonLabel>>,
    pub kb_matters: Option<Vec<MatterLabel>>,
    /// Additive occasion section, same absent-vs-empty rule. Decode
    /// only — gesture/occasion scoring is future work.
    pub occasions: Option<OccasionsMirror>,
}

/// The typed answer form the CLI attaches to ask envelopes. Only the
/// fields scoring reads are mirrored (outcome, lang, rows'
/// senderDisplay, counts.total, the typed answer value); tool, notes,
/// and future additive fields decode as unknown and drop.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AskFormDoc {
    pub outcome: String,
    /// The routed language tag ("en"/"fr") the answer rendered in —
    /// additive; older forms decode without it.
    pub lang: Option<String>,
    pub rows: Vec<AskFormRowDoc>,
    pub counts: Option<AskFormCountsDoc>,
    /// The typed answer value (date/number/text) the form answers
    /// with — additive; forms stored before the field decode with None.
    pub value: Option<AskFormValueDoc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AskFormValueDoc {
    /// "date" | "number" | "text"; exactly the matching payload is
    /// present on a valid envelope.
    pub kind: Option<String>,
    pub date: Option<String>,
    pub number: Option<f64>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AskFormRowDoc {
    pub sender_display: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskFormCountsDoc {
    pub total: i64,
}

/// The router decision trace newer app builds attach to ask
/// envelopes. Only the action — the shape the answer came from — is
/// mirrored; the rest of the trace decodes as unknown and drops.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskRouterDoc {
    pub action: Option<String>,
}

/// ask_query NEVER sets is_error; failure arrives as `status != "ok"`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskEnvelope {
    pub schema_version: u32,
    pub answer: Option<String>,
    pub status: String,
    pub model: Option<String>,
    pub extraction_version: u64,
    /// Present on CLI builds that emit typed answer forms; None on
    /// older envelopes, which grade through the string heuristics.
    pub form: Option<AskFormDoc>,
    /// Present on CLI builds that emit the router decision trace;
    /// None on older envelopes, which fall back to a shape label.
    pub router: Option<AskRouterDoc>,
}

impl AskEnvelope {
    /// The tool-ish label a card's last-answered pair carries: the
    /// router's action when the envelope carries a decision, else a
    /// shape label from the form (its typed value, else the
    /// outcome), else the plain text answer. Never fails on a
    /// missing field.
    pub fn ask_tool_label(&self) -> String {
        if let Some(action) = self
            .router
            .as_ref()
            .and_then(|router| router.action.as_deref())
        {
            if !action.is_empty() {
                return action.to_string();
            }
        }
        match self.form.as_ref() {
            Some(form) if form.value.is_some() => "form-value".to_string(),
            Some(form) if !form.outcome.is_empty() => form.outcome.clone(),
            _ => "text".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_doc_decodes_and_derives_readiness() {
        let doc: HealthDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "store":{"active":true,"messages":149},
                "model":{"configured":true,"base_url":"http://127.0.0.1:8787","model":"m","healthy":true,"warming":false},
                "versions":{"extraction_version":1,"layer0_version":1,"bodies_derivation_version":1,"mirror_derivation_version":1},
                "some_future_field":true}"#,
        )
        .unwrap();
        assert!(doc.ready());
        assert_eq!(doc.store.messages, 149);
        // configured stays true throughout warming — only ready() is
        // the correct readiness signal.
        let warming: HealthDoc = serde_json::from_str(
            r#"{"schema_version":1,"store":{"active":true,"messages":0},
                "model":{"configured":true,"healthy":false,"warming":true},
                "versions":{}}"#,
        )
        .unwrap();
        assert!(warming.model.configured);
        assert!(!warming.ready());
    }

    #[test]
    fn flattened_pipeline_status_decodes() {
        let doc: PipelineStatusDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "versions":{"extraction_version":1,"layer0_version":1,"bodies_derivation_version":1,"mirror_derivation_version":1},
                "running":false,"processed":2,"extracted":2,"terminal_failed":0,"retryable":0,
                "idle_done":true,"last_error":null}"#,
        )
        .unwrap();
        assert!(doc.succeeded());
        // Old-shape doc (pre filing/embeddings/phase/progress/live
        // facts): every additive field decodes with defaults.
        assert_eq!(doc.filing, PipelineFilingDoc::default());
        assert_eq!(doc.embeddings, PipelineEmbeddingsDoc::default());
        assert_eq!(doc.phase, None);
        assert_eq!(doc.progress, None);
        assert_eq!(doc.last_email, None);
        assert_eq!(doc.last_matter, None);
        assert!(doc.email_facts.is_empty());
        assert!(doc.matter_emails.is_empty());
        assert_eq!(doc.facts_total, 0);
        assert_eq!(doc.filings_total, 0);
        let failed: PipelineStatusDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "running":false,"processed":0,"extracted":0,"terminal_failed":0,"retryable":7,
                "idle_done":false,"last_error":"pipeline endpoint unavailable"}"#,
        )
        .unwrap();
        assert!(!failed.succeeded());
        assert_eq!(
            failed.last_error.as_deref(),
            Some("pipeline endpoint unavailable")
        );
        let live: PipelineStatusDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "running":true,"processed":34,"extracted":34,"terminal_failed":0,"retryable":0,
                "idle_done":false,"last_error":null,
                "filing":{"filed":2,"tags_only":7,"pending":5,"failed":0},
                "embeddings":{"embedded":700,"skipped_no_model":false,"elapsed_ms":9000},
                "phase":"embedding",
                "progress":{"done":700,"total":812,"rate_per_sec":28.4,"eta_ms":4000},
                "last_email":{"sender":"sarah@northlightstudio.example","subject":"Contract renewal"},
                "email_facts":[{"kind":"contact_name","subject":"sarah@northlightstudio.example","predicate":"display_name","value":"Sarah Chen"},
                               {"kind":"deadline","subject":"sarah@northlightstudio.example","predicate":"deadline","value":"3 January 2024"}],
                "facts_total":218,
                "last_matter":"Halcyon rebrand",
                "matter_emails":["Contract renewal","Budget sign-off"],
                "filings_total":41}"#,
        )
        .unwrap();
        assert!(live.running);
        assert_eq!(
            live.filing,
            PipelineFilingDoc {
                filed: 2,
                tags_only: 7,
                pending: 5,
                failed: 0
            }
        );
        assert_eq!(live.embeddings.embedded, 700);
        assert!(!live.embeddings.skipped_no_model);
        assert_eq!(live.embeddings.elapsed_ms, 9000);
        assert_eq!(live.phase.as_deref(), Some("embedding"));
        let progress = live.progress.as_ref().expect("progress decodes");
        assert_eq!((progress.done, progress.total), (700, 812));
        assert_eq!(progress.eta_ms, Some(4000));
        assert_eq!(progress.rate_per_sec, 28.4);
        assert_eq!(
            progress.elapsed_ms, 0,
            "pre-elapsed progress JSON decodes with zero elapsed"
        );
        assert_eq!(
            live.last_email,
            Some(LastEmailDoc {
                sender: "sarah@northlightstudio.example".to_string(),
                subject: "Contract renewal".to_string(),
            })
        );
        assert_eq!(live.last_matter.as_deref(), Some("Halcyon rebrand"));
        assert_eq!(live.facts_total, 218);
        assert_eq!(live.filings_total, 41);
        assert_eq!(live.email_facts.len(), 2);
        assert_eq!(live.email_facts[0].kind, "contact_name");
        assert_eq!(live.email_facts[0].value, "Sarah Chen");
        assert_eq!(live.email_facts[1].value, "3 January 2024");
        assert_eq!(
            live.matter_emails,
            vec![
                "Contract renewal".to_string(),
                "Budget sign-off".to_string()
            ]
        );
        let round_trip: PipelineStatusDoc =
            serde_json::from_str(&serde_json::to_string(&live).unwrap()).unwrap();
        assert_eq!(round_trip, live, "the new shape round-trips");
        let elapsed: PipelineProgressDoc = serde_json::from_str(
            r#"{"done":61,"total":149,"rate_per_sec":0.25,"elapsed_ms":12000,"eta_ms":240000}"#,
        )
        .unwrap();
        assert_eq!(elapsed.elapsed_ms, 12_000);
    }

    #[test]
    fn labels_doc_decodes_message_and_fact_rows() {
        let doc: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "versions":{"extraction_version":1,"layer0_version":1,"bodies_derivation_version":1,"mirror_derivation_version":1},
                "messages":[{ "rfc_message_id":"e001.s@northlightstudio.example","message_id":-1,"mail_rowid":-1,
                              "conversation_id":1,"origin":"import","subject":"S","sender":"a@b.example",
                              "date_sent":100,"body_state":"ready","extraction_state":"extracted",
                              "fail_reason":null,"classification":null}],
                "conversations":[{ "conversation_id":1,"message_count":1,"last_date_sent":100}],
                "facts":[{ "kind":"contact_name","subject":"a@b.example","predicate":"display_name",
                           "value":"Ann","status":"auto_accepted","source":"model","model_id":"m",
                           "extraction_version":1,"message_id":null,
                           "evidence":[{"message_id":1,"span":"Ann"}],"created_at_unix_ms":3}]}"#,
        )
        .unwrap();
        assert_eq!(doc.messages.len(), 1);
        assert_eq!(
            doc.messages[0].rfc_message_id.as_deref(),
            Some("e001.s@northlightstudio.example")
        );
        assert_eq!(
            doc.facts[0].evidence,
            Some(serde_json::json!([{ "message_id": 1, "span": "Ann" }]))
        );
    }

    /// kb_matters/persons decode through the mirror so run records
    /// keep the payload as evidence; payloads predating the fields
    /// decode with None, not an empty vec.
    #[test]
    fn labels_doc_decodes_kb_matters_and_persons_additively() {
        let doc: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "versions":{},
                "messages":[],
                "conversations":[],
                "facts":[],
                "persons":[{"entity_id":3,"person_type":"person",
                            "display_name":"Sarah Chen",
                            "addresses":["sarah@northlightstudio.example"]}],
                "kb_matters":[{"entity_id":1099511627778,"name":"Halcyon rebrand",
                               "status":"active","conversation_ids":[7,-5]}]}"#,
        )
        .unwrap();
        let persons = doc.persons.expect("persons decode");
        assert_eq!(persons.len(), 1);
        assert_eq!(persons[0].display_name, "Sarah Chen");
        let matters = doc.kb_matters.expect("kb_matters decode");
        assert_eq!(matters.len(), 1);
        assert_eq!(matters[0].entity_id, 1_099_511_627_778);
        assert_eq!(matters[0].conversation_ids, vec![7, -5]);

        let old: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "messages":[],"conversations":[],"facts":[]}"#,
        )
        .unwrap();
        assert_eq!(old.persons, None, "absent ≠ empty: evidence is missing");
        assert_eq!(old.kb_matters, None, "absent ≠ empty: evidence is missing");
    }

    /// gesture + occasions decode through the mirror for evidence
    /// preservation, with the same absent-vs-empty rule as the KB
    /// sections. Decode only — scoring arrives later.
    #[test]
    fn labels_doc_decodes_gesture_and_occasions_additively() {
        let doc: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "messages":[{ "rfc_message_id":"r@example.test","message_id":-2,"mail_rowid":-2,
                              "conversation_id":1,"origin":"import","subject":"S","sender":"a@b.example",
                              "date_sent":100,"body_state":"ready","extraction_state":null,
                              "fail_reason":null,
                              "classification":{"category":"receipt","source":"model"},
                              "gesture":{"category":"thank-you","source":"user"}}],
                "conversations":[],"facts":[],
                "occasions":{"tags":[{"id":1,"name":"Annual report","origin":"user"}],
                             "assignments":[{"matter_entity_id":1099511627778,
                                             "occasion_tag_id":1}]}}"#,
        )
        .unwrap();
        assert_eq!(
            doc.messages[0].gesture,
            Some(ClassificationLabel {
                category: "thank-you".to_string(),
                source: "user".to_string(),
            })
        );
        assert_eq!(
            doc.messages[0].classification,
            Some(ClassificationLabel {
                category: "receipt".to_string(),
                source: "model".to_string(),
            })
        );
        let occasions = doc.occasions.expect("occasions decode");
        assert_eq!(
            occasions.tags,
            vec![OccasionTagMirror {
                id: 1,
                name: "Annual report".to_string(),
                origin: "user".to_string(),
            }]
        );
        assert_eq!(
            occasions.assignments,
            vec![MatterOccasionMirror {
                matter_entity_id: 1_099_511_627_778,
                occasion_tag_id: 1,
            }]
        );

        let empty: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "messages":[],"conversations":[],"facts":[],
                "occasions":{"tags":[],"assignments":[]}}"#,
        )
        .unwrap();
        assert_eq!(
            empty.occasions,
            Some(OccasionsMirror::default()),
            "present-but-empty is a real empty result"
        );

        let old: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,"versions":{},
                "messages":[{ "rfc_message_id":"r@example.test","message_id":-2,"mail_rowid":-2,
                              "conversation_id":1,"origin":"import","subject":"S","sender":"a@b.example",
                              "date_sent":100,"body_state":"ready","extraction_state":null,
                              "fail_reason":null,"classification":null}],
                "conversations":[],"facts":[]}"#,
        )
        .unwrap();
        assert_eq!(old.occasions, None, "absent ≠ empty: evidence is missing");
        assert_eq!(
            old.messages[0].gesture, None,
            "pre-gesture payloads decode with gesture None"
        );
    }

    /// Typed facts decode additively: value_date/value_number ride
    /// through for fact grading, and payloads predating the fields
    /// decode with None.
    #[test]
    fn labels_doc_decodes_typed_facts_additively() {
        let doc: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "versions":{"extraction_version":3,"layer0_version":1,
                            "bodies_derivation_version":4,"mirror_derivation_version":1,
                            "typed_facts":1},
                "messages":[],
                "conversations":[],
                "facts":[{ "kind":"deadline","subject":"a@b.example","predicate":"deadline",
                           "value":"3 January 2024","status":"auto_accepted","source":"model",
                           "model_id":"m","extraction_version":3,"message_id":-1,
                           "evidence":[{"message_id":-1,"span":"by 3 January 2024"}],
                           "created_at_unix_ms":9,
                           "value_date":"2024-01-03"},
                          { "kind":"amount","subject":"a@b.example","predicate":"balance",
                            "value":"490","status":"candidate","source":"model",
                            "model_id":"m","extraction_version":3,"message_id":-2,
                            "evidence":null,"created_at_unix_ms":9,
                            "value_number":"490"}]}"#,
        )
        .unwrap();
        assert_eq!(doc.versions.typed_facts, 1);
        assert_eq!(
            doc.facts[0].value_date.as_deref(),
            Some("2024-01-03"),
            "the ISO payload rides through"
        );
        assert_eq!(doc.facts[0].value_number, None);
        assert_eq!(
            doc.facts[1].value_number.as_deref(),
            Some("490"),
            "the canonical decimal rides through"
        );
        assert_eq!(doc.facts[1].value_date, None);

        let old: LabelsDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "versions":{"extraction_version":3},
                "messages":[],"conversations":[],
                "facts":[{ "kind":"deadline","subject":"a@b.example","predicate":"deadline",
                           "value":"3 January 2024","status":"candidate","source":"model",
                           "model_id":"m","extraction_version":3,"message_id":-1,
                           "evidence":null,"created_at_unix_ms":9}]}"#,
        )
        .unwrap();
        assert_eq!(
            old.versions.typed_facts, 0,
            "pre-stamp payloads decode with 0"
        );
        assert_eq!(
            old.facts[0].value_date, None,
            "pre-typed payloads decode with None"
        );
        assert_eq!(old.facts[0].value_number, None);
    }

    #[test]
    fn seed_doc_decodes_counts_and_unknown_mids() {
        let doc: SeedDoc = serde_json::from_str(
            r#"{"schema_version":1,"resolved":138,"unknown":0,"unknown_mids":[],"future":true}"#,
        )
        .unwrap();
        assert_eq!(doc.resolved, 138);
        assert_eq!(doc.unknown, 0);
        assert!(doc.unknown_mids.is_empty());
        let doc: SeedDoc = serde_json::from_str(
            r#"{"schema_version":1,"resolved":2,"unknown":1,"unknown_mids":["ghost@example.test"]}"#,
        )
        .unwrap();
        assert_eq!(doc.unknown_mids, vec!["ghost@example.test".to_string()]);
    }

    #[test]
    fn ask_envelope_decodes_failure_without_is_error() {
        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":null,"status":"model warming","model":null,"extraction_version":1}"#,
        )
        .unwrap();
        assert_eq!(envelope.status, "model warming");
        assert_eq!(envelope.answer, None);
    }

    #[test]
    fn ask_envelope_tolerates_the_router_trace_field() {
        // Newer CLI builds add an optional router trace; the eval
        // client reads answer/status only and must keep decoding —
        // and the card's tool label now survives the parse.
        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"ok text","status":"ok","model":"m","extraction_version":1,
                "router":{"action":"search","sender":"Jean Perron","to":null,"mailbox":"any",
                           "order":null,"since_days":null,"terms":[],
                           "provenance":"model","degraded":false,"hit_count":0}}"#,
        )
        .unwrap();
        assert_eq!(envelope.status, "ok");
        assert_eq!(envelope.answer.as_deref(), Some("ok text"));
        assert!(envelope.form.is_none(), "pre-form envelopes stay formless");
        assert_eq!(
            envelope
                .router
                .as_ref()
                .and_then(|router| router.action.as_deref()),
            Some("search"),
            "the router action survives the parse"
        );
        assert_eq!(envelope.ask_tool_label(), "search");

        // Routerless envelopes fall back to a shape label from the
        // form: its typed value, else the outcome, else plain text.
        let form_value: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"answered","status":"ok","extraction_version":1,
                "form":{"outcome":"answered","lang":"en","rows":[],
                        "value":{"kind":"number","number":1450}}}"#,
        )
        .unwrap();
        assert_eq!(
            form_value.router, None,
            "old envelopes decode without a router"
        );
        assert_eq!(form_value.ask_tool_label(), "form-value");
        let form_only: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"answered","status":"ok","extraction_version":1,
                "form":{"outcome":"no_match","lang":"en","rows":[]}}"#,
        )
        .unwrap();
        assert_eq!(form_only.ask_tool_label(), "no_match");
        let plain: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"ok text","status":"ok","extraction_version":1}"#,
        )
        .unwrap();
        assert_eq!(plain.ask_tool_label(), "text");
    }

    #[test]
    fn ask_envelope_decodes_the_typed_form() {
        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"5 messages (1 unread) in your indexed mail.",
                "status":"ok","model":"m","extraction_version":1,
                "form":{"outcome":"answered","lang":"en","tool":"count_mail","rows":[],
                        "counts":{"total":5,"unread":1,"sender":null,"to":null,
                                  "sinceDays":null,"unreadOnly":false,"mailbox":null},
                        "plainText":null,"notes":[],"droppedRows":0}}"#,
        )
        .unwrap();
        let form = envelope.form.expect("form decodes");
        assert_eq!(form.outcome, "answered");
        assert_eq!(form.lang.as_deref(), Some("en"));
        assert_eq!(form.counts.map(|counts| counts.total), Some(5));
        assert!(form.rows.is_empty());
    }

    /// The typed answer value decodes with its kind and exactly the
    /// matching payload; forms stored before the field existed decode
    /// with None.
    #[test]
    fn ask_form_value_decodes_per_kind_and_old_forms_stay_formless() {
        let decode = |value_json: &str| {
            let envelope: AskEnvelope = serde_json::from_str(&format!(
                r#"{{"schema_version":1,"answer":"answered","status":"ok",
                    "form":{{"outcome":"answered","lang":"en","rows":[],
                            "value":{value_json}}}}}"#
            ))
            .unwrap();
            envelope.form.expect("form decodes").value
        };
        let date = decode(r#"{"kind":"date","date":"2026-11-15"}"#).expect("date value");
        assert_eq!(date.kind.as_deref(), Some("date"));
        assert_eq!(date.date.as_deref(), Some("2026-11-15"));
        assert_eq!(date.number, None);
        assert_eq!(date.text, None);
        let number = decode(r#"{"kind":"number","number":1450}"#).expect("number value");
        assert_eq!(number.number, Some(1450.0));
        let text = decode(r#"{"kind":"text","text":"1,450.00 EUR"}"#).expect("text value");
        assert_eq!(text.text.as_deref(), Some("1,450.00 EUR"));

        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"answered","status":"ok",
                "form":{"outcome":"answered","lang":"en","rows":[]}}"#,
        )
        .unwrap();
        assert_eq!(
            envelope.form.expect("form decodes").value,
            None,
            "pre-value forms decode with None"
        );
    }

    #[test]
    fn ask_form_rows_decode_sender_display() {
        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"who","status":"ok",
                "form":{"outcome":"answered","lang":"en",
                        "rows":[{"kind":"person","subject":null,"senderDisplay":"Sarah Chen","dateUnixS":null},
                                {"kind":"message","subject":"Contract","senderDisplay":null,"dateUnixS":1740000000}]}}"#,
        )
        .unwrap();
        let rows = envelope.form.expect("form decodes").rows;
        assert_eq!(rows[0].sender_display.as_deref(), Some("Sarah Chen"));
        assert_eq!(rows[1].sender_display, None);
    }

    /// Person rows carry messageCount and group; the mirror drops
    /// both (scoring reads senderDisplay only) but must keep
    /// decoding rows that carry them.
    #[test]
    fn ask_form_rows_decode_and_drop_message_count_and_group() {
        let envelope: AskEnvelope = serde_json::from_str(
            r#"{"schema_version":1,"answer":"who","status":"ok",
                "form":{"outcome":"answered","lang":"fr","tool":"list_senders",
                        "notes":[{"rowIndex":0,"text":"writes about the loft"}],
                        "droppedRows":2,
                        "rows":[{"kind":"person","subject":null,"senderDisplay":"Noa Sender","senderAddress":"noa@humans.example","dateUnixS":null,"messageCount":3,"group":1},
                                {"kind":"person","subject":null,"senderDisplay":"Noa Sender","senderAddress":"noa2@humans.example","dateUnixS":null,"messageCount":1,"group":1}]}}"#,
        )
        .unwrap();
        let form = envelope.form.expect("form decodes");
        assert_eq!(form.outcome, "answered");
        assert_eq!(form.rows.len(), 2);
        assert!(form
            .rows
            .iter()
            .all(|row| row.sender_display.as_deref() == Some("Noa Sender")));
    }
}
