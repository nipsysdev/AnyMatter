//! Machine-readable read-only subcommands for the future GUI: JSON on
//! stdout, human errors on stderr, exit 0/1/2 (2 = usage). Every
//! output doc carries `schema_version` and follows the additive
//! `#[serde(default)]` discipline of the run record: new fields
//! decode with defaults, unknown fields drop. The docs carry codes,
//! counts, aggregates, and synthetic-fixture display data only —
//! never real message-derived content; expected answers join in the
//! `report --questions-detail` read path alone and never reach the
//! run record or `.report.txt`.

pub mod compare;
pub mod docs;
pub mod report;
pub mod runs;
pub mod scenarios;
pub mod trend;

use std::path::{Path, PathBuf};

pub const SCENARIOS_USAGE: &str = "scenarios";
pub const RUNS_USAGE: &str = "runs";
pub const REPORT_USAGE: &str = "report <run-id> [--questions-detail]";
pub const TREND_USAGE: &str = "trend <scenario> [--last N (default 20, max 20)]";
pub const COMPARE_USAGE: &str = "compare <run-a> <run-b>";

/// A command failure that already reads as the complete stderr story:
/// the message (with usage when relevant) plus the exit code it
/// deserves (2 = usage, 1 = data).
#[derive(Debug)]
pub struct JsonCmdError {
    pub message: String,
    pub exit: u8,
}

impl JsonCmdError {
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit: 2,
        }
    }

    pub fn data(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit: 1,
        }
    }
}

/// One run record file in the runs directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRef {
    /// The record filename stem — the run id.
    pub id: String,
    pub path: PathBuf,
}

/// Every `*.json` record in the runs directory (temp files excluded),
/// sorted by filename. Unreadable entries are the caller's problem:
/// this lists files, not parses them.
pub fn list_run_refs(runs_dir: &Path) -> Vec<RunRef> {
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    let mut refs: Vec<RunRef> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_stem()?.to_string_lossy().into_owned();
            Some(RunRef { id, path })
        })
        .collect();
    refs.sort_by(|a, b| a.id.cmp(&b.id));
    refs
}

#[derive(Debug, PartialEq, Eq)]
pub enum RunIdResolution {
    Matched(RunRef),
    NoMatches,
    Ambiguous(Vec<RunRef>),
}

/// Exact record-stem match first, else a unique id prefix — the same
/// discipline the scenario picker applies to inbox names.
pub fn resolve_run_id(arg: &str, runs: &[RunRef]) -> RunIdResolution {
    if let Some(found) = runs.iter().find(|run| run.id == arg) {
        return RunIdResolution::Matched(found.clone());
    }
    let matches: Vec<RunRef> = runs
        .iter()
        .filter(|run| run.id.starts_with(arg))
        .cloned()
        .collect();
    match matches.as_slice() {
        [] => RunIdResolution::NoMatches,
        [only] => RunIdResolution::Matched(only.clone()),
        _ => RunIdResolution::Ambiguous(matches),
    }
}

/// Resolve a run id or fail with the stderr story: zero matches list
/// the available ids, several matches list the candidates (exit 2).
pub fn require_run_id(arg: &str, runs: &[RunRef]) -> Result<RunRef, JsonCmdError> {
    match resolve_run_id(arg, runs) {
        RunIdResolution::Matched(found) => Ok(found),
        RunIdResolution::NoMatches => {
            let available: Vec<&str> = runs.iter().map(|run| run.id.as_str()).collect();
            let mut message = format!("error: no run matches '{arg}'");
            if available.is_empty() {
                message.push_str(" — the runs directory holds no records");
            } else {
                message.push_str(&format!("\navailable runs: {}", available.join(", ")));
            }
            Err(JsonCmdError::usage(message))
        }
        RunIdResolution::Ambiguous(matches) => {
            let ids: Vec<&str> = matches.iter().map(|run| run.id.as_str()).collect();
            Err(JsonCmdError::usage(format!(
                "error: '{arg}' matches several runs: {}\nuse the exact id from: {}",
                ids.join(", "),
                ids.join(", ")
            )))
        }
    }
}

/// The `.report.txt` path beside a record (same rule as the scorer's
/// default report path).
pub fn report_path_of(record_path: &Path) -> PathBuf {
    let mut path = record_path.to_path_buf();
    path.set_extension("report.txt");
    path
}

/// Shared test fixture: a scenario tree with a scoreable manifest and
/// a matching run-record builder, so the command tests exercise the
/// real scoring path end to end on disk.
#[cfg(test)]
pub(crate) mod fixture {
    use crate::client::docs::{
        AskFormCountsDoc, AskFormDoc, AskFormValueDoc, ClassificationLabel, LabelsDoc,
        MessageLabel, Versions,
    };
    use crate::manifest::DDL;
    use crate::record::{
        AskRecord, RepeatRecord, RunConfigRecord, RunRecord, RUN_RECORD_SCHEMA_VERSION,
    };
    use rusqlite::{params, Connection};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    pub const SCENARIO: &str = "jsonfix";
    pub const WORLD_HASH: &str = "jfix0123456789ab";
    /// The answer key's count query expects 7 — no observed answer in
    /// the fixture records ever says 7, so leak assertions can pin on
    /// the expected value.
    pub const EXPECTED_COUNT: i64 = 7;

