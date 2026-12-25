//! Facts store: extracted knowledge as (kind, subject, predicate,
//! value) rows with provenance, plus per-message extraction
//! bookkeeping. Plain functions on `&Connection`. Callers supply
//! time so everything stays deterministic and testable without
//! Tauri.
//!
//! Rows carry no foreign key into the message store (keyed on the
//! stable mail message_id, never mail_rowid). Only a full store reset
//! deletes the knowledge.
//!
//! PRECEDENCE LAW: user decisions are final. A model write never
//! supersedes or modifies a row carrying user authority (source='user'
//! or a user status). The effective view resolves any user word
//! above every model row for the same (kind, subject, predicate).
//! Supersede scopes are narrow on purpose. Message-level extraction
//! retires only rows whose evidence cites that message. Aggregate
//! layers retire only their own model_id's rows; layers mining the
//! same key never clobber each other. 'superseded' rows stay as the
//! audit trail, never deleted.
//!
//! PRIVACY: `value` and evidence spans are message-derived text.
//! They live in the store and never reach logs, errors, or events.
//! Extraction `fail_reason` is a fixed code string only.

use std::fmt;
use std::str::FromStr;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub(crate) mod amount;
pub(crate) mod extraction;
pub(crate) mod lang;
pub(crate) mod layer0;
pub(crate) mod layer1;
pub(crate) mod typed;

/// Statuses a user decision may land on; the rest belong to the
/// extraction pipeline.
const USER_STATUSES: &str = "'user_confirmed','user_rejected','user_override'";
/// Statuses a model row may hold while still displacement-eligible.
const MODEL_LIVE_STATUSES: &str = "'candidate','auto_accepted'";

/// The per-message supersede scope, shared by the message-extraction
/// write and the verified-fact seam: prior live model rows for the
/// same key retire only when their evidence cites the message or
/// their `message_id` stamp names it.
pub(crate) const SUPERSEDE_MESSAGE_SCOPED_SQL: &str = "UPDATE facts SET status = 'superseded'
   WHERE kind = ?1 AND subject = ?2 AND predicate = ?3
     AND source = 'model'
     AND status IN ('candidate','auto_accepted')
     AND (EXISTS (SELECT 1 FROM json_each(facts.evidence) je
                   WHERE CAST(json_extract(je.value, '$.message_id') AS INTEGER) = ?4)
          OR facts.message_id = ?5)";

#[allow(dead_code)] // constructed only by tests; read-side mapping for legacy user rows
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactSource {
    Model,
    User,
}

impl FactSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::User => "user",
        }
    }
}

impl fmt::Display for FactSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FactSource {
    type Err = FactParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "model" => Ok(Self::Model),
            "user" => Ok(Self::User),
            _ => Err(FactParseError),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactStatus {
    Candidate,
    AutoAccepted,
    UserConfirmed,
    UserRejected,
    UserOverride,
    Superseded,
}

impl FactStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::AutoAccepted => "auto_accepted",
            Self::UserConfirmed => "user_confirmed",
            Self::UserRejected => "user_rejected",
            Self::UserOverride => "user_override",
            Self::Superseded => "superseded",
        }
    }
}

impl fmt::Display for FactStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FactStatus {
    type Err = FactParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "candidate" => Ok(Self::Candidate),
            "auto_accepted" => Ok(Self::AutoAccepted),
            "user_confirmed" => Ok(Self::UserConfirmed),
            "user_rejected" => Ok(Self::UserRejected),
            "user_override" => Ok(Self::UserOverride),
            "superseded" => Ok(Self::Superseded),
            _ => Err(FactParseError),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FactParseError;

impl fmt::Display for FactParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown fact status or source string")
    }
}

impl std::error::Error for FactParseError {}

/// One verbatim quote anchoring a fact to the message it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EvidenceSpan {
    pub(crate) message_id: i64,
    pub(crate) span: String,
}

/// An incoming fact. `record_model_facts_tx` honors `status`
/// (candidate, or auto_accepted for the deterministic layer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fact {
    pub(crate) kind: String,
    pub(crate) subject: String,
    pub(crate) predicate: String,
    pub(crate) value: String,
    pub(crate) status: FactStatus,
    pub(crate) evidence: Vec<EvidenceSpan>,
}

/// A stored fact row with every column; evidence parsed from its JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FactOutcome {
    pub(crate) id: i64,
    pub(crate) kind: String,
    pub(crate) subject: String,
    pub(crate) predicate: String,
    pub(crate) value: String,
    pub(crate) status: FactStatus,
    pub(crate) source: FactSource,
    pub(crate) model_id: Option<String>,
    pub(crate) extraction_version: i64,
    pub(crate) message_id: Option<i64>,
    pub(crate) evidence: Vec<EvidenceSpan>,
    pub(crate) created_at_unix_ms: i64,
    pub(crate) entity_id: Option<i64>,
    pub(crate) polarity: String,
    pub(crate) valid_from_unix_ms: Option<i64>,
    pub(crate) valid_to_unix_ms: Option<i64>,
    pub(crate) temporal_status: String,
}

