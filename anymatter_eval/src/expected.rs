//! Expected-side reader for a frozen manifest_eval.db: the scenario
//! identity, the query/answer join, and the email rows the eval grades
//! against. Read-only; expected answers stop here and never enter the
//! run record or any log.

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedQuery {
    pub id: String,
    pub question: String,
    /// Raw JSON as stored in the answers table; kept verbatim for the
    /// grading stage, never embedded in the run record.
    pub answer_json: String,
    pub refusal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedEmail {
    pub id: String,
    pub from_addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedManifest {
    pub scenario_id: String,
    pub world_hash: String,
    pub manifest_sha256: String,
    pub queries: Vec<ExpectedQuery>,
    pub emails: Vec<ExpectedEmail>,
}

pub fn read(path: &Path) -> Result<ExpectedManifest, ExpectedError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let scenario_id = meta_value(&conn, "scenario_id")?;
    let world_hash = meta_value(&conn, "world_hash")?;

    let mut query_stmt = conn.prepare(
        "SELECT q.id, q.question, a.answer, a.refusal
           FROM queries q JOIN answers a ON a.query_id = q.id
          ORDER BY q.id",
    )?;
    let queries = query_stmt
        .query_map([], |row| {
            Ok(ExpectedQuery {
                id: row.get(0)?,
                question: row.get(1)?,
                answer_json: row.get(2)?,
                refusal: row.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut email_stmt = conn.prepare("SELECT id, from_addr FROM emails ORDER BY id")?;
    let emails = email_stmt
        .query_map([], |row| {
            Ok(ExpectedEmail {
                id: row.get(0)?,
                from_addr: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ExpectedManifest {
        scenario_id,
        world_hash,
        manifest_sha256: manifest_sha256(path)?,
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

/// The domain used to mint the corpus Message-ID: the text after the
/// LAST '@' of the sender address (same rule as
/// `format::threading::sender_domain`).
pub fn sender_domain_of(from_addr: &str) -> &str {
    match from_addr.rsplit_once('@') {
        Some((_, domain)) => domain,
        None => from_addr,
    }
}

/// `<{email_id_lowercase}.{scenario_id}@{sender_domain}>` — the join
/// key matching LabelsDoc's `rfc_message_id`.
pub fn expected_rfc_message_id(email_id: &str, scenario_id: &str, from_addr: &str) -> String {
    format!(
        "<{}.{}@{}>",
        email_id.to_lowercase(),
        scenario_id,
        sender_domain_of(from_addr)
    )
}

/// The bracket-stripped form: LabelsDoc stores Message-IDs without the
/// angle brackets.
pub fn expected_rfc_message_id_bare(email_id: &str, scenario_id: &str, from_addr: &str) -> String {
    expected_rfc_message_id(email_id, scenario_id, from_addr)
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::mbox_io::read_mboxrd;
    use mail_parser::MessageParser;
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
        assert_eq!(manifest.queries.len(), 10, "frozen fixture has 10 queries");
        assert_eq!(manifest.emails.len(), 149, "frozen fixture has 149 emails");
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

    #[test]
    fn sha256_is_stable_hex() {
        let path = fixture_dir().join("manifest_eval.db");
        let first = manifest_sha256(&path).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(first, manifest_sha256(&path).unwrap());
    }

    #[test]
    fn join_key_lowercases_and_uses_last_at_domain() {
        assert_eq!(
            expected_rfc_message_id(
                "E001",
                "northlight-machine",
                "sarah.chen@northlightstudio.example"
            ),
            "<e001.northlight-machine@northlightstudio.example>"
        );
        assert_eq!(
            expected_rfc_message_id("E001", "northlight-machine", "weird@user@example.test"),
            "<e001.northlight-machine@example.test>",
            "domain is after the LAST @"
        );
        assert_eq!(
            expected_rfc_message_id_bare(
                "E001",
                "northlight-machine",
                "sarah.chen@northlightstudio.example"
            ),
            "e001.northlight-machine@northlightstudio.example"
        );
        assert_eq!(sender_domain_of("no-at-sign"), "no-at-sign");
    }

    /// The derived join keys must equal the Message-IDs actually minted
    /// into the frozen corpus: every fixture email cross-checked
    /// against the mbox wire form.
    #[test]
    fn fixture_join_keys_match_corpus_message_ids() {
        let manifest = fixture_manifest();
        let corpus = std::fs::read(fixture_dir().join("corpus.mbox")).unwrap();
        let mut wire_ids: Vec<String> = read_mboxrd(&corpus)
            .unwrap()
            .iter()
            .filter_map(|message| {
                let parsed = MessageParser::default().parse(&message.bytes)?;
                parsed.message_id().map(str::to_string)
            })
            .collect();
        wire_ids.sort_unstable();

        let mut derived: Vec<String> = manifest
            .emails
            .iter()
            .map(|email| {
                expected_rfc_message_id_bare(&email.id, &manifest.scenario_id, &email.from_addr)
            })
            .collect();
        derived.sort_unstable();

        assert_eq!(wire_ids, derived);
    }

    #[test]
    fn missing_manifest_file_is_an_error() {
        let err = read(Path::new("/nonexistent/anymatter-eval-manifest.db")).unwrap_err();
        assert!(matches!(err, ExpectedError::Db(_)));
    }
}