    pub fn eval_root_with_scenario(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-fix-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("scenarios").join(SCENARIO);
        std::fs::create_dir_all(&dir).unwrap();
        write_manifest(&dir.join("manifest_eval.db"));
        std::fs::write(
            dir.join("world.yaml"),
            format!("meta:\n  scenario_id: {SCENARIO}\n  title: JSON Fixture\n"),
        )
        .unwrap();
        root
    }

    pub fn manifest_path(eval_root: &Path) -> PathBuf {
        eval_root
            .join("scenarios")
            .join(SCENARIO)
            .join("manifest_eval.db")
    }

    fn write_manifest(path: &Path) {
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
        for (id, class, ml, otp, spam, thread, from) in [
            ("E1", "personal", 0, 0, 0, "t1", "sarah@north.example"),
            ("E2", "transactional", 0, 1, 0, "t1", "alerts@bank.example"),
            ("E3", "newsletter", 1, 0, 1, "t2", "news@list.example"),
        ] {
            email
                .execute(params![
                    id,
                    class,
                    ml,
                    otp,
                    spam,
                    thread,
                    from,
                    "sarah@north.example",
                    "Re: Draft",
                    "2026-01-02T09:00:00+00:00"
                ])
                .unwrap();
        }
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
        for (entity_id, alias, source) in [
            ("p1", "Sarah Chen", None::<&str>),
            ("p1", "S. Chen", Some("E1")),
            ("p2", "Bob Reyes", Some("E3")),
        ] {
            conn.execute(
                "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
                params![entity_id, alias, source],
            )
            .unwrap();
        }
        for (email_id, entity_id, surface) in [
            ("E1", "p1", "prose"),
            ("E2", "p1", "greeting"),
            ("E3", "p2", "header"),
        ] {
            conn.execute(
                "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES (?1, ?2, ?3)",
                params![email_id, entity_id, surface],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO traps (entity_id, note) VALUES ('p2', 'expected_refusal target')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_count', 'How many emails?', '[]', 0)",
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
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_prose', 'What is Sarah working on?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_count', ?1, 0)",
            params![format!(r#"{{"count": {EXPECTED_COUNT}}}"#)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal)
             VALUES ('q_trap', '{\"entity\": \"p2\"}', 1)",
            [],
        )
        .unwrap();
        // Multi-field shape: deliberately ungradable (prose bucket).
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_value', 'When is the invoice due?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal)
             VALUES ('q_value', '{\"value\": \"2026-03-02\"}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal)
             VALUES ('q_prose', '{\"name\": \"Sarah Chen\", \"topic\": \"loft redesign\"}', 0)",
            [],
        )
        .unwrap();
        for (key, value) in [
            ("scenario_id", SCENARIO),
            ("world_hash", WORLD_HASH),
            ("schema_version", "2"),
            ("generator", "fixture"),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
        }
    }

    /// A scoreable run record for the fixture manifest. `count_total`
    /// controls the count query's observed form (EXPECTED_COUNT makes
    /// it correct); `world_hash` lets vintage-mismatch fixtures lie.
    pub fn scoreable_record(
        manifest: &Path,
        created: &str,
        count_total: i64,
        world_hash: &str,
    ) -> RunRecord {
        let mut repeat = RepeatRecord::new(0);
        repeat.phases_ms.insert("spawn".into(), 100);
        repeat.phases_ms.insert("ask".into(), 900);
        let messages = [
            ("E1", "personal", 1, "north.example"),
            ("E2", "verification-code", 1, "bank.example"),
            ("E3", "mailing-list", 2, "list.example"),
        ]
        .into_iter()
        .enumerate()
        .map(
            |(index, (email_id, category, conversation, domain))| MessageLabel {
                rfc_message_id: Some(format!(
                    "<e{}.{SCENARIO}@{domain}>",
                    email_id.to_lowercase()
                )),
                message_id: -(index as i64) - 1,
                mail_rowid: -(index as i64) - 1,
                conversation_id: Some(conversation),
                origin: "import".to_string(),
                classification: Some(ClassificationLabel {
                    category: category.to_string(),
                    source: "model".to_string(),
                }),
                ..MessageLabel::default()
            },
        )
        .collect();
        repeat.labels = Some(LabelsDoc {
            schema_version: 1,
            versions: Versions {
                extraction_version: 3,
                layer0_version: 2,
                bodies_derivation_version: 4,
                mirror_derivation_version: 1,
                typed_facts: 1,
            },
            messages,
            ..LabelsDoc::default()
        });
        let count_form = |total: i64| AskFormDoc {
            outcome: "answered".to_string(),
            lang: Some("en".to_string()),
            rows: Vec::new(),
            counts: Some(AskFormCountsDoc { total }),
            value: None,
        };
        repeat.asks = vec![
            AskRecord {
                query_id: "q_count".to_string(),
                question: "How many emails?".to_string(),
                answer: Some(format!("{count_total} messages in your indexed mail.")),
                status: "ok".to_string(),
                latency_ms: 40,
                form: Some(count_form(count_total)),
            },
            AskRecord {
                query_id: "q_trap".to_string(),
                question: "Who is Bob Reyes?".to_string(),
                answer: Some("I don't have anything on that.".to_string()),
                status: "ok".to_string(),
                latency_ms: 35,
                form: Some(AskFormDoc {
                    outcome: "no_match".to_string(),
                    lang: Some("en".to_string()),
                    rows: Vec::new(),
                    counts: None,
                    value: None,
                }),
            },
            AskRecord {
                query_id: "q_value".to_string(),
                question: "When is the invoice due?".to_string(),
                answer: Some("The invoice is due 2026-03-02.".to_string()),
                status: "ok".to_string(),
                latency_ms: 45,
                form: Some(AskFormDoc {
                    outcome: "answered".to_string(),
                    lang: Some("en".to_string()),
                    rows: Vec::new(),
                    counts: None,
                    value: Some(AskFormValueDoc {
                        kind: Some("date".to_string()),
                        date: Some("2026-03-02".to_string()),
                        number: None,
                        text: None,
                    }),
                }),
            },
            AskRecord {
                query_id: "q_prose".to_string(),
                question: "What is Sarah working on?".to_string(),
                answer: Some("Sarah is working on the loft redesign.".to_string()),
                status: "ok".to_string(),
                latency_ms: 60,
                form: None,
            },
        ];
        RunRecord {
            schema_version: RUN_RECORD_SCHEMA_VERSION,
            scenario_id: SCENARIO.to_string(),
            world_hash: world_hash.to_string(),
            manifest_sha256: crate::expected::manifest_sha256(manifest).unwrap(),
            corpus_vintage: None,
            created_utc: created.to_string(),
            duration_ms: None,
            config: RunConfigRecord {
                cli_path: "anymatter-cli".to_string(),
                cli_absolute_path: "/usr/local/bin/anymatter-cli".to_string(),
                repeats: 1,
                model_mode: "base-url".to_string(),
                model_acquisition: "external".to_string(),
                timeout_secs: BTreeMap::new(),
                stall_window_secs: 900,
                git_short_hash: "abc1234".to_string(),
                dirty: false,
            },
            repeats: vec![repeat],
        }
    }

    pub fn write_record(runs_dir: &Path, id: &str, record: &RunRecord) -> PathBuf {
        std::fs::create_dir_all(runs_dir).unwrap();
        let path = runs_dir.join(format!("{id}.json"));
        std::fs::write(&path, serde_json::to_string_pretty(record).unwrap()).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(ids: &[&str]) -> Vec<RunRef> {
        ids.iter()
            .map(|id| RunRef {
                id: (*id).to_string(),
                path: PathBuf::from(format!("/runs/{id}.json")),
            })
            .collect()
    }

    #[test]
    fn exact_match_wins_over_prefix() {
        let list = runs(&["alpha-2026", "alpha-2025"]);
        assert_eq!(
            resolve_run_id("alpha-2026", &list),
            RunIdResolution::Matched(list[0].clone())
        );
    }

    #[test]
    fn unique_prefix_matches() {
        let list = runs(&["north-2026", "south-2026"]);
        assert_eq!(
            resolve_run_id("north", &list),
            RunIdResolution::Matched(list[0].clone())
        );
    }

    #[test]
    fn ambiguous_prefix_lists_candidates() {
        let list = runs(&["north-a", "north-b"]);
        assert_eq!(
            resolve_run_id("north", &list),
            RunIdResolution::Ambiguous(vec![list[0].clone(), list[1].clone()])
        );
        let err = require_run_id("north", &list).unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(err.message.contains("north-a, north-b"), "{}", err.message);
    }

    #[test]
    fn zero_matches_list_available_ids() {
        let list = runs(&["alpha-2026"]);
        assert_eq!(resolve_run_id("ghost", &list), RunIdResolution::NoMatches);
        let err = require_run_id("ghost", &list).unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(err.message.contains("available runs: alpha-2026"));
        let err = require_run_id("ghost", &[]).unwrap_err();
        assert!(err.message.contains("holds no records"), "{}", err.message);
    }

    #[test]
    fn listing_skips_non_json_and_sorts() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-list-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zeta-1.json"), b"{}").unwrap();
        std::fs::write(dir.join("alpha-2.json"), b"{}").unwrap();
        std::fs::write(dir.join("alpha-2.report.txt"), b"card").unwrap();
        std::fs::write(dir.join("partial.json.tmp-42"), b"{}").unwrap();
        let listed = list_run_refs(&dir);
        assert_eq!(
            listed.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            vec!["alpha-2", "zeta-1"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
