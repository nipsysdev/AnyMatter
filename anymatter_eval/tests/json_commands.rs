//! End-to-end sweep of the JSON commands over one completed
//! fake-server run: `run` writes a record, `score` grades it, then
//! `runs`, `report`, `trend`, and `compare` read the artifacts back
//! as JSON. This test drives real binaries and is therefore opt-in
//! (`--ignored`), the same policy as run_cli.rs.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::fake_swiftlm::spawn_fake_swiftlm;
use serde_json::{json, Value};

fn scenario_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine")
}

fn eval_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anymatter_eval"))
}

fn cli_bin() -> PathBuf {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/target/debug/anymatter-cli");
    assert!(
        path.is_file(),
        "anymatter-cli is not built: {} — build it first (cd src-tauri && cargo build --bin anymatter-cli)",
        path.display()
    );
    path
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-eval-json-e2e-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_eval(args: &[&str], runs_dir: &Path, base_url: Option<String>) -> Output {
    let mut cmd = Command::new(eval_bin());
    cmd.args(args)
        .env("ANYMATTER_EVAL_RUNS_DIR", runs_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(base_url) = base_url {
        cmd.env("ANYMATTER_MLX_BASE_URL", base_url);
    }
    let child = cmd.spawn().expect("spawn eval");
    child.wait_with_output().expect("eval completes")
}

fn json_of(stdout: &[u8]) -> Value {
    let text = String::from_utf8_lossy(stdout);
    let start = text.find('{').expect("stdout holds JSON");
    serde_json::from_str(text[start..].trim()).expect("stdout parses as JSON")
}

/// The lone run record in the test-private runs dir.
fn record_path_of(runs_dir: &Path) -> PathBuf {
    let mut records: Vec<PathBuf> = std::fs::read_dir(runs_dir)
        .expect("runs dir readable")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    records.sort();
    assert_eq!(
        records.len(),
        1,
        "expected exactly one run record, found: {records:?}"
    );
    records.remove(0)
}

/// One fake-server run, then the read commands over its artifacts.
/// Opt-in: pass --ignored to run (real binaries, minutes of wall time).
#[test]
#[ignore = "drives the real eval + anymatter-cli binaries; run explicitly with --ignored"]
fn json_commands_over_a_completed_fake_run() {
    let dir = scratch_dir("sweep");
    let runs_dir = dir.join("runs");
    let port = spawn_fake_swiftlm();

    let run = run_eval(
        &[
            "run",
            scenario_dir().to_string_lossy().as_ref(),
            "--cli",
            cli_bin().to_string_lossy().as_ref(),
            "--repeats",
            "1",
            "--timeout-pipeline-secs",
            "180",
        ],
        &runs_dir,
        Some(format!("http://127.0.0.1:{port}")),
    );
    assert!(
        run.status.success(),
        "the fake-server run must complete:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    // The canned fake answers the French query in English, so the
    // scorer's live-language pin refuses to grade at run end — that
    // downgrade-to-warning (exit 0, no card) is the contract.
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("warning: scoring after the run failed"),
        "scoring warning on stderr:\n{stderr}"
    );

    let record_path = record_path_of(&runs_dir);

    let runs = run_eval(&["runs"], &runs_dir, None);
    assert!(runs.status.success());
    let runs_doc = json_of(&runs.stdout);
    let listed = runs_doc["runs"].as_array().expect("runs array");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["scenario"], json!("northlight-machine"));
    assert_eq!(listed[0]["repeats_ok"], json!(1));
    assert_eq!(
        listed[0]["graded"],
        json!(false),
        "a fake run is never graded at run end"
    );
    assert!(
        listed[0].get("report_path").is_none(),
        "report_path serializes only when graded"
    );
    assert!(
        listed[0]["duration_ms"].is_u64(),
        "new records carry duration"
    );
    let run_id = listed[0]["id"].as_str().unwrap().to_string();

    // The French-language pin is a hard gate the canned fake cannot
    // satisfy (its answers carry the wrong language tag), so the sweep
    // pins the tag on the stored record before the score-carrying
    // commands: the record becomes scoreable while the scores stay
    // garbage — every assertion below tolerates any value.
    let mut record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_path).unwrap()).unwrap();
    for repeat in record["repeats"].as_array_mut().expect("repeats array") {
        for ask in repeat["asks"].as_array_mut().expect("asks array") {
            if ask["query_id"] == json!("Q09") && ask["form"].is_object() {
                ask["form"]["lang"] = json!("fr");
            }
        }
    }
    std::fs::write(&record_path, serde_json::to_string_pretty(&record).unwrap()).unwrap();

    let report = run_eval(&["report", &run_id], &runs_dir, None);
    assert!(
        report.status.success(),
        "report over the fake run:\n{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report_doc = json_of(&report.stdout);
    assert_eq!(report_doc["schema_version"], json!(1));
    assert_eq!(report_doc["run"]["id"], json!(run_id));
    let dimensions = report_doc["dimensions"]
        .as_array()
        .expect("dimensions array");
    assert_eq!(dimensions.len(), 7, "every dimension present");
    for dimension in dimensions {
        assert_eq!(
            dimension["per_repeat"].as_array().map(Vec::len),
            Some(1),
            "one scored repeat per dimension: {dimension}"
        );
    }
    let questions = report_doc["questions"].as_array().expect("questions array");
    assert!(!questions.is_empty());
    for question in questions {
        assert_eq!(
            question["per_repeat_verdicts"].as_array().map(Vec::len),
            Some(1),
            "one verdict per scored repeat: {question}"
        );
    }

    let manifest = scenario_dir().join("manifest_eval.db");
    let score = run_eval(
        &[
            "score",
            record_path.to_string_lossy().as_ref(),
            "--manifest",
            manifest.to_string_lossy().as_ref(),
        ],
        &runs_dir,
        None,
    );
    assert!(
        score.status.success(),
        "grading the pinned record:\n{}",
        String::from_utf8_lossy(&score.stderr)
    );
    assert!(
        record_path.with_extension("report.txt").is_file(),
        "score writes the report beside the record"
    );

    let runs = run_eval(&["runs"], &runs_dir, None);
    assert!(runs.status.success());
    let runs_doc = json_of(&runs.stdout);
    assert_eq!(
        runs_doc["runs"][0]["graded"],
        json!(true),
        "graded after score"
    );
    assert!(runs_doc["runs"][0]["report_path"].is_string());

    let trend = run_eval(&["trend", "northlight-machine"], &runs_dir, None);
    assert!(trend.status.success());
    let trend_doc = json_of(&trend.stdout);
    let points = trend_doc["points"].as_array().expect("points array");
    assert_eq!(points.len(), 1);
    assert_eq!(points[0]["run_id"], json!(run_id));
    let scores = points[0]["scores"].as_object().expect("scores object");
    assert_eq!(scores.len(), 7, "one score per dimension");
    assert!(scores.values().all(Value::is_number));
    assert!(
        trend_doc["skipped"]
            .as_array()
            .expect("skipped array")
            .is_empty(),
        "the graded fake run is trended, not skipped"
    );

    // A second record from a foreign vintage: compare still shows the
    // numbers but flags them not_honest.
    let alt_path = runs_dir.join(format!("{run_id}-alt.json"));
    let mut alt = record.clone();
    alt["world_hash"] = json!("0".repeat(64));
    std::fs::write(&alt_path, serde_json::to_string_pretty(&alt).unwrap()).unwrap();

    let compare = run_eval(
        &["compare", &run_id, &format!("{run_id}-alt")],
        &runs_dir,
        None,
    );
    assert!(
        compare.status.success(),
        "compare over the fake runs:\n{}",
        String::from_utf8_lossy(&compare.stderr)
    );
    let compare_doc = json_of(&compare.stdout);
    assert_eq!(compare_doc["schema_version"], json!(1));
    assert_eq!(compare_doc["vintage_mismatch"], json!(true));
    assert_eq!(compare_doc["not_honest"], json!(true));
    assert_eq!(
        compare_doc["dimensions"].as_array().map(Vec::len),
        Some(7),
        "compare carries every dimension"
    );
    assert!(
        compare_doc["questions_moved"].is_array(),
        "questions_moved present even when no question moved"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}
