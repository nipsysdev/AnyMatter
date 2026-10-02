//! End-to-end tests for `anymatter_eval run`: the real eval binary as
//! a subprocess, the real anymatter-cli built from src-tauri, and a
//! fake SwiftLM HTTP server (request-discriminating, std-only — the
//! proven pattern from src-tauri/tests/cli_mcp.rs). Every test keeps
//! its state inside its own scratch dir: the runs-dir override env
//! goes on the subprocess Command, never the test process.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use anymatter_door::runtime::CLAIMS_LOCK;
use anymatter_eval::client::MODEL_ENV_KEYS;

/// Hard ceiling for one eval invocation — the phase timeouts bound the
/// child already; this catches a pathological hang in the harness.
const EVAL_CAP: Duration = Duration::from_secs(300);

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
        "anymatter-cli is not built: {}\nbuild it first: cd src-tauri && cargo build --bin anymatter-cli",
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

// ---- fake SwiftLM ----

const HEALTH_OK: &str = r#"{"status":"ok","model":"fake-model"}"#;
const EXTRACTION_REPLY: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
/// The filing drain answers every assign-or-create call with a
/// fixed create decision (a file decision would need a live
/// candidate id; create is always valid).
const FILING_REPLY: &str = r#"{"action":"create","title":"Filed matter","observations":[]}"#;
const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
const PLAIN_ANSWER: &str = "Two messages, both about the root note.";
/// Canned replies for the sender-list seams: the sectioned picker
/// wants a row-number list, the one-liner a {relevant, line} JSON
/// object (digit-free line, so the fence keeps it).
const SELECTION_REPLY: &str = "1";
const ONELINER_REPLY: &str = r#"{"relevant": true, "line": "writes about the loft"}"#;

/// Minimal SwiftLM stand-in on an ephemeral port: GET /health answers
/// the ready probe (status must be exactly "ok"); POST
/// /v1/chat/completions is classified by the prompt discriminator
/// (layer-1 extraction vs ask router vs ask responder) and answered
/// with canned assistant content. An unrecognized request panics — the
/// fake no longer models the real prompt set, and answering garbage
/// would be worse than dying loudly.
fn spawn_fake_swiftlm() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(sock) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            continue;
        }
        let is_health = request_line.starts_with("GET /health");
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => break,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        let response = if is_health {
            HEALTH_OK.to_string()
        } else {
            let body = String::from_utf8_lossy(&body);
            if body.contains("You convert a question") {
                // Wire contract of the tools seam: the router request
                // must carry the menu and disabled thinking, and the
                // reply must put the tool call in the top-level
                // tool_calls channel — decide() reads only that
                // channel, so a content-wrapped canned reply routes
                // to the undecided terminal.
                assert!(
                    body.contains("\"tools\"") && body.contains("search_mail"),
                    "router request missing the tools menu"
                );
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["enable_thinking"],
                    Value::Bool(false),
                    "router request must disable thinking"
                );
                ROUTER_COUNTS.to_string()
            } else {
                let content = if body.contains("You extract structured facts") {
                    EXTRACTION_REPLY
                } else if body.contains("You file one email conversation") {
                    FILING_REPLY
                } else if body.contains("You are AnyMatter") {
                    PLAIN_ANSWER
                } else if body.contains("You are selecting rows from a numbered list.") {
                    SELECTION_REPLY
                } else if body.contains("You verify one row against a criterion.") {
                    ONELINER_REPLY
                } else {
                    panic!(
                        "fake swiftlm: completion request matched no discriminator (len={}): \
                          tried 'You extract structured facts', 'You convert a question', \
                          'You file one email conversation', 'You are AnyMatter', \
                          'You are selecting rows from a numbered list.', \
                          'You verify one row against a criterion.'",
                        body.len()
                    );
                };
                json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": content},
                        "finish_reason": "stop"
                    }]
                })
                .to_string()
            }
        };
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        let _ = stream.write_all(http.as_bytes());
        let _ = stream.flush();
    });
    port
}

// ---- eval subprocess plumbing ----

