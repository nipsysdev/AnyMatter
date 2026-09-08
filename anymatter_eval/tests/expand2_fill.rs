use anymatter_eval::expand2::Expander2;
use anymatter_eval::glm::GlmClient;
use anymatter_eval::lint;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

/// Canned two-call client: serves the studio roster fixture for the
/// naming call, then fills every requested slot with kind-valid strings.
/// Asserting the call count here pins the v2 contract: exactly two model
/// calls per scenario when the model returns every key.
struct FakeFillClient {
    calls: RefCell<Vec<(String, String)>>,
    /// Number of trailing keys the first fill response drops, and the
    /// repair round must re-request (the observed live failure class:
    /// long single responses lose their tail).
    drop_tail_first: usize,
    /// First response reuses one local part for two address slots (the
    /// second observed live class); the repair must ban and replace it.
    duplicate_address_first: bool,
    /// First response writes an under-length writing sample (the third
    /// observed live class); the repair context must say what was wrong.
    short_sample_first: bool,
    /// First response names two distinct people identically (the fourth
    /// observed live class); the repair must force a distinct name.
    duplicate_name_first: bool,
    /// First roster response carries an unrepaired duplicate name (the
    /// sixth live class, exposed once fills anchored to roster names):
    /// the roster stage must reject and re-draw, not the fill.
    duplicate_roster_first: bool,
}

