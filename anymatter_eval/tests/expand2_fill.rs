use anymatter_eval::expand2::Expander2;
use anymatter_eval::glm::GlmClient;
use anymatter_eval::lint;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

/// Canned two-call client: serves the studio roster fixture for the
/// naming call, then fills every requested slot with kind-valid strings.
/// Asserting the call count here pins the v2 contract: exactly two model
/// calls per scenario.
struct FakeFillClient {
    calls: RefCell<Vec<(String, String)>>,
}

impl FakeFillClient {
    fn fill_payload(user: &str) -> String {
        let slots: Vec<(String, String, String)> =
            serde_json::from_str(user).expect("fill payload is the slot array");
        let mut values = HashMap::new();
        let mut n = 0usize;
        for (key, kind, _) in slots {
            n += 1;
            let value = match kind.as_str() {
                "person_name" => format!("Person {n}"),
                "org_name" => format!("Studio Org {n}"),
                "address" => format!("person{n}"),
                "title" => "Fake Studio Scenario".to_string(),
                "subject" => "Quarterly design review".to_string(),
                "value_date" => "2025-06-15".to_string(),
                "fact" => "Fact about this person for the eval.".to_string(),
                "summary" => "A matter summary sentence.".to_string(),
                "note" => "Purpose note for this email.".to_string(),
                "sample" => {
                    format!(
                        "{}{}",
                        "Writing sample in this person's voice. ",
                        "x".repeat(100)
                    )
                }
                other => panic!("unknown slot kind {other}"),
            };
            values.insert(key, value);
        }
        serde_json::to_string(&serde_json::json!({ "values": values })).unwrap()
    }
}

impl GlmClient for FakeFillClient {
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
        if system.contains("NAMING roster") {
            Ok(include_str!("fixtures/studio-roster.json").to_string())
        } else if system.contains("fill prose slots") {
            Ok(Self::fill_payload(user))
        } else {
            Err(anymatter_eval::glm::GlmError::Transport(
                "unexpected stage".into(),
            ))
        }
    }
}

fn temp_out_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-eval-expand2-{tag}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

#[test]
fn fill_call_produces_lint_clean_world_in_two_calls() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
    };
    let out = temp_out_dir("fill");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the fake fill test.")
        .expect("expand2 run succeeds with canned model");

    assert_eq!(
        client.calls.borrow().len(),
        2,
        "v2 is exactly two model calls: roster + fill"
    );
    let findings = lint::run(&world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
        .collect();
    assert!(
        errors.is_empty(),
        "filled world must stay lint-clean:\n{}",
        errors.join("\n")
    );
    assert!(
        (100..=140).contains(&world.emails.len()),
        "corpus stays in the acceptance range: {}",
        world.emails.len()
    );

    let yaml = std::fs::read_to_string(out.join("world.yaml")).expect("world.yaml written");
    assert!(
        !yaml.contains("{{k:"),
        "no unfilled slot tokens may survive the fill call"
    );
    assert!(
        yaml.contains("@freemail.example"),
        "synthesized correspondents live at the personal-mail domain"
    );
    let traps: Vec<_> = world.cast.people.iter().filter(|p| p.trap).collect();
    assert!(!traps.is_empty(), "traps survive the fill");
    for trap in traps {
        assert!(!trap.appears_in.is_empty(), "trap {} designated", trap.id);
    }
    let collisions: Vec<&str> = world
        .threads
        .iter()
        .filter(|t| t.kind == anymatter_eval::schema::ThreadKind::SubjectCollision)
        .filter_map(|t| t.subject_pinned.as_deref())
        .collect();
    assert!(collisions.len() >= 2, "collision pair exists post-fill");
    assert!(
        collisions.windows(2).all(|p| p[0] == p[1]),
        "collision partners keep the identical filled subject: {collisions:?}"
    );
}
