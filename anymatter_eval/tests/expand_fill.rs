use anymatter_eval::expand::Expander;
use anymatter_eval::glm::GlmClient;
use anymatter_eval::lint;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

/// Canned two-call client: serves the studio roster fixture for the
/// naming call, then fills every requested slot with kind-valid strings.
/// Asserting the call count here pins the expander contract: exactly two model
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
    /// First response embeds a "{{k:...}}" token inside a sample value:
    /// splice would blindly re-replace it, so the repair round must
    /// rewrite the value as plain text before anything is spliced.
    token_value_first: bool,
    /// First response names two distinct people identically (the fourth
    /// observed live class); the repair must force a distinct name.
    duplicate_name_first: bool,
    /// First roster response carries an unrepaired duplicate name (the
    /// sixth live class, exposed once fills anchored to roster names):
    /// the roster stage must reject and re-draw, not the fill.
    duplicate_roster_first: bool,
    /// A later chunk returns a person name already used by an EARLIER
    /// chunk: only the cross-chunk view can catch it, and the repair
    /// must ban it after the first chunk is already paid for.
    cross_chunk_name_dup: bool,
    /// Every fill response drops its whole payload: the repair ladder
    /// must exhaust and fail the run after a bounded number of calls.
    always_drop: bool,
    /// The final partial chunk omits one MIDDLE key once (the scattered
    /// class the final sweep exists to recover).
    drop_middle_last_chunk: bool,
    /// Person-name values handed out so far, for cross-chunk theft.
    seen_names: RefCell<Vec<String>>,
    /// One-shot latch for drop_middle_last_chunk.
    middle_dropped: RefCell<Option<bool>>,
}