/// One full fact row by id — the read-back shape for write paths
/// that must return exactly what landed.
pub(crate) fn fact_by_id(conn: &Connection, id: i64) -> rusqlite::Result<Option<FactOutcome>> {
    conn.query_row(
        "SELECT id, kind, subject, predicate, value, status, source, model_id,
                extraction_version, message_id, evidence, created_at_unix_ms, entity_id,
                polarity, valid_from_unix_ms, valid_to_unix_ms, temporal_status
           FROM facts WHERE id = ?1",
        params![id],
        map_fact_outcome,
    )
    .optional()
}

/// Land one message's model-extracted facts in a single transaction.
/// Supersede scope: prior live model rows for the same key whose
/// evidence cites THIS message or whose `message_id` stamp names it.
/// Empty-evidence rows (meta/topic/transaction) retire via the
/// stamp. Re-extracting message X retires only X's own rows.
/// Mention-shaped facts from different messages coexist. Other
/// layers' rows survive. `source_message_id` is the stamp's source:
/// the extraction write path passes the message it extracted. None
/// stamps nothing and disables the stamp leg of the supersede.
/// User-touched rows are never modified (the precedence law).
/// Incoming rows insert as source='model' at `version`, and the
/// message's extraction bookkeeping lands state='extracted'.
/// [`record_model_facts_tx`] on a caller-owned transaction is the
/// write path. The extraction tick lands its facts and advances its
/// cursor atomically, so a crash between the two can neither skip
/// nor double-process a message.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_model_facts_tx(
    tx: &rusqlite::Transaction<'_>,
    message_id: i64,
    source_message_id: Option<i64>,
    version: u64,
    model_id: Option<&str>,
    raw_output: Option<&str>,
    facts: &[Fact],
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    validate_model_statuses(facts)?;
    {
        let mut supersede = tx.prepare(SUPERSEDE_MESSAGE_SCOPED_SQL)?;
        for fact in facts {
            supersede.execute(params![
                fact.kind,
                fact.subject,
                fact.predicate,
                message_id,
                source_message_id
            ])?;
        }
        insert_model_rows(tx, source_message_id, model_id, version, facts, now_unix_ms)?;
    }
    tx.execute(
        "INSERT INTO message_extractions
           (message_id, state, extraction_version, model, raw_output,
            created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, 'extracted', ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(message_id) DO UPDATE SET
           state = 'extracted',
           extraction_version = excluded.extraction_version,
           model = excluded.model,
           raw_output = excluded.raw_output,
           fail_reason = NULL,
           updated_at_unix_ms = excluded.updated_at_unix_ms",
        params![
            message_id,
            version as i64,
            model_id,
            raw_output,
            now_unix_ms as i64
        ],
    )?;
    Ok(())
}

/// Stamp a message's extraction as terminally failed: state
/// 'terminal_failed' plus a FIXED-CODE `fail_reason` ('parse',
/// 'length', or 'transport') and the raw output for audit. Contrast
/// with retryable failures, which deliberately write NOTHING — with no
/// row, the message stays claimable by a later pass.
pub(crate) fn mark_extraction_terminal(
    conn: &Connection,
    message_id: i64,
    version: u64,
    fail_reason: &str,
    raw_output: Option<&str>,
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO message_extractions
           (message_id, state, extraction_version, fail_reason, raw_output,
            created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, 'terminal_failed', ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(message_id) DO UPDATE SET
           state = 'terminal_failed',
           extraction_version = excluded.extraction_version,
           fail_reason = excluded.fail_reason,
           raw_output = excluded.raw_output,
           updated_at_unix_ms = excluded.updated_at_unix_ms",
        params![
            message_id,
            version as i64,
            fail_reason,
            raw_output,
            now_unix_ms as i64
        ],
    )?;
    Ok(())
}

/// Land a deterministic/aggregate layer's facts: same insert shape as
/// message-level extraction but with no per-message bookkeeping, and a
/// layer-scoped supersede — only live model rows carrying THIS
/// model_id retire, so re-running the layer is idempotent while a
/// different layer (or message extraction) writing the same key leaves
/// these rows alone. All facts land in one transaction; rows sharing a
/// key within the batch coexist as live rows (multi-value facts such
/// as several display-name personas for one address).
pub(crate) fn record_aggregate_facts(
    conn: &Connection,
    model_id: &str,
    version: u64,
    facts: &[Fact],
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    validate_model_statuses(facts)?;
    let tx = conn.unchecked_transaction()?;
    {
        let mut supersede = tx.prepare(&format!(
            "UPDATE facts SET status = 'superseded'
              WHERE kind = ?1 AND subject = ?2 AND predicate = ?3
                AND source = 'model'
                AND status IN ({MODEL_LIVE_STATUSES})
                AND model_id = ?4"
        ))?;
        for fact in facts {
            supersede.execute(params![fact.kind, fact.subject, fact.predicate, model_id])?;
        }
        insert_model_rows(&tx, None, Some(model_id), version, facts, now_unix_ms)?;
    }
    tx.commit()
}

fn validate_model_statuses(facts: &[Fact]) -> rusqlite::Result<()> {
    for fact in facts {
        match fact.status {
            FactStatus::Candidate | FactStatus::AutoAccepted => {}
            _ => {
                return Err(rusqlite::Error::InvalidParameterName(
                    "model facts must land as candidate or auto_accepted".to_string(),
                ))
            }
        }
    }
    Ok(())
}

