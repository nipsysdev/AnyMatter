//! The eval labels snapshot: a versioned, all-rows view of the store
//! (messages with type/gesture classifications, conversations,
//! facts, KB persons and matters, occasion tags) for the synthetic
//! eval harness to grade against. Plain SQL over one connection;
//! nothing here writes or calls the model.
//! `schema_version` bumps ONLY on breaking shape change — additive
//! fields keep the version.
//!
//! PRIVACY: this document is the deliberate exception to the
//! never-emit-PII rule — it leaves the process only inside the eval
//! harness's own tool channel, never logs. Errors stay fixed codes.

use serde::{Deserialize, Serialize};

use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::facts::layer0::LAYER0_VERSION;
use crate::store::facts::layer1::EXTRACTION_VERSION;
use crate::store::facts::typed::TYPED_FACTS_VERSION;
use crate::store::occasions::list_occasion_tags;
use crate::store::sync::MIRROR_DERIVATION_VERSION;
use crate::store::Store;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versions {
    pub extraction_version: u64,
    pub layer0_version: u64,
    pub bodies_derivation_version: u64,
    pub mirror_derivation_version: u64,
    /// Stamp of the typed-facts sweep; older payloads decode with 0.
    #[serde(default)]
    pub typed_facts: u64,
}

impl Versions {
    pub fn current() -> Self {
        Self {
            extraction_version: EXTRACTION_VERSION,
            layer0_version: LAYER0_VERSION,
            bodies_derivation_version: BODIES_DERIVATION_VERSION,
            mirror_derivation_version: MIRROR_DERIVATION_VERSION,
            typed_facts: TYPED_FACTS_VERSION,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassificationLabel {
    pub category: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// The type-kind classification; `gesture` is the gesture-kind
    /// one. Each is None when the message holds no effective row of
    /// that kind. Additive: older recorded docs predate `gesture`.
    pub classification: Option<ClassificationLabel>,
    #[serde(default)]
    pub gesture: Option<ClassificationLabel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationLabel {
    pub conversation_id: i64,
    pub message_count: i64,
    pub last_date_sent: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// canonical decimal text); facts predating the columns
    /// serialize null and decode as None.
    #[serde(default)]
    pub value_date: Option<String>,
    #[serde(default)]
    pub value_number: Option<String>,
}

/// One KB person-book entry: a person or a shared mailbox with its
/// address aliases. Organizations stay out — they are domain-derived
/// and carry no message-derived text beyond what the aliases hold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersonLabel {
    pub entity_id: i64,
    pub person_type: String,
    pub display_name: String,
    pub addresses: Vec<String>,
}

/// One KB matter with its member conversations.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatterLabel {
    pub entity_id: i64,
    pub name: String,
    pub status: String,
    pub conversation_ids: Vec<i64>,
}

/// One governed occasion tag from the store's vocabulary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OccasionTagLabel {
    pub id: i64,
    pub name: String,
    pub origin: String,
}

/// One matter ↔ occasion-tag assignment row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatterOccasionLabel {
    pub matter_entity_id: i64,
    pub occasion_tag_id: i64,
}

/// The occasion section: the tag vocabulary plus the matter
/// assignments, both in store order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OccasionsDoc {
    pub tags: Vec<OccasionTagLabel>,
    pub assignments: Vec<MatterOccasionLabel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LabelsDoc {
    pub schema_version: u32,
    pub versions: Versions,
    pub messages: Vec<MessageLabel>,
    pub conversations: Vec<ConversationLabel>,
    pub facts: Vec<FactLabel>,
    /// Additive KB fields: older payloads predate them, so both
    /// default to empty rather than failing the decode.
    #[serde(default)]
    pub persons: Vec<PersonLabel>,
    #[serde(default)]
    pub kb_matters: Vec<MatterLabel>,
    /// Additive occasion section, same rule: current builds always
    /// emit it; older payloads decode as empty.
    #[serde(default)]
    pub occasions: OccasionsDoc,
}

pub fn eval_labels_snapshot(store: &Store) -> Result<LabelsDoc, String> {
    store
        .with_conn(|conn| build(conn).map_err(|_| "labels query failed"))
        .ok_or("store inactive")?
        .map_err(str::to_string)
}

