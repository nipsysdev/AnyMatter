//! Truth-side reader: loads the scoring IR's ground truth (`model::Truth`)
//! from a frozen `manifest_eval.db`. Read-only; mirrors `expected`
//! conventions (read-only open, meta lookups, file-byte SHA-256).

use crate::expected::{expected_rfc_message_id_bare, manifest_sha256};
use crate::score::model::{
    self, Flags, TruthEmail, TruthEntity, TruthMatter, TruthQuery, TruthThread,
};
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum TruthError {
    #[error("sqlite: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest meta is missing '{0}'")]
    MissingMeta(&'static str),
    #[error("hashing the manifest file: {0}")]
    Hash(#[from] crate::expected::ExpectedError),
}

/// Load the manifest's ground truth, filling every `Truth` field. The
/// RFC Message-ID join key is recomputed bare per email (same rule as
/// `expected::expected_rfc_message_id_bare`).
///
/// Two reconstruction choices, because the manifest persists less than
/// the world:
///
/// *Threads*: the manifest has no threads table — threads are rebuilt by
/// grouping `emails.thread_id`, members ordered by `date_utc` (RFC 3339
/// with a fixed offset, so byte order is chronological) then id. Kind is
/// derived: a one-email group is `singleton`; larger groups are reported
/// as `chain`, the canonical multi-email kind, because chain/fork/broken
/// are indistinguishable from the manifest alone and no scorer
/// special-cases them (see `model::TruthThread`).
///
/// *Mentions*: the world's per-person mention list (`appears_in`) is not
/// persisted as a table (it survives only inside `traps.note` prose), so
/// `mentioned_in` is the union of `entity_aliases.source_email_id` pins
/// across the entity's alias rows — the emails where a specific alias
/// form is designated.
pub fn load_truth(manifest_path: &Path) -> Result<model::Truth, TruthError> {
    let conn = Connection::open_with_flags(manifest_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let scenario_id = meta_value(&conn, "scenario_id")?;
    let world_hash = meta_value(&conn, "world_hash")?;
    let rows = email_rows(&conn)?;
    let emails = truth_emails(&rows, &scenario_id);
    let threads = truth_threads(&rows);
    let matters = truth_matters(&conn)?;
    let entities = truth_entities(&conn)?;
    let queries = truth_queries(&conn)?;

    Ok(model::Truth {
        scenario_id,
        world_hash,
        manifest_sha256: manifest_sha256(manifest_path)?,
        emails,
        threads,
        matters,
        entities,
        queries,
    })
}

struct EmailRow {
    id: String,
    class: String,
    is_mailing_list: i64,
    is_otp: i64,
    spam: i64,
    thread_id: String,
    from_addr: String,
    date_utc: String,
}

fn meta_value(conn: &Connection, key: &'static str) -> Result<String, TruthError> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .map_err(|_| TruthError::MissingMeta(key))
}

fn email_rows(conn: &Connection) -> Result<Vec<EmailRow>, TruthError> {
    let mut stmt = conn.prepare(
        "SELECT id, class, is_mailing_list, is_otp, spam_flag, thread_id, from_addr, date_utc
           FROM emails
          ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(EmailRow {
            id: row.get(0)?,
            class: row.get(1)?,
            is_mailing_list: row.get(2)?,
            is_otp: row.get(3)?,
            spam: row.get(4)?,
            thread_id: row.get(5)?,
            from_addr: row.get(6)?,
            date_utc: row.get(7)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(TruthError::from)
}

fn truth_emails(rows: &[EmailRow], scenario_id: &str) -> Vec<TruthEmail> {
    rows.iter()
        .map(|row| TruthEmail {
            rfc_message_id: expected_rfc_message_id_bare(&row.id, scenario_id, &row.from_addr),
            id: row.id.clone(),
            class: row.class.clone(),
            flags: Flags {
                is_mailing_list: row.is_mailing_list != 0,
                is_otp: row.is_otp != 0,
                spam: row.spam != 0,
            },
            thread_id: row.thread_id.clone(),
        })
        .collect()
}

fn truth_threads(rows: &[EmailRow]) -> Vec<TruthThread> {
    let mut grouped: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for row in rows {
        grouped
            .entry(row.thread_id.as_str())
            .or_default()
            .push((row.date_utc.as_str(), row.id.as_str()));
    }
    grouped
        .into_iter()
        .map(|(id, mut members)| {
            members.sort_unstable();
            let emails: Vec<String> = members
                .into_iter()
                .map(|(_, email_id)| email_id.to_owned())
                .collect();
            TruthThread {
                id: id.to_owned(),
                kind: derived_thread_kind(emails.len()).to_owned(),
                emails,
            }
        })
        .collect()
}

/// The manifest cannot distinguish the multi-email kinds; see
/// `load_truth` for the full rationale.
fn derived_thread_kind(email_count: usize) -> &'static str {
    if email_count == 1 {
        "singleton"
    } else {
        "chain"
    }
}

fn truth_matters(conn: &Connection) -> Result<Vec<TruthMatter>, TruthError> {
    let mut id_stmt = conn.prepare("SELECT id FROM matters ORDER BY id")?;
    let matter_ids = id_stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut link_stmt = conn.prepare("SELECT matter_id, email_id FROM matter_emails")?;
    let mut links: HashMap<String, HashSet<String>> = HashMap::new();
    let link_rows = link_stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for (matter_id, email_id) in link_rows.collect::<Result<Vec<_>, _>>()? {
        links.entry(matter_id).or_default().insert(email_id);
    }
    Ok(matter_ids
        .into_iter()
        .map(|id| TruthMatter {
            emails: links.remove(&id).unwrap_or_default(),
            id,
        })
        .collect())
}

fn truth_entities(conn: &Connection) -> Result<Vec<TruthEntity>, TruthError> {
    let mut alias_stmt =
        conn.prepare("SELECT entity_id, alias, source_email_id FROM entity_aliases ORDER BY id")?;
    let mut aliases: HashMap<String, (Vec<String>, HashSet<String>)> = HashMap::new();
    let alias_rows = alias_stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    for (entity_id, alias, source_email_id) in alias_rows.collect::<Result<Vec<_>, _>>()? {
        let (alias_list, mentioned_in) = aliases.entry(entity_id).or_default();
        if !alias_list.contains(&alias) {
            alias_list.push(alias);
        }
        if let Some(email_id) = source_email_id {
            mentioned_in.insert(email_id);
        }
    }

    let mut trap_stmt = conn.prepare("SELECT DISTINCT entity_id FROM traps")?;
    let trap_ids: HashSet<String> = trap_stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;

    let mut entity_stmt =
        conn.prepare("SELECT canonical_id, name, type FROM entities ORDER BY canonical_id")?;
    let entity_rows = entity_stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    Ok(entity_rows
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(canonical_id, name, entity_type)| {
            let (aliases, mentioned_in) = aliases.remove(&canonical_id).unwrap_or_default();
            TruthEntity {
                trap: trap_ids.contains(&canonical_id),
                canonical_id,
                entity_type,
                name,
                aliases,
                mentioned_in,
            }
        })
        .collect())
}

fn truth_queries(conn: &Connection) -> Result<Vec<TruthQuery>, TruthError> {
    let mut stmt = conn.prepare(
        "SELECT q.id, a.answer, a.refusal
           FROM queries q
           LEFT JOIN answers a ON a.query_id = q.id
          ORDER BY q.id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    })?;
    Ok(rows
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(query_id, answer, refusal)| {
            let answer_json = answer
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok());
            let expected_count = answer_json
                .as_ref()
                .and_then(|value: &serde_json::Value| value.get("count"))
                .and_then(serde_json::Value::as_i64);
            TruthQuery {
                query_id,
                refusal: refusal.unwrap_or(0) != 0,
                expected_count,
                answer_json,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::path::PathBuf;

    const SCENARIO: &str = "truth-fixture";

    fn id_set<const N: usize>(ids: [&str; N]) -> HashSet<String> {
        ids.into_iter().map(str::to_owned).collect()
    }

    // Mirrors manifest::tables DDL so the fixture is a faithful
    // manifest_eval.db shape (reader under test, not the writer).
    const DDL: &str = "
CREATE TABLE emails (
    id TEXT PRIMARY KEY,
    class TEXT NOT NULL,
    is_mailing_list INTEGER NOT NULL,
    is_otp INTEGER NOT NULL,
    spam_flag INTEGER NOT NULL,
    thread_id TEXT NOT NULL,
    from_addr TEXT NOT NULL,
    to_addrs TEXT NOT NULL,
    subject TEXT NOT NULL,
    date_utc TEXT NOT NULL
);
CREATE TABLE matters (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL
);
CREATE TABLE matter_emails (
    matter_id TEXT NOT NULL,
    email_id TEXT NOT NULL,
    is_primary INTEGER NOT NULL
);
CREATE TABLE matter_threads (
    matter_id TEXT NOT NULL,
    thread_id TEXT NOT NULL
);
CREATE TABLE entities (
    canonical_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    role TEXT,
    organization_id TEXT
);
CREATE TABLE entity_aliases (
    id INTEGER PRIMARY KEY,
    entity_id TEXT NOT NULL,
    alias TEXT NOT NULL,
    source_email_id TEXT
);
CREATE TABLE traps (
    entity_id TEXT NOT NULL,
    note TEXT NOT NULL
);
CREATE TABLE value_tables (
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE queries (
    id TEXT PRIMARY KEY,
    question TEXT NOT NULL,
    lookup_rule TEXT NOT NULL,
    tie_break TEXT,
    expected_refusal INTEGER NOT NULL,
    answer_shape TEXT
);
CREATE TABLE answers (
    query_id TEXT PRIMARY KEY,
    answer TEXT NOT NULL,
    refusal INTEGER NOT NULL
);
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
PRAGMA user_version = 1;
";

    fn temp_manifest(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anymatter-truth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("manifest_eval.db")
    }

    fn write_fixture(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(DDL).unwrap();
        let mut email = conn
            .prepare(
                "INSERT INTO emails
                    (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                     from_addr, to_addrs, subject, date_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .unwrap();
        // E1 carries the LATER date with the smaller id: the thread's
        // email order must come out date-ascending, not id-ascending.
        email
            .execute(params![
                "E1",
                "personal",
                0,
                0,
                0,
                "t1",
                "sarah@north.example",
                "bob@client.example",
                "Re: Draft",
                "2026-01-02T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E2",
                "transactional",
                0,
                1,
                0,
                "t1",
                "alerts@bank.example",
                "sarah@north.example",
                "Re: Draft",
                "2026-01-01T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E3",
                "newsletter",
                1,
                0,
                1,
                "t2",
                "news@list.example",
                "sarah@north.example",
                "Weekly digest",
                "2026-01-03T09:00:00+00:00"
            ])
            .unwrap();

        conn.execute(
            "INSERT INTO matters (id, name) VALUES ('m1', 'Engagement draft')",
            [],
        )
        .unwrap();
        for (email_id, is_primary) in [("E1", 1), ("E2", 0), ("E3", 0)] {
            conn.execute(
                "INSERT INTO matter_emails (matter_id, email_id, is_primary) VALUES ('m1', ?1, ?2)",
                params![email_id, is_primary],
            )
            .unwrap();
        }
        for thread_id in ["t1", "t2"] {
            conn.execute(
                "INSERT INTO matter_threads (matter_id, thread_id) VALUES ('m1', ?1)",
                params![thread_id],
            )
            .unwrap();
        }

        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p2', 'Bob Reyes', 'person')",
            [],
        )
        .unwrap();
        // Same alias pinned to two emails is exactly what the writer
        // emits for a multi-pin alias surface.
        let aliases = [
            ("p1", "Sarah Chen", None::<&str>),
            ("p1", "S. Chen", Some("E1")),
            ("p1", "S. Chen", Some("E2")),
            ("p2", "Bob Reyes", Some("E3")),
        ];
        for (entity_id, alias, source) in aliases {
            conn.execute(
                "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
                params![entity_id, alias, source],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO traps (entity_id, note) VALUES ('p2', 'expected_refusal target; designated: E3')",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_count', 'How many emails name S. Chen?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_trap', 'Who is Bob Reyes?', '[]', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_count', '{\"count\": 2}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_trap', '{\"entity\": \"p2\"}', 1)",
            [],
        )
        .unwrap();

        for (key, value) in [
            ("scenario_id", SCENARIO),
            ("world_hash", "0123456789abcdef"),
            ("schema_version", "1"),
            ("generator", "anymatter_eval render"),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
        }
    }

    #[test]
    fn loads_every_truth_field_from_a_minimal_manifest() {
        let path = temp_manifest("full");
        write_fixture(&path);
        let truth = load_truth(&path).unwrap();

        assert_eq!(truth.scenario_id, SCENARIO);
        assert_eq!(truth.world_hash, "0123456789abcdef");
        assert_eq!(truth.manifest_sha256.len(), 64);
        assert!(truth.manifest_sha256.chars().all(|c| c.is_ascii_hexdigit()));

        assert_eq!(
            truth
                .emails
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["E1", "E2", "E3"]
        );
        assert_eq!(
            truth.emails[0].rfc_message_id, "e1.truth-fixture@north.example",
            "bare join key: lowercase id, no angle brackets, domain after the last @"
        );
        assert_eq!(
            truth.emails[1].rfc_message_id,
            "e2.truth-fixture@bank.example"
        );
        assert_eq!(
            truth.emails[2].rfc_message_id,
            "e3.truth-fixture@list.example"
        );
        assert_eq!(truth.emails[0].class, "personal");
        assert_eq!(
            truth.emails[0].flags,
            Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false
            }
        );
        assert!(truth.emails[1].flags.is_otp);
        assert!(!truth.emails[1].flags.is_mailing_list);
        assert!(!truth.emails[1].flags.spam);
        assert!(truth.emails[2].flags.is_mailing_list);
        assert!(truth.emails[2].flags.spam);
        assert_eq!(truth.emails[0].thread_id, "t1");
        assert_eq!(truth.emails[2].thread_id, "t2");

        assert_eq!(truth.threads.len(), 2);
        assert_eq!(truth.threads[0].id, "t1");
        assert_eq!(truth.threads[0].kind, "chain");
        assert_eq!(truth.threads[0].emails, ["E2", "E1"], "date-ascending");
        assert_eq!(truth.threads[1].id, "t2");
        assert_eq!(truth.threads[1].kind, "singleton");
        assert_eq!(truth.threads[1].emails, ["E3"]);

        assert_eq!(truth.matters.len(), 1);
        assert_eq!(truth.matters[0].id, "m1");
        assert_eq!(truth.matters[0].emails, id_set(["E1", "E2", "E3"]));

        assert_eq!(truth.entities.len(), 2);
        let sarah = &truth.entities[0];
        assert_eq!(sarah.canonical_id, "p1");
        assert_eq!(sarah.entity_type, "person");
        assert_eq!(sarah.name, "Sarah Chen");
        assert_eq!(sarah.aliases, ["Sarah Chen", "S. Chen"], "pins dedupe");
        assert!(!sarah.trap);
        assert_eq!(sarah.mentioned_in, id_set(["E1", "E2"]));
        let bob = &truth.entities[1];
        assert_eq!(bob.canonical_id, "p2");
        assert!(bob.trap, "a traps row marks the entity");
        assert_eq!(bob.aliases, ["Bob Reyes"]);
        assert_eq!(bob.mentioned_in, id_set(["E3"]));

        assert_eq!(truth.queries.len(), 2);
        let count_query = &truth.queries[0];
        assert_eq!(count_query.query_id, "q_count");
        assert!(!count_query.refusal);
        assert_eq!(count_query.expected_count, Some(2));
        assert_eq!(
            count_query.answer_json,
            Some(serde_json::json!({ "count": 2 }))
        );
        let refusal_query = &truth.queries[1];
        assert_eq!(refusal_query.query_id, "q_trap");
        assert!(refusal_query.refusal);
        assert_eq!(refusal_query.expected_count, None);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_scenario_id_meta_is_an_error() {
        let path = temp_manifest("meta");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        assert!(matches!(err, TruthError::MissingMeta("scenario_id")));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_manifest_file_is_an_error() {
        let err = load_truth(Path::new("/nonexistent/anymatter-truth-manifest.db")).unwrap_err();
        assert!(matches!(err, TruthError::Db(_)));
    }
}