impl FakeFillClient {
    fn fill_payload(
        user: &str,
        drop_tail: usize,
        duplicate_address: bool,
        short_sample: bool,
        duplicate_name: bool,
    ) -> String {
        let slots: Vec<(String, String, String)> =
            serde_json::from_str(user).expect("fill payload is the slot array");
        let mut values: HashMap<String, String> = HashMap::new();
        let mut address_index = 0usize;
        let mut name_index = 0usize;
        for (key, kind, _) in slots.iter().take(slots.len().saturating_sub(drop_tail)) {
            // Key-derived numbering stays unique across repair rounds,
            // where a per-payload counter would restart and collide.
            let num = key.rsplit('-').next().unwrap_or("0");
            let value = match kind.as_str() {
                "person_name" => {
                    name_index += 1;
                    if duplicate_name && name_index == 2 {
                        // Reuse the first person's name — the duplicate
                        // the repair round must reject.
                        values
                            .values()
                            .find(|v| v.starts_with("Person "))
                            .cloned()
                            .unwrap_or_else(|| format!("Person {num}"))
                    } else {
                        format!("Person {num}")
                    }
                }
                "org_name" => format!("Studio Org {num}"),
                "address" => {
                    address_index += 1;
                    if duplicate_address && address_index == 2 {
                        // Reuse the first address slot's local part — the
                        // collision the repair round must detect and ban.
                        values
                            .values()
                            .find(|v| v.starts_with("person") && !v.contains(' '))
                            .cloned()
                            .unwrap_or_else(|| format!("person{num}"))
                    } else {
                        format!("person{num}")
                    }
                }
                "title" => "Fake Studio Scenario".to_string(),
                "subject" => "Quarterly design review".to_string(),
                "value_date" => "2025-06-15".to_string(),
                "fact" => "Fact about this person for the eval.".to_string(),
                "summary" => "A matter summary sentence.".to_string(),
                "note" => "Purpose note for this email.".to_string(),
                "sample" => {
                    let base = "Writing sample in this person's voice. ";
                    if short_sample {
                        base.to_string()
                    } else {
                        format!("{}{}", base, "x".repeat(100))
                    }
                }
                other => panic!("unknown slot kind {other}"),
            };
            values.insert(key.clone(), value);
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
        let fill_round = self
            .calls
            .borrow()
            .iter()
            .filter(|(s, _)| s.contains("fill prose slots"))
            .count();
        self.calls
            .borrow_mut()
            .push((system.to_string(), user.to_string()));
        if system.contains("NAMING roster") {
            let roster_round = self
                .calls
                .borrow()
                .iter()
                .filter(|(s, _)| s.contains("NAMING roster"))
                .count()
                - 1;
            if self.duplicate_roster_first && roster_round == 0 {
                let mut roster: serde_json::Value =
                    serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
                // Rename a second oneoff to an existing unrelated
                // person's name — a duplicate with no collision pair.
                roster["people"][10]["name"] = "Dana Whitfield".into();
                return Ok(roster.to_string());
            }
            Ok(include_str!("fixtures/studio-roster.json").to_string())
        } else if system.contains("fill prose slots") {
            let drop = if fill_round == 0 {
                self.drop_tail_first
            } else {
                0
            };
            // Duplicate on the first payload carrying at least two
            // address slots — correspondent addresses live in the later
            // chunks of the slot list.
            let short_sample = self.short_sample_first
                && user.matches("\"sample\"").count() >= 1
                && !self.calls.borrow().iter().take(fill_round).any(|(s, u)| {
                    s.contains("fill prose slots") && u.matches("\"sample\"").count() >= 1
                });
            let duplicate = self.duplicate_address_first
                && user.matches("\"address\"").count() >= 2
                && !self.calls.borrow().iter().take(fill_round).any(|(s, u)| {
                    s.contains("fill prose slots") && u.matches("\"address\"").count() >= 2
                });
            Ok(Self::fill_payload(
                user,
                drop,
                duplicate,
                short_sample,
                self.duplicate_name_first,
            ))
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
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
    };
    let out = temp_out_dir("fill");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the fake fill test.")
        .expect("expand2 run succeeds with canned model");

    // Chunked fill: one roster call plus bounded-size fill calls, each
    // payload no larger than the chunk cap and the union of payloads
    // covering every slot exactly once.
    let calls = client.calls.borrow();
    let fill_calls: Vec<&(String, String)> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .collect();
    assert!(
        fill_calls.len() >= 2,
        "fill is chunked, not one monolithic call"
    );
    let mut requested: Vec<String> = Vec::new();
    for (_, payload) in &fill_calls {
        let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
        assert!(
            slots.len() <= 50,
            "fill payloads stay at the response-size cap: {}",
            slots.len()
        );
        requested.extend(slots.into_iter().map(|(key, _, _)| key));
    }
    assert_eq!(
        requested.len(),
        requested
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        "no slot is requested twice in the clean path"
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
    for email in &world.emails {
        if let Some(note) = &email.notes {
            assert!(
                !note.starts_with('['),
                "every email note is prose, not a code marker: {note:?}"
            );
        }
    }
    for person in &world.cast.people {
        assert!(
            !person.canonical.name.trim().is_empty(),
            "canonical names fill alongside display aliases: {}",
            person.id
        );
    }
    let trap_hosts: Vec<Vec<String>> = world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.appears_in.clone())
        .collect();
    assert!(!trap_hosts.is_empty(), "traps exist");
    if trap_hosts.len() > 1 && trap_hosts[0].len() == 1 {
        let firsts: std::collections::HashSet<&String> = trap_hosts.iter().map(|h| &h[0]).collect();
        assert_eq!(
            firsts.len(),
            trap_hosts.len().min(
                world
                    .emails
                    .iter()
                    .filter(|e| e.class == anymatter_eval::schema::EmailClass::Newsletter)
                    .count()
            ),
            "traps spread across distinct newsletter hosts"
        );
    }
    for persona in &world.personas {
        for fact in &persona.facts {
            assert!(
                !fact.ends_with('-'),
                "skeleton padding must not survive the fill: {fact:?}"
            );
        }
        for sample in &persona.writing_samples {
            assert!(
                !sample.ends_with('-'),
                "skeleton padding must not survive the fill: {sample:?}"
            );
        }
    }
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

/// The observed live failure class: one long fill response drops its
/// trailing keys (facts and samples at the end of the slot array), and
/// replaying the identical payload would fail identically. The repair
/// round must re-request ONLY the missing slots and still finish clean.
#[test]
fn dropped_tail_keys_get_a_targeted_repair_round() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 17,
        duplicate_address_first: false,
        short_sample_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
    };
    let out = temp_out_dir("repair");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the repair round test.")
        .expect("run succeeds via repair");

    let calls = client.calls.borrow();
    let fill_calls: Vec<&(String, String)> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .collect();
    let payload_sizes: Vec<usize> = fill_calls
        .iter()
        .map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            slots.len()
        })
        .collect();
    // First chunk at cap, then one repair call carrying exactly the 17
    // dropped keys, then the remaining chunks.
    assert_eq!(payload_sizes[0], 50, "first fill call is a full chunk");
    assert_eq!(
        payload_sizes[1], 17,
        "repair round carries exactly the dropped tail"
    );
    assert!(
        payload_sizes.iter().all(|size| *size <= 50),
        "no payload exceeds the chunk cap: {payload_sizes:?}"
    );

    let findings = lint::run(&world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(
        errors.is_empty(),
        "repaired world is lint-clean: {errors:?}"
    );
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"), "every slot filled after repair");
}

