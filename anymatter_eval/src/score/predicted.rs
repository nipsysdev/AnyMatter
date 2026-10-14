//! Predicted-side adapter: turns one repeat of a run record into the
//! scoring IR's [`model::Predictions`]. Normalizes join keys (bare RFC
//! Message-IDs) and filters facts down to current claims; nothing here
//! reads the manifest or computes scores.

use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use super::model;
use crate::client::docs::{
    AskFormDoc, HealthDoc, IngestDoc, LabelsDoc, PipelineStatusDoc, SeedDoc,
};
use crate::record::{AskRecord, RepeatRecord, RunConfigRecord, RunRecord};

#[derive(Debug, thiserror::Error)]
pub enum PredictedError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

// The record types are writer-facing (Serialize only). These tolerant
// mirrors are the read side: fields a future record adds decode as
// unknown (ignored), fields an old record omits fall back to Default —
// same additive-evolution policy as the client docs.
#[derive(Default, Deserialize)]
#[serde(default)]
struct AskRecordJson {
    query_id: String,
    question: String,
    answer: Option<String>,
    status: String,
    latency_ms: u64,
    form: Option<AskFormDoc>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RepeatRecordJson {
    index: usize,
    status: String,
    error: Option<String>,
    stderr_tail: Option<String>,
    phases_ms: BTreeMap<String, u64>,
    ingest: Option<IngestDoc>,
    sent_ingest: Option<IngestDoc>,
    seed: Option<SeedDoc>,
    notes: Vec<String>,
    health: Option<HealthDoc>,
    pipeline_status: Option<PipelineStatusDoc>,
    labels: Option<LabelsDoc>,
    asks: Vec<AskRecordJson>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RunConfigRecordJson {
    cli_path: String,
    cli_absolute_path: String,
    repeats: usize,
    model_mode: String,
    model_acquisition: String,
    timeout_secs: BTreeMap<String, u64>,
    stall_window_secs: u64,
    git_short_hash: String,
    dirty: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RunRecordJson {
    schema_version: u32,
    scenario_id: String,
    world_hash: String,
    manifest_sha256: String,
    /// Additive: absent on records from before the field.
    corpus_vintage: Option<u64>,
    created_utc: String,
    /// Additive: absent on records from before the field.
    duration_ms: Option<u64>,
    config: RunConfigRecordJson,
    repeats: Vec<RepeatRecordJson>,
}

impl From<AskFormDoc> for model::AskForm {
    fn from(doc: AskFormDoc) -> Self {
        model::AskForm {
            outcome: doc.outcome,
            lang: doc.lang,
            counts: doc.counts.map(|counts| model::AskFormCounts {
                total: counts.total,
            }),
            rows: doc
                .rows
                .into_iter()
                .map(|row| model::AskFormRow {
                    sender_display: row.sender_display,
                })
                .collect(),
            value: doc.value.map(|value| model::AskFormValue {
                kind: value.kind,
                date: value.date,
                number: value.number,
                text: value.text,
            }),
        }
    }
}

impl From<AskRecordJson> for AskRecord {
    fn from(json: AskRecordJson) -> Self {
        AskRecord {
            query_id: json.query_id,
            question: json.question,
            answer: json.answer,
            status: json.status,
            latency_ms: json.latency_ms,
            form: json.form,
        }
    }
}

impl From<RepeatRecordJson> for RepeatRecord {
    fn from(json: RepeatRecordJson) -> Self {
        RepeatRecord {
            index: json.index,
            status: json.status,
            error: json.error,
            stderr_tail: json.stderr_tail,
            phases_ms: json.phases_ms,
            sent_ingest: json.sent_ingest,
            seed: json.seed,
            notes: json.notes,
            ingest: json.ingest,
            health: json.health,
            pipeline_status: json.pipeline_status,
            labels: json.labels,
            asks: json.asks.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<RunConfigRecordJson> for RunConfigRecord {
    fn from(json: RunConfigRecordJson) -> Self {
        RunConfigRecord {
            cli_path: json.cli_path,
            cli_absolute_path: json.cli_absolute_path,
            repeats: json.repeats,
            model_mode: json.model_mode,
            model_acquisition: json.model_acquisition,
            timeout_secs: json.timeout_secs,
            stall_window_secs: json.stall_window_secs,
            git_short_hash: json.git_short_hash,
            dirty: json.dirty,
        }
    }
}

impl From<RunRecordJson> for RunRecord {
    fn from(json: RunRecordJson) -> Self {
        RunRecord {
            schema_version: json.schema_version,
            scenario_id: json.scenario_id,
            world_hash: json.world_hash,
            manifest_sha256: json.manifest_sha256,
            corpus_vintage: json.corpus_vintage,
            created_utc: json.created_utc,
            duration_ms: json.duration_ms,
            config: json.config.into(),
            repeats: json.repeats.into_iter().map(Into::into).collect(),
        }
    }
}

/// Load a run record JSON file back from disk.
pub fn load_run(path: &Path) -> Result<RunRecord, PredictedError> {
    let file = std::fs::File::open(path)?;
    let json: RunRecordJson = serde_json::from_reader(std::io::BufReader::new(file))?;
    Ok(json.into())
}

/// `<local@domain>` → `local@domain`; the same strip rule as
/// `expected::expected_rfc_message_id_bare` so both sides of the join
/// agree.
fn bare_message_id(raw: &str) -> String {
    raw.trim_start_matches('<')
        .trim_end_matches('>')
        .to_string()
}

fn is_current_claim(source: &str, status: &str) -> bool {
    source == "model" && matches!(status, "candidate" | "auto_accepted")
}

/// The typed-fact kinds the fact-agreement card grades. Superseded
/// history rows count as stored for recall — latest-wins is app-side
/// read logic, never graded here.
const GRADED_FACT_KINDS: [&str; 4] = ["deadline", "amount", "promise", "status"];

/// The verbatim spans a FactLabel claims as evidence, out of its
/// additive JSON evidence payload (an array of `{message_id, span}`).
fn evidence_spans(evidence: Option<&serde_json::Value>) -> Vec<String> {
    evidence
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("span").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn app_type_to_corpus(category: &str) -> Option<(String, model::Flags)> {
    let (class, is_mailing_list, is_otp) = match category {
        "newsletter" => ("newsletter", false, false),
        "verification-code" => ("transactional", false, true),
        "receipt" => ("transactional", false, false),
        "auto-reply" | "bounce" => ("automated", false, false),
        "notification" => ("notification", false, false),
        "mailing-list" => ("newsletter", true, false),
        "calendar" => ("calendar", false, false),
        "personal" => ("personal", false, false),
        _ => return None,
    };
    Some((
        class.to_string(),
        model::Flags {
            is_mailing_list,
            is_otp,
            // The vocabulary has no spam type: gold spam rows surface as flag mismatches, never predictions.
            spam: false,
        },
    ))
}

/// Adapt one repeat's LabelsDoc and ask records into scoring-side
/// [`model::Predictions`].
pub fn predictions_from_repeat(repeat: &RepeatRecord) -> Result<model::Predictions, String> {
    let labels = repeat.labels.as_ref().ok_or_else(|| {
        format!(
            "repeat {} has no labels doc (status: {})",
            repeat.index, repeat.status
        )
    })?;

    // FactLabel.message_id holds the pipeline's INTERNAL message id
    // (the MessageLabel.message_id space, negative for imports), never
    // the RFC id — message-scoped facts resolve through this map.
    let bare_by_message_id: BTreeMap<i64, String> = labels
        .messages
        .iter()
        .filter_map(|message| {
            message
                .rfc_message_id
                .as_deref()
                .map(|raw| (message.message_id, bare_message_id(raw)))
        })
        .collect();

    // Matters arrive keyed by conversation; threaded membership
    // resolves through the messages carrying that conversation.
    let rfc_by_conversation: BTreeMap<i64, Vec<String>> = labels
        .messages
        .iter()
        .filter(|message| message.conversation_id.unwrap_or(0) > 0)
        .filter_map(|message| {
            message
                .rfc_message_id
                .as_deref()
                .map(|raw| (message.conversation_id.unwrap(), bare_message_id(raw)))
        })
        .fold(BTreeMap::new(), |mut map, (conversation, rfc)| {
            map.entry(conversation).or_default().push(rfc);
            map
        });

    // kb_matters None (a payload predating the field) keeps the card's
    // dash — the evidence is missing, not zero. Some scores real
    // membership, an empty set included. A negative conversation id is
    // the pipeline's singleton key -|message_id|; imports are negative
    // (key == message_id) and mirrored ids positive (key == -message_id),
    // so both lookups are tried.
    let matters = labels.kb_matters.as_ref().map(|matter_labels| {
        matter_labels
            .iter()
            .map(|matter| {
                let mut emails: HashSet<String> = HashSet::new();
                for conversation in &matter.conversation_ids {
                    if *conversation > 0 {
                        if let Some(rfcs) = rfc_by_conversation.get(conversation) {
                            emails.extend(rfcs.iter().cloned());
                        }
                    } else if let Some(rfc) = bare_by_message_id
                        .get(conversation)
                        .or_else(|| bare_by_message_id.get(&-*conversation))
                    {
                        emails.insert(rfc.clone());
                    }
                }
                model::PredictedMatter {
                    key: matter.entity_id.to_string(),
                    emails,
                }
            })
            .collect()
    });

    let messages = labels
        .messages
        .iter()
        // A row without an RFC id cannot join to truth emails.
        .filter_map(|message| {
            message.rfc_message_id.as_deref().map(|raw| {
                let (class, flags) = match message
                    .classification
                    .as_ref()
                    .and_then(|label| app_type_to_corpus(&label.category))
                {
                    Some((class, flags)) => (Some(class), Some(flags)),
                    None => (None, None),
                };
                model::PredictedMessage {
                    rfc_message_id: bare_message_id(raw),
                    // The app encodes "no conversation" as id <= 0.
                    conversation_id: message.conversation_id.unwrap_or(0),
                    class,
                    flags,
                }
            })
        })
        .collect();

    let mentions = labels
        .facts
        .iter()
        .filter(|fact| is_current_claim(&fact.source, &fact.status))
        .filter_map(|fact| match fact.kind.as_str() {
            "salutation_name" => fact
                .message_id
                .and_then(|id| bare_by_message_id.get(&id))
                .map(|bare| model::PredictedMention {
                    message: Some(bare.clone()),
                    name: fact.value.clone(),
                    surface: Some(model::PredictedSurface::Greeting),
                }),
            "signature_name" => fact
                .message_id
                .and_then(|id| bare_by_message_id.get(&id))
                .map(|bare| model::PredictedMention {
                    message: Some(bare.clone()),
                    name: fact.value.clone(),
                    surface: Some(model::PredictedSurface::SignOff),
                }),
            "contact_name" => Some(model::PredictedMention {
                message: None,
                name: fact.value.clone(),
                surface: None,
            }),
            _ => None,
        })
        .collect();

    let asks = repeat
        .asks
        .iter()
        .map(|ask| model::PredictedAsk {
            query_id: ask.query_id.clone(),
            answer: ask.answer.clone(),
            // Ask failure arrives as status != "ok" (see AskEnvelope);
            // an answer string alone is not success.
            answered: ask.answer.is_some() && ask.status == "ok",
            form: ask.form.clone().map(Into::into),
        })
        .collect();

    let facts = labels
        .facts
        .iter()
        .filter(|fact| GRADED_FACT_KINDS.contains(&fact.kind.as_str()))
        .filter_map(|fact| {
            fact.message_id
                .and_then(|id| bare_by_message_id.get(&id))
                .map(|bare| model::PredictedFact {
                    message: bare.clone(),
                    kind: fact.kind.clone(),
                    value: fact.value.clone(),
                    value_date: fact.value_date.clone(),
                    value_number: fact.value_number.clone(),
                    evidence: evidence_spans(fact.evidence.as_ref()),
                })
        })
        .collect();

    Ok(model::Predictions {
        messages,
        mentions,
        matters,
        // The person book has no predicted side yet; the resolution
        // card stays dashed until it does.
        resolutions: None,
        asks,
        facts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::docs::{
        ClassificationLabel, FactLabel, LabelsDoc, MatterLabel, MessageLabel,
    };
    use crate::record::RUN_RECORD_SCHEMA_VERSION;

    fn message(
        rfc: &str,
        message_id: i64,
        conversation_id: Option<i64>,
        classification: Option<ClassificationLabel>,
    ) -> MessageLabel {
        MessageLabel {
            rfc_message_id: Some(rfc.to_string()),
            message_id,
            conversation_id,
            classification,
            ..MessageLabel::default()
        }
    }

    fn fact(
        kind: &str,
        predicate: &str,
        value: &str,
        status: &str,
        source: &str,
        message_id: Option<i64>,
    ) -> FactLabel {
        FactLabel {
            kind: kind.to_string(),
            predicate: predicate.to_string(),
            value: value.to_string(),
            status: status.to_string(),
            source: source.to_string(),
            message_id,
            ..FactLabel::default()
        }
    }

    fn ask(query_id: &str, answer: Option<&str>, status: &str) -> AskRecord {
        AskRecord {
            query_id: query_id.to_string(),
            question: "question".to_string(),
            answer: answer.map(str::to_string),
            status: status.to_string(),
            latency_ms: 5,
            form: None,
        }
    }

    fn ask_with_form(query_id: &str, form: AskFormDoc) -> AskRecord {
        AskRecord {
            query_id: query_id.to_string(),
            question: "question".to_string(),
            answer: Some("rendered answer text".to_string()),
            status: "ok".to_string(),
            latency_ms: 5,
            form: Some(form),
        }
    }

    fn sample_repeat() -> RepeatRecord {
        let labels = LabelsDoc {
            messages: vec![
                message(
                    "<e001.northlight-machine@northlightstudio.example>",
                    -1,
                    Some(7),
                    None,
                ),
                message(
                    "e002.northlight-machine@northlightstudio.example",
                    -2,
                    Some(7),
                    Some(ClassificationLabel {
                        category: "newsletter".to_string(),
                        source: "model".to_string(),
                    }),
                ),
            ],
            facts: vec![
                fact(
                    "salutation_name",
                    "mention",
                    "Ann",
                    "candidate",
                    "model",
                    Some(-1),
                ),
                fact(
                    "contact_name",
                    "display_name",
                    "Bob Reyes",
                    "auto_accepted",
                    "model",
                    None,
                ),
                fact(
                    "signature_name",
                    "mention",
                    "Sarah Chen",
                    "candidate",
                    "model",
                    Some(-2),
                ),
                fact(
                    "salutation_name",
                    "mention",
                    "Stale",
                    "superseded",
                    "model",
                    Some(-1),
                ),
                fact(
                    "contact_name",
                    "display_name",
                    "Coded",
                    "candidate",
                    "code",
                    None,
                ),
                fact(
                    "signature_name",
                    "mention",
                    "Ghost",
                    "auto_accepted",
                    "model",
                    Some(-99),
                ),
            ],
            ..LabelsDoc::default()
        };
        let mut repeat = RepeatRecord::new(0);
        repeat.labels = Some(labels);
        repeat.asks = vec![
            ask_with_form(
                "Q01",
                AskFormDoc {
                    outcome: "answered".to_string(),
                    lang: Some("en".to_string()),
                    counts: Some(crate::client::docs::AskFormCountsDoc { total: 5 }),
                    rows: vec![crate::client::docs::AskFormRowDoc {
                        sender_display: Some("Sarah Chen".to_string()),
                    }],
                    value: Some(crate::client::docs::AskFormValueDoc {
                        kind: Some("number".to_string()),
                        date: None,
                        number: Some(490.0),
                        text: None,
                    }),
                },
            ),
            ask("Q02", None, "model warming"),
            ask("Q03", Some("partial"), "error"),
        ];
        repeat
    }

    #[test]
    fn messages_map_with_bare_ids_conversation_and_null_classification() {
        let predictions = predictions_from_repeat(&sample_repeat()).unwrap();
        assert_eq!(predictions.messages.len(), 2);

        let first = &predictions.messages[0];
        assert_eq!(
            first.rfc_message_id, "e001.northlight-machine@northlightstudio.example",
            "angle brackets stripped"
        );
        assert_eq!(first.conversation_id, 7);
        assert_eq!(first.class, None);
        assert!(first.flags.is_none());

        let second = &predictions.messages[1];
        assert_eq!(
            second.rfc_message_id, "e002.northlight-machine@northlightstudio.example",
            "bare form passes through unchanged"
        );
        assert_eq!(second.conversation_id, 7);
        assert_eq!(second.class.as_deref(), Some("newsletter"));
        assert_eq!(
            second.flags,
            Some(model::Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false
            })
        );
    }

    #[test]
    fn app_type_vocabulary_maps_to_corpus_classes_and_flags() {
        let plain = model::Flags {
            is_mailing_list: false,
            is_otp: false,
            spam: false,
        };
        let cases = [
            ("newsletter", "newsletter", plain.clone()),
            (
                "verification-code",
                "transactional",
                model::Flags {
                    is_otp: true,
                    ..plain.clone()
                },
            ),
            ("receipt", "transactional", plain.clone()),
            ("auto-reply", "automated", plain.clone()),
            ("bounce", "automated", plain.clone()),
            ("notification", "notification", plain.clone()),
            (
                "mailing-list",
                "newsletter",
                model::Flags {
                    is_mailing_list: true,
                    ..plain.clone()
                },
            ),
            ("calendar", "calendar", plain.clone()),
            ("personal", "personal", plain),
        ];
        for (category, class, flags) in &cases {
            let (mapped_class, mapped_flags) =
                app_type_to_corpus(category).expect("known category maps");
            assert_eq!(mapped_class, *class, "{category}");
            assert_eq!(mapped_flags, *flags, "{category}");
        }
        assert!(
            app_type_to_corpus("transactional").is_none(),
            "corpus-native names are not app categories"
        );
        assert!(
            app_type_to_corpus("future-type").is_none(),
            "unknown categories stay unclassified"
        );
    }

    #[test]
    fn classified_messages_carry_corpus_classes_and_flags() {
        let classified = |rfc: &str, message_id: i64, category: &str| {
            message(
                rfc,
                message_id,
                Some(1),
                Some(ClassificationLabel {
                    category: category.to_string(),
                    source: "model".to_string(),
                }),
            )
        };
        let mut repeat = RepeatRecord::new(0);
        repeat.labels = Some(LabelsDoc {
            messages: vec![
                classified("receipt@x.example", -1, "receipt"),
                classified("otp@x.example", -2, "verification-code"),
                classified("list@x.example", -3, "mailing-list"),
                classified("person@x.example", -4, "personal"),
                message("unclassified@x.example", -5, None, None),
            ],
            ..LabelsDoc::default()
        });

        let predictions = predictions_from_repeat(&repeat).unwrap();
        let by_rfc: BTreeMap<&str, &model::PredictedMessage> = predictions
            .messages
            .iter()
            .map(|message| (message.rfc_message_id.as_str(), message))
            .collect();

        let receipt = by_rfc["receipt@x.example"];
        assert_eq!(receipt.class.as_deref(), Some("transactional"));
        assert_eq!(
            receipt.flags,
            Some(model::Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false
            })
        );

        let otp = by_rfc["otp@x.example"];
        assert_eq!(otp.class.as_deref(), Some("transactional"));
        assert_eq!(
            otp.flags,
            Some(model::Flags {
                is_mailing_list: false,
                is_otp: true,
                spam: false
            })
        );

        let list = by_rfc["list@x.example"];
        assert_eq!(list.class.as_deref(), Some("newsletter"));
        assert_eq!(
            list.flags,
            Some(model::Flags {
                is_mailing_list: true,
                is_otp: false,
                spam: false
            })
        );

        let person = by_rfc["person@x.example"];
        assert_eq!(person.class.as_deref(), Some("personal"));
        assert_eq!(
            person.flags,
            Some(model::Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false
            })
        );

        let unclassified = by_rfc["unclassified@x.example"];
        assert_eq!(unclassified.class, None);
        assert_eq!(unclassified.flags, None);
    }

    #[test]
    fn all_unclassified_labels_keep_the_classification_dash() {
        let mut repeat = RepeatRecord::new(0);
        repeat.labels = Some(LabelsDoc {
            messages: vec![
                message("old@x.example", -1, None, None),
                message(
                    "unknown@x.example",
                    -2,
                    None,
                    Some(ClassificationLabel {
                        category: "future-type".to_string(),
                        source: "model".to_string(),
                    }),
                ),
            ],
            ..LabelsDoc::default()
        });

        let predictions = predictions_from_repeat(&repeat).unwrap();
        assert!(predictions
            .messages
            .iter()
            .all(|message| message.class.is_none()));

        let truth = model::Truth {
            scenario_id: "northlight-machine".to_string(),
            world_hash: String::new(),
            manifest_sha256: String::new(),
            emails: vec![],
            threads: vec![],
            matters: vec![],
            entities: vec![],
            queries: vec![],
            fact_gold: model::FactGold::default(),
        };
        let card = crate::score::dims::score(&predictions, &truth);
        assert!(
            card.classification.dash,
            "a doc with no mappable classification stays dashed"
        );
    }

    #[test]
    fn mentions_keep_current_model_claims_only() {
        let predictions = predictions_from_repeat(&sample_repeat()).unwrap();
        assert_eq!(predictions.mentions.len(), 3);

        let salutation = &predictions.mentions[0];
        assert_eq!(
            salutation.message.as_deref(),
            Some("e001.northlight-machine@northlightstudio.example"),
            "internal fact message_id resolved to the bare RFC id"
        );
        assert_eq!(salutation.name, "Ann");
        assert_eq!(
            salutation.surface,
            Some(model::PredictedSurface::Greeting),
            "salutation_name reports the greeting surface"
        );

        let contact = &predictions.mentions[1];
        assert_eq!(contact.message, None, "contact_name is aggregate");
        assert_eq!(contact.name, "Bob Reyes");
        assert_eq!(
            contact.surface, None,
            "aggregate facts carry no in-text surface"
        );

        let signature = &predictions.mentions[2];
        assert_eq!(
            signature.message.as_deref(),
            Some("e002.northlight-machine@northlightstudio.example")
        );
        assert_eq!(signature.name, "Sarah Chen");
        assert_eq!(
            signature.surface,
            Some(model::PredictedSurface::SignOff),
            "signature_name reports the sign-off surface"
        );
    }

    #[test]
    fn labels_without_kb_matters_keep_the_dash() {
        // sample_repeat's labels predate the field: the evidence is
        // missing (None), not an empty result.
        let predictions = predictions_from_repeat(&sample_repeat()).unwrap();
        assert!(predictions.matters.is_none());
        assert!(predictions.resolutions.is_none());
    }

    #[test]
    fn matter_membership_resolves_conversations_and_singleton_keys() {
        let mut repeat = sample_repeat();
        let labels = repeat.labels.as_mut().unwrap();
        labels.messages.extend([
            // Unthreaded import singleton: filing key == message_id.
            message(
                "e003.northlight-machine@northlightstudio.example",
                -3,
                None,
                None,
            ),
            // Unthreaded mirrored singleton: filing key == -message_id.
            message(
                "e004.northlight-machine@northlightstudio.example",
                9,
                None,
                None,
            ),
        ]);
        labels.kb_matters = Some(vec![MatterLabel {
            entity_id: 1_099_511_627_778,
            name: "Halcyon rebrand".to_string(),
            status: "active".to_string(),
            conversation_ids: vec![7, -3, -9],
        }]);

        let predictions = predictions_from_repeat(&repeat).unwrap();
        let matters = predictions.matters.expect("matters score for real");
        assert_eq!(matters.len(), 1);
        assert_eq!(matters[0].key, "1099511627778");
        let mut emails: Vec<_> = matters[0].emails.iter().cloned().collect();
        emails.sort_unstable();
        assert_eq!(
            emails,
            vec![
                "e001.northlight-machine@northlightstudio.example",
                "e002.northlight-machine@northlightstudio.example",
                "e003.northlight-machine@northlightstudio.example",
                "e004.northlight-machine@northlightstudio.example",
            ],
            "conversation 7 files both members; -3 resolves the import \
             singleton; -9 resolves the mirrored singleton"
        );
    }

    #[test]
    fn matter_without_resolvable_members_scores_an_empty_set() {
        // A conversation key naming no known message contributes
        // nothing — the matter stays present with an empty set rather
        // than vanishing from the scored population.
        let mut repeat = sample_repeat();
        let labels = repeat.labels.as_mut().unwrap();
        labels.kb_matters = Some(vec![MatterLabel {
            entity_id: 1_099_511_627_780,
            name: "Ghost matter".to_string(),
            status: "active".to_string(),
            conversation_ids: vec![-424_242],
        }]);

        let predictions = predictions_from_repeat(&repeat).unwrap();
        let matters = predictions.matters.expect("matters score for real");
        assert_eq!(matters.len(), 1);
        assert!(matters[0].emails.is_empty());
    }

    #[test]
    fn asks_are_answered_only_with_text_and_ok_status() {
        let predictions = predictions_from_repeat(&sample_repeat()).unwrap();
        assert_eq!(predictions.asks.len(), 3);

        let answered = &predictions.asks[0];
        assert_eq!(answered.query_id, "Q01");
        assert_eq!(answered.answer.as_deref(), Some("rendered answer text"));
        assert!(answered.answered);

        let unanswered = &predictions.asks[1];
        assert_eq!(unanswered.query_id, "Q02");
        assert_eq!(unanswered.answer, None);
        assert!(!unanswered.answered);

        let errored = &predictions.asks[2];
        assert_eq!(errored.query_id, "Q03");
        assert_eq!(errored.answer.as_deref(), Some("partial"));
        assert!(
            !errored.answered,
            "an answer string with a non-ok status is not a success"
        );
    }

    #[test]
    fn ask_forms_map_into_the_scoring_ir() {
        let predictions = predictions_from_repeat(&sample_repeat()).unwrap();
        let form = predictions.asks[0].form.as_ref().expect("form mapped");
        assert_eq!(form.outcome, "answered");
        assert_eq!(form.lang.as_deref(), Some("en"));
        assert_eq!(form.counts.as_ref().map(|counts| counts.total), Some(5));
        assert_eq!(form.rows[0].sender_display.as_deref(), Some("Sarah Chen"));
        assert_eq!(
            form.value.as_ref().expect("value mapped").number,
            Some(490.0),
            "the typed answer value rides into the scoring IR"
        );
        assert!(
            predictions.asks[1].form.is_none(),
            "formless records stay formless through the adapter"
        );
    }

    /// Typed facts adapt for every supersession status — history rows
    /// count as stored — with evidence spans lifted out of the JSON
    /// payload, and non-graded kinds stay out.
    #[test]
    fn typed_facts_adapt_regardless_of_supersession() {
        let typed = |kind: &str,
                     status: &str,
                     message_id: Option<i64>,
                     evidence: Option<serde_json::Value>| FactLabel {
            kind: kind.to_string(),
            status: status.to_string(),
            source: "model".to_string(),
            message_id,
            value_date: (kind == "deadline").then(|| "2024-01-06".to_string()),
            value_number: (kind == "amount").then(|| "490".to_string()),
            evidence,
            ..FactLabel::default()
        };
        let mut repeat = RepeatRecord::new(0);
        repeat.labels = Some(LabelsDoc {
            messages: vec![message("e001@x.example", -1, None, None)],
            facts: vec![
                typed(
                    "deadline",
                    "auto_accepted",
                    Some(-1),
                    Some(serde_json::json!([{"message_id": -1, "span": "by 6 January 2024"}])),
                ),
                typed("amount", "superseded", Some(-1), None),
                typed(
                    "promise",
                    "candidate",
                    Some(-1),
                    Some(serde_json::json!([])),
                ),
                typed("status", "auto_accepted", None, None),
                typed("contact_name", "auto_accepted", Some(-1), None),
            ],
            ..LabelsDoc::default()
        });

        let predictions = predictions_from_repeat(&repeat).unwrap();
        assert_eq!(
            predictions.facts.len(),
            3,
            "the messageless status row and contact_name stay out"
        );
        let deadline = &predictions.facts[0];
        assert_eq!(deadline.message, "e001@x.example");
        assert_eq!(deadline.kind, "deadline");
        assert_eq!(deadline.value_date.as_deref(), Some("2024-01-06"));
        assert_eq!(deadline.evidence, vec!["by 6 January 2024".to_string()]);
        let amount = &predictions.facts[1];
        assert_eq!(
            amount.kind, "amount",
            "a superseded history row still counts as stored"
        );
        assert_eq!(amount.value_number.as_deref(), Some("490"));
        assert!(predictions.facts[2].evidence.is_empty());
    }

    #[test]
    fn repeat_without_labels_is_an_error() {
        let failed = RepeatRecord::failed(1, "pipeline failed".to_string());
        let err = predictions_from_repeat(&failed).unwrap_err();
        assert!(err.contains("repeat 1"), "error names the repeat: {err}");
        assert!(err.contains("failed"), "error names the status: {err}");
    }

    #[test]
    fn load_run_round_trips_a_written_record() {
        let record = crate::record::RunRecord {
            schema_version: RUN_RECORD_SCHEMA_VERSION,
            scenario_id: "northlight-machine".to_string(),
            world_hash: "0123456789abcdef".to_string(),
            manifest_sha256: "a".repeat(64),
            corpus_vintage: Some(2),
            created_utc: "2026-09-17T00:00:00Z".to_string(),
            duration_ms: Some(91_500),
            config: RunConfigRecord {
                cli_path: "anymatter-cli".to_string(),
                cli_absolute_path: "/usr/local/bin/anymatter-cli".to_string(),
                repeats: 1,
                model_mode: "base-url".to_string(),
                model_acquisition: "external".to_string(),
                timeout_secs: BTreeMap::from([("ask".to_string(), 150)]),
                stall_window_secs: 900,
                git_short_hash: "abc1234".to_string(),
                dirty: false,
            },
            repeats: vec![sample_repeat()],
        };
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-predicted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.json");
        std::fs::write(&path, serde_json::to_string_pretty(&record).unwrap()).unwrap();

        let loaded = load_run(&path).unwrap();
        assert_eq!(loaded.scenario_id, "northlight-machine");
        assert_eq!(loaded.duration_ms, Some(91_500), "duration decodes");
        assert_eq!(loaded.corpus_vintage, Some(2), "vintage decodes");
        assert_eq!(loaded.repeats.len(), 1);
        let repeat = &loaded.repeats[0];
        assert!(repeat.labels.is_some());
        assert_eq!(repeat.labels.as_ref().unwrap().messages.len(), 2);
        assert_eq!(repeat.asks[0].status, "ok");
        assert_eq!(
            repeat.asks[0].answer.as_deref(),
            Some("rendered answer text")
        );
        assert!(repeat.asks[0].form.is_some(), "the form round-trips");

        // The adapter runs unchanged over the loaded record.
        let predictions = predictions_from_repeat(repeat).unwrap();
        assert_eq!(predictions.messages.len(), 2);
        assert_eq!(predictions.mentions.len(), 3);
        assert_eq!(predictions.asks.len(), 3);
        assert!(predictions.asks[0].form.is_some());

        // A record stored before duration_ms decodes with None.
        let mut old_style = record;
        old_style.duration_ms = None;
        old_style.corpus_vintage = None;
        let old_path = dir.join("old-record.json");
        std::fs::write(&old_path, serde_json::to_string_pretty(&old_style).unwrap()).unwrap();
        let old_json = std::fs::read_to_string(&old_path).unwrap();
        assert!(!old_json.contains("duration_ms"));
        assert!(!old_json.contains("corpus_vintage"));
        let old_loaded = load_run(&old_path).unwrap();
        assert_eq!(old_loaded.duration_ms, None);
        assert_eq!(old_loaded.corpus_vintage, None, "pre-vintage stays None");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_run_missing_file_is_an_io_error() {
        let err = load_run(Path::new("/nonexistent/anymatter-eval-run.json")).unwrap_err();
        assert!(matches!(err, PredictedError::Io(_)));
    }
}
