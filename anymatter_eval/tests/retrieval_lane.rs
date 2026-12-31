use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

#[test]
fn retrieval_lane_runs_and_scores_the_merged_world() {
    let cli =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/target/debug/anymatter-cli");
    assert!(
        cli.is_file(),
        "anymatter-cli is not built: {} — build it first (cd src-tauri && cargo build -p anymatter-cli)",
        cli.display()
    );
    let runs = std::env::temp_dir().join(format!(
        "anymatter-eval-retrieval-lane-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&runs);
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine");
    let output = Command::new(env!("CARGO_BIN_EXE_anymatter_eval"))
        .args([
            "retrieval",
            scenario.to_string_lossy().as_ref(),
            "--cli",
            cli.to_string_lossy().as_ref(),
        ])
        .env("ANYMATTER_EVAL_RUNS_DIR", &runs)
        .output()
        .expect("spawn the eval binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the lane failed (exit {:?}): {stderr}",
        output.status.code()
    );
    let records: Vec<PathBuf> = std::fs::read_dir(&runs)
        .expect("runs dir readable")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(records.len(), 1, "expected one run record: {records:?}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&records[0]).expect("record readable"))
            .expect("the run record parses as JSON");
    let overall = record["overall_hit10"]
        .as_f64()
        .expect("the record carries a numeric overall_hit10");
    assert!(
        (0.0..=1.0).contains(&overall),
        "overall hit@10 must sit in [0,1], got {overall}"
    );
    for class in ["exact", "inflection", "elision", "number"] {
        assert!(
            record["per_class"][class].is_object(),
            "per_class missing '{class}'"
        );
    }
    for mailbox in ["inbox", "sent"] {
        assert!(
            record["per_mailbox"][mailbox].is_object(),
            "per_mailbox missing '{mailbox}'"
        );
    }
    assert!(
        record["already_hitting_failure_questions"].is_array(),
        "the record carries the failure-class hit list"
    );
    let _ = std::fs::remove_dir_all(&runs);
}