/// The second observed live class: the model reused one local part for
/// two correspondents. The repair loop must drop the losing duplicate,
/// ban its value in the re-request context, and finish with unique
/// addresses.
#[test]
fn duplicate_local_parts_get_banned_and_repaired() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: true,
        short_sample_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
    };
    let out = temp_out_dir("dupaddr");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the duplicate address test.")
        .expect("run succeeds via banned repair");

    let calls = client.calls.borrow();
    let fill_calls: Vec<&(String, String)> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .collect();
    let repairs: Vec<Vec<(String, String, String)>> = fill_calls
        .iter()
        .filter_map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            (slots.len() < 50).then_some(slots)
        })
        .collect();
    assert!(
        repairs.iter().any(|slots| slots.len() < 50
            && slots
                .iter()
                .any(|(_, kind, ctx)| kind == "address" && ctx.contains("must not be"))),
        "a repair round carries the banned local part in its context"
    );

    let findings = lint::run(&world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(
        errors.is_empty(),
        "repaired world is lint-clean: {errors:?}"
    );
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"), "every slot filled after repair");
}

/// The third observed live class: a sample slot fails the 120-char bar
/// repeatedly because the bare re-request never says what was wrong.
/// The repair context must carry the deficiency.
#[test]
fn short_samples_get_the_deficiency_in_the_repair_context() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: true,
        duplicate_name_first: false,
        duplicate_roster_first: false,
    };
    let out = temp_out_dir("shortsample");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the short sample test.")
        .expect("run succeeds via deficiency repair");

    let calls = client.calls.borrow();
    let repairs: Vec<Vec<(String, String, String)>> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .filter_map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            (slots.len() < 50).then_some(slots)
        })
        .collect();
    assert!(
        repairs.iter().any(|slots| slots
            .iter()
            .any(|(_, kind, ctx)| kind == "sample" && ctx.to_lowercase().contains("120"))),
        "the repair context states the 120-char requirement"
    );
    for persona in &world.personas {
        for sample in &persona.writing_samples {
            assert!(
                sample.chars().count() >= 120,
                "samples meet the bar post-repair"
            );
        }
    }
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"));
}

/// The fourth observed live class: two distinct people named
/// identically, which the alias-collision lint forbids outside a
/// collision group (whose members share one slot by construction).
#[test]
fn duplicate_person_names_get_banned_and_repaired() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        duplicate_name_first: true,
        duplicate_roster_first: false,
    };
    let out = temp_out_dir("dupname");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the duplicate name test.")
        .expect("run succeeds via banned-name repair");

    let calls = client.calls.borrow();
    let repairs: Vec<Vec<(String, String, String)>> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .filter_map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            (slots.len() < 50).then_some(slots)
        })
        .collect();
    assert!(
        repairs.iter().any(|slots| slots
            .iter()
            .any(|(_, kind, ctx)| kind == "person_name" && ctx.contains("already named"))),
        "the repair context names the collision"
    );
    let mut by_name: std::collections::HashMap<&str, Vec<Option<&str>>> =
        std::collections::HashMap::new();
    for person in &world.cast.people {
        by_name
            .entry(person.canonical.name.as_str())
            .or_default()
            .push(person.collision_group.as_deref());
    }
    let bad: Vec<(&str, usize)> = by_name
        .iter()
        .filter(|(_, groups)| {
            // A shared name is legal only when every holder belongs to
            // the SAME collision group (None is not a group).
            let legal = groups.iter().all(|g| g.is_some() && *g == groups[0]);
            groups.len() > 1 && !legal
        })
        .map(|(name, _)| (*name, by_name[name].len()))
        .collect();
    assert!(
        bad.is_empty(),
        "names duplicate only inside a collision group: {bad:?}"
    );
}

/// The sixth live class: the naming call itself emitted two unrelated
/// people with the same name. Once fills anchor to roster names, that
/// is unrepairable downstream — the roster stage must reject and re-draw.
#[test]
fn duplicate_roster_names_get_rejected_and_redrawn() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: true,
    };
    let out = temp_out_dir("duproster");
    let expander = Expander2::new(&client, "studio-v2", &out);
    let world = expander
        .run("Outline for the duplicate roster test.")
        .expect("run succeeds via roster redraw");

    let roster_calls = client
        .calls
        .borrow()
        .iter()
        .filter(|(s, _)| s.contains("NAMING roster"))
        .count();
    assert_eq!(roster_calls, 2, "one rejected roster, one clean redraw");
    let mut by_name: std::collections::HashMap<&str, Vec<Option<&str>>> =
        std::collections::HashMap::new();
    for person in &world.cast.people {
        by_name
            .entry(person.canonical.name.as_str())
            .or_default()
            .push(person.collision_group.as_deref());
    }
    let bad: Vec<&str> = by_name
        .iter()
        .filter(|(_, groups)| {
            let legal = groups.iter().all(|g| g.is_some() && *g == groups[0]);
            groups.len() > 1 && !legal
        })
        .map(|(name, _)| *name)
        .collect();
    assert!(
        bad.is_empty(),
        "redrawn world duplicates names only inside a collision group: {bad:?}"
    );
}