/// Build the `run` command with a deterministic model environment:
/// every model var is stripped first (the parent test process might
/// carry them), then the fake base URL is set when asked for. Records
/// are redirected into the test's own runs dir.
fn eval_run(cli: &Path, runs_dir: &Path, base_url: Option<&str>) -> Command {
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
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(&cli_bin(), &runs, Some(&format!("http://127.0.0.1:{port}")))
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
    // Both corpus files ingest: corpus.mbox as archive (141) and the
    // owner's sent.mbox as sent (10) — every count below sees the
    // full 151-email manifest.
    assert_eq!(repeat["ingest"]["messages"], json!(141));
    assert_eq!(repeat["sent_ingest"]["messages"], json!(10));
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
    // The manifest maps 140 of 151 emails (OOO trio + calendar stay
    // unseeded) and every mid resolves against the imported rows.
    assert_eq!(repeat["seed"]["resolved"], json!(140));
    assert_eq!(repeat["seed"]["unknown"], json!(0));
    assert_eq!(repeat["seed"]["unknown_mids"], json!([]));
    assert_eq!(
        repeat["labels"]["messages"].as_array().map(Vec::len),
        Some(151),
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
    assert_eq!(seeded_sender_classes, 140);
    let asks = repeat["asks"].as_array().unwrap();
    assert_eq!(asks.len(), expected.queries.len());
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
            assert_eq!(ask["form"]["counts"]["total"], json!(151));
        }
    }
    let by_id = |id: &str| asks.iter().find(|a| a["query_id"] == json!(id)).unwrap();
    // Q01 asks who the inbox owner is; her sent.mbox mail grounds
    // the who-is search.
    assert_eq!(by_id("Q01")["form"]["outcome"], json!("answered"));
    assert_eq!(
        by_id("Q09")["form"]["rows"].as_array().map(Vec::len),
        Some(3),
        "french who-is question answers as person rows"
    );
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

    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A scenario directory without sent.mbox is legacy-shaped, not
/// broken: the run stays green, the corpus ingest covers the archive,
/// and the repeat records the skip as a note.
#[test]
fn missing_sent_mbox_skips_with_a_recorded_note() {
    let dir = scratch_dir("no-sent");
    let runs = dir.join("runs");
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
    let outcome = finish_eval(&mut cmd);
    assert_success(&outcome);

    let (_, record) = single_record(&runs);
    let repeat = &record["repeats"][0];
    assert_eq!(repeat["status"], json!("ok"));
    assert_eq!(repeat["ingest"]["messages"], json!(141));
    assert!(repeat.get("sent_ingest").is_none());
    assert_eq!(
        repeat["notes"].as_array().map(|notes| notes[0].clone()),
        Some(json!("sent.mbox absent; sent-mail ingest skipped"))
    );
    // Seeds still run: sent mail is not the seed source, the manifest
    // is — the ten sent-mail mids simply resolve to nothing and land
    // in the unknown list (they were never ingested).
    assert_eq!(repeat["seed"]["resolved"], json!(130));
    assert_eq!(repeat["seed"]["unknown"], json!(10));
    assert!(leftover_eval_dirs(outcome.child_pid).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn determinism_self_test_two_repeats() {
    let dir = scratch_dir("determinism");
    let runs = dir.join("runs");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(&cli_bin(), &runs, Some(&format!("http://127.0.0.1:{port}")))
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
    assert_eq!(repeat["ingest"]["messages"], json!(141));
    assert_eq!(repeat["sent_ingest"]["messages"], json!(10));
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
    assert_eq!(by_id("Q01")["form"]["outcome"], json!("answered"));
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
    let outcome = finish_eval(
        eval_run(Path::new("/nonexistent/anymatter-cli"), &runs, None).args(["--repeats", "1"]),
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
    let mut cmd = eval_run(&cli_bin(), &runs, None);
    cmd.args(["--repeats", "1"])
        .env("ANYMATTER_MLX_STATE_DIR", &state)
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
        !runs.exists(),
        "no record is written when acquisition fails"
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

#[test]
fn no_orphan_temp_dirs_after_success() {
    let dir = scratch_dir("orphans");
    let runs = dir.join("runs");
    let port = spawn_fake_swiftlm();
    let outcome = finish_eval(
        eval_run(&cli_bin(), &runs, Some(&format!("http://127.0.0.1:{port}")))
            .args(["--repeats", "1"]),
    );
    assert_success(&outcome);
    assert!(
        leftover_eval_dirs(outcome.child_pid).is_empty(),
        "repeat temp dirs must be cleaned up after a successful run"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
