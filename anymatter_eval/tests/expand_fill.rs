use anymatter_eval::expand::Expander;
use anymatter_eval::glm::GlmClient;
use anymatter_eval::lint;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// Canned client: serves the studio roster fixture for the naming call,
/// then fills every requested slot with kind-valid strings (chunked —
/// the expander requests bounded batches). The call-count assertions
/// pin the chunking contract: one roster call plus fill calls of at
/// most the chunk cap, covering every slot exactly once.
#[derive(Default)]
struct FakeFillClient {
    calls: Mutex<Vec<(String, String)>>,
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
    /// The nickname slot (owned by the inbox owner) is answered with
    /// ANOTHER person's filled display name. The value is kind-valid
    /// (nickname checks are emptiness-only), so every fill-stage gate
    /// passes and only the final lint gate can catch the alias theft.
    nickname_steals_name: bool,
    /// The naming call returns the duplicate-name roster on EVERY round:
    /// the roster stage must exhaust its bounded redraws and fail.
    duplicate_roster_always: bool,
    /// Note/fact/title values carry quotes, colons, an apostrophe, and
    /// an embedded newline: splice must escape them into valid YAML and
    /// the world must round-trip through parse_world.
    punctuated_values: bool,
    /// The second fill response additionally clobbers one slot from the
    /// already-completed first chunk with an invalid value, and every
    /// later request for that key is dropped: only the final sweep can
    /// notice, and it must exhaust its bounded rounds and fail.
    sweep_starvation: bool,
    /// Person-name values handed out so far, for cross-chunk theft.
    seen_names: Mutex<Vec<String>>,
    /// One-shot latch for drop_middle_last_chunk.
    middle_dropped: Mutex<Option<bool>>,
    /// First slot of a kind carrying a validity bar (subject, sample,
    /// fact) — the earliest chunk's candidate for a late clobber.
    first_breakable_key: Mutex<Option<(String, String)>>,
    /// The key whose value the sweep must never recover, once clobbered.
    cursed_key: Mutex<Option<String>>,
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
        steal_for_nickname: bool,
        punctuated: bool,
        seen_names: &Mutex<Vec<String>>,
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
                        seen_names.lock().unwrap()[0].clone()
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
                "title" if punctuated => "Sarah's Studio Fix: Autumn".to_string(),
                "title" => "Fake Studio Scenario".to_string(),
                "subject" => "Quarterly design review".to_string(),
                "fact" if punctuated => {
                    "First line of the fact.\nSecond line after the newline.".to_string()
                }
                "fact" => "Fact about this person for the eval.".to_string(),
                "summary" => "A matter summary sentence.".to_string(),
                "note" if punctuated => "Sarah's \"quick\" fix: done".to_string(),
                "note" => "Purpose note for this email.".to_string(),
                "nickname" if steal_for_nickname && seen_names.lock().unwrap().len() >= 2 => {
                    // The inbox owner (the nickname's target) is the
                    // first roster person, so the second handed-out
                    // display name belongs to somebody else entirely.
                    seen_names.lock().unwrap()[1].clone()
                }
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
                seen_names.lock().unwrap().push(value.clone());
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
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s.contains("fill prose slots"))
            .count();
        self.calls
            .lock()
            .unwrap()
            .push((system.to_string(), user.to_string()));
        if system.contains("NAMING roster") {
            let roster_round = self
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(s, _)| s.contains("NAMING roster"))
                .count()
                - 1;
            if self.duplicate_roster_always || (self.duplicate_roster_first && roster_round == 0) {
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
                && !self
                    .middle_dropped
                    .lock()
                    .unwrap()
                    .is_some_and(|dropped| dropped);
            let steal_name = self.cross_chunk_name_dup
                && fill_round > 0
                && payload_slots.len() == 50
                && payload_slots.iter().any(|(_, k, _)| k == "person_name")
                && !self.seen_names.lock().unwrap().is_empty();
            // Duplicate on the first payload carrying at least two
            // address slots — correspondent addresses live in the later
            // chunks of the slot list.
            let short_sample = self.short_sample_first
                && user.matches("\"sample\"").count() >= 1
                && !self
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .take(fill_round)
                    .any(|(s, u)| {
                        s.contains("fill prose slots") && u.matches("\"sample\"").count() >= 1
                    });
            let token_sample = self.token_value_first
                && user.matches("\"sample\"").count() >= 1
                && !self
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .take(fill_round)
                    .any(|(s, u)| {
                        s.contains("fill prose slots") && u.matches("\"sample\"").count() >= 1
                    });
            let duplicate = self.duplicate_address_first
                && user.matches("\"address\"").count() >= 2
                && !self
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .take(fill_round)
                    .any(|(s, u)| {
                        s.contains("fill prose slots") && u.matches("\"address\"").count() >= 2
                    });
            if drop_middle {
                *self.middle_dropped.lock().unwrap() = Some(true);
            }
            let mut response: serde_json::Value = serde_json::from_str(&Self::fill_payload(
                user,
                drop,
                duplicate,
                short_sample,
                token_sample,
                self.duplicate_name_first,
                steal_name,
                drop_middle,
                self.nickname_steals_name,
                self.punctuated_values,
                &self.seen_names,
            ))
            .expect("fill payload is valid JSON");
            if self.sweep_starvation {
                // Record the earliest slot whose kind has a validity
                // bar the clobber can break; chunk one's subject slot
                // is the first such slot in the payload sequence.
                let mut first_breakable = self.first_breakable_key.lock().unwrap();
                if first_breakable.is_none() {
                    if let Some((key, kind, _)) = payload_slots.iter().find(|(_, kind, _)| {
                        kind == "subject" || kind == "sample" || kind == "fact"
                    }) {
                        *first_breakable = Some((key.clone(), kind.clone()));
                    }
                }
                std::mem::drop(first_breakable);
                let mut cursed = self.cursed_key.lock().unwrap();
                if cursed.is_none() && fill_round == 1 {
                    // The second fill call implies chunk one already
                    // reported success, so its slot is "done" — yet the
                    // response now smuggles in an invalid overwrite for
                    // it that no per-chunk check can see.
                    if let Some((key, kind)) = self.first_breakable_key.lock().unwrap().clone() {
                        let broken = match kind.as_str() {
                            "subject" => "x".repeat(70),
                            "sample" => "Too short.".to_string(),
                            _ => String::new(),
                        };
                        response["values"][key.as_str()] = broken.into();
                        *cursed = Some(key);
                    }
                } else if let Some(key) = cursed.as_ref() {
                    // Starvation: any later re-request for the cursed
                    // key (the sweep) is answered without it.
                    response["values"]
                        .as_object_mut()
                        .unwrap()
                        .remove(key.as_str());
                }
            }
            Ok(response.to_string())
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
    let client = FakeFillClient::default();
    let out = temp_out_dir("fill");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the fake fill test.")
        .expect("expand run succeeds with canned model");

    // Chunked fill: one roster call plus bounded-size fill calls, each
    // payload no larger than the chunk cap and the union of payloads
    // covering every slot exactly once.
    let calls = client.calls.lock().unwrap();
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
        drop_tail_first: 17,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("repair");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the repair round test.")
        .expect("run succeeds via repair");

    let calls = client.calls.lock().unwrap();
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
        duplicate_address_first: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("dupaddr");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the duplicate address test.")
        .expect("run succeeds via banned repair");

    let calls = client.calls.lock().unwrap();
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
        short_sample_first: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("shortsample");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the short sample test.")
        .expect("run succeeds via deficiency repair");

    let calls = client.calls.lock().unwrap();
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
        duplicate_name_first: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("dupname");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the duplicate name test.")
        .expect("run succeeds via banned-name repair");

    let calls = client.calls.lock().unwrap();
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
        duplicate_roster_first: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("duproster");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the duplicate roster test.")
        .expect("run succeeds via roster redraw");

    let roster_calls = client
        .calls
        .lock()
        .unwrap()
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
        cross_chunk_name_dup: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("crosschunk");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the cross-chunk theft test.")
        .expect("run succeeds via cross-chunk ban");

    // A repair round is any payload carrying a ban note; original slot
    // contexts never contain these phrases.
    let calls = client.calls.lock().unwrap();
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
        always_drop: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("hopeless");
    let expander = Expander::new(&client, "studio-test", &out);
    let result = expander.run("Outline for the exhaustion test.");
    assert!(result.is_err(), "the run fails cleanly");
    let fill_calls = client
        .calls
        .lock()
        .unwrap()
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
        drop_middle_last_chunk: true,
        ..FakeFillClient::default()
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
        .lock()
        .unwrap()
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
        token_value_first: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("tokenfill");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the token fill test.")
        .expect("run succeeds via token repair");

    let calls = client.calls.lock().unwrap();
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

/// The fill stage's kind-scoped gates cannot see cross-entity rules:
/// a nickname slot answered with ANOTHER person's filled display name
/// is non-empty, token-free, and nicknames carry no uniqueness check,
/// so every fill gate passes, splice completes, and only the final
/// lint gate (alias-collision: one surface form on two people outside
/// a shared collision group) can kill the run — after the spend.
#[test]
fn nickname_alias_theft_slips_the_fill_and_fails_the_final_gate() {
    let client = FakeFillClient {
        nickname_steals_name: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("finalgate");
    let expander = Expander::new(&client, "studio-test", &out);
    let message = expander
        .run("Outline for the final-gate test.")
        .expect_err("alias theft must fail the run")
        .to_string();
    assert!(
        message.contains("final-gate"),
        "error names the final gate: {message}"
    );
    assert!(
        message.contains("alias-collision"),
        "the alias-collision lint caught the theft: {message}"
    );

    let failed =
        std::fs::read_to_string(out.join("world-failed.yaml")).expect("failed world is saved");
    assert!(
        !failed.contains("{{k:"),
        "the failed world is fully spliced, proving the run died after filling"
    );
    let world = anymatter_eval::parse_world(&failed).expect("world-failed.yaml parses as a world");

    // Mechanism: the stolen display name is the second person name the
    // fake handed out (the first belongs to the nickname's owner, the
    // inbox owner), and it now sits on two people with no shared group.
    let stolen = client.seen_names.lock().unwrap()[1].clone();
    let mut groups_by_form: HashMap<String, Vec<Option<String>>> = HashMap::new();
    for person in &world.cast.people {
        for alias in &person.aliases {
            groups_by_form
                .entry(alias.form.clone())
                .or_default()
                .push(person.collision_group.clone());
        }
    }
    let holders = groups_by_form
        .get(&stolen)
        .unwrap_or_else(|| panic!("stolen form {stolen:?} exists in the failed world"));
    assert!(
        holders.len() >= 2,
        "the stolen form sits on multiple people: {stolen:?}"
    );
    assert!(
        holders.iter().any(|group| group.is_none()),
        "at least one holder is outside any collision group: {holders:?}"
    );

    assert!(
        !out.join("world.yaml").exists(),
        "no clean world is written when the gate fails"
    );
    assert!(
        out.join("roster.json").exists(),
        "the roster is preserved alongside the failed world for a fixture"
    );
}

/// The roster stage owns name uniqueness: when the naming call returns
/// the duplicate-name roster on EVERY round, the bounded redraw ladder
/// must exhaust, fail with the roster stage named, and leave the exact
/// raw payload on disk for a fixture.
#[test]
fn hopeless_roster_exhausts_its_redraws_and_fails() {
    let client = FakeFillClient {
        duplicate_roster_always: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("rosterbound");
    let expander = Expander::new(&client, "studio-test", &out);
    let message = expander
        .run("Outline for the roster exhaustion test.")
        .expect_err("permanently invalid rosters must fail the run")
        .to_string();
    assert!(
        message.contains("stage 'roster'"),
        "error names the roster stage: {message}"
    );
    assert!(
        message.contains("never valid after retries"),
        "error explains the exhaustion: {message}"
    );

    let raw = std::fs::read_to_string(out.join("roster-failed.json"))
        .expect("the raw bad payload is kept on disk");
    let payload: serde_json::Value =
        serde_json::from_str(&raw).expect("saved payload is the raw model JSON, not a report");
    let danas = payload["people"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|person| person["name"] == "Dana Whitfield")
        .count();
    assert_eq!(
        danas, 2,
        "the saved payload is the exact duplicate-name roster the model returned"
    );

    let roster_calls = client
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(system, _)| system.contains("NAMING roster"))
        .count();
    assert_eq!(roster_calls, 3, "roster redraws stop at the retry bound");
    assert!(
        !out.join("roster.json").exists(),
        "no accepted roster is saved on exhaustion"
    );
    assert!(!out.join("world.yaml").exists(), "no world is written");
}

/// Splice is token replacement over rendered YAML, so prose carrying
/// quotes, colons, and embedded newlines is the hazard. The splice
/// contract (read from splice()): newlines become one space, double
/// quotes become single quotes, apostrophes double inside the
/// single-quoted scalar and collapse on reparse. The run must succeed
/// and every literal must survive the round-trip in that exact shape.
#[test]
fn punctuated_values_survive_the_splice_round_trip() {
    let client = FakeFillClient {
        punctuated_values: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("splice");
    let expander = Expander::new(&client, "studio-test", &out);
    let world = expander
        .run("Outline for the splice escaping test.")
        .expect("punctuation must not break the splice");

    assert_eq!(
        world.meta.title, "Sarah's Studio Fix: Autumn",
        "apostrophe and colon round-trip in the title"
    );
    let note = world
        .emails
        .iter()
        .find_map(|email| email.notes.as_deref())
        .expect("notes exist");
    assert_eq!(
        note, "Sarah's 'quick' fix: done",
        "double quotes fold to single quotes, the apostrophe and colon survive"
    );
    for email in &world.emails {
        if let Some(note) = &email.notes {
            assert!(
                !note.contains('"'),
                "no raw double quote survives the splice: {note:?}"
            );
            assert!(
                !note.contains('\n'),
                "newlines are flattened before the YAML write: {note:?}"
            );
        }
    }
    let fact = world
        .personas
        .iter()
        .flat_map(|persona| persona.facts.iter())
        .find(|fact| fact.contains("First line"))
        .expect("the punctuated fact exists");
    assert_eq!(
        fact, "First line of the fact. Second line after the newline.",
        "an embedded newline splices as exactly one space"
    );

    let yaml = std::fs::read_to_string(out.join("world.yaml")).unwrap();
    anymatter_eval::parse_world(&yaml).expect("world.yaml reparses after the escape folding");
}

/// The final sweep's exhaustion path: a slot from an already-completed
/// chunk is clobbered with an invalid value by a LATER chunk's response
/// (invisible to every per-chunk check — exactly the scattered class
/// the sweep exists for), and every sweep re-request for it is dropped.
/// The sweep must exhaust its bounded rounds, name the slot, and fail
/// the run without writing a world.
#[test]
fn starved_final_sweep_exhausts_and_fails() {
    let client = FakeFillClient {
        sweep_starvation: true,
        ..FakeFillClient::default()
    };
    let out = temp_out_dir("sweepstarve");
    let expander = Expander::new(&client, "studio-test", &out);
    let message = expander
        .run("Outline for the sweep exhaustion test.")
        .expect_err("a never-recovered slot must fail the run")
        .to_string();
    assert!(
        message.contains("stage 'fill'"),
        "error names the fill stage: {message}"
    );
    assert!(
        message.contains("final sweep"),
        "error explains the sweep exhaustion: {message}"
    );
    let cursed = client
        .cursed_key
        .lock()
        .unwrap()
        .clone()
        .expect("a completed-chunk slot was clobbered");
    assert!(
        message.contains(&cursed),
        "error names the never-filled slot: {message}"
    );

    let sweep_calls = client
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(system, _)| system.contains("fill prose slots"))
        .filter(|(_, payload)| {
            let slots: Vec<(String, String, String)> = serde_json::from_str(payload).unwrap();
            slots.len() == 1 && slots[0].0 == cursed
        })
        .count();
    // The cursed slot's original chunk call also carried it; only the
    // single-slot re-requests are the sweep's bounded rounds.
    assert_eq!(
        sweep_calls, 4,
        "the sweep retries MAX_FILL_RETRIES+1 times, then stops"
    );
    assert!(
        !out.join("world.yaml").exists(),
        "no world is written on sweep exhaustion"
    );
    assert!(
        out.join("roster.json").exists(),
        "the roster stage had succeeded before the fill failed"
    );
}
