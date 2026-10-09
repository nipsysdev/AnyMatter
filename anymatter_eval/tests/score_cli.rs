//! End-to-end tests for `anymatter_eval score`: the real eval binary as
//! a subprocess scoring a hand-built minimal manifest_eval.db against a
//! fixture run record. The record's labels mirror what the oracle
//! derives from the same manifest, so the happy path exercises the
//! fingerprint gate, the oracle self-test, the paired `--compare`
//! bootstrap, and byte-stable report output.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::{params, Connection};

use anymatter_eval::manifest::DDL;

const SCENARIO: &str = "score-cli-fixture";
const WORLD_HASH: &str = "0123456789abcdef";

fn eval_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anymatter_eval"))
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("anymatter-score-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Mirrors the manifest row each label joins against: the fixture's
/// entity_aliases carry no addresses, so every row reads
/// sender_is_person = false, exactly what truth's projection derives.
fn rfc_of(email_id: &str, from_addr: &str, is_mailing_list: bool, date_utc: &str) -> String {
    anymatter_eval::expected::expected_rfc_message_id_bare(
        email_id,
        SCENARIO,
        from_addr,
        false,
        is_mailing_list,
        date_utc,
    )
    .unwrap()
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
    // E1 carries the later date with the smaller id: the multi-email
    // thread t1 must rebuild date-ascending, not id-ascending.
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
    drop(email);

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
        ("p1", "S. Chen", Some("E2")),
        ("p2", "Bob Reyes", None::<&str>),
    ] {
        conn.execute(
            "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
            params![entity_id, alias, source],
        )
        .unwrap();
    }
    // Gold mentions come only from email_mentions: p1 in-text on two
    // surfaces (prose E1, greeting E2), the trap p2 header-only.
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
        "INSERT INTO traps (entity_id, note) VALUES ('p2', 'expected refusal target')",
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
        "INSERT INTO answers (query_id, answer, refusal)
         VALUES ('q_trap', '{\"entity\": \"p2\"}', 1)",
        [],
    )
    .unwrap();

    for (key, value) in [
        ("scenario_id", SCENARIO),
        ("world_hash", WORLD_HASH),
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

/// A run record whose single ok repeat is scoreable: messages join on
/// the manifest's recomputed bare RFC ids, conversations align with the
/// truth threads (t1 together, t2 alone), one salutation fact carries a
/// pinned alias mention, and both queries are answered in the oracle's
/// exact strict formats.
fn fixture_record(manifest: &Path, world_hash: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "scenario_id": SCENARIO,
        "world_hash": world_hash,
        "manifest_sha256": anymatter_eval::expected::manifest_sha256(manifest).unwrap(),
        "created_utc": "2026-09-18T00:00:00Z",
        "config": {
            "cli_path": "anymatter-cli",
            "cli_absolute_path": "/usr/local/bin/anymatter-cli",
            "repeats": 1,
            "model_mode": "base-url",
            "timeout_secs": {},
            "git_short_hash": "abc1234",
            "dirty": false
        },
        "repeats": [{
            "index": 0,
            "status": "ok",
            "phases_ms": {},
            "labels": {
                "schema_version": 1,
                "versions": {
                    "extraction_version": 3,
                    "layer0_version": 2,
                    "bodies_derivation_version": 4,
                    "mirror_derivation_version": 1
                },
                "messages": [
                    {
                        "rfc_message_id": rfc_of("E1", "sarah@north.example", false, "2026-01-02T09:00:00+00:00"),
                        "message_id": -1,
                        "mail_rowid": -1,
                        "conversation_id": 7,
                        "origin": "import",
                        "body_state": "ready",
                        "classification": {"category": "personal", "source": "model"}
                    },
                    {
                        "rfc_message_id": rfc_of("E2", "alerts@bank.example", false, "2026-01-01T09:00:00+00:00"),
                        "message_id": -2,
                        "mail_rowid": -2,
                        "conversation_id": 7,
                        "origin": "import",
                        "body_state": "ready",
                        "classification": {"category": "transactional", "source": "model"}
                    },
                    {
                        "rfc_message_id": rfc_of("E3", "news@list.example", true, "2026-01-03T09:00:00+00:00"),
                        "message_id": -3,
                        "mail_rowid": -3,
                        "conversation_id": 8,
                        "origin": "import",
                        "body_state": "ready",
                        "classification": {"category": "newsletter", "source": "model"}
                    }
                ],
                "conversations": [
                    {"conversation_id": 7, "message_count": 2, "last_date_sent": 1767267600},
                    {"conversation_id": 8, "message_count": 1, "last_date_sent": 1767354000}
                ],
                "facts": [{
                    "kind": "salutation_name",
                    "subject": "",
                    "predicate": "mention",
                    "value": "S. Chen",
                    "status": "candidate",
                    "source": "model",
                    "message_id": -1
                }]
            },
            "asks": [
                {
                    "query_id": "q_count",
                    "question": "How many emails name S. Chen?",
                    "answer": "From anyone: 2 messages in your indexed mail.",
                    "status": "ok",
                    "latency_ms": 1
                },
                {
                    "query_id": "q_trap",
                    "question": "Who is Bob Reyes?",
                    "answer": "I don't have any messages with Bob Reyes.",
                    "status": "ok",
                    "latency_ms": 1
                }
            ]
        }]
    })
}

