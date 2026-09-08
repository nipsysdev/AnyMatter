use anymatter_eval::expand::Expander;
use anymatter_eval::glm::GlmClient;
use anymatter_eval::lint;
use anymatter_eval::parse_world;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

const MINIMAL: &str = include_str!("fixtures/minimal.yaml");

/// Canned client: responses keyed by stage, served in order; records every
/// (system, user) pair so tests can assert the repair loop fed findings
/// back into the prompts.
struct FakeClient {
    calls: RefCell<Vec<(String, String)>>,
    queues: HashMap<&'static str, Vec<String>>,
}

impl FakeClient {
    fn stage_of(system: &str) -> &'static str {
        if system.contains("Derive calibration ranges") {
            "meta-style"
        } else if system.contains("writing samples >= 20 chars") {
            "cast"
        } else if system.contains("Events cover the mutable facts") {
            "timeline"
        } else if system.contains("PLANNING list of the structured conversations") {
            "thread-specs"
        } else if system.contains("for ONE conversation exactly as specified") {
            "thread"
        } else if system.contains("the SINGLETON batch") {
            "plan"
        } else if system.contains("one singleton thread per email") {
            "emails"
        } else {
            "queries"
        }
    }
}

impl GlmClient for FakeClient {
    fn complete_json(
        &self,
        system: &str,
        user: &str,
        _temperature: f64,
        _thinking: bool,
    ) -> Result<String, anymatter_eval::glm::GlmError> {
        self.calls
            .borrow_mut()
            .push((system.to_string(), user.to_string()));
        let stage = Self::stage_of(system);
        let position = self
            .calls
            .borrow()
            .iter()
            .filter(|(s, _)| Self::stage_of(s) == stage)
            .count()
            - 1;
        self.queues
            .get(stage)
            .and_then(|queue| queue.get(position).or_else(|| queue.last()))
            .cloned()
            .ok_or_else(|| anymatter_eval::glm::GlmError::Transport("fake exhausted".into()))
    }
}

fn minimal_value() -> serde_json::Value {
    let world = parse_world(MINIMAL).expect("minimal fixture parses");
    serde_json::to_value(&world).expect("minimal serializes")
}

fn temp_out_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-eval-expand-{tag}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