/// The supersede pass runs to completion before any insert, so same-key
/// facts inside one batch never retire each other.
fn insert_model_rows(
    tx: &rusqlite::Transaction<'_>,
    source_message_id: Option<i64>,
    model_id: Option<&str>,
    version: u64,
    facts: &[Fact],
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    let mut insert = tx.prepare(
        "INSERT INTO facts
           (kind, subject, predicate, value, status, source, model_id,
            extraction_version, message_id, evidence, created_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, 'model', ?6, ?7, ?8, ?9, ?10)",
    )?;
    for fact in facts {
        insert.execute(params![
            fact.kind,
            fact.subject,
            fact.predicate,
            fact.value,
            fact.status.as_str(),
            model_id,
            version as i64,
            source_message_id,
            evidence_json(&fact.evidence)?,
            now_unix_ms as i64
        ])?;
    }
    Ok(())
}

/// The effective view for every subject of a kind at once: the
/// precedence law resolved per (subject, predicate) by the canonical
/// SQL — the batch shape for callers classifying whole kinds, so the
/// law never gets re-implemented at the call site.
pub(crate) fn effective_facts_by_kind(
    conn: &Connection,
    kind: &str,
) -> rusqlite::Result<Vec<FactOutcome>> {
    let mut stmt = conn.prepare(&effective_sql(false, false))?;
    let rows = stmt.query_map(params![kind], map_fact_outcome)?;
    rows.collect()
}