fn build(conn: &rusqlite::Connection) -> rusqlite::Result<LabelsDoc> {
    let messages = message_labels(conn)?;

    let mut conversations_stmt = conn.prepare(
        "SELECT conversation_id, message_count, last_date_sent
           FROM conversations ORDER BY conversation_id",
    )?;
    let conversations = conversations_stmt
        .query_map([], |row| {
            Ok(ConversationLabel {
                conversation_id: row.get(0)?,
                message_count: row.get(1)?,
                last_date_sent: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut facts_stmt = conn.prepare(
        "SELECT kind, subject, predicate, value, status, source, model_id,
                extraction_version, message_id, evidence, created_at_unix_ms,
                value_date, value_number
           FROM facts ORDER BY id",
    )?;
    let facts = facts_stmt
        .query_map([], |row| {
            let evidence: Option<serde_json::Value> = row
                .get::<_, String>(9)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok());
            Ok(FactLabel {
                kind: row.get(0)?,
                subject: row.get(1)?,
                predicate: row.get(2)?,
                value: row.get(3)?,
                status: row.get(4)?,
                source: row.get(5)?,
                model_id: row.get(6)?,
                extraction_version: row.get(7)?,
                message_id: row.get(8)?,
                evidence,
                created_at_unix_ms: row.get(10)?,
                value_date: row.get(11)?,
                value_number: row.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(LabelsDoc {
        schema_version: 1,
        versions: Versions::current(),
        messages,
        conversations,
        facts,
        persons: person_labels(conn)?,
        kb_matters: matter_labels(conn)?,
        occasions: occasion_labels(conn)?,
    })
}

/// The person book as labels: person and shared-mailbox entities in
/// entity-id order, each with its display name (the bare address for
/// shared mailboxes) and its address aliases in value order.
fn person_labels(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<PersonLabel>> {
    let mut entities_stmt = conn.prepare(
        "SELECT e.entity_id, e.type, COALESCE(p.display_name, sm.address, '')
           FROM entities e
           LEFT JOIN persons p ON p.entity_id = e.entity_id
           LEFT JOIN shared_mailboxes sm ON sm.entity_id = e.entity_id
          WHERE e.type IN ('person','shared_mailbox')
          ORDER BY e.entity_id",
    )?;
    let mut labels = entities_stmt
        .query_map([], |row| {
            Ok(PersonLabel {
                entity_id: row.get(0)?,
                person_type: row.get(1)?,
                display_name: row.get(2)?,
                addresses: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    {
        let mut aliases_stmt = conn.prepare(
            "SELECT value FROM entity_aliases
              WHERE entity_id = ?1 AND kind = 'address'
              ORDER BY value",
        )?;
        for label in &mut labels {
            let rows = aliases_stmt.query_map([label.entity_id], |row| row.get(0))?;
            label.addresses = rows.collect::<Result<Vec<_>, _>>()?;
        }
    }
    Ok(labels)
}

/// Every matter with its member conversations, both in id order.
fn matter_labels(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<MatterLabel>> {
    let mut matters_stmt =
        conn.prepare("SELECT m.entity_id, m.name, m.status FROM matters m ORDER BY m.entity_id")?;
    let mut labels = matters_stmt
        .query_map([], |row| {
            Ok(MatterLabel {
                entity_id: row.get(0)?,
                name: row.get(1)?,
                status: row.get(2)?,
                conversation_ids: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    {
        let mut members_stmt = conn.prepare(
            "SELECT conversation_id FROM matter_members
              WHERE matter_entity_id = ?1 ORDER BY conversation_id",
        )?;
        for label in &mut labels {
            let rows = members_stmt.query_map([label.entity_id], |row| row.get(0))?;
            label.conversation_ids = rows.collect::<Result<Vec<_>, _>>()?;
        }
    }
    Ok(labels)
}

fn message_labels(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<MessageLabel>> {
    let mut messages_stmt = conn.prepare(
        "SELECT m.rfc_message_id, m.message_id, m.mail_rowid, m.conversation_id,
                COALESCE(mb.origin, 'apple'), m.subject, m.sender, m.date_sent,
                m.body_state, me.state, me.fail_reason,
                cc.category, cc.source, cg.category, cg.source
           FROM messages m
           LEFT JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
           LEFT JOIN message_extractions me ON me.message_id = m.message_id
           LEFT JOIN classification_current cc
                  ON cc.message_id = m.message_id AND cc.kind = 'type'
           LEFT JOIN classification_current cg
                  ON cg.message_id = m.message_id AND cg.kind = 'gesture'
          ORDER BY m.mail_rowid",
    )?;
    let labels = messages_stmt
        .query_map([], |row| {
            Ok(MessageLabel {
                rfc_message_id: row.get(0)?,
                message_id: row.get(1)?,
                mail_rowid: row.get(2)?,
                conversation_id: row.get(3)?,
                origin: row.get(4)?,
                subject: row.get(5)?,
                sender: row.get(6)?,
                date_sent: row.get(7)?,
                body_state: row.get(8)?,
                extraction_state: row.get(9)?,
                fail_reason: row.get(10)?,
                classification: classification_label(row, 11)?,
                gesture: classification_label(row, 13)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(labels)
}

/// Build one classification label from a (category, source) column
/// pair; a null category means the kind-filtered join found no row.
fn classification_label(
    row: &rusqlite::Row<'_>,
    category_col: usize,
) -> rusqlite::Result<Option<ClassificationLabel>> {
    match row.get::<_, Option<String>>(category_col)? {
        Some(category) => Ok(Some(ClassificationLabel {
            category,
            source: row.get(category_col + 1)?,
        })),
        None => Ok(None),
    }
}

/// The occasion vocabulary via the store helper, assignments by
/// direct ordered read (the store exposes no assignment list helper).
fn occasion_labels(conn: &rusqlite::Connection) -> rusqlite::Result<OccasionsDoc> {
    let tags = list_occasion_tags(conn)?
        .into_iter()
        .map(|tag| OccasionTagLabel {
            id: tag.id,
            name: tag.name,
            origin: tag.origin,
        })
        .collect();
    let mut assignments_stmt = conn.prepare(
        "SELECT matter_entity_id, occasion_tag_id
           FROM matter_occasion_tags
          ORDER BY matter_entity_id, occasion_tag_id",
    )?;
    let assignments = assignments_stmt
        .query_map([], |row| {
            Ok(MatterOccasionLabel {
                matter_entity_id: row.get(0)?,
                occasion_tag_id: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(OccasionsDoc { tags, assignments })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::testdata::two_message_mbox;
    use crate::import::{import_mbox_bytes, MailboxKind};
    use crate::store::facts::{record_aggregate_facts, EvidenceSpan, Fact, FactSource, FactStatus};
    use crate::store::kb::facts::{record_verified_fact, Polarity, VerifiedFactIn};
    use crate::store::kb::rebuild_kb;
    use crate::store::ledger::{set_classification, ClassificationKind, ClassificationSource};
    use crate::store::occasions::create_occasion_tag;
    use crate::store::testutil::scratch;
    use crate::store::testutil::{crafted, ready_row};
    use std::path::PathBuf;

    fn labeled_store(tag: &str) -> (Store, PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        import_mbox_bytes(&store, &two_message_mbox(), tag, MailboxKind::Archive).unwrap();
        let reply_message_id: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT message_id FROM messages
                      WHERE rfc_message_id = 'reply@example.test'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
            })
            .unwrap();
        store
            .with_conn(|conn| {
                set_classification(
                    conn,
                    reply_message_id,
                    ClassificationKind::Type,
                    "receipt",
                    ClassificationSource::Model,
                    Some("gemma"),
                    Some("v1"),
                    Some(0.8),
                    2_000,
                )
                .unwrap();
            })
            .unwrap();
        store
            .with_conn(|conn| {
                record_aggregate_facts(
                    conn,
                    "builtin/test-layer",
                    1,
                    &[Fact {
                        kind: "contact_name".to_string(),
                        subject: "ann@example.test".to_string(),
                        predicate: "display_name".to_string(),
                        value: "Ann One".to_string(),
                        status: FactStatus::AutoAccepted,
                        evidence: vec![EvidenceSpan {
                            message_id: 1,
                            span: "Ann One".to_string(),
                        }],
                    }],
                    3_000,
                )
                .unwrap();
            })
            .unwrap();
        (store, dir)
    }

    #[test]
    fn snapshot_covers_messages_conversations_and_versions() {
        let (store, dir) = labeled_store("labels-shape");
        let doc = eval_labels_snapshot(&store).unwrap();

        assert_eq!(doc.schema_version, 1);
        assert_eq!(
            doc.versions,
            Versions {
                extraction_version: EXTRACTION_VERSION,
                layer0_version: LAYER0_VERSION,
                bodies_derivation_version: BODIES_DERIVATION_VERSION,
                mirror_derivation_version: MIRROR_DERIVATION_VERSION,
                typed_facts: TYPED_FACTS_VERSION,
            }
        );

        assert_eq!(doc.messages.len(), 2);
        // Import allocates mail_rowids descending, so ascending order
        // lists the reply (-2) before the root (-1).
        let (reply, root) = (&doc.messages[0], &doc.messages[1]);
        assert!(root.mail_rowid > reply.mail_rowid, "ORDER BY mail_rowid");
        assert_eq!(root.rfc_message_id.as_deref(), Some("root@example.test"));
        assert_eq!(reply.rfc_message_id.as_deref(), Some("reply@example.test"));
        assert_eq!(root.subject.as_deref(), Some("Root note"));
        assert_eq!(reply.subject.as_deref(), Some("Re: Root note"));
        assert_eq!(root.sender.as_deref(), Some("ann@example.test"));
        assert_eq!(reply.sender.as_deref(), Some("bob@example.test"));
        assert_eq!(root.date_sent, Some(1_740_060_245));
        assert_eq!(reply.date_sent, Some(1_740_128_400));
        for message in [root, reply] {
            assert_eq!(message.origin, "import");
            assert_eq!(message.body_state, "ready");
            assert_eq!(message.extraction_state, None);
            assert_eq!(message.fail_reason, None);
            assert!(message.message_id < 0, "import ids are negative");
            assert!(message.conversation_id.is_some());
        }
        assert_eq!(root.classification, None);
        assert_eq!(
            reply.classification,
            Some(ClassificationLabel {
                category: "receipt".to_string(),
                source: "model".to_string(),
            })
        );
        assert_eq!(root.gesture, None);
        assert_eq!(reply.gesture, None, "no gesture row -> null");
        assert_eq!(
            doc.occasions,
            OccasionsDoc::default(),
            "empty occasion tables -> empty arrays"
        );
        assert_eq!(
            serde_json::to_value(&doc).unwrap()["occasions"],
            serde_json::json!({ "tags": [], "assignments": [] }),
            "occasions serializes present, never null"
        );

        assert_eq!(doc.conversations.len(), 1, "reply threads under root");
        let conversation = &doc.conversations[0];
        assert_eq!(conversation.message_count, 2);
        assert_eq!(conversation.last_date_sent, Some(1_740_128_400));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_round_trips_fact_rows_with_parsed_evidence() {
        let (store, dir) = labeled_store("labels-facts");
        let doc = eval_labels_snapshot(&store).unwrap();
        assert_eq!(doc.facts.len(), 1);
        let fact = &doc.facts[0];
        assert_eq!(fact.kind, "contact_name");
        assert_eq!(fact.subject, "ann@example.test");
        assert_eq!(fact.predicate, "display_name");
        assert_eq!(fact.value, "Ann One");
        assert_eq!(fact.status, "auto_accepted");
        assert_eq!(fact.source, "model");
        assert_eq!(fact.model_id.as_deref(), Some("builtin/test-layer"));
        assert_eq!(fact.extraction_version, 1);
        assert_eq!(fact.message_id, None, "aggregate rows carry no stamp");
        assert_eq!(fact.created_at_unix_ms, 3_000);
        assert_eq!(
            fact.evidence,
            Some(serde_json::json!([{ "message_id": 1, "span": "Ann One" }]))
        );
        assert_eq!(fact.value_date, None, "legacy facts carry no typed value");
        assert_eq!(fact.value_number, None);
        let fact_json = &serde_json::to_value(&doc).unwrap()["facts"][0];
        assert!(
            fact_json.as_object().unwrap().contains_key("value_date"),
            "typed fields serialize present-as-null, never skipped"
        );
        assert_eq!(fact_json["value_date"], serde_json::Value::Null);
        assert_eq!(fact_json["value_number"], serde_json::Value::Null);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stored typed fact rides the wire: the deadline's ISO date and
    /// the amount's canonical decimal surface as value_date /
    /// value_number, the versions block carries the typed-facts stamp,
    /// and the schema_version stays untouched.
    #[test]
    fn snapshot_surfaces_typed_fact_values_additively() {
        let (store, dir) = crafted("labels-typed-facts");
        ready_row(
            &store,
            1,
            101,
            "The annual-report draft will be delivered by 8 May 2026. \
             The outstanding balance is $1,840.00.",
        );
        store
            .with_conn(|conn| rebuild_kb(conn, 1_000))
            .unwrap()
            .unwrap();
        store
            .with_conn(|conn| {
                record_verified_fact(
                    conn,
                    &VerifiedFactIn {
                        subject_entity_id: None,
                        subject_address: Some("someone@example.test"),
                        kind: "deadline",
                        predicate: "annual-report.delivery-date",
                        value: "8 May 2026",
                        value_date: Some("2026-05-08"),
                        value_number: None,
                        polarity: Polarity::Positive,
                        verbatim_date: Some("8 May 2026"),
                        evidence: EvidenceSpan {
                            message_id: 101,
                            span: "by 8 May 2026".to_string(),
                        },
                        source: FactSource::Model,
                        model_id: Some("test-model"),
                    },
                    0,
                    2_000,
                )
                .unwrap();
                record_verified_fact(
                    conn,
                    &VerifiedFactIn {
                        subject_entity_id: None,
                        subject_address: Some("someone@example.test"),
                        kind: "amount",
                        predicate: "account.balance",
                        value: "USD 1840.00",
                        value_date: None,
                        value_number: Some("1840.00"),
                        polarity: Polarity::Positive,
                        verbatim_date: None,
                        evidence: EvidenceSpan {
                            message_id: 101,
                            span: "$1,840.00".to_string(),
                        },
                        source: FactSource::Model,
                        model_id: Some("test-model"),
                    },
                    0,
                    2_100,
                )
                .unwrap();
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();

        let doc = eval_labels_snapshot(&store).unwrap();
        assert_eq!(doc.schema_version, 1, "additive fields never bump it");
        assert_eq!(
            doc.versions.typed_facts, TYPED_FACTS_VERSION,
            "the versions block carries the typed-facts stamp"
        );

        assert_eq!(doc.facts.len(), 2);
        let deadline = doc.facts.iter().find(|f| f.kind == "deadline").unwrap();
        assert_eq!(
            deadline.value_date.as_deref(),
            Some("2026-05-08"),
            "the ISO date rides through"
        );
        assert_eq!(deadline.value_number, None);
        let amount = doc.facts.iter().find(|f| f.kind == "amount").unwrap();
        assert_eq!(
            amount.value_number.as_deref(),
            Some("1840.00"),
            "the canonical decimal rides through"
        );
        assert_eq!(amount.value_date, None);

        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["facts"][0]["value_date"],
            serde_json::json!("2026-05-08")
        );
        assert_eq!(
            json["facts"][1]["value_number"],
            serde_json::json!("1840.00")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unparseable_evidence_degrades_to_null() {
        let (store, dir) = labeled_store("labels-evidence");
        store
            .with_conn(|conn| {
                conn.execute("UPDATE facts SET evidence = 'not json'", [])
                    .unwrap();
            })
            .unwrap();
        let doc = eval_labels_snapshot(&store).unwrap();
        assert_eq!(doc.facts[0].evidence, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A terminal extraction surfaces both its state and its
    /// fail_reason on the message label.
    #[test]
    fn terminal_extraction_surfaces_state_and_fail_reason() {
        let (store, dir) = labeled_store("labels-fail-reason");
        let root_message_id: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT message_id FROM messages
                      WHERE rfc_message_id = 'root@example.test'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                       (message_id, state, extraction_version, fail_reason,
                        created_at_unix_ms, updated_at_unix_ms)
                     VALUES (?1, 'terminal_failed', 1, 'transport', 4_000, 4_000)",
                    [root_message_id],
                )
                .unwrap();
            })
            .unwrap();
        let doc = eval_labels_snapshot(&store).unwrap();
        let root = doc
            .messages
            .iter()
            .find(|message| message.rfc_message_id.as_deref() == Some("root@example.test"))
            .unwrap();
        assert_eq!(root.extraction_state.as_deref(), Some("terminal_failed"));
        assert_eq!(root.fail_reason.as_deref(), Some("transport"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closed_store_is_a_fixed_error() {
        let dir = scratch("labels-closed");
        let store = Store::new(dir.join("anymatter.db"));
        assert_eq!(eval_labels_snapshot(&store).unwrap_err(), "store inactive");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The additive gesture + occasions fields: a gesture row rides
    /// beside the type row without multiplying messages, and the
    /// occasion vocabulary and assignments surface with all fields.
    #[test]
    fn snapshot_carries_gesture_and_occasions_additively() {
        let (store, dir) = labeled_store("labels-gesture");
        let reply_message_id: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT message_id FROM messages
                      WHERE rfc_message_id = 'reply@example.test'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        let tag = store
            .with_conn(|conn| {
                set_classification(
                    conn,
                    reply_message_id,
                    ClassificationKind::Gesture,
                    "thank-you",
                    ClassificationSource::User,
                    None,
                    None,
                    None,
                    2_500,
                )
                .unwrap();
                let tag = create_occasion_tag(conn, "Annual report", 5_000).unwrap();
                conn.execute(
                    "INSERT INTO matter_occasion_tags
                        (matter_entity_id, occasion_tag_id, source)
                     VALUES (9_007, ?1, 'user')",
                    [tag],
                )
                .unwrap();
                Ok::<_, rusqlite::Error>(tag)
            })
            .unwrap()
            .unwrap();

        let doc = eval_labels_snapshot(&store).unwrap();
        assert_eq!(
            doc.schema_version, 1,
            "additive fields never bump the version"
        );
        assert_eq!(
            doc.messages.len(),
            2,
            "kind-filtered joins never multiply message rows"
        );

        let find = |rfc: &str| {
            doc.messages
                .iter()
                .find(|message| message.rfc_message_id.as_deref() == Some(rfc))
                .unwrap()
        };
        let reply = find("reply@example.test");
        let root = find("root@example.test");
        assert_eq!(
            reply.classification,
            Some(ClassificationLabel {
                category: "receipt".to_string(),
                source: "model".to_string(),
            }),
            "classification stays the kind='type' row"
        );
        assert_eq!(
            reply.gesture,
            Some(ClassificationLabel {
                category: "thank-you".to_string(),
                source: "user".to_string(),
            })
        );
        assert_eq!(root.gesture, None);

        assert_eq!(
            doc.occasions,
            OccasionsDoc {
                tags: vec![OccasionTagLabel {
                    id: tag,
                    name: "Annual report".to_string(),
                    origin: "user".to_string(),
                }],
                assignments: vec![MatterOccasionLabel {
                    matter_entity_id: 9_007,
                    occasion_tag_id: tag,
                }],
            }
        );

        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["occasions"],
            serde_json::json!({
                "tags": [{ "id": tag, "name": "Annual report", "origin": "user" }],
                "assignments": [{ "matter_entity_id": 9_007, "occasion_tag_id": tag }],
            })
        );
        let reply_json = json["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["rfc_message_id"].as_str() == Some("reply@example.test"))
            .unwrap();
        assert_eq!(
            reply_json["classification"],
            serde_json::json!({ "category": "receipt", "source": "model" })
        );
        assert_eq!(
            reply_json["gesture"],
            serde_json::json!({ "category": "thank-you", "source": "user" })
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pre-KB labels JSON (no `persons` / `kb_matters` fields)
    /// decodes with both vecs empty and the schema_version untouched.
    #[test]
    fn old_payload_without_kb_fields_decodes_with_empty_vecs() {
        let old = serde_json::json!({
            "schema_version": 1,
            "versions": Versions::current(),
            "messages": [],
            "conversations": [],
            "facts": [],
        });
        let doc: LabelsDoc =
            serde_json::from_str(&old.to_string()).expect("old payload must decode");
        assert_eq!(doc.schema_version, 1);
        assert!(doc.persons.is_empty());
        assert!(doc.kb_matters.is_empty());
        assert_eq!(doc.occasions, OccasionsDoc::default());
        assert!(doc.messages.is_empty());
    }

    /// The additive KB fields: persons (with shared mailboxes) and
    /// filed matters populate from the kb tables, round-trip through
    /// serde JSON with their shapes intact, and leave the pinned
    /// schema_version untouched.
    #[test]
    fn snapshot_carries_kb_persons_and_matters_additively() {
        use crate::store::kb::matters::{create_matter, file_matter, KbSource};
        use crate::store::kb::testkit::{kbh, msg, rebuild, Msg};

        let k = kbh("labels-kb");
        k.store
            .with_conn(|conn| {
                for (rowid, sender, name, conversation) in [
                    (10, "alice@halcyon.com", Some("Alice Aster"), Some(30)),
                    (11, "bob@halcyon.com", Some("Bob Brier"), None),
                    (12, "noreply@news.halcyon.com", None, None),
                ] {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some(sender),
                            sender_name: name,
                            conversation,
                            date: 100,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        rebuild(&k);
        let matter = k
            .store
            .with_conn(|conn| {
                let matter =
                    create_matter(conn, "Estate transfer", "", 4_000, KbSource::User).unwrap();
                file_matter(conn, matter, 30, 4_100, KbSource::User).unwrap();
                Ok::<_, rusqlite::Error>(matter)
            })
            .unwrap()
            .unwrap();

        let doc = eval_labels_snapshot(&k.store).unwrap();
        assert_eq!(
            doc.schema_version, 1,
            "additive fields never bump the version"
        );

        let alice_id = doc
            .persons
            .iter()
            .find(|person| person.display_name == "Alice Aster")
            .unwrap()
            .entity_id;
        let shared = doc
            .persons
            .iter()
            .find(|person| person.person_type == "shared_mailbox")
            .unwrap();
        assert_eq!(shared.display_name, "noreply@news.halcyon.com");
        assert_eq!(
            shared.addresses,
            vec!["noreply@news.halcyon.com".to_string()]
        );
        let alice = doc
            .persons
            .iter()
            .find(|person| person.entity_id == alice_id)
            .unwrap();
        assert_eq!(alice.person_type, "person");
        assert_eq!(alice.addresses, vec!["alice@halcyon.com".to_string()]);
        assert_eq!(doc.persons.len(), 3, "two persons and one shared mailbox");

        assert_eq!(doc.kb_matters.len(), 1);
        assert_eq!(
            doc.kb_matters[0].entity_id, matter,
            "band ids serialize as plain integers"
        );
        assert_eq!(doc.kb_matters[0].name, "Estate transfer");
        assert_eq!(doc.kb_matters[0].status, "active");
        assert_eq!(doc.kb_matters[0].conversation_ids, vec![30]);

        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["persons"][0],
            serde_json::json!({
                "entity_id": alice_id,
                "person_type": "person",
                "display_name": "Alice Aster",
                "addresses": ["alice@halcyon.com"],
            })
        );
        assert_eq!(
            json["kb_matters"][0]["conversation_ids"],
            serde_json::json!([30])
        );
        let round_tripped: LabelsDoc =
            serde_json::from_value(serde_json::from_str(&json.to_string()).unwrap()).unwrap();
        assert_eq!(round_tripped.schema_version, doc.schema_version);
        assert_eq!(round_tripped.persons.len(), doc.persons.len());
        assert_eq!(
            round_tripped.kb_matters[0].conversation_ids,
            doc.kb_matters[0].conversation_ids
        );

        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }
}
