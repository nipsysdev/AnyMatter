//! Expected-side reader for a frozen manifest_eval.db: the scenario
//! identity, the query/answer join, and the email rows the eval grades
//! against. Read-only; expected answers stop here and never enter the
//! run record or any log.
//!
//! # Trap questions and the hybrid refusal answer
//!
//! (2026-10-07, spec-112-corpus-v2.md §6, ruling 1.) A trap query's
//! expected shape — `refusal: true` on the query row plus the prose
//! annex the model appends ("I don't have any messages with Bob Reyes
//! that mention…") — is intended honest behavior, not a scorer defect:
//! the lookup short-circuits at the trap entity and the answer states
//! the miss together with what the reader does have. Grading semantics
//! for refusal queries are unchanged by corpus v2.

use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ExpectedError {
    #[error("sqlite: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest meta is missing '{0}'")]
    MissingMeta(&'static str),
    #[error("manifest predates schema 2 — re-render the scenario")]
    LegacySchema,
    #[error("unparseable date_utc {0:?} — the row cannot mint a Message-ID")]
    BadDate(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedQuery {
    pub id: String,
    pub question: String,
    /// Raw JSON as stored in the answers table; kept verbatim for the
    /// grading stage, never embedded in the run record.
    pub answer_json: String,
    pub refusal: bool,
    /// The locked-drawer marker: checkpoint-only, excluded from
    /// default runs. A manifest predating the column (schema 3) reads
    /// as all-core — old scenarios stay runnable against new code.
    pub drawer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedEmail {
    pub id: String,
    pub from_addr: String,
    /// The manifest's class label (personal, newsletter, transactional,
    /// notification, calendar, automated) — seed-side material.
    pub class: String,
    /// The mailbox the emission split placed this email in
    /// (archive | sent).
    pub mailbox: String,
    /// The email's UTC timestamp (RFC 3339) — the seed-side recency
    /// window input.
    pub date_utc: String,
    /// True when the sender address resolves to a person entity — the
    /// OOO-skip input for sender-class seeding.
    pub sender_is_person: bool,
    /// The manifest's list flag — one of the inputs the shared
    /// Message-ID minting keys on.
    pub is_mailing_list: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedManifest {
    pub scenario_id: String,
    pub world_hash: String,
    pub manifest_sha256: String,
    /// The corpus generation the manifest's human bodies came from
    /// (meta `bodies_vintage`). None on manifests from before the
    /// row existed — such runs ride the legacy vintage bucket.
    pub bodies_vintage: Option<u64>,
    pub queries: Vec<ExpectedQuery>,
    pub emails: Vec<ExpectedEmail>,
}

pub fn read(path: &Path) -> Result<ExpectedManifest, ExpectedError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let scenario_id = meta_value(&conn, "scenario_id")?;
    let world_hash = meta_value(&conn, "world_hash")?;

    // The drawer column arrived with schema 4; a schema-3 manifest
    // (an older scenario dir) has none, and every query reads as
    // core. The SELECT names the column only when it exists so the
    // prepare cannot fail on the older shape.
    let drawer_column = queries_drawer_column(&conn)?;
    let mut query_stmt = conn.prepare(&format!(
        "SELECT q.id, q.question, a.answer, a.refusal{} FROM queries q JOIN answers a ON a.query_id = q.id ORDER BY q.id",
        if drawer_column { ", q.drawer" } else { "" }
    ))?;
    let queries = query_stmt
        .query_map([], |row| {
            Ok(ExpectedQuery {
                id: row.get(0)?,
                question: row.get(1)?,
                answer_json: row.get(2)?,
                refusal: row.get::<_, i64>(3)? != 0,
                drawer: drawer_column && row.get::<_, i64>(4)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    reject_legacy_emails_table(&conn)?;
    let mut email_stmt = conn.prepare(
        "SELECT e.id, e.from_addr, e.class, e.mailbox, e.date_utc, e.is_mailing_list,
                EXISTS(SELECT 1 FROM entity_aliases a
                        JOIN entities en ON en.canonical_id = a.entity_id
                       WHERE a.alias = e.from_addr AND en.type = 'person')
           FROM emails e ORDER BY e.id",
    )?;
    let emails = email_stmt
        .query_map([], |row| {
            Ok(ExpectedEmail {
                id: row.get(0)?,
                from_addr: row.get(1)?,
                class: row.get(2)?,
                mailbox: row.get(3)?,
                date_utc: row.get(4)?,
                is_mailing_list: row.get::<_, i64>(5)? != 0,
                sender_is_person: row.get::<_, i64>(6)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ExpectedManifest {
        scenario_id,
        world_hash,
        manifest_sha256: manifest_sha256(path)?,
        bodies_vintage: meta_value_opt(&conn, "bodies_vintage")?
            .and_then(|value| value.parse::<u64>().ok()),
        queries,
        emails,
    })
}

fn meta_value(conn: &Connection, key: &'static str) -> Result<String, ExpectedError> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .map_err(|_| ExpectedError::MissingMeta(key))
}

/// Tolerant meta read for additive rows: a manifest without the row
/// (or with a value that no longer parses) reads as None.
fn meta_value_opt(conn: &Connection, key: &str) -> Result<Option<String>, ExpectedError> {
    match conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get::<_, String>(0)
    }) {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// The email query selects the schema-2 `mailbox` column; a v1
/// manifest (a legacy scenario dir) lacks it and would die inside
/// rusqlite with a cryptic prepare error. Gate on column presence
/// instead, and when the emails table exists without the column say
/// plainly that the manifest predates schema 2 and needs a re-render.
/// A manifest with no emails table at all keeps the raw sqlite error
/// from the query itself.
fn reject_legacy_emails_table(conn: &Connection) -> Result<(), ExpectedError> {
    let mut stmt = conn.prepare("PRAGMA table_info(emails)")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !columns.is_empty() && !columns.iter().any(|name| name == "mailbox") {
        return Err(ExpectedError::LegacySchema);
    }
    Ok(())
}

/// Whether the queries table carries the schema-4 drawer column.
fn queries_drawer_column(conn: &Connection) -> Result<bool, ExpectedError> {
    let mut stmt = conn.prepare("PRAGMA table_info(queries)")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(columns.iter().any(|name| name == "drawer"))
}

pub fn manifest_sha256(path: &Path) -> Result<String, ExpectedError> {
    let bytes = std::fs::read(path)?;
    Ok(hex(&Sha256::digest(&bytes)))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// `<{id-left}@{sender_domain}>` — the join key matching LabelsDoc's
/// `rfc_message_id`, minted by the same single function the emission
/// layer uses (`format::threading::message_id_from_parts`), so no
/// second id shape exists to drift. A `date_utc` that will not parse
/// is an error, never a silent epoch fallback.
#[allow(clippy::too_many_arguments)]
pub fn expected_rfc_message_id(
    email_id: &str,
    scenario_id: &str,
    from_addr: &str,
    sender_is_person: bool,
    is_mailing_list: bool,
    date_utc: &str,
) -> Result<String, ExpectedError> {
    let date = chrono::DateTime::<chrono::FixedOffset>::parse_from_rfc3339(date_utc)
        .map(|instant| instant.with_timezone(&chrono::Utc))
        .map_err(|_| ExpectedError::BadDate(date_utc.to_string()))?;
    Ok(crate::format::threading::message_id_from_parts(
        scenario_id,
        email_id,
        from_addr,
        sender_is_person,
        is_mailing_list,
        date,
    ))
}

/// The bracket-stripped form: LabelsDoc stores Message-IDs without the
/// angle brackets.
#[allow(clippy::too_many_arguments)]
pub fn expected_rfc_message_id_bare(
    email_id: &str,
    scenario_id: &str,
    from_addr: &str,
    sender_is_person: bool,
    is_mailing_list: bool,
    date_utc: &str,
) -> Result<String, ExpectedError> {
    Ok(expected_rfc_message_id(
        email_id,
        scenario_id,
        from_addr,
        sender_is_person,
        is_mailing_list,
        date_utc,
    )?
    .trim_start_matches('<')
    .trim_end_matches('>')
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::mbox_io::read_mboxrd;
    use mail_parser::MessageParser;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine")
    }

    fn fixture_manifest() -> ExpectedManifest {
        read(&fixture_dir().join("manifest_eval.db")).unwrap()
    }

    #[test]
    fn fixture_meta_and_join_are_complete() {
        let manifest = fixture_manifest();
        assert_eq!(manifest.scenario_id, "northlight-machine");
        assert!(!manifest.world_hash.is_empty());
        assert_eq!(
            manifest.bodies_vintage,
            Some(3),
            "the frozen fixture carries its corpus vintage"
        );
        let drawer: Vec<&ExpectedQuery> = manifest
            .queries
            .iter()
            .filter(|query| query.drawer)
            .collect();
        assert_eq!(
            manifest.queries.len() - drawer.len(),
            35,
            "the frozen fixture's core set is untouched by the drawer"
        );
        assert_eq!(
            drawer.len(),
            7,
            "the frozen fixture carries the locked drawer"
        );
        assert_eq!(
            drawer
                .iter()
                .map(|query| query.id.as_str())
                .collect::<Vec<_>>(),
            vec!["Q36", "Q37", "Q38", "Q39", "Q40", "Q41", "Q42"],
            "drawer rows are the appended Q36-Q42 block"
        );
        assert_eq!(manifest.emails.len(), 175, "frozen fixture has 175 emails");
        for query in &manifest.queries {
            assert!(!query.id.is_empty());
            assert!(!query.question.is_empty());
            assert!(
                !query.answer_json.is_empty(),
                "every query has an answer row"
            );
        }
        assert!(manifest.queries.iter().any(|q| q.refusal));
    }

    /// The seed-side projection over the frozen manifest: mailbox split
    /// (155 archive / 13 sent), every class label known, and the OOO
    /// trio — automated class from person senders — flagged as the
    /// skip case the payload builder keys on.
    #[test]
    fn fixture_email_projection_carries_class_mailbox_and_person_flag() {
        let manifest = fixture_manifest();
        let by_mailbox: BTreeMap<String, usize> =
            manifest
                .emails
                .iter()
                .fold(BTreeMap::new(), |mut counts, email| {
                    *counts.entry(email.mailbox.clone()).or_insert(0) += 1;
                    counts
                });
        assert_eq!(
            by_mailbox.get("archive").copied(),
            Some(161),
            "archive holds the non-owner mail"
        );
        assert_eq!(
            by_mailbox.get("sent").copied(),
            Some(14),
            "owner-sent mail (eleven originals plus the DSN-wrapped externals)"
        );
        let classes: BTreeSet<&str> = manifest
            .emails
            .iter()
            .map(|email| email.class.as_str())
            .collect();
        assert_eq!(
            classes,
            BTreeSet::from([
                "automated",
                "calendar",
                "newsletter",
                "notification",
                "personal",
                "transactional"
            ])
        );
        let ooo: Vec<&ExpectedEmail> = manifest
            .emails
            .iter()
            .filter(|email| email.class == "automated" && email.sender_is_person)
            .collect();
        assert_eq!(
            ooo.iter()
                .map(|email| email.id.as_str())
                .collect::<Vec<_>>(),
            vec!["E082", "E083", "E084"],
            "the three person auto-replies are the OOO fixtures"
        );
    }

    #[test]
    fn sha256_is_stable_hex() {
        let path = fixture_dir().join("manifest_eval.db");
        let first = manifest_sha256(&path).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(first, manifest_sha256(&path).unwrap());
    }

    #[test]
    fn join_key_mints_the_shared_id_shapes() {
        // A person sender always lands in one of the three client
        // fingerprint families, with the RHS on the sender domain.
        let person = expected_rfc_message_id(
            "E001",
            "northlight-machine",
            "sarah.chen@northlightstudio.example",
            true,
            false,
            "2025-06-01T12:00:00+00:00",
        )
        .unwrap();
        assert!(
            person.ends_with("@northlightstudio.example>")
                && !person.contains("northlight-machine"),
            "person ids carry a client fingerprint, not the scenario literal: {person}"
        );
        // Domain is after the LAST '@'.
        assert_eq!(
            crate::format::threading::sender_domain("weird@user@example.test"),
            "example.test"
        );
        // The daemon stamp keys on the bounce instant.
        let dsn = expected_rfc_message_id(
            "E045",
            "northlight-machine",
            "mailer-daemon@meridianbank.example",
            false,
            false,
            "2025-03-04T05:06:07+00:00",
        )
        .unwrap();
        assert!(
            dsn.starts_with("<20250304050607."),
            "daemon ids stamp the instant: {dsn}"
        );
        assert!(dsn.ends_with("@meridianbank.example>"));
        let queue_id = dsn
            .trim_start_matches("<20250304050607.")
            .trim_end_matches("@meridianbank.example>");
        assert_eq!(queue_id.len(), 11);
        assert!(
            queue_id
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
            "Postfix queue ids are upper alnum: {queue_id}"
        );
        let list = expected_rfc_message_id(
            "E030",
            "northlight-machine",
            "fieldnotes@fieldnotesweekly.example",
            false,
            true,
            "2025-01-15T09:30:00+00:00",
        )
        .unwrap();
        assert!(
            list.starts_with("<fieldnotesweekly.20250115.")
                && list.ends_with("@fieldnotesweekly.example>"),
            "list posts carry the list-manager stamp: {list}"
        );
        let bare = expected_rfc_message_id_bare(
            "E001",
            "northlight-machine",
            "sarah.chen@northlightstudio.example",
            true,
            false,
            "2025-06-01T12:00:00+00:00",
        )
        .unwrap();
        assert!(!bare.starts_with('<') && !bare.ends_with('>'));
        // An unparseable date errors loudly; no epoch fallback exists.
        let bad = expected_rfc_message_id(
            "E001",
            "northlight-machine",
            "sarah.chen@northlightstudio.example",
            true,
            false,
            "not-a-date",
        );
        assert!(matches!(bad, Err(ExpectedError::BadDate(_))));
    }

    /// The derived join keys must equal the Message-IDs actually minted
    /// into the frozen corpus: every fixture email cross-checked
    /// against the wire — both mbox files, since the owner's sent mail
    /// lives in sent.mbox.
    #[test]
    fn fixture_join_keys_match_corpus_message_ids() {
        let manifest = fixture_manifest();
        let dir = fixture_dir();
        let mut wire: Vec<String> = ["corpus.mbox", "sent.mbox"]
            .iter()
            .flat_map(|name| read_mboxrd(&std::fs::read(dir.join(name)).unwrap()).unwrap())
            .filter_map(|message| {
                let parsed = MessageParser::default().parse(&message.bytes)?;
                parsed.message_id().map(str::to_string)
            })
            .collect();
        wire.sort_unstable();

        let mut derived: Vec<String> = manifest
            .emails
            .iter()
            .map(|email| {
                expected_rfc_message_id_bare(
                    &email.id,
                    &manifest.scenario_id,
                    &email.from_addr,
                    email.sender_is_person,
                    email.is_mailing_list,
                    &email.date_utc,
                )
                .unwrap()
            })
            .collect();
        derived.sort_unstable();

        assert_eq!(wire, derived);
    }

    #[test]
    fn missing_manifest_file_is_an_error() {
        let err = read(Path::new("/nonexistent/anymatter-eval-manifest.db")).unwrap_err();
        assert!(matches!(err, ExpectedError::Db(_)));
    }

    /// A v1 manifest (emails without the schema-2 mailbox column) is
    /// refused with the re-render instruction, not a raw rusqlite
    /// prepare error.
    #[test]
    fn manifest_without_the_mailbox_column_is_rejected_clearly() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-legacy-manifest-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manifest_eval.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta VALUES ('scenario_id', 'legacy'), ('world_hash', 'h');
                 CREATE TABLE queries (id TEXT PRIMARY KEY, question TEXT);
                 CREATE TABLE answers (query_id TEXT, answer TEXT, refusal INTEGER);
                 CREATE TABLE emails (id TEXT PRIMARY KEY, class TEXT);",
            )
            .unwrap();
        }
        let err = read(&path).unwrap_err();
        assert!(matches!(err, ExpectedError::LegacySchema));
        let text = err.to_string();
        assert!(
            text.contains("predates schema 2") && text.contains("re-render"),
            "error names the condition and the fix: {text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A schema-3 manifest (queries before the drawer column) reads as
    /// all-core, so an older scenario dir stays runnable against
    /// current code instead of dying on the missing column.
    #[test]
    fn manifest_without_the_drawer_column_reads_all_core() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-schema3-manifest-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("manifest_eval.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta VALUES ('scenario_id', 's3'), ('world_hash', 'h');
                 CREATE TABLE queries (id TEXT PRIMARY KEY, question TEXT);
                 CREATE TABLE answers (query_id TEXT PRIMARY KEY, answer TEXT, refusal INTEGER NOT NULL);
                 INSERT INTO queries VALUES ('Q01', 'q');
                 INSERT INTO answers VALUES ('Q01', '{\"count\": 2}', 0);
                 CREATE TABLE emails (
                    id TEXT PRIMARY KEY, from_addr TEXT, class TEXT, mailbox TEXT,
                    date_utc TEXT, is_mailing_list INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO emails VALUES ('E001', 'a@b.example', 'personal', 'archive',
                    '2025-01-01T00:00:00+00:00', 0);
                 CREATE TABLE entities (canonical_id TEXT PRIMARY KEY, name TEXT NOT NULL,
                    type TEXT NOT NULL, role TEXT, organization_id TEXT);
                 CREATE TABLE entity_aliases (id INTEGER PRIMARY KEY, entity_id TEXT NOT NULL,
                    alias TEXT NOT NULL, source_email_id TEXT);",
            )
            .unwrap();
        }
        let manifest = read(&path).unwrap();
        assert_eq!(manifest.queries.len(), 1);
        assert!(!manifest.queries[0].drawer, "schema 3 has no drawer rows");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