/// Knowledge view over kind='contact_name': each address with its
/// best display name, a user word first, else the newest live model
/// row. Addresses whose newest user word is a rejection are absent.
pub(crate) fn contact_display_names(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut facts = effective_facts_by_kind(conn, "contact_name")?;
    // One predicate per address is the shape; if more ever appear,
    // user words outrank model rows, then the newest wins.
    facts.sort_by(|a, b| {
        user_word(b)
            .cmp(&user_word(a))
            .then(b.created_at_unix_ms.cmp(&a.created_at_unix_ms))
            .then(b.id.cmp(&a.id))
    });
    let mut seen = std::collections::HashSet::new();
    let mut names = Vec::new();
    for fact in facts {
        if seen.insert(fact.subject.clone()) {
            names.push((fact.subject, fact.value));
        }
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(names)
}

/// Own-identity personas across every own address, kind-wide: the
/// newest user persona per address, or — when no user word exists —
/// every live model persona (a mailbox with several signatures stays
/// multi-name). Superseded rows and addresses whose newest user word
/// is a rejection are absent.
pub(crate) fn own_identities(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT f.subject, f.value FROM facts f
          WHERE f.kind = 'own_identity'
            AND (
              (f.source = 'user' AND f.status IN ('user_confirmed','user_override')
                AND NOT EXISTS (SELECT 1 FROM facts u
                                 WHERE u.kind = f.kind AND u.subject = f.subject
                                   AND u.predicate = f.predicate
                                   AND u.source = 'user'
                                   AND u.status IN ('user_confirmed','user_rejected','user_override')
                                   AND (u.created_at_unix_ms, u.id) > (f.created_at_unix_ms, f.id)))
              OR
              (f.source = 'model' AND f.status IN ('candidate','auto_accepted')
                AND NOT EXISTS (SELECT 1 FROM facts u
                                 WHERE u.kind = f.kind AND u.subject = f.subject
                                   AND u.predicate = f.predicate
                                   AND u.source = 'user'
                                   AND u.status IN ('user_confirmed','user_rejected','user_override')))
            )
          ORDER BY f.subject, f.value",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut seen = std::collections::HashSet::new();
    let mut personas = Vec::new();
    for row in rows {
        let (address, name) = row?;
        if seen.insert((address.to_lowercase(), layer1::normalize_for_span(&name))) {
            personas.push((address, name));
        }
    }
    Ok(personas)
}

fn user_word(fact: &FactOutcome) -> bool {
    matches!(
        fact.status,
        FactStatus::UserConfirmed | FactStatus::UserOverride
    )
}

/// The precedence law as one SELECT. `kind` is always bound (?1).
/// Subject (?2) and predicate (?3) bind on demand. A row surfaces
/// when it is the newest user word for its predicate, or, when no
/// user word exists at all, the newest live model row.
fn effective_sql(bind_subject: bool, bind_predicate: bool) -> String {
    let subject_filter = if bind_subject {
        " AND f.subject = ?2"
    } else {
        ""
    };
    let predicate_filter = if bind_predicate {
        " AND f.predicate = ?3"
    } else {
        ""
    };
    format!(
        "SELECT f.id, f.kind, f.subject, f.predicate, f.value, f.status, f.source,
                f.model_id, f.extraction_version, f.message_id, f.evidence,
                f.created_at_unix_ms, f.entity_id, f.polarity, f.valid_from_unix_ms,
                f.valid_to_unix_ms, f.temporal_status
           FROM facts f
          WHERE f.kind = ?1{subject_filter}{predicate_filter}
            AND (
              (f.status IN ('user_confirmed','user_override')
                AND NOT EXISTS (SELECT 1 FROM facts u
                                 WHERE u.kind = f.kind AND u.subject = f.subject
                                   AND u.predicate = f.predicate
                                   AND u.status IN ({USER_STATUSES})
                                   AND (u.created_at_unix_ms, u.id) > (f.created_at_unix_ms, f.id)))
              OR
              (f.source = 'model' AND f.status IN ({MODEL_LIVE_STATUSES})
                AND NOT EXISTS (SELECT 1 FROM facts u
                                 WHERE u.kind = f.kind AND u.subject = f.subject
                                   AND u.predicate = f.predicate
                                   AND u.status IN ({USER_STATUSES}))
                AND NOT EXISTS (SELECT 1 FROM facts m
                                 WHERE m.kind = f.kind AND m.subject = f.subject
                                   AND m.predicate = f.predicate
                                   AND m.source = 'model'
                                   AND m.status IN ({MODEL_LIVE_STATUSES})
                                   AND (m.created_at_unix_ms, m.id) > (f.created_at_unix_ms, f.id)))
            )
          ORDER BY f.subject, f.predicate, f.created_at_unix_ms, f.id"
    )
}

fn map_fact_outcome(row: &rusqlite::Row<'_>) -> rusqlite::Result<FactOutcome> {
    let status: String = row.get(5)?;
    let source: String = row.get(6)?;
    let evidence: String = row.get(10)?;
    Ok(FactOutcome {
        id: row.get(0)?,
        kind: row.get(1)?,
        subject: row.get(2)?,
        predicate: row.get(3)?,
        value: row.get(4)?,
        status: parse_column(5, &status)?,
        source: parse_column(6, &source)?,
        model_id: row.get(7)?,
        extraction_version: row.get(8)?,
        message_id: row.get(9)?,
        evidence: parse_evidence(&evidence)?,
        created_at_unix_ms: row.get(11)?,
        entity_id: row.get(12)?,
        polarity: row.get(13)?,
        valid_from_unix_ms: row.get(14)?,
        valid_to_unix_ms: row.get(15)?,
        temporal_status: row.get(16)?,
    })
}

fn parse_column<T>(idx: usize, text: &str) -> rusqlite::Result<T>
where
    T: FromStr<Err = FactParseError>,
{
    T::from_str(text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

pub(crate) fn evidence_json(evidence: &[EvidenceSpan]) -> rusqlite::Result<String> {
    serde_json::to_string(evidence)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn parse_evidence(json: &str) -> rusqlite::Result<Vec<EvidenceSpan>> {
    serde_json::from_str(json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })
}

#[cfg(test)]
pub(crate) use tests::{live_facts, record_model_facts};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::rebuild::wipe_derived;
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    fn opened(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        (conn, dir)
    }

    fn fact(kind: &str, subject: &str, predicate: &str, value: &str) -> Fact {
        Fact {
            kind: kind.to_string(),
            subject: subject.to_string(),
            predicate: predicate.to_string(),
            value: value.to_string(),
            status: FactStatus::Candidate,
            evidence: vec![],
        }
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    fn status_of(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT status FROM facts WHERE id = ?1", [id], |r| r.get(0))
            .unwrap()
    }

    fn sole_id(conn: &Connection, value: &str) -> i64 {
        conn.query_row(
            "SELECT id FROM facts WHERE value = ?1 ORDER BY id LIMIT 1",
            [value],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// One extraction write in its own committed transaction — the
    /// test-only shape of the production caller-owned-transaction path.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_model_facts(
        conn: &Connection,
        message_id: i64,
        source_message_id: Option<i64>,
        version: u64,
        model_id: Option<&str>,
        raw_output: Option<&str>,
        facts: &[Fact],
        now_unix_ms: u64,
    ) -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        record_model_facts_tx(
            &tx,
            message_id,
            source_message_id,
            version,
            model_id,
            raw_output,
            facts,
            now_unix_ms,
        )?;
        tx.commit()
    }

    /// Raw-row audit view: every non-superseded row for one
    /// (kind, subject), user words and coexisting model rows included.
    pub(crate) fn live_facts(
        conn: &Connection,
        kind: &str,
        subject: &str,
    ) -> rusqlite::Result<Vec<FactOutcome>> {
        let mut stmt = conn.prepare(
            "SELECT id, kind, subject, predicate, value, status, source,
                model_id, extraction_version, message_id, evidence, created_at_unix_ms,
                entity_id, polarity, valid_from_unix_ms, valid_to_unix_ms, temporal_status
           FROM facts
          WHERE kind = ?1 AND subject = ?2 AND status != 'superseded'
          ORDER BY subject, predicate, created_at_unix_ms, id",
        )?;
        let rows = stmt.query_map(params![kind, subject], map_fact_outcome)?;
        rows.collect()
    }

    /// The effective view narrowed to one subject, composed from the
    /// kind-wide production read.
    fn effective_for_subject(
        conn: &Connection,
        kind: &str,
        subject: &str,
    ) -> rusqlite::Result<Vec<FactOutcome>> {
        Ok(effective_facts_by_kind(conn, kind)?
            .into_iter()
            .filter(|fact| fact.subject == subject)
            .collect())
    }

    /// Turn an existing row into a user word: exactly the status and
    /// recency stamp a user decision carries.
    fn set_user_status(conn: &Connection, fact_id: i64, status: FactStatus, now_unix_ms: u64) {
        let changed = conn
            .execute(
                "UPDATE facts SET status = ?1, created_at_unix_ms = ?2 WHERE id = ?3",
                params![status.as_str(), now_unix_ms as i64, fact_id],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    /// A user-authored row as it exists in the store: source='user',
    /// no model, no extraction version.
    fn insert_user_fact(conn: &Connection, fact: &Fact, status: FactStatus, now_unix_ms: u64) {
        conn.execute(
            "INSERT INTO facts
               (kind, subject, predicate, value, status, source, model_id,
                extraction_version, evidence, created_at_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'user', NULL, 0, ?6, ?7)",
            params![
                fact.kind,
                fact.subject,
                fact.predicate,
                fact.value,
                status.as_str(),
                evidence_json(&fact.evidence).unwrap(),
                now_unix_ms as i64
            ],
        )
        .unwrap();
    }

    #[test]
    fn status_and_source_strings_round_trip() {
        for (status, text) in [
            (FactStatus::Candidate, "candidate"),
            (FactStatus::AutoAccepted, "auto_accepted"),
            (FactStatus::UserConfirmed, "user_confirmed"),
            (FactStatus::UserRejected, "user_rejected"),
            (FactStatus::UserOverride, "user_override"),
            (FactStatus::Superseded, "superseded"),
        ] {
            assert_eq!(status.to_string(), text);
            assert_eq!(FactStatus::from_str(text).unwrap(), status);
        }
        for (source, text) in [(FactSource::Model, "model"), (FactSource::User, "user")] {
            assert_eq!(source.to_string(), text);
            assert_eq!(FactSource::from_str(text).unwrap(), source);
        }
        assert!(FactStatus::from_str("guessed").is_err());
        assert!(FactSource::from_str("agent").is_err());
    }

    #[test]
    fn model_then_model_supersedes_old_row_new_is_effective() {
        let (conn, dir) = opened("model-supersedes");
        let span = |quote: &str| EvidenceSpan {
            message_id: 1001,
            span: quote.to_string(),
        };
        let first = Fact {
            evidence: vec![span("old quote")],
            ..fact("contact_name", "a@example.test", "display_name", "Old Name")
        };
        let second = Fact {
            evidence: vec![span("new quote")],
            ..fact("contact_name", "a@example.test", "display_name", "New Name")
        };
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[first],
            1_000,
        )
        .unwrap();
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[second],
            2_000,
        )
        .unwrap();

        let superseded_id = sole_id(&conn, "Old Name");
        assert_eq!(status_of(&conn, superseded_id), "superseded");
        let superseded_evidence: String = conn
            .query_row(
                "SELECT evidence FROM facts WHERE id = ?1",
                [superseded_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            superseded_evidence,
            r#"[{"message_id":1001,"span":"old quote"}]"#
        );

        let effective = effective_for_subject(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "New Name");
        assert_eq!(effective[0].status, FactStatus::Candidate);
        assert_eq!(effective[0].source, FactSource::Model);
        assert_eq!(effective[0].extraction_version, 2);
        assert_eq!(effective[0].evidence, vec![span("new quote")]);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two messages writing the same key coexist as live rows; a
    /// re-extraction of one message retires only that message's own
    /// prior rows — the per-message supersede scope.
    #[test]
    fn per_message_supersede_two_messages_coexist() {
        let (conn, dir) = opened("per-message-supersede");
        let span = |message_id: i64, quote: &str| EvidenceSpan {
            message_id,
            span: quote.to_string(),
        };
        let from = |message_id: i64, value: &str| Fact {
            evidence: vec![span(message_id, value)],
            ..fact("contact_name", "a@example.test", "display_name", value)
        };
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[from(1001, "one")],
            1_000,
        )
        .unwrap();
        record_model_facts(
            &conn,
            1002,
            Some(1002),
            1,
            Some("gemma-x"),
            None,
            &[from(1002, "two")],
            2_000,
        )
        .unwrap();

        let live = live_facts(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["one", "two"],
            "both messages' facts stay live"
        );

        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[from(1001, "one-again")],
            3_000,
        )
        .unwrap();
        let live = live_facts(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["two", "one-again"],
            "only message 1001's old row retired"
        );
        assert_eq!(count(&conn, "facts"), 3, "superseded row kept as audit");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Meta/topic/transaction facts carry empty evidence: a
    /// re-extraction of the same message retires the old generation
    /// via the `message_id` stamp, so a version bump leaves no live
    /// ghosts in the raw-material view.
    #[test]
    fn re_extraction_retires_empty_evidence_rows_via_message_id_stamp() {
        let (conn, dir) = opened("stamp-supersede");
        let meta = |lang: &str| fact("message_meta", "1001", "language", lang);
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[meta("en")],
            1_000,
        )
        .unwrap();
        let stamped: Option<i64> = conn
            .query_row("SELECT message_id FROM facts WHERE value = 'en'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stamped, Some(1001), "the stamp landed on the inserted row");

        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[meta("fr")],
            2_000,
        )
        .unwrap();
        assert_eq!(status_of(&conn, sole_id(&conn, "en")), "superseded");
        let live = live_facts(&conn, "message_meta", "1001").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["fr"],
            "the v1 empty-evidence row no longer surfaces"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Aggregate layers supersede only their own model_id's rows: a
    /// different layer writing the same key coexists, a re-run of the
    /// layer retires exactly its prior rows, and a message-level
    /// extraction retires aggregate rows only when their evidence
    /// cites that message.
    #[test]
    fn aggregate_supersede_is_layer_scoped() {
        let (conn, dir) = opened("aggregate-layer-scoped");
        let span = |quote: &str| EvidenceSpan {
            message_id: 1001,
            span: quote.to_string(),
        };
        let keyed = |value: &str| Fact {
            evidence: vec![span(value)],
            ..fact("contact_name", "a@example.test", "display_name", value)
        };
        record_aggregate_facts(&conn, "builtin/layer0-v1", 1, &[keyed("layer0")], 1_000).unwrap();
        record_aggregate_facts(&conn, "builtin/other-v1", 1, &[keyed("other")], 2_000).unwrap();
        let live = live_facts(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["layer0", "other"],
            "different layers coexist on the same key"
        );

        record_aggregate_facts(&conn, "builtin/layer0-v1", 2, &[keyed("layer0-v2")], 3_000)
            .unwrap();
        let live = live_facts(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["other", "layer0-v2"],
            "the re-run retired only layer0's own row"
        );

        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "message-level",
            )],
            4_000,
        )
        .unwrap();
        let live = live_facts(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(
            live.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["message-level"],
            "rows citing message 1001 retired by its re-extraction"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn aggregate_write_never_touches_user_rows() {
        let (conn, dir) = opened("aggregate-user-wins");
        insert_user_fact(
            &conn,
            &fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "User Name",
            ),
            FactStatus::UserConfirmed,
            1_000,
        );
        record_aggregate_facts(
            &conn,
            "builtin/layer0-v1",
            1,
            &[fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "Layer Name",
            )],
            2_000,
        )
        .unwrap();
        assert_eq!(
            status_of(&conn, sole_id(&conn, "User Name")),
            "user_confirmed"
        );
        let effective = effective_for_subject(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "User Name");
        assert_eq!(effective[0].source, FactSource::User);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_after_user_never_touches_user_row() {
        let (conn, dir) = opened("model-after-user");
        insert_user_fact(
            &conn,
            &fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "User Name",
            ),
            FactStatus::UserConfirmed,
            1_000,
        );
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "Model Name",
            )],
            2_000,
        )
        .unwrap();

        assert_eq!(
            status_of(&conn, sole_id(&conn, "User Name")),
            "user_confirmed"
        );
        let effective = effective_for_subject(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "User Name");
        assert_eq!(effective[0].source, FactSource::User);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Re-landing the same version's extraction supersedes the
    /// displaced rows and inserts fresh ones: the table keeps every
    /// generation as the audit trail, and the effective view stays
    /// deduplicated.
    #[test]
    fn identical_rewrite_keeps_effective_view_deduplicated() {
        let (conn, dir) = opened("identical-rewrite");
        for now in [1_000, 2_000] {
            record_model_facts(
                &conn,
                1001,
                Some(1001),
                1,
                Some("builtin/layer0-v1"),
                None,
                &[fact("topic", "1001", "topic", "fixture-topic")],
                now,
            )
            .unwrap();
        }

        assert_eq!(count(&conn, "facts"), 2);
        let effective = effective_for_subject(&conn, "topic", "1001").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "fixture-topic");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_reject_hides_model_and_model_write_cannot_revive() {
        let (conn, dir) = opened("user-reject");
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "fixture-topic")],
            1_000,
        )
        .unwrap();
        let model_row = sole_id(&conn, "fixture-topic");
        set_user_status(&conn, model_row, FactStatus::UserRejected, 2_000);
        assert_eq!(
            effective_for_subject(&conn, "topic", "1001").unwrap(),
            Vec::<FactOutcome>::new()
        );

        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "revival-attempt")],
            3_000,
        )
        .unwrap();
        assert_eq!(
            status_of(&conn, model_row),
            "user_rejected",
            "the rejected row keeps its user word"
        );
        assert_eq!(
            effective_for_subject(&conn, "topic", "1001").unwrap(),
            Vec::<FactOutcome>::new(),
            "no model row beats a user word"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn promoted_candidate_outranks_later_model_rows() {
        let (conn, dir) = opened("promote-beats-model");
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "first-model")],
            1_000,
        )
        .unwrap();
        set_user_status(
            &conn,
            sole_id(&conn, "first-model"),
            FactStatus::UserConfirmed,
            2_000,
        );
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "second-model")],
            3_000,
        )
        .unwrap();

        let effective = effective_for_subject(&conn, "topic", "1001").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "first-model");
        assert_eq!(effective[0].status, FactStatus::UserConfirmed);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_facts_must_land_as_candidate_or_auto_accepted() {
        let (conn, dir) = opened("model-status-validation");
        let auto = Fact {
            status: FactStatus::AutoAccepted,
            ..fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "Layer Name",
            )
        };
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("builtin/layer0-v1"),
            None,
            &[auto],
            1_000,
        )
        .unwrap();
        let effective = effective_for_subject(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(effective[0].status, FactStatus::AutoAccepted);

        let bogus = Fact {
            status: FactStatus::UserConfirmed,
            ..fact("contact_name", "b@example.test", "display_name", "Smuggled")
        };
        assert!(
            record_model_facts(&conn, 1002, Some(1002), 1, None, None, &[bogus], 2_000).is_err(),
            "nothing lands, so no extraction bookkeeping either"
        );
        let smuggled: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM facts WHERE subject = 'b@example.test'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(smuggled, 0);
        let bookkeeping: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message_extractions WHERE message_id = 1002",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bookkeeping, 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn contact_display_names_prefers_user_then_newest_model() {
        let (conn, dir) = opened("contact-names");
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[
                fact("contact_name", "a@example.test", "display_name", "Old Name"),
                fact(
                    "contact_name",
                    "b@example.test",
                    "display_name",
                    "Only Name",
                ),
                fact(
                    "contact_name",
                    "c@example.test",
                    "display_name",
                    "Rejected Name",
                ),
            ],
            1_000,
        )
        .unwrap();
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "New Name",
            )],
            2_000,
        )
        .unwrap();
        set_user_status(
            &conn,
            sole_id(&conn, "Rejected Name"),
            FactStatus::UserRejected,
            3_000,
        );
        insert_user_fact(
            &conn,
            &fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "Final Name",
            ),
            FactStatus::UserOverride,
            4_000,
        );

        assert_eq!(
            contact_display_names(&conn).unwrap(),
            vec![
                ("a@example.test".to_string(), "Final Name".to_string()),
                ("b@example.test".to_string(), "Only Name".to_string()),
            ]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn own_identities_keep_model_personas_and_honor_user_words() {
        let (conn, dir) = opened("own-identities");
        record_aggregate_facts(
            &conn,
            "builtin/layer0-v1",
            1,
            &[
                fact("own_identity", "me@x.test", "display_name", "Rollo Dupont"),
                fact("own_identity", "me@x.test", "display_name", "Lex"),
                fact("own_identity", "alt@x.test", "display_name", "R. Dupont"),
                fact("own_identity", "gone@x.test", "display_name", "Ghost"),
            ],
            1_000,
        )
        .unwrap();
        assert_eq!(
            own_identities(&conn).unwrap(),
            vec![
                ("alt@x.test".to_string(), "R. Dupont".to_string()),
                ("gone@x.test".to_string(), "Ghost".to_string()),
                ("me@x.test".to_string(), "Lex".to_string()),
                ("me@x.test".to_string(), "Rollo Dupont".to_string()),
            ]
        );

        // A layer re-run supersedes its own rows per address and lands
        // a fresh persona set (Lex dropped, Rolloy added).
        record_aggregate_facts(
            &conn,
            "builtin/layer0-v1",
            1,
            &[
                fact("own_identity", "me@x.test", "display_name", "Rollo Dupont"),
                fact("own_identity", "me@x.test", "display_name", "Rolloy"),
            ],
            1_500,
        )
        .unwrap();
        assert_eq!(
            own_identities(&conn).unwrap(),
            vec![
                ("alt@x.test".to_string(), "R. Dupont".to_string()),
                ("gone@x.test".to_string(), "Ghost".to_string()),
                ("me@x.test".to_string(), "Rollo Dupont".to_string()),
                ("me@x.test".to_string(), "Rolloy".to_string()),
            ]
        );

        // A user rejection hides one address; a user word on another
        // replaces its model personas.
        set_user_status(
            &conn,
            sole_id(&conn, "Ghost"),
            FactStatus::UserRejected,
            2_000,
        );
        insert_user_fact(
            &conn,
            &fact(
                "own_identity",
                "alt@x.test",
                "display_name",
                "Official Name",
            ),
            FactStatus::UserOverride,
            3_000,
        );
        assert_eq!(
            own_identities(&conn).unwrap(),
            vec![
                ("alt@x.test".to_string(), "Official Name".to_string()),
                ("me@x.test".to_string(), "Rollo Dupont".to_string()),
                ("me@x.test".to_string(), "Rolloy".to_string()),
            ]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn record_model_facts_stamps_extraction_bookkeeping() {
        let (conn, dir) = opened("extraction-bookkeeping");
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "fixture-topic")],
            1_000,
        )
        .unwrap();
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-y"),
            None,
            &[fact("topic", "1001", "topic", "re-derived")],
            2_000,
        )
        .unwrap();
        let (state, version, model, created, updated): (String, i64, Option<String>, i64, i64) =
            conn.query_row(
                "SELECT state, extraction_version, model, created_at_unix_ms, updated_at_unix_ms
                   FROM message_extractions WHERE message_id = 1001",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            (state.as_str(), version, model.as_deref(), created, updated),
            ("extracted", 2, Some("gemma-y"), 1_000, 2_000)
        );

        record_model_facts(&conn, 1002, Some(1002), 1, None, None, &[], 3_000).unwrap();
        let (state, model): (String, Option<String>) = conn
            .query_row(
                "SELECT state, model FROM message_extractions WHERE message_id = 1002",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), model), ("extracted", None));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn record_model_facts_lands_raw_output_on_upsert() {
        let (conn, dir) = opened("raw-output");
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            1,
            Some("gemma-x"),
            Some(r#"{"language":"en"}"#),
            &[fact("topic", "1001", "topic", "fixture-topic")],
            1_000,
        )
        .unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT raw_output FROM message_extractions WHERE message_id = 1001",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw.as_deref(), Some(r#"{"language":"en"}"#));

        record_model_facts(
            &conn,
            1001,
            Some(1001),
            2,
            Some("gemma-x"),
            None,
            &[],
            2_000,
        )
        .unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT raw_output FROM message_extractions WHERE message_id = 1001",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, None, "the upsert overwrites with the new value");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn record_model_facts_upsert_clears_stale_fail_reason() {
        let (conn, dir) = opened("extracted-clears-fail-reason");
        mark_extraction_terminal(&conn, 1001, 3, "parse", Some("not json"), 1_000).unwrap();
        record_model_facts(
            &conn,
            1001,
            Some(1001),
            4,
            Some("gemma-x"),
            None,
            &[fact("topic", "1001", "topic", "fixture-topic")],
            2_000,
        )
        .unwrap();
        let row: (String, i64, Option<String>) = conn
            .query_row(
                "SELECT state, extraction_version, fail_reason
                   FROM message_extractions WHERE message_id = 1001",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            ("extracted".to_string(), 4, None),
            "the re-extracted row drops the terminal row's stale fail_reason"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mark_extraction_terminal_stamps_state_reason_and_raw() {
        let (conn, dir) = opened("terminal-failed");
        mark_extraction_terminal(&conn, 1001, 1, "parse", Some("not json"), 1_000).unwrap();
        let row: (String, i64, Option<String>, Option<String>, i64, i64) = conn
            .query_row(
                "SELECT state, extraction_version, fail_reason, raw_output,
                        created_at_unix_ms, updated_at_unix_ms
                   FROM message_extractions WHERE message_id = 1001",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "terminal_failed".to_string(),
                1,
                Some("parse".to_string()),
                Some("not json".to_string()),
                1_000,
                1_000
            )
        );

        // Upserts an earlier successful extraction: the terminal stamp
        // wins, preserving created_at.
        record_model_facts(
            &conn,
            1002,
            Some(1002),
            1,
            Some("gemma-x"),
            None,
            &[fact("topic", "1002", "topic", "fixture-topic")],
            2_000,
        )
        .unwrap();
        mark_extraction_terminal(&conn, 1002, 2, "length", None, 3_000).unwrap();
        let row: (String, i64, Option<String>, i64, i64) = conn
            .query_row(
                "SELECT state, extraction_version, fail_reason,
                        created_at_unix_ms, updated_at_unix_ms
                   FROM message_extractions WHERE message_id = 1002",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "terminal_failed".to_string(),
                2,
                Some("length".to_string()),
                2_000,
                3_000
            )
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_schema_creates_facts_tables_with_check_constraints() {
        let (conn, dir) = opened("facts-checks");
        for table in ["facts", "message_extractions"] {
            assert_eq!(count(&conn, table), 0, "table {table} exists");
        }
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            schema::SCHEMA_VERSION
        );
        assert!(conn
            .execute(
                "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                    extraction_version, created_at_unix_ms)
                 VALUES ('k','s','p','v','guessed','model',1,1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                    extraction_version, created_at_unix_ms)
                 VALUES ('k','s','p','v','candidate','agent',1,1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO message_extractions (message_id, state, extraction_version,
                                                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES (1,'vanished',1,1,1)",
                [],
            )
            .is_err());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The derived wipe leaves import mail rows in place (their
    /// derivation is not stale by construction) and authored facts and
    /// extraction bookkeeping survive it untouched.
    #[test]
    fn facts_and_extractions_survive_derived_wipe() {
        let (conn, dir) = opened("wipe-survival");
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
             VALUES (-1, 'import://wipe-survival', 'acct', 'Wipe Survival', 'archive', 'import')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id) VALUES (-1, -1, -1)",
            [],
        )
        .unwrap();
        record_model_facts(
            &conn,
            -1,
            Some(-1),
            1,
            Some("gemma-x"),
            None,
            &[fact("topic", "-1", "topic", "import-topic")],
            1_000,
        )
        .unwrap();
        insert_user_fact(
            &conn,
            &fact(
                "contact_name",
                "a@example.test",
                "display_name",
                "User Name",
            ),
            FactStatus::UserConfirmed,
            2_000,
        );

        wipe_derived(&conn).unwrap();

        assert_eq!(count(&conn, "messages"), 1);
        assert_eq!(count(&conn, "facts"), 2);
        assert_eq!(count(&conn, "message_extractions"), 1);
        let effective = effective_for_subject(&conn, "contact_name", "a@example.test").unwrap();
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].value, "User Name");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_reset_still_deletes_facts() {
        let dir = scratch("reset-deletes-facts");
        let db = dir.join("anymatter.db");
        let store = Store::new(db);
        store.ensure_open(1_000).unwrap();
        store
            .with_conn(|conn| {
                insert_user_fact(
                    conn,
                    &fact(
                        "contact_name",
                        "a@example.test",
                        "display_name",
                        "User Name",
                    ),
                    FactStatus::UserConfirmed,
                    1_000,
                );
            })
            .unwrap();
        assert_eq!(store.with_conn(|conn| count(conn, "facts")).unwrap(), 1);

        store.reset(2_000).unwrap();
        assert_eq!(store.with_conn(|conn| count(conn, "facts")).unwrap(), 0);
        assert_eq!(
            store
                .with_conn(|conn| count(conn, "message_extractions"))
                .unwrap(),
            0
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
