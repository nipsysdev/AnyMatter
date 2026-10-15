//! End-to-end tests for `anymatter_eval run`: the real eval binary as
//! a subprocess, the real anymatter-cli built from src-tauri, and the
//! shared fake SwiftLM HTTP server (tests/common/fake_swiftlm.rs).
//! Every test keeps its state inside its own scratch dir: the runs-dir
//! override env goes on the subprocess Command, never the test process.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::fake_swiftlm::{
    spawn_fake_swiftlm, spawn_fake_swiftlm_freezing_after, spawn_fake_swiftlm_slow_start,
    spawn_fake_swiftlm_with_read_timeout,
};
use serde_json::{json, Value};

use anymatter_door::runtime::CLAIMS_LOCK;
use anymatter_eval::client::MODEL_ENV_KEYS;

/// Hard ceiling for one eval invocation. The phase timeouts bound the
/// child already; this catches a pathological hang in the harness. It
/// must exceed the child's OWN worst case plus setup and scoring —
/// with the tests' --timeout-repeat-secs 300 the child can legitimately
/// run past 300s under load, so the ceiling carries real headroom
/// instead of equaling one phase budget.
const EVAL_CAP: Duration = Duration::from_secs(600);

fn scenario_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine")
}

fn eval_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anymatter_eval"))
}

/// The eval measures the app, so the app binary must exist: resolve it
/// from the repo layout and fail loudly with build instructions
/// instead of skipping.
fn cli_bin() -> PathBuf {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/target/debug/anymatter-cli");
    assert!(
        path.is_file(),
        "anymatter-cli is not built: {}\nbuild it first: cd src-tauri && cargo build -p anymatter-cli",
        path.display()
    );
    path
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anymatter-eval-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---- eval subprocess plumbing ----

/// Build the `run` command with a deterministic model environment:
/// every model var is stripped first (the parent test process might
/// carry them), then the fake base URL is set when asked for. Records
/// are redirected into the test's own runs dir and the state dir into
/// a fresh temp dir, so run cards never land in the real
/// `~/.anymatter/runs` where the dev GUI's start gate would see them.
fn eval_run(cli: &Path, runs_dir: &Path, state_dir: &Path, base_url: Option<&str>) -> Command {
    let mut cmd = Command::new(eval_bin());
    cmd.arg("run")
        .arg(scenario_dir())
        .arg("--cli")
        .arg(cli)
        .arg("--timeout-readiness-secs")
        .arg("10")
        .arg("--timeout-pipeline-secs")
        .arg("180")
        .arg("--timeout-repeat-secs")
        .arg("300");
    for key in MODEL_ENV_KEYS {
        cmd.env_remove(key);
    }
    if let Some(base_url) = base_url {
        cmd.env("ANYMATTER_MLX_BASE_URL", base_url);
    }
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", runs_dir);
    cmd.env("ANYMATTER_MLX_STATE_DIR", state_dir);
    cmd
}

struct EvalOutcome {
    output: Output,
    /// Pid of the eval subprocess — its repeat temp dirs are named
    /// `anymatter-eval-run-<pid>-rN`, so leftovers are checkable
    /// without racing against other tests' children.
    child_pid: u32,
}

fn finish_eval(cmd: &mut Command) -> EvalOutcome {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anymatter_eval");
    let child_pid = child.id();
    let deadline = Instant::now() + EVAL_CAP;
    loop {
        if child.try_wait().expect("poll anymatter_eval").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "anymatter_eval did not finish within {}s",
            EVAL_CAP.as_secs()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    let output = child.wait_with_output().expect("collect eval output");
    EvalOutcome { output, child_pid }
}

fn assert_success(outcome: &EvalOutcome) {
    let stdout = String::from_utf8_lossy(&outcome.output.stdout);
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        outcome.output.status.success(),
        "eval failed ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        outcome.output.status.code()
    );
}

/// Repeat temp dirs still on disk for one eval child pid.
fn leftover_eval_dirs(child_pid: u32) -> Vec<PathBuf> {
    let prefix = format!("anymatter-eval-run-{child_pid}-");
    let mut leftovers = Vec::new();
    let Ok(entries) = std::env::temp_dir().read_dir() else {
        return leftovers;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            leftovers.push(entry.path());
        }
    }
    leftovers
}

/// Exactly one run record in the (test-private) runs dir, parsed.
fn single_record(runs_dir: &Path) -> (PathBuf, Value) {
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
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&records[0]).unwrap()).unwrap();
    (records[0].clone(), record)
}

/// Labels with the one wall-clock field zeroed: fact rows carry the
/// pipeline's insert timestamp, which legitimately differs between
/// repeats. Everything content-bearing stays in the comparison.
fn normalized_labels(labels: &Value) -> Value {
    let mut labels = labels.clone();
    if let Some(facts) = labels["facts"].as_array_mut() {
        for fact in facts {
            fact["created_at_unix_ms"] = json!(0);
        }
    }
    labels
}

fn total_phase_ms(repeat: &Value) -> u64 {
    repeat["phases_ms"]
        .as_object()
        .map(|phases| phases.values().filter_map(Value::as_u64).sum())
        .unwrap_or(0)
}

// ---- door plumbing ----

/// An ephemeral port with nothing listening: bind :0 and close.
fn unused_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// True when an exclusive, non-blocking flock on the door's claims
/// lock can be taken — the outside-world view of "no claim is held"
/// once the eval process has exited. The lock FILE may legitimately
/// exist; only the held state matters.
fn claims_lock_is_free(state_dir: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join(CLAIMS_LOCK))
    else {
        return true;
    };
    let ok = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if ok {
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    }
    ok
}

// ---- tests ----