impl FakeFillClient {
    #[allow(clippy::too_many_arguments)]
    fn fill_payload(
        user: &str,
        drop_tail: usize,
        duplicate_address: bool,
        short_sample: bool,
        token_sample: bool,
        duplicate_name: bool,
        steal_name: bool,
        drop_middle: bool,
        seen_names: &RefCell<Vec<String>>,
    ) -> String {
        let slots: Vec<(String, String, String)> =
            serde_json::from_str(user).expect("fill payload is the slot array");
        let mut values: HashMap<String, String> = HashMap::new();
        let mut address_index = 0usize;
        let mut name_index = 0usize;
        let skip_middle = drop_middle && slots.len() > 3;
        for (_, (key, kind, _)) in slots
            .iter()
            .enumerate()
            .take(slots.len().saturating_sub(drop_tail))
            .filter(|(index, _)| !(skip_middle && *index == slots.len() / 2))
        {
            // Key-derived numbering stays unique across repair rounds,
            // where a per-payload counter would restart and collide.
            let num = key.rsplit('-').next().unwrap_or("0");
            let value = match kind.as_str() {
                "person_name" => {
                    name_index += 1;
                    if steal_name && name_index == 1 {
                        // Steal the first name an earlier chunk returned
                        // — invisible to per-chunk checks.
                        seen_names.borrow()[0].clone()
                    } else if duplicate_name && name_index == 2 {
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
                "nickname" => format!("Nick {num}"),
                "typo" => format!("Persno {num}"),
                "formal" => format!("Me Person {num}"),
                "question" => format!("Qui est Person {num} ? Donnez son nom et son organisation."),
                "sample" => {
                    let base = "Writing sample in this person's voice. ";
                    if short_sample {
                        base.to_string()
                    } else if token_sample {
                        format!("{}{} {{{{k:other-slot}}}}", base, "x".repeat(100))
                    } else {
                        format!("{}{}", base, "x".repeat(100))
                    }
                }
                other => panic!("unknown slot kind {other}"),
            };
            if kind == "person_name" {
                seen_names.borrow_mut().push(value.clone());
            }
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
            let drop = if self.always_drop {
                usize::MAX / 2
            } else if fill_round == 0 {
                self.drop_tail_first
            } else {
                0
            };
            // Cross-chunk theft: a full (non-repair) chunk reuses a
            // name an earlier chunk returned (tracked in seen_names).
            let payload_slots: Vec<(String, String, String)> =
                serde_json::from_str(user).unwrap_or_default();
            let drop_middle = self.drop_middle_last_chunk
                && payload_slots.len() < 50
                && payload_slots.len() > 3
                && !self.middle_dropped.borrow().is_some_and(|dropped| dropped);
            let steal_name = self.cross_chunk_name_dup
                && fill_round > 0
                && payload_slots.len() == 50
                && payload_slots.iter().any(|(_, k, _)| k == "person_name")
                && !self.seen_names.borrow().is_empty();
            // Duplicate on the first payload carrying at least two
            // address slots — correspondent addresses live in the later
            // chunks of the slot list.
            let short_sample = self.short_sample_first
                && user.matches("\"sample\"").count() >= 1
                && !self.calls.borrow().iter().take(fill_round).any(|(s, u)| {
                    s.contains("fill prose slots") && u.matches("\"sample\"").count() >= 1
                });
            let token_sample = self.token_value_first
                && user.matches("\"sample\"").count() >= 1
                && !self.calls.borrow().iter().take(fill_round).any(|(s, u)| {
                    s.contains("fill prose slots") && u.matches("\"sample\"").count() >= 1
                });
            let duplicate = self.duplicate_address_first
                && user.matches("\"address\"").count() >= 2
                && !self.calls.borrow().iter().take(fill_round).any(|(s, u)| {
                    s.contains("fill prose slots") && u.matches("\"address\"").count() >= 2
                });
            if drop_middle {
                *self.middle_dropped.borrow_mut() = Some(true);
            }
            Ok(Self::fill_payload(
                user,
                drop,
                duplicate,
                short_sample,
                token_sample,
                self.duplicate_name_first,
                steal_name,
                drop_middle,
                &self.seen_names,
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
        "anymatter-eval-expand-{tag}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

#[test]
fn chunked_fill_produces_lint_clean_world() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("fill");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the fake fill test.")
        .expect("expand run succeeds with canned model");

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
    // The skeleton's structural email set (french-share chains, the spam
    // trio, cc-reason notifications) sits on top of the census solver's
    // landing point, so the filled corpus runs past the roster target by
    // construction.
    assert!(
        (100..=150).contains(&world.emails.len()),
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
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("repair");
    let expander = Expander::new(&client, "studio-test", &out);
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
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("dupaddr");
    let expander = Expander::new(&client, "studio-test", &out);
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
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("shortsample");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the short sample test.")
        .expect("run succeeds via deficiency repair");

    let calls = client.calls.borrow();
    for (i, (s, payload)) in calls.iter().enumerate() {
        if s.contains("fill prose slots") {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            let addr = slots.iter().filter(|(_, k, _)| k == "address").count();
            eprintln!("[dbg] call {i}: {} slots, {addr} addresses", slots.len());
        }
    }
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
        token_value_first: false,
        duplicate_name_first: true,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("dupname");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the duplicate name test.")
        .expect("run succeeds via banned-name repair");

    let calls = client.calls.borrow();
    for (i, (s, payload)) in calls.iter().enumerate() {
        if s.contains("fill prose slots") {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            let addr = slots.iter().filter(|(_, k, _)| k == "address").count();
            eprintln!("[dbg] call {i}: {} slots, {addr} addresses", slots.len());
        }
    }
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
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: true,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("duproster");
    let expander = Expander::new(&client, "studio-test", &out);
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

/// A local part stolen from an EARLIER chunk: per-chunk dedup cannot
/// see it, the full-set view must, and the repair must re-request with
/// the ban — all after the first chunk is already paid for.
#[test]
fn cross_chunk_name_theft_is_banned_and_repaired() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: true,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("crosschunk");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the cross-chunk theft test.")
        .expect("run succeeds via cross-chunk ban");

    // A repair round is any payload carrying a ban note; original slot
    // contexts never contain these phrases.
    let calls = client.calls.borrow();
    let banned: Vec<String> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .filter_map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            slots
                .iter()
                .find(|(_, kind, ctx)| *kind == "person_name" && ctx.contains("already named"))
                .map(|(_, _, ctx)| ctx.clone())
        })
        .collect();
    assert!(
        !banned.is_empty(),
        "the stolen name is banned in a repair context"
    );
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"));
    assert!(lint::run(&world)
        .iter()
        .all(|f| f.severity != lint::Severity::Error));
}

#[test]
fn hopeless_chunk_exhausts_repairs_and_fails() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: true,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("hopeless");
    let expander = Expander::new(&client, "studio-test", &out);
    let result = expander.run("Outline for the exhaustion test.");
    assert!(result.is_err(), "the run fails cleanly");
    let fill_calls = client
        .calls
        .borrow()
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .count();
    // One roster call + MAX_FILL_RETRIES+1 attempts on the first chunk,
    // then it stops: never more, regardless of chunk count.
    assert!(
        fill_calls <= 4,
        "repair ladder is bounded: {fill_calls} calls"
    );
    assert!(
        !out.join("world.yaml").exists(),
        "no partial world is written on fill failure"
    );
}

/// The scattered-miss class: the final chunk returns every key except
/// one in the middle. The chunk loop sees its payload complete, so only
/// the full-set sweep can notice and recover — the run must not die
/// after the whole spend.
#[test]
fn scattered_missing_keys_recovered_by_final_sweep() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        token_value_first: false,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: true,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("sweep");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the sweep test.")
        .expect("sweep recovers the scattered miss");
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"));
    assert!(lint::run(&world)
        .iter()
        .all(|f| f.severity != lint::Severity::Error));
    // The sweep call carries exactly the one omitted slot.
    let sweep_calls: Vec<Vec<(String, String, String)>> = client
        .calls
        .borrow()
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .filter_map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            (slots.len() == 1).then_some(slots)
        })
        .collect();
    assert!(
        !sweep_calls.is_empty(),
        "a one-slot sweep call ran after the chunks"
    );
}

/// Splice is a blind token replacement over the rendered YAML, so a
/// fill VALUE carrying a "{{k:...}}" token would itself be clobbered by
/// a later slot's replacement. validate_fill must reject such values
/// with a message naming the key — rejection is what keeps them from
/// ever reaching splice.
#[test]
fn fill_values_containing_a_token_are_rejected_by_key() {
    use anymatter_eval::expand::validate_fill;

    let slots = vec![(
        "sample-1".to_string(),
        "sample".to_string(),
        "writing sample for the persona".to_string(),
    )];
    let base = "Northlight's autumn newsletter is drafting the rebrand announcement with two paragraphs of warm, concrete prose due before Friday's print deadline";
    let mut values = HashMap::new();
    values.insert(
        "sample-1".to_string(),
        format!("{base} {{{{k:other-slot}}}}"),
    );
    let errors = validate_fill(&slots, &values);
    assert_eq!(errors.len(), 1, "exactly the token rejection: {errors:?}");
    assert!(
        errors[0].contains("sample-1"),
        "error names the key: {}",
        errors[0]
    );
    assert!(
        errors[0].contains("{{k:"),
        "error names the token class: {}",
        errors[0]
    );

    values.insert("sample-1".to_string(), base.to_string());
    assert!(
        validate_fill(&slots, &values).is_empty(),
        "the same sample without the token passes every check"
    );
}

/// A model answer embedding a fill token must be rewritten by the
/// repair round (the deficiency travels in the re-request context), and
/// the finished world must carry no leftover tokens.
#[test]
fn token_bearing_values_get_rewritten_by_the_repair_round() {
    let client = FakeFillClient {
        calls: RefCell::new(Vec::new()),
        drop_tail_first: 0,
        duplicate_address_first: false,
        short_sample_first: false,
        token_value_first: true,
        duplicate_name_first: false,
        duplicate_roster_first: false,
        cross_chunk_name_dup: false,
        always_drop: false,
        drop_middle_last_chunk: false,
        seen_names: RefCell::new(Vec::new()),
        middle_dropped: RefCell::new(None),
    };
    let out = temp_out_dir("tokenfill");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the token fill test.")
        .expect("run succeeds via token repair");

    let calls = client.calls.borrow();
    let repairs: Vec<Vec<(String, String, String)>> = calls
        .iter()
        .filter(|(s, _)| s.contains("fill prose slots"))
        .map(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            slots
        })
        .collect();
    assert!(
        repairs.iter().any(|slots| slots
            .iter()
            .any(|(_, kind, ctx)| kind == "sample" && ctx.contains("fill token"))),
        "a repair round tells the model to drop the fill token"
    );
    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    assert!(!yaml.contains("{{k:"), "no token survives into the world");
    assert!(lint::run(&world)
        .iter()
        .all(|f| f.severity != lint::Severity::Error));
}