fn write_json(path: &Path, value: &serde_json::Value) {
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn run_score(record: &Path, manifest: &Path, extra: &[&str]) -> Output {
    Command::new(eval_bin())
        .arg("score")
        .arg(record)
        .arg("--manifest")
        .arg(manifest)
        .args(extra)
        .output()
        .expect("spawn anymatter_eval score")
}

fn assert_success(output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "score failed ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
}

/// The command prints `report: <out path>` after the card; that line
/// names the intentionally different --out target, so determinism is
/// asserted over everything else on stdout.
fn stdout_minus_report_path(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.starts_with("report: "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn score_command_output_is_deterministic() {
    let dir = scratch_dir("determinism");
    let manifest = dir.join("manifest_eval.db");
    write_manifest(&manifest);
    let record = dir.join("run.json");
    write_json(&record, &fixture_record(&manifest, WORLD_HASH));
    let compare = dir.join("run-copy.json");
    std::fs::copy(&record, &compare).unwrap();
    let out_first = dir.join("first.report.txt");
    let out_second = dir.join("second.report.txt");

    let first = run_score(
        &record,
        &manifest,
        &[
            "--compare",
            compare.to_str().unwrap(),
            "--draws",
            "25",
            "--out",
            out_first.to_str().unwrap(),
        ],
    );
    let second = run_score(
        &record,
        &manifest,
        &[
            "--compare",
            compare.to_str().unwrap(),
            "--draws",
            "25",
            "--out",
            out_second.to_str().unwrap(),
        ],
    );
    assert_success(&first);
    assert_success(&second);

    let first_stdout = stdout_minus_report_path(&first.stdout);
    let second_stdout = stdout_minus_report_path(&second.stdout);
    assert!(
        first_stdout.contains("[oracle self-test: PASS"),
        "oracle self-test reported in the card:\n{first_stdout}"
    );
    assert!(
        first_stdout.contains("scenario: score-cli-fixture"),
        "report names the scenario:\n{first_stdout}"
    );
    assert!(
        first_stdout.contains("surfaces: prose "),
        "the extraction row carries the surface breakdown:\n{first_stdout}"
    );
    assert!(
        first_stdout.contains("header unscored (1)"),
        "header shown unscored with its count:\n{first_stdout}"
    );
    assert_eq!(
        first_stdout, second_stdout,
        "identical inputs must print identical reports"
    );

    let first_file = std::fs::read(&out_first).unwrap();
    let second_file = std::fs::read(&out_second).unwrap();
    assert_eq!(
        first_file, second_file,
        "both report files are byte-identical"
    );
    assert_eq!(
        first_stdout.trim_end(),
        String::from_utf8_lossy(&first_file).trim_end(),
        "stdout card body and the report file agree"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn world_hash_mismatch_is_rejected_without_a_report() {
    let dir = scratch_dir("mismatch");
    let manifest = dir.join("manifest_eval.db");
    write_manifest(&manifest);
    let record = dir.join("run.json");
    write_json(&record, &fixture_record(&manifest, "ffffffffffffffff"));
    let out = dir.join("report.txt");

    let output = run_score(&record, &manifest, &["--out", out.to_str().unwrap()]);

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("world_hash mismatch"),
        "error names the mismatch: {stderr}"
    );
    assert!(
        stderr.contains(WORLD_HASH) && stderr.contains("ffffffffffffffff"),
        "error names both sides: {stderr}"
    );
    assert!(!out.exists(), "no report for a mismatched run");
    assert!(
        !dir.join("run.report.txt").exists(),
        "no default-path report either"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn oracle_self_test_failure_fails_the_command() {
    let dir = scratch_dir("oracle");
    let manifest = dir.join("manifest_eval.db");
    write_manifest(&manifest);
    {
        // p1 keeps its gold mention rows but loses every declared
        // alias: the manifest still loads, yet the truth-in oracle
        // mints mentions from aliases only — it cannot reproduce
        // p1's pairs, recall collapses, and the self-test fires.
        let conn = Connection::open(&manifest).unwrap();
        conn.execute("DELETE FROM entity_aliases WHERE entity_id = 'p1'", [])
            .unwrap();
    }
    let record = dir.join("run.json");
    write_json(&record, &fixture_record(&manifest, WORLD_HASH));

    let output = run_score(&record, &manifest, &[]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("oracle"),
        "stderr names the oracle failure: {stderr}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A manifest predating the email_mentions table must be refused
/// loudly, with a pointer to re-rendering it.
#[test]
fn manifest_without_email_mentions_is_rejected_loudly() {
    let dir = scratch_dir("no-mentions");
    let manifest = dir.join("manifest_eval.db");
    write_manifest(&manifest);
    {
        let conn = Connection::open(&manifest).unwrap();
        conn.execute("DROP TABLE email_mentions", []).unwrap();
    }
    let record = dir.join("run.json");
    write_json(&record, &fixture_record(&manifest, WORLD_HASH));

    let output = run_score(&record, &manifest, &[]);

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("email_mentions") && stderr.contains("re-render"),
        "error names the missing table and the fix: {stderr}"
    );
    assert!(
        !dir.join("run.report.txt").exists(),
        "no report for a manifest that cannot yield gold"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