#[test]
fn happy_path_single_repeat() {
    let dir = scratch_dir("happy");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1"]),
    );
    assert_success(&outcome);

    let (record_path, record) = single_record(&runs);
    let expected =
        anymatter_eval::expected::read(&scenario_dir().join("manifest_eval.db")).unwrap();
    assert_eq!(record["scenario_id"], json!("northlight-machine"));
    assert_eq!(record["manifest_sha256"], json!(expected.manifest_sha256));
    assert_eq!(record["world_hash"], json!(expected.world_hash));
    assert_eq!(record["config"]["repeats"], json!(1));
    assert_eq!(record["config"]["model_mode"], json!("base-url"));
    assert!(record["config"]["git_short_hash"]
        .as_str()
        .is_some_and(|hash| !hash.is_empty()));

    let repeats = record["repeats"].as_array().unwrap();
    assert_eq!(repeats.len(), 1);
    let repeat = &repeats[0];
    assert_eq!(repeat["status"], json!("ok"));
    // Both corpus files ingest: corpus.mbox as archive (161) and the
    // owner's sent.mbox as sent (14) — every count below sees the
    // full 175-email manifest.
    assert_eq!(repeat["ingest"]["messages"], json!(161));
    assert_eq!(repeat["sent_ingest"]["messages"], json!(14));
    // notes is skip-serialized when empty — a present, empty, or
    // absent array both mean "nothing to report".
    assert!(repeat["notes"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(repeat["pipeline_status"]["idle_done"], json!(true));
    // Record catch-up: the filing/embeddings sub-objects must survive
    // into the stored record (proving those drains ran or skipped)
    // instead of being dropped by an outdated mirror.
    assert!(
        repeat["pipeline_status"]["filing"].is_object(),
        "filing counts present in the stored pipeline status"
    );
    assert!(
        repeat["pipeline_status"]["embeddings"].is_object(),
        "embeddings counts present in the stored pipeline status"
    );
    // Whether embeddings ran is machine-dependent (they need a model
    // endpoint): either the CLI embedded something, or it skipped for
    // lack of a model with nothing embedded.
    let embeddings = &repeat["pipeline_status"]["embeddings"];
    let skipped_no_model = embeddings["skipped_no_model"].as_bool().unwrap();
    let embedded = embeddings["embedded"].as_u64().unwrap();
    assert!(
        (skipped_no_model && embedded == 0) || embedded > 0,
        "embeddings must either embed messages or skip with no model"
    );
    // The manifest maps 163 of 175 emails (OOO trio + calendar stay
    // unseeded) and every mid resolves against the imported rows.
    assert_eq!(repeat["seed"]["resolved"], json!(163));
    assert_eq!(repeat["seed"]["unknown"], json!(0));
    assert_eq!(repeat["seed"]["unknown_mids"], json!([]));
    assert_eq!(
        repeat["labels"]["messages"].as_array().map(Vec::len),
        Some(175),
        "labels cover every ingested message"
    );
    let seeded_sender_classes = repeat["labels"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|fact| {
            fact["kind"] == json!("message_meta")
                && fact["predicate"] == json!("sender_class")
                && fact["model_id"] == json!("builtin/eval-seed-v1")
        })
        .count();
    assert_eq!(seeded_sender_classes, 163);
    let asks = repeat["asks"].as_array().unwrap();
    // A default run asks the core set alone: the locked drawer
    // (Q36-Q42) only joins with --with-drawer, so the record carries
    // exactly the non-drawer questions no matter how the manifest
    // grows.
    assert_eq!(
        asks.len(),
        expected.queries.iter().filter(|q| !q.drawer).count(),
        "a default run asks the core set alone — the drawer stays locked"
    );
    for ask in asks {
        assert!(ask["question"].as_str().is_some_and(|q| !q.is_empty()));
        assert_eq!(ask["status"], json!("ok"));
        // The typed form survives the whole chain — CLI envelope to
        // client doc to run record. The fake router always decides
        // count_mail over the whole corpus; the who-is shaped
        // questions escape that shape through the deterministic
        // backstop rewrite (person rows, or the zero-hit refusal).
        let outcome = ask["form"]["outcome"].as_str().unwrap();
        assert!(["answered", "no_match"].contains(&outcome));
        if ask["form"]["counts"].is_object() {
            assert_eq!(ask["form"]["counts"]["total"], json!(175));
        }
    }
    let by_id = |id: &str| asks.iter().find(|a| a["query_id"] == json!(id)).unwrap();
    // The de-echoed who-is questions route differently: Q01's nickname
    // anchor still parses as a who-is name, but the deterministic
    // backstop finds no person rows for it and the question lands as
    // the zero-hit refusal; Q09's work-descriptor anchor is no longer
    // a who-is shape at all (article-opening), so the fake model's
    // count_mail route answers it. The trap refusal keeps its shape.
    assert_eq!(by_id("Q01")["form"]["outcome"], json!("no_match"));
    assert_eq!(by_id("Q09")["form"]["outcome"], json!("answered"));
    assert_eq!(by_id("Q10")["form"]["outcome"], json!("no_match"));
    assert!(by_id("Q10")["form"]["rows"].as_array().unwrap().is_empty());

    let record_text = std::fs::read_to_string(&record_path).unwrap();
    for query in &expected.queries {
        assert!(
            !record_text.contains(&query.answer_json),
            "expected answer of {} leaked into the run record",
            query.id
        );
    }

    // Scoring is on by default, but the fake model answers the French
    // query in English, so the scorer's live-language pin fails it —
    // by contract that downgrades to a warning: the run stays green,
    // the record is complete, no card or report is produced, and the
    // retry command is named. The card itself is proven by the
    // real-model run.
    let stdout = String::from_utf8_lossy(&outcome.output.stdout);
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("warning: scoring after the run failed"),
        "scoring warning on stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(&format!("score {}", record_path.display())),
        "warning names the retry command:\n{stderr}"
    );
    assert!(
        !stdout.contains("=== AnyMatter Pipeline Eval v0.1 ==="),
        "no card for a failed scoring:\n{stdout}"
    );
    assert!(
        !record_path.with_extension("report.txt").exists(),
        "no report beside the record for a failed scoring"
    );

    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--with-drawer` opens the locked drawer end to end: the record
/// carries the full manifest set (core plus the seven checkpoint
/// rows), every drawer ask flows through the same typed envelope as
/// the core, and the drawer rows' deterministic fake-router outcomes
/// stay pinned without a real model. The strict/recorded grading of
/// an opted-in drawer is the scorer's own contract, pinned by its
/// unit tests; this test pins the run-mode half.
#[test]
fn with_drawer_run_unlocks_the_locked_drawer() {
    let dir = scratch_dir("drawer");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1", "--with-drawer"]),
    );
    assert_success(&outcome);

    let (record_path, record) = single_record(&runs);
    let expected =
        anymatter_eval::expected::read(&scenario_dir().join("manifest_eval.db")).unwrap();
    let repeat = &record["repeats"].as_array().unwrap()[0];
    let asks = repeat["asks"].as_array().unwrap();
    // The whole set rides: one ask per manifest query, core and
    // drawer alike, in query-id order — 42 on the frozen corpus.
    assert_eq!(
        asks.len(),
        expected.queries.len(),
        "--with-drawer asks every manifest question"
    );
    let ask_ids: Vec<&str> = asks
        .iter()
        .map(|ask| ask["query_id"].as_str().unwrap())
        .collect();
    let expected_ids: Vec<&str> = expected.queries.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ask_ids, expected_ids, "drawer rows join in query-id order");

    for ask in asks {
        assert!(ask["question"].as_str().is_some_and(|q| !q.is_empty()));
        assert_eq!(ask["status"], json!("ok"));
        // The typed envelope survives identically for drawer rows:
        // the fake router's count route answers with the whole-corpus
        // count, and the deterministic backstop owns the who-is rows.
        let outcome = ask["form"]["outcome"].as_str().unwrap();
        assert!(["answered", "no_match"].contains(&outcome));
        if ask["form"]["counts"].is_object() {
            assert_eq!(ask["form"]["counts"]["total"], json!(175));
        }
    }
    let by_id = |id: &str| asks.iter().find(|a| a["query_id"] == json!(id)).unwrap();
    // The drawer's deterministic fake-router outcomes. Q36 carries the
    // canonical who-is shape, so the backstop rescues the count route
    // into a sender-scoped search and the mirror answers with the
    // contact's own mail. Q42's presupposition shape ("Do we know who
    // … is?") is not a who-is form, so it rides the count route like
    // Q37-Q41 — the fake router cannot specialize any of them; the
    // trap refusal itself is proven against a real model.
    assert_eq!(by_id("Q36")["form"]["outcome"], json!("answered"));
    let q36_rows = by_id("Q36")["form"]["rows"].as_array().unwrap();
    assert_eq!(
        q36_rows.len(),
        3,
        "the backstop search finds the contact's mail: {q36_rows:?}"
    );
    for id in ["Q37", "Q38", "Q39", "Q40", "Q41", "Q42"] {
        assert_eq!(by_id(id)["form"]["outcome"], json!("answered"), "{id}");
        assert_eq!(by_id(id)["form"]["counts"]["total"], json!(175), "{id}");
    }

    let record_text = std::fs::read_to_string(&record_path).unwrap();
    for query in &expected.queries {
        assert!(
            !record_text.contains(&query.answer_json),
            "expected answer of {} leaked into the run record",
            query.id
        );
    }

    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Live-fire gate for the card's last-answered pair: the full pipeline
/// under the fake model writes `ask_last` onto the whiteboard card in
/// the redirected state dir, and the pair that lands carries the LAST
/// asked question — swap-on-answer — with a non-empty answer-or-value
/// and a tool label. The fake model's asks are near-instant, so one
/// repeat's whole ask phase can pass inside a single 200ms heartbeat
/// window; with two repeats the final pair provably survives the ask
/// loop into the second repeat's long pipeline phase, where the
/// heartbeat flushes it and the poll reads it. The card is deleted at
/// clean finish, so the test then kills the child: the unclean exit
/// leaves the card behind (the abnormal-death shape) and the durable
/// copy carries the assertions.
#[test]
fn ask_last_pair_lands_on_the_live_card_with_the_final_question() {
    let dir = scratch_dir("ask-last");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let expected =
        anymatter_eval::expected::read(&scenario_dir().join("manifest_eval.db")).unwrap();
    let last_core = expected
        .queries
        .iter()
        .rev()
        .find(|query| !query.drawer)
        .expect("the manifest has core queries");

    let port = spawn_fake_swiftlm();
    let mut child = eval_run(
        &cli_bin(),
        &runs,
        &state,
        Some(&format!("http://127.0.0.1:{port}")),
    )
    .args(["--repeats", "2"])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn anymatter_eval");
    let child_pid = child.id();

    // The card's file name carries the minted run id, so match by
    // content: exactly one card lives under the redirected state dir.
    let cards_dir = state.join("runs");
    let mut last_seen: Option<Value> = None;
    let mut exit_status: Option<std::process::ExitStatus> = None;
    let deadline = Instant::now() + EVAL_CAP;
    let observed = loop {
        let mut found = None;
        if let Ok(entries) = std::fs::read_dir(&cards_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.extension().is_some_and(|ext| ext == "json") {
                    continue;
                }
                let Ok(card) = serde_json::from_str::<Value>(
                    &std::fs::read_to_string(&path).unwrap_or_default(),
                ) else {
                    continue;
                };
                if card["ask_last"]["qid"] == json!(last_core.id) {
                    found = Some(card);
                    break;
                }
                last_seen = Some(card);
            }
        }
        if let Some(card) = found {
            break Some(card);
        }
        if let Some(status) = child.try_wait().expect("poll anymatter_eval") {
            exit_status = Some(status);
            break None;
        }
        assert!(
            Instant::now() < deadline,
            "the card never carried the final pair within {}s",
            EVAL_CAP.as_secs()
        );
        std::thread::sleep(Duration::from_millis(25));
    };

    let _ = child.kill();
    let _ = child.wait();
    let Some(_) = observed else {
        let status = exit_status.expect("exit status recorded on the miss path");
        panic!(
            "the run finished ({status}) before the card carried the \
             final pair; last card seen: {}",
            last_seen
                .map(|card| card["ask_last"].to_string())
                .unwrap_or_else(|| "none".to_string())
        );
    };

    // The card outlives the killed run: the pair was written by the
    // live run and never went through a clean-finish delete.
    let mut cards: Vec<PathBuf> = std::fs::read_dir(&cards_dir)
        .expect("card runs dir readable after the kill")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    cards.sort();
    assert_eq!(cards.len(), 1, "exactly the one card survives: {cards:?}");
    let card: Value = serde_json::from_str(&std::fs::read_to_string(&cards[0]).unwrap()).unwrap();
    assert_eq!(card["schema"], json!("anymatter.eval.runcard"));
    let ask_last = &card["ask_last"];
    assert_eq!(
        ask_last["qid"],
        json!(last_core.id),
        "swap-on-answer: the pair holds the last asked question: {ask_last}"
    );
    assert_eq!(
        ask_last["question"],
        json!(last_core.question),
        "the pair carries that question's text: {ask_last}"
    );
    assert!(
        ask_last["answer"]
            .as_str()
            .is_some_and(|answer| !answer.is_empty())
            || ask_last["value"].as_object().is_some(),
        "the pair carries a non-empty answer or a typed value: {ask_last}"
    );
    assert!(
        ask_last["tool"]
            .as_str()
            .is_some_and(|tool| !tool.is_empty()),
        "the pair carries a tool label: {ask_last}"
    );

    for leftover in leftover_eval_dirs(child_pid) {
        let _ = std::fs::remove_dir_all(leftover);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--json-events` reserves stdout for one JSON object per line: the
/// human stream (opening line, progress, card) moves to stderr, every
/// stdout line decodes as a schema-1 event from the known envelope,
/// run_start opens with the resolved config, one repeat_done closes
/// per repeat with its durations, and run_end is the last event with
/// the record path and the exit code. Progress samples are checked
/// only when present: the fake model's drain can finish inside the
/// first throttle window, and the throttle contract is pinned by the
/// runner's unit tests instead.
#[test]
fn json_events_stream_is_machine_readable() {
    let dir = scratch_dir("events");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1", "--json-events"]),
    );
    assert_success(&outcome);

    let stdout = String::from_utf8_lossy(&outcome.output.stdout);
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        !stdout.contains("eval run:"),
        "stdout carries no human lines:\n{stdout}"
    );
    assert!(
        stderr.contains("inbox: northlight-machine"),
        "the human opening line moved to stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("eval run:"),
        "the human run line moved to stderr:\n{stderr}"
    );

    let lines: Vec<&str> = stdout.lines().collect();
    assert!(!lines.is_empty(), "at least run_start and run_end");
    let mut events: Vec<(String, Value)> = Vec::with_capacity(lines.len());
    for line in &lines {
        let value: Value = serde_json::from_str(line)
            .unwrap_or_else(|err| panic!("stdout line is not one JSON object: {line}\n{err}"));
        assert_eq!(value["schema_version"], json!(1), "line: {line}");
        let name = value["event"]
            .as_str()
            .unwrap_or_else(|| panic!("event tag missing: {line}"))
            .to_string();
        assert!(
            ["run_start", "progress", "repeat_done", "run_end"].contains(&name.as_str()),
            "unknown event name {name}: {line}"
        );
        events.push((name, value));
    }
    assert_eq!(events.first().unwrap().0, "run_start");
    assert_eq!(
        events.last().unwrap().0,
        "run_end",
        "run_end closes the stream"
    );

    let run_start = &events[0].1;
    assert_eq!(run_start["scenario"], json!("northlight-machine"));
    assert_eq!(run_start["repeats"], json!(1));
    assert!(
        run_start["cli_path"]
            .as_str()
            .is_some_and(|path| path.ends_with("anymatter-cli")),
        "resolved binary path rides run_start: {run_start}"
    );
    assert_eq!(run_start["model_acquisition"], json!("external"));
    assert_eq!(run_start["model_mode"], json!("base-url"));
    assert!(
        run_start["world_hash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty()),
        "identity hashes ride run_start"
    );

    for (name, event) in &events {
        if name != "progress" {
            continue;
        }
        assert_eq!(event["repeat"], json!(0));
        assert!(
            event["phase"].as_str().is_some_and(|phase| [
                "extracting",
                "filing",
                "embedding",
                "ask"
            ]
            .contains(&phase)),
            "progress phase from the known vocabulary: {event}"
        );
    }

    let repeat_dones: Vec<&Value> = events
        .iter()
        .filter(|(name, _)| name == "repeat_done")
        .map(|(_, event)| event)
        .collect();
    assert_eq!(repeat_dones.len(), 1, "one repeat_done per repeat");
    assert_eq!(repeat_dones[0]["repeat"], json!(0));
    assert_eq!(repeat_dones[0]["status"], json!("ok"));
    assert!(
        repeat_dones[0]["phases_ms"]
            .as_object()
            .is_some_and(|phases| !phases.is_empty()),
        "phase durations ride repeat_done"
    );

    let (record_path, record) = single_record(&runs);
    assert_eq!(record["repeats"][0]["status"], json!("ok"));
    let run_end = events.last().unwrap().1.clone();
    assert_eq!(
        run_end["record_path"].as_str(),
        Some(record_path.display().to_string()).as_deref(),
        "run_end names the record path: {run_end}"
    );
    assert!(
        run_end["report_path"].is_null(),
        "the fake model cannot pass scoring, so no report: {run_end}"
    );
    assert_eq!(
        run_end["score"],
        json!("failed"),
        "the scoring outcome distinguishes a failed score from an off opt-out: {run_end}"
    );
    assert_eq!(run_end["exit"], json!(0));
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A client that promises a body then stalls past the fake server's
/// read timeout is a load artifact (scheduler starvation), not a
/// protocol mismatch: the server must close THAT connection and keep
/// serving — the accept-loop thread dying (the pre-fix behavior: the
/// empty body tripped the discriminator panic) takes the whole model
/// endpoint down for the rest of the test, which is the under-load
/// failure shape the harness hardening targets. The mid-header
/// variant exercises the header loop's truncated-request path.
#[test]
fn fake_server_survives_a_client_that_stalls_mid_request() {
    let port = spawn_fake_swiftlm_with_read_timeout(Duration::from_secs(1));
    let mut staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    staller
        .write_all(
            b"POST /v1/chat/completions HTTP/1.1\r\nHost: fake\r\nContent-Length: 100\r\n\r\n",
        )
        .unwrap();
    staller.flush().unwrap();
    let mut header_staller = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    header_staller
        .write_all(b"POST /v1/chat/completions HTTP/1.1\r\nHost: fak")
        .unwrap();
    header_staller.flush().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    drop(staller);
    drop(header_staller);

    let mut probe = std::net::TcpStream::connect(("127.0.0.1", port))
        .expect("the server thread survived the stalled client");
    probe
        .write_all(b"GET /health HTTP/1.1\r\nHost: fake\r\n\r\n")
        .unwrap();
    let mut reply = String::new();
    probe.read_to_string(&mut reply).unwrap();
    assert!(
        reply.contains("\"status\":\"ok\""),
        "the server still answers after a stalled client:\n{reply}"
    );
}

/// A scenario directory without sent.mbox is legacy-shaped, not
/// broken: the run stays green, the corpus ingest covers the archive,
/// and the repeat records the skip as a note.
#[test]
fn missing_sent_mbox_skips_with_a_recorded_note() {
    let dir = scratch_dir("no-sent");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let scenario = dir.join("scenario");
    std::fs::create_dir_all(&scenario).unwrap();
    std::fs::copy(
        scenario_dir().join("manifest_eval.db"),
        scenario.join("manifest_eval.db"),
    )
    .unwrap();
    std::fs::copy(
        scenario_dir().join("corpus.mbox"),
        scenario.join("corpus.mbox"),
    )
    .unwrap();

    let mut cmd = Command::new(eval_bin());
    cmd.arg("run")
        .arg(&scenario)
        .arg("--cli")
        .arg(cli_bin())
        .arg("--repeats")
        .arg("1")
        .arg("--timeout-readiness-secs")
        .arg("10")
        .arg("--timeout-pipeline-secs")
        .arg("180");
    for key in MODEL_ENV_KEYS {
        cmd.env_remove(key);
    }
    let port = spawn_fake_swiftlm();
    cmd.env("ANYMATTER_MLX_BASE_URL", format!("http://127.0.0.1:{port}"));
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", &runs);
    cmd.env("ANYMATTER_MLX_STATE_DIR", &state);
    let outcome = finish_eval(&mut cmd);
    assert_success(&outcome);

    let (_, record) = single_record(&runs);
    let repeat = &record["repeats"][0];
    assert_eq!(repeat["status"], json!("ok"));
    assert_eq!(repeat["ingest"]["messages"], json!(161));
    assert!(repeat.get("sent_ingest").is_none());
    assert_eq!(
        repeat["notes"].as_array().map(|notes| notes[0].clone()),
        Some(json!("sent.mbox absent; sent-mail ingest skipped"))
    );
    // Seeds still run: sent mail is not the seed source, the manifest
    // is — the fourteen sent-mail mids simply resolve to nothing and land
    // in the unknown list (they were never ingested).
    assert_eq!(repeat["seed"]["resolved"], json!(149));
    assert_eq!(repeat["seed"]["unknown"], json!(14));
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn determinism_self_test_two_repeats() {
    let dir = scratch_dir("determinism");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "2"]),
    );
    assert_success(&outcome);

    let (_, record) = single_record(&runs);
    assert_eq!(record["config"]["repeats"], json!(2));
    let repeats = record["repeats"].as_array().unwrap();
    assert_eq!(repeats.len(), 2);
    let (first, second) = (&repeats[0], &repeats[1]);
    assert_eq!(first["status"], json!("ok"));
    assert_eq!(second["status"], json!("ok"));

    assert_eq!(
        normalized_labels(&first["labels"]),
        normalized_labels(&second["labels"]),
        "labels are identical across repeats (modulo the fact insert timestamp)"
    );

    let first_asks = first["asks"].as_array().unwrap();
    let second_asks = second["asks"].as_array().unwrap();
    assert_eq!(first_asks.len(), second_asks.len());
    for (a, b) in first_asks.iter().zip(second_asks) {
        assert_eq!(a["query_id"], b["query_id"]);
        assert_eq!(a["question"], b["question"]);
        assert_eq!(a["answer"], b["answer"]);
        assert_eq!(a["status"], b["status"]);
        assert_eq!(a["form"], b["form"], "typed forms are deterministic");
    }

    for field in ["extracted", "processed", "terminal_failed"] {
        assert_eq!(
            first["pipeline_status"][field], second["pipeline_status"][field],
            "pipeline counter {field} differs across repeats"
        );
    }
    assert_eq!(
        first["ingest"]["messages"], second["ingest"]["messages"],
        "ingest count differs across repeats"
    );

    // Wall-clock fields are deliberately excluded above — prove they
    // really are wall-clock by differing between the two repeats.
    assert_ne!(
        total_phase_ms(first),
        total_phase_ms(second),
        "phase timings were identical — the exclusion may be hiding a comparison bug"
    );

    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_scenario_lists_available_inboxes() {
    let dir = scratch_dir("nolist");
    let mut cmd = Command::new(eval_bin());
    cmd.arg("run");
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", dir.join("runs"));
    let outcome = finish_eval(&mut cmd);
    assert_eq!(outcome.output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("available inboxes: northlight-machine"),
        "listing on stderr: {stderr}"
    );
    assert!(
        stderr.contains("try `run northlight-machine`"),
        "hint on stderr: {stderr}"
    );
    assert!(
        !dir.join("runs").exists(),
        "no record is written when nothing ran"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_inbox_name_lists_available_inboxes() {
    let dir = scratch_dir("unknown");
    let mut cmd = Command::new(eval_bin());
    cmd.arg("run").arg("no-such-inbox");
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", dir.join("runs"));
    let outcome = finish_eval(&mut cmd);
    assert_eq!(outcome.output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("no inbox matches 'no-such-inbox'"),
        "failure names the argument: {stderr}"
    );
    assert!(
        stderr.contains("available inboxes: northlight-machine"),
        "listing on stderr: {stderr}"
    );
    assert!(
        !dir.join("runs").exists(),
        "no record is written when nothing ran"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The just-works form end to end through the door: a bare scenario
/// id, no --cli, no BASE_URL. The engine adopts the healthy fake on
/// the door port ("borrowed (already running)"), hands the endpoint
/// to every CLI child (external-mode, no locks), and the run completes
/// like the happy path — ending with the claim released.
#[test]
fn door_route_adopts_the_running_sidecar_end_to_end() {
    cli_bin(); // assert the auto-resolvable debug binary exists
    let dir = scratch_dir("dooradopt");
    let runs = dir.join("runs");
    let state = dir.join("door-state");
    std::fs::create_dir_all(&state).unwrap();
    let port = spawn_fake_swiftlm();
    let mut cmd = Command::new(eval_bin());
    cmd.arg("run")
        .arg("northlight-machine")
        .arg("--repeats")
        .arg("1")
        .arg("--timeout-readiness-secs")
        .arg("10")
        .arg("--timeout-pipeline-secs")
        .arg("180")
        .arg("--timeout-repeat-secs")
        .arg("300");
    for key in MODEL_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.env("ANYMATTER_MLX_STATE_DIR", &state)
        .env("ANYMATTER_MLX_PORT", port.to_string())
        .env("ANYMATTER_MLX_MODEL", "fake-model")
        .env("ANYMATTER_MLX_SIDECAR", dir.join("no-swiftlm"));
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", &runs);
    let outcome = finish_eval(&mut cmd);
    assert_success(&outcome);

    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("inbox: northlight-machine · app binary:"),
        "opening line on stderr: {stderr}"
    );
    assert!(
        stderr.contains("model: borrowed (already running)"),
        "adoption line on stderr: {stderr}"
    );

    let (_, record) = single_record(&runs);
    assert_eq!(record["config"]["model_acquisition"], json!("door-adopted"));
    assert_eq!(record["config"]["model_mode"], json!("sidecar"));
    assert!(
        !record["config"]["cli_path"].as_str().unwrap().is_empty(),
        "the auto-resolved binary is recorded like an explicit one"
    );
    let repeats = record["repeats"].as_array().unwrap();
    assert_eq!(repeats.len(), 1);
    let repeat = &repeats[0];
    assert_eq!(repeat["status"], json!("ok"));
    assert_eq!(repeat["ingest"]["messages"], json!(161));
    assert_eq!(repeat["sent_ingest"]["messages"], json!(14));
    assert_eq!(repeat["pipeline_status"]["idle_done"], json!(true));
    assert_eq!(
        repeat["health"]["model"]["base_url"],
        json!(format!("http://127.0.0.1:{port}")),
        "children ran external-mode against the adopted endpoint"
    );
    let asks = repeat["asks"].as_array().unwrap();
    assert!(!asks.is_empty());
    for ask in asks {
        assert_eq!(ask["status"], json!("ok"));
    }
    let by_id = |id: &str| asks.iter().find(|a| a["query_id"] == json!(id)).unwrap();
    assert_eq!(by_id("Q01")["form"]["outcome"], json!("no_match"));
    assert_eq!(by_id("Q10")["form"]["outcome"], json!("no_match"));

    assert!(
        leftover_eval_dirs(outcome.child_pid).is_empty(),
        "repeat temp dirs cleaned up"
    );
    assert!(
        claims_lock_is_free(&state),
        "the engine releases its claim at run end"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_cli_path_fails_cleanly() {
    let dir = scratch_dir("badcli");
    let runs = dir.join("runs");
    let state = dir.join("state");
    // The env makes the model plan external so the run reaches the
    // --cli check: on machines without a repo sidecar (CI checkouts)
    // the missing-sidecar fail-fast would fire first instead.
    let outcome = finish_eval(
        eval_run(Path::new("/nonexistent/anymatter-cli"), &runs, &state, None)
            .env("ANYMATTER_MLX_SIDECAR", dir.join("no-swiftlm"))
            .args(["--repeats", "1"]),
    );
    assert_eq!(outcome.output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("--cli path is not a file"),
        "clear failure message on stderr: {stderr}"
    );
    assert!(
        leftover_eval_dirs(outcome.child_pid).is_empty(),
        "no repeat temp dirs survive a pre-spawn failure"
    );
    assert!(
        !runs.exists(),
        "no record is written for a pre-spawn failure"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// No BASE_URL means the door route: with the door pointed at a fresh
/// state dir, an ephemeral port, and a sidecar binary that does not
/// exist, acquisition fails fast with the plain-language spawn error
/// and exits 1 — and the failed acquire leaves no claim held.
#[test]
fn door_route_without_a_sidecar_fails_fast_and_releases_the_claim() {
    let dir = scratch_dir("doorfail");
    let runs = dir.join("runs");
    let state = dir.join("door-state");
    std::fs::create_dir_all(&state).unwrap();
    let mut cmd = eval_run(&cli_bin(), &runs, &state, None);
    cmd.args(["--repeats", "1"])
        .env("ANYMATTER_MLX_PORT", unused_port().to_string())
        .env("ANYMATTER_MLX_SIDECAR", dir.join("no-swiftlm"));
    let outcome = finish_eval(&mut cmd);
    assert_eq!(outcome.output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("failed to spawn"),
        "plain door failure on stderr: {stderr}"
    );
    assert!(
        stderr.contains("ANYMATTER_MLX_SIDECAR"),
        "fix hint on stderr: {stderr}"
    );
    assert!(
        std::fs::read_dir(&runs)
            .map(|entries| {
                entries.flatten().all(|entry| {
                    entry
                        .metadata()
                        .map(|meta| meta.len() == 0)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false),
        "a failed acquisition leaves only empty record reservations, no record"
    );
    assert!(
        claims_lock_is_free(&state),
        "the failed acquire must not leave a claim held"
    );
    assert!(
        leftover_eval_dirs(outcome.child_pid).is_empty(),
        "no repeat temp dirs survive a failed acquisition"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An external endpoint that never answers still produces a complete
/// record: the repeat fails at readiness with the named error, the
/// CLI's stderr tail is captured for the record, and the run exits 1.
#[test]
fn dead_external_endpoint_times_out_at_readiness() {
    let dir = scratch_dir("deadendpoint");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{}", unused_port())),
        )
        .args(["--repeats", "1", "--timeout-readiness-secs", "2"]),
    );
    assert_eq!(outcome.output.status.code(), Some(1));

    let (_, record) = single_record(&runs);
    assert_eq!(record["config"]["model_mode"], json!("base-url"));
    let repeats = record["repeats"].as_array().unwrap();
    assert_eq!(repeats.len(), 1);
    let repeat = &repeats[0];
    assert_eq!(repeat["status"], json!("failed"));
    let error = repeat["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("never became ready"),
        "error names the readiness failure: {error}"
    );
    let tail = repeat["stderr_tail"].as_str().unwrap_or_default();
    assert!(
        tail.contains("[anymatter:cli]"),
        "fixed-code CLI stderr captured in the tail: {tail}"
    );
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A model endpoint that goes silent mid-drain wedges the pipeline
/// with a frozen (phase, done) pair: the stall detector must kill the
/// repeat at the (tiny, test) stall window — seconds — while the
/// pipeline budget behind it is far higher (600s), and the failed
/// record carries the frozen status sample, no labels, and no asks.
#[test]
fn stalled_pipeline_fails_at_the_stall_window_not_the_total_cap() {
    let dir = scratch_dir("stallkill");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm_freezing_after(3);
    let started = Instant::now();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args([
            "--repeats",
            "1",
            "--stall-window-secs",
            "5",
            "--timeout-pipeline-secs",
            "600",
        ]),
    );
    let elapsed = started.elapsed();
    assert_eq!(outcome.output.status.code(), Some(1));
    assert!(
        elapsed < Duration::from_secs(120),
        "the stall kill must end the run in seconds, took {elapsed:?} — \
         that is the total-cap shape, not the stall shape"
    );

    let (record_path, record) = single_record(&runs);
    let repeat = &record["repeats"].as_array().unwrap()[0];
    assert_eq!(repeat["status"], json!("failed"));
    let error = repeat["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("pipeline stalled"),
        "error names the stall: {error}"
    );
    assert!(
        !error.contains("budget"),
        "the total cap must not be the binding limit: {error}"
    );
    assert!(
        repeat["pipeline_status"].is_object(),
        "the frozen status sample is recorded as evidence: {}",
        repeat["pipeline_status"]
    );
    assert!(
        repeat["labels"].is_null(),
        "no labels on a failed repeat: {}",
        repeat["labels"]
    );
    assert!(
        repeat["asks"].as_array().is_some_and(Vec::is_empty),
        "no asks ran past the stall"
    );
    assert!(
        !record_path.with_extension("report.txt").exists(),
        "a failed repeat is not scored"
    );
    let stderr = String::from_utf8_lossy(&outcome.output.stderr);
    assert!(
        stderr.contains("no scoreable repeats"),
        "scoring skips an all-failed run: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&outcome.output.stdout);
    assert!(
        stdout.contains("stall suspected"),
        "the half-window warning reaches the run's stdout: {stdout}"
    );
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The budget cap stays behind the stall detector as the total backstop:
/// a slow-but-progressing drain never trips the stall (default window),
/// yet the tiny pipeline budget still fails the repeat with the
/// budget message.
#[test]
fn budget_cap_still_trips_despite_progress() {
    let dir = scratch_dir("budgetcap");
    let runs = dir.join("runs");
    let state = dir.join("state");
    // Every completion answered after 1s: done keeps advancing, the
    // default 900s stall window can never fire, the 5s budget does.
    let port = spawn_fake_swiftlm_slow_start(1_000, Duration::from_secs(1));
    let started = Instant::now();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1", "--timeout-pipeline-secs", "5"]),
    );
    let elapsed = started.elapsed();
    assert_eq!(outcome.output.status.code(), Some(1));
    assert!(
        elapsed < Duration::from_secs(120),
        "the budget kill must end the run quickly, took {elapsed:?}"
    );

    let (_, record) = single_record(&runs);
    let repeat = &record["repeats"].as_array().unwrap()[0];
    assert_eq!(repeat["status"], json!("failed"));
    let error = repeat["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("did not reach a terminal state within the budget"),
        "error names the budget: {error}"
    );
    assert!(
        !error.contains("pipeline stalled"),
        "progressing work must never read as a stall: {error}"
    );
    assert!(
        repeat["labels"].is_null(),
        "no labels on a failed repeat: {}",
        repeat["labels"]
    );
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A drain that advances on a slow cadence (a completion every ~2s,
/// stall window 5s) resets the freeze clock on every sample: the run
/// completes and the record never carries a stall failure.
#[test]
fn advancing_progress_never_trips_stall() {
    let dir = scratch_dir("advancing");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm_slow_start(6, Duration::from_secs(2));
    let started = Instant::now();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1", "--stall-window-secs", "5"]),
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(300),
        "a slow-start run must still finish promptly, took {elapsed:?}"
    );
    assert_success(&outcome);

    let (_, record) = single_record(&runs);
    assert_eq!(record["repeats"][0]["status"], json!("ok"));
    let record_text = serde_json::to_string(&record).unwrap();
    assert!(
        !record_text.contains("pipeline stalled"),
        "advancing progress must never produce a stall failure:\n{record_text}"
    );
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_orphan_temp_dirs_after_success() {
    let dir = scratch_dir("orphans");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1"]),
    );
    assert_success(&outcome);
    assert!(
        leftover_eval_dirs(outcome.child_pid).is_empty(),
        "repeat temp dirs must be cleaned up after a successful run"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--no-score` keeps the run and its record intact but skips the
/// card: no report file beside the record, no card lines on stdout.
#[test]
fn no_score_flag_skips_the_card_and_report() {
    let dir = scratch_dir("noscore");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(
            &cli_bin(),
            &runs,
            &state,
            Some(&format!("http://127.0.0.1:{port}")),
        )
        .args(["--repeats", "1", "--no-score"]),
    );
    assert_success(&outcome);

    let (record_path, record) = single_record(&runs);
    assert_eq!(record["repeats"][0]["status"], json!("ok"));
    let stdout = String::from_utf8_lossy(&outcome.output.stdout);
    assert!(
        !stdout.contains("Pipeline Eval"),
        "no score card on stdout:\n{stdout}"
    );
    assert!(
        !record_path.with_extension("report.txt").exists(),
        "no report file beside the record"
    );
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A scoring failure after a successful run must not fail the run:
/// the manifest is swapped for garbage once the repeats have started
/// (the run hashed the original at start), so the in-process score
/// step cannot load the truth — the record is still complete, the
/// warning names it and the retry command, and the exit stays 0.
#[test]
fn scoring_failure_after_success_warns_without_failing_the_run() {
    let dir = scratch_dir("scorefail");
    let runs = dir.join("runs");
    let state = dir.join("state");
    let scenario = dir.join("scenario");
    std::fs::create_dir_all(&scenario).unwrap();
    let manifest = scenario.join("manifest_eval.db");
    std::fs::copy(scenario_dir().join("manifest_eval.db"), &manifest).unwrap();
    std::fs::copy(
        scenario_dir().join("corpus.mbox"),
        scenario.join("corpus.mbox"),
    )
    .unwrap();

    let mut cmd = Command::new(eval_bin());
    cmd.arg("run")
        .arg(&scenario)
        .arg("--manifest")
        .arg(&manifest)
        .arg("--cli")
        .arg(cli_bin())
        .arg("--repeats")
        .arg("1")
        .arg("--timeout-readiness-secs")
        .arg("10")
        .arg("--timeout-pipeline-secs")
        .arg("180")
        .arg("--timeout-repeat-secs")
        .arg("300");
    for key in MODEL_ENV_KEYS {
        cmd.env_remove(key);
    }
    let port = spawn_fake_swiftlm();
    cmd.env("ANYMATTER_MLX_BASE_URL", format!("http://127.0.0.1:{port}"));
    cmd.env("ANYMATTER_EVAL_RUNS_DIR", &runs);
    cmd.env("ANYMATTER_MLX_STATE_DIR", &state);

    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anymatter_eval");
    let mut stdout_reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        stderr_pipe.read_to_string(&mut buf).expect("read stderr");
        buf
    });
    // Everything before the run-start line is setup; by then the
    // manifest hash is already locked into the record-to-be.
    let mut stdout = String::new();
    let mut started = false;
    for _ in 0..100 {
        let mut line = String::new();
        if stdout_reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        stdout.push_str(&line);
        if line.starts_with("eval run:") {
            started = true;
            break;
        }
    }
    assert!(
        started,
        "run-start line never appeared on stdout:\n{stdout}"
    );
    std::fs::write(&manifest, b"not a database").unwrap();

    let deadline = Instant::now() + EVAL_CAP;
    loop {
        if child.try_wait().expect("poll anymatter_eval").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "anymatter_eval did not finish within {}s",
            EVAL_CAP.as_secs()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    let run_ok = child.wait().expect("wait anymatter_eval").success();
    stdout_reader
        .read_to_string(&mut stdout)
        .expect("drain stdout");
    let stderr = stderr_reader.join().expect("stderr reader thread");

    assert!(run_ok, "scoring must not fail a successful run");
    let (record_path, record) = single_record(&runs);
    assert_eq!(record["repeats"][0]["status"], json!("ok"));
    assert!(
        stderr.contains("warning: scoring after the run failed"),
        "plain warning on stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(&format!("anymatter_eval score {}", record_path.display())),
        "warning names the retry command with the record path:\n{stderr}"
    );
    assert!(
        !stdout.contains("Pipeline Eval"),
        "no card on stdout after a scoring failure:\n{stdout}"
    );
    assert!(
        !record_path.with_extension("report.txt").exists(),
        "no report file after a scoring failure"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