fn queues_from(pairs: Vec<(&'static str, String)>) -> HashMap<&'static str, Vec<String>> {
    let mut queues: HashMap<&'static str, Vec<String>> = HashMap::new();
    for (stage, response) in pairs {
        queues.entry(stage).or_default().push(response);
    }
    queues
}

fn by_id(value: &serde_json::Value, key: &str, id: &str) -> serde_json::Value {
    value[key]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .cloned()
        .expect("id present in fixture")
}

fn deadline_table(value: &serde_json::Value) -> serde_json::Value {
    value["value_tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|table| table["thread"] == "T001" && table["key"] == "deadline")
        .cloned()
        .expect("deadline table present")
}

/// The structured-stage decomposition of the minimal fixture: the four
/// thread specs and their per-thread responses (singleton emails come from
/// the plan/batch path instead).
fn structured_thread_responses(value: &serde_json::Value) -> Vec<(&'static str, String)> {
    let specs = serde_json::json!({
        "specs": [
            {"purpose": "deadline chain", "kind": "chain", "participants": ["P01", "P02"], "matter": "M01", "email_count": 2, "value_changes": 1, "language": "en"},
            {"purpose": "review fork", "kind": "fork", "participants": ["P01", "P02", "P03"], "matter": "M01", "email_count": 3, "value_changes": 0, "language": "en"},
            {"purpose": "broken reply", "kind": "broken", "participants": ["P01", "P03"], "matter": "M01", "email_count": 2, "value_changes": 0, "language": "en"},
            {"purpose": "subject-collision pair", "kind": "subject_collision", "participants": ["P01", "P02", "P03"], "matter": "M01", "email_count": 2, "value_changes": 0, "language": "en"}
        ]
    });
    vec![
        ("thread-specs", specs.to_string()),
        (
            "thread",
            serde_json::json!({
                "threads": [by_id(value, "threads", "T001")],
                "emails": [by_id(value, "emails", "E001"), by_id(value, "emails", "E002")],
                "value_tables": [deadline_table(value)]
            })
            .to_string(),
        ),
        (
            "thread",
            serde_json::json!({
                "threads": [by_id(value, "threads", "T002")],
                "emails": [by_id(value, "emails", "E003"), by_id(value, "emails", "E004"), by_id(value, "emails", "E005")],
                "value_tables": []
            })
            .to_string(),
        ),
        (
            "thread",
            serde_json::json!({
                "threads": [by_id(value, "threads", "T003")],
                "emails": [by_id(value, "emails", "E006"), by_id(value, "emails", "E007")],
                "value_tables": []
            })
            .to_string(),
        ),
        (
            "thread",
            serde_json::json!({
                "threads": [by_id(value, "threads", "T004"), by_id(value, "threads", "T005")],
                "emails": [by_id(value, "emails", "E008"), by_id(value, "emails", "E009")],
                "value_tables": []
            })
            .to_string(),
        ),
    ]
}

/// The singleton path of the minimal fixture: trap host designation, plan
/// lines for E010-E020, and the batch carrying them.
fn singleton_responses(value: &serde_json::Value) -> Vec<(&'static str, String)> {
    let plan = serde_json::json!({
        "plan": [
            {"address": "marc@halcyon.example", "class": "personal", "count": 1},
            {"address": "notifications@meridian.example", "class": "transactional", "count": 1},
            {"address": "hello@fieldnotes.example", "class": "newsletter", "count": 1},
            {"address": "notifications@meridian.example", "class": "notification", "count": 1},
            {"address": "devi@northlight.studio", "class": "calendar", "count": 1},
            {"address": "devi@northlight.studio", "class": "automated", "count": 1},
            {"address": "it-helpdesk@freemail.example", "class": "notification", "count": 1},
            {"address": "no-reply@northbeam.example", "class": "transactional", "count": 1},
            {"address": "notifications@meridian.example", "class": "newsletter", "count": 1},
            {"address": "mailer-daemon@meridian.example", "class": "automated", "count": 1},
            {"address": "devi@northlight.studio", "class": "personal", "count": 1}
        ],
        "organizations": [],
        "people": [],
        "trap_hosts": [{"person": "P06", "emails": ["E012"]}]
    });
    let mut threads = Vec::new();
    let mut emails = Vec::new();
    for thread_id in [
        "T006", "T007", "T008", "T009", "T010", "T011", "T012", "T013", "T014", "T015", "T016",
    ] {
        threads.push(by_id(value, "threads", thread_id));
    }
    for email_id in [
        "E010", "E011", "E012", "E013", "E014", "E015", "E016", "E017", "E018", "E019", "E020",
    ] {
        emails.push(by_id(value, "emails", email_id));
    }
    vec![
        ("plan", plan.to_string()),
        (
            "emails",
            serde_json::json!({"threads": threads, "emails": emails}).to_string(),
        ),
    ]
}

/// Cast with the trap's appears_in cleared — the plan stage fills it via
/// trap_hosts, exactly as the real flow does.
fn cast_response(value: &serde_json::Value) -> String {
    let mut cast = value["cast"].clone();
    for person in cast["people"].as_array_mut().unwrap() {
        if person["trap"] == serde_json::json!(true) {
            person["appears_in"] = serde_json::json!([]);
        }
    }
    serde_json::json!({"cast": cast, "personas": value["personas"]}).to_string()
}

fn queries_response(value: &serde_json::Value) -> String {
    serde_json::json!({"queries": value["queries"], "coverage": value["coverage"]}).to_string()
}

#[test]
fn expansion_round_trips_the_minimal_world() {
    let value = minimal_value();
    let mut responses = vec![
        (
            "meta-style",
            serde_json::json!({"meta": value["meta"], "style": value["style"]}).to_string(),
        ),
        ("cast", cast_response(&value)),
        (
            "timeline",
            serde_json::json!({"timeline": value["timeline"], "matters": value["matters"]})
                .to_string(),
        ),
    ];
    responses.extend(structured_thread_responses(&value));
    responses.extend(singleton_responses(&value));
    responses.push(("queries", queries_response(&value)));

    let client = FakeClient {
        calls: RefCell::new(Vec::new()),
        queues: queues_from(responses),
    };
    let out_dir = temp_out_dir("happy");
    let world = Expander::new(&client, "minimal-fixture", &out_dir)
        .run("a test outline", false)
        .expect("expansion succeeds");
    assert_eq!(world.emails.len(), 20);
    assert_eq!(world.queries.len(), 2);
    let findings = lint::run(&world);
    assert!(
        !lint::has_errors(&findings),
        "expanded world must be lint-clean: {findings:#?}"
    );
    let written = std::fs::read_to_string(out_dir.join("world.yaml")).expect("world.yaml written");
    assert!(parse_world(&written).is_ok(), "written YAML must re-parse");
}

#[test]
fn email_batches_repair_from_lint_findings() {
    let value = minimal_value();
    let mut broken_batch = singleton_responses(&value);
    let last = broken_batch.last_mut().expect("batch response present");
    // Corrupt E016's date to collide with E014 — the batch's structural
    // gate must catch it and the next call must receive the finding.
    let mut payload: serde_json::Value =
        serde_json::from_str(&last.1).expect("batch response is JSON");
    for email in payload["emails"].as_array_mut().unwrap() {
        if email["id"] == "E016" {
            email["date"] = serde_json::json!("2025-03-17T10:30:00Z");
        }
    }
    last.1 = payload.to_string();
    let mut responses = vec![
        (
            "meta-style",
            serde_json::json!({"meta": value["meta"], "style": value["style"]}).to_string(),
        ),
        ("cast", cast_response(&value)),
        (
            "timeline",
            serde_json::json!({"timeline": value["timeline"], "matters": value["matters"]})
                .to_string(),
        ),
    ];
    responses.extend(structured_thread_responses(&value));
    responses.extend(broken_batch);
    responses.extend(singleton_responses(&value));
    responses.push(("queries", queries_response(&value)));

    let client = FakeClient {
        calls: RefCell::new(Vec::new()),
        queues: queues_from(responses),
    };
    let out_dir = temp_out_dir("repair");
    let world = Expander::new(&client, "minimal-fixture", &out_dir)
        .run("a test outline", false)
        .expect("expansion with one repair succeeds");

    let email_stage_calls: Vec<(String, String)> = client
        .calls
        .borrow()
        .iter()
        .filter(|(s, _)| FakeClient::stage_of(s) == "emails")
        .cloned()
        .collect();
    assert_eq!(email_stage_calls.len(), 2, "broken batch then one repair");
    assert!(
        email_stage_calls[1].1.contains("date-unique"),
        "repair prompt must carry the lint finding, got: {}",
        email_stage_calls[1].1
    );
    assert_eq!(world.emails.len(), 20);
    assert!(!lint::has_errors(&lint::run(&world)));
}

#[test]
fn parse_retries_feed_the_error_back() {
    let value = minimal_value();
    let responses = vec![
        (
            "meta-style",
            serde_json::json!({"meta": value["meta"], "style": value["style"]}).to_string(),
        ),
        ("cast", cast_response(&value)),
        (
            "timeline",
            serde_json::json!({"timeline": value["timeline"], "matters": value["matters"]})
                .to_string(),
        ),
    ];
    let mut with_bad_first = vec![("meta-style", "```json\n{not valid}\n```".to_string())];
    with_bad_first.extend(responses);
    with_bad_first.extend(structured_thread_responses(&value));
    with_bad_first.extend(singleton_responses(&value));
    with_bad_first.push(("queries", queries_response(&value)));

    let client = FakeClient {
        calls: RefCell::new(Vec::new()),
        queues: queues_from(with_bad_first),
    };
    let out_dir = temp_out_dir("parse-retry");
    let world = Expander::new(&client, "minimal-fixture", &out_dir)
        .run("a test outline", false)
        .expect("expansion recovers after one bad JSON reply");
    assert_eq!(world.emails.len(), 20);
    let meta_calls: Vec<(String, String)> = client
        .calls
        .borrow()
        .iter()
        .filter(|(s, _)| FakeClient::stage_of(s) == "meta-style")
        .cloned()
        .collect();
    assert_eq!(meta_calls.len(), 2);
    assert!(
        meta_calls[1].0.contains("not valid JSON"),
        "retry system prompt must demand valid JSON"
    );
}
