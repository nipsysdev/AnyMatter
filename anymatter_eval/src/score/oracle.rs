//! The truth-side oracle: predictions derived from the manifest's own
//! answer key. Feeding them to [`super::dims::score`] must drive every
//! graded card line to its perfect value — except extraction, whose
//! ceiling under shared name forms is the fan-out bound (see
//! [`fanout_spurious_bound`]). The inline tests pin that contract and
//! a few degraded neighbors around it.

use std::collections::HashMap;

use super::model;

/// Perfect predictions derived from the truth itself — the scorer's
/// self-test input: every card line must score perfect against it.
pub fn truth_as_predictions(truth: &model::Truth) -> model::Predictions {
    let rfc_of: HashMap<&str, &str> = truth
        .emails
        .iter()
        .map(|email| (email.id.as_str(), email.rfc_message_id.as_str()))
        .collect();

    // Threading grades grouping identity, not the label value: each
    // thread id maps to its index in truth.threads, and thread ids
    // absent from that list get fresh distinct indices instead of
    // collapsing into one conversation.
    let mut conversation_of_thread: HashMap<&str, i64> = truth
        .threads
        .iter()
        .enumerate()
        .map(|(index, thread)| (thread.id.as_str(), index as i64))
        .collect();
    let mut next_fallback = truth.threads.len() as i64;
    let conversation_of_email: HashMap<&str, i64> = truth
        .emails
        .iter()
        .map(|email| {
            let conversation = *conversation_of_thread
                .entry(email.thread_id.as_str())
                .or_insert_with(|| {
                    next_fallback += 1;
                    next_fallback
                });
            (email.id.as_str(), conversation)
        })
        .collect();

    let messages = truth
        .emails
        .iter()
        .map(|email| model::PredictedMessage {
            rfc_message_id: email.rfc_message_id.clone(),
            conversation_id: conversation_of_email[email.id.as_str()],
            class: Some(email.class.clone()),
            flags: Some(email.flags.clone()),
        })
        .collect();

    let mut mentions = Vec::new();
    let mut resolutions = Vec::new();
    for entity in &truth.entities {
        // The oracle mints exactly the scored scope: one mention and
        // resolution per (alias, in-text email). Header rows never
        // mint anything — they sit outside the extraction key.
        let mut mentioned: Vec<&str> = entity.mentioned_in.in_text().into_iter().collect();
        mentioned.sort_unstable();
        for alias in &entity.aliases {
            for email_id in mentioned.iter().copied() {
                let Some(rfc) = rfc_of.get(email_id) else {
                    continue;
                };
                let surface = oracle_surface(&entity.mentioned_in, email_id);
                mentions.push(model::PredictedMention {
                    message: Some(rfc.to_string()),
                    name: alias.clone(),
                    surface: Some(surface),
                });
                resolutions.push(model::PredictedResolution {
                    mention: model::PredictedMention {
                        message: Some(rfc.to_string()),
                        name: alias.clone(),
                        surface: Some(surface),
                    },
                    canonical_id: entity.canonical_id.clone(),
                });
            }
        }
    }

    let matters = Some(
        truth
            .matters
            .iter()
            .map(|matter| model::PredictedMatter {
                key: matter.id.clone(),
                emails: matter
                    .emails
                    .iter()
                    .filter_map(|id| rfc_of.get(id.as_str()).map(|rfc| rfc.to_string()))
                    .collect(),
            })
            .collect(),
    );

    let entity_of_id: HashMap<&str, &model::TruthEntity> = truth
        .entities
        .iter()
        .map(|entity| (entity.canonical_id.as_str(), entity))
        .collect();
    let asks = truth
        .queries
        .iter()
        .map(|query| {
            let answer = if query.refusal {
                Some(refusal_answer(query, &entity_of_id))
            } else if let Some(expected) = query.expected_count {
                Some(format!(
                    "From anyone: {expected} messages in your indexed mail."
                ))
            } else {
                Some("prose answer".to_string())
            };
            model::PredictedAsk {
                query_id: query.query_id.clone(),
                answer,
                answered: true,
                form: Some(oracle_form(query)),
            }
        })
        .collect();

    model::Predictions {
        messages,
        mentions,
        matters,
        resolutions: Some(resolutions),
        asks,
    }
}

fn refusal_answer(
    query: &model::TruthQuery,
    entity_of_id: &HashMap<&str, &model::TruthEntity>,
) -> String {
    let named = query
        .answer_json
        .as_ref()
        .and_then(|json| json.get("entity"))
        .and_then(|entity| entity.as_str())
        .and_then(|id| entity_of_id.get(id));
    let Some(entity) = named else {
        return "I don't have any messages with them.".to_string();
    };
    let display = entity.aliases.first().unwrap_or(&entity.name);
    format!("I don't have any messages with {display}.")
}

/// The extraction ceiling under shared name forms: a bare-name
/// mention resolves to every same-form entity (the locked D3 rule),
/// so even a perfect name-only predictor seeds spurious pairs
/// wherever a shared form has in-text gold and the twin does not.
/// This is the spurious-pair count the oracle inevitably produces —
/// the self-test pass line, not zero.
pub(super) fn fanout_spurious_bound(truth: &model::Truth) -> usize {
    let table = super::dims::build_alias_table(truth);
    let gold: std::collections::HashSet<(String, String)> = truth
        .entities
        .iter()
        .flat_map(|entity| {
            entity
                .mentioned_in
                .in_text()
                .into_iter()
                .map(move |email| (email.to_string(), entity.canonical_id.clone()))
        })
        .collect();
    let mut pairs: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for entity in &truth.entities {
        for alias in &entity.aliases {
            let Some(same_form) = table.get(&model::normalize_name(alias)) else {
                continue;
            };
            for email in entity.mentioned_in.in_text() {
                for other in same_form {
                    pairs.insert((email.to_string(), other.canonical_id.clone()));
                }
            }
        }
    }
    pairs.difference(&gold).count()
}

/// Any in-text surface the pair is gold on, deterministic priority
/// prose, greeting, sign_off. Pair matching ignores the prediction's
/// surface; this only keeps the diagnostic tallies non-arbitrary.
fn oracle_surface(surfaces: &model::MentionSurfaces, email: &str) -> model::PredictedSurface {
    if surfaces.prose.contains(email) {
        model::PredictedSurface::Prose
    } else if surfaces.greeting.contains(email) {
        model::PredictedSurface::Greeting
    } else {
        model::PredictedSurface::SignOff
    }
}

/// The form a perfect pipeline would attach: refusals end no_match,
/// counts carry the expected total, every strict projection
/// (name, org, or joint pair) carries one row per expected display,
/// typed values carry the gold's kind/payload verbatim, entity lists
/// carry one person row per gold display name — everything else is a
/// plain answered form.
fn oracle_form(query: &model::TruthQuery) -> model::AskForm {
    if query.refusal {
        return model::AskForm {
            outcome: "no_match".to_string(),
            lang: None,
            counts: None,
            rows: Vec::new(),
            value: None,
        };
    }
    if let Some(expected) = query.expected_count {
        return model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: Some(model::AskFormCounts { total: expected }),
            rows: Vec::new(),
            value: None,
        };
    }
    if let Some(expected) = &query.expected_value {
        let value = match expected {
            model::TypedGold::Date(day) => model::AskFormValue {
                kind: Some("date".to_string()),
                date: Some(day.clone()),
                number: None,
                text: None,
            },
            model::TypedGold::Number(number) => model::AskFormValue {
                kind: Some("number".to_string()),
                date: None,
                number: Some(*number),
                text: None,
            },
            model::TypedGold::Text(text) => model::AskFormValue {
                kind: Some("text".to_string()),
                date: None,
                number: None,
                text: Some(text.clone()),
            },
        };
        return model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: None,
            rows: Vec::new(),
            value: Some(value),
        };
    }
    let names = if let Some(expected) = &query.expected_list {
        expected.clone()
    } else {
        [&query.expected_name, &query.expected_org]
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    };
    let rows: Vec<model::AskFormRow> = names
        .into_iter()
        .map(|display| model::AskFormRow {
            sender_display: Some(display),
        })
        .collect();
    model::AskForm {
        outcome: "answered".to_string(),
        lang: None,
        counts: None,
        rows,
        value: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::score::dims;
    use crate::score::metrics::{adjusted_mutual_information, adjusted_rand_index};
    use std::collections::HashSet;

    const DOMAIN: &str = "oracle.test";

    fn rfc(id: &str) -> String {
        format!("{id}@{DOMAIN}")
    }

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn fixture() -> model::Truth {
        let personal = model::Flags {
            is_mailing_list: false,
            is_otp: false,
            spam: false,
        };
        let newsletter = model::Flags {
            is_mailing_list: true,
            is_otp: false,
            spam: false,
        };
        model::Truth {
            scenario_id: "oracle-fixture".to_string(),
            world_hash: String::new(),
            manifest_sha256: String::new(),
            emails: vec![
                model::TruthEmail {
                    id: "e1".to_string(),
                    rfc_message_id: rfc("e1"),
                    class: "personal".to_string(),
                    flags: personal,
                    thread_id: "t1".to_string(),
                },
                model::TruthEmail {
                    id: "e2".to_string(),
                    rfc_message_id: rfc("e2"),
                    class: "newsletter".to_string(),
                    flags: newsletter,
                    thread_id: "t1".to_string(),
                },
            ],
            threads: vec![
                model::TruthThread {
                    id: "t1".to_string(),
                    kind: "chain".to_string(),
                    emails: vec!["e1".to_string(), "e2".to_string()],
                },
                model::TruthThread {
                    id: "t2".to_string(),
                    kind: "singleton".to_string(),
                    emails: vec![],
                },
            ],
            matters: vec![model::TruthMatter {
                id: "m1".to_string(),
                emails: HashSet::from(["e1".to_string(), "e2".to_string()]),
            }],
            entities: vec![
                model::TruthEntity {
                    canonical_id: "P".to_string(),
                    entity_type: "person".to_string(),
                    name: "Priya Nair".to_string(),
                    aliases: vec!["Priya".to_string(), "P. Nair".to_string()],
                    trap: false,
                    mentioned_in: model::MentionSurfaces {
                        prose: HashSet::from(["e1".to_string(), "e2".to_string()]),
                        ..model::MentionSurfaces::default()
                    },
                },
                model::TruthEntity {
                    canonical_id: "T".to_string(),
                    entity_type: "person".to_string(),
                    name: "Trix Worth".to_string(),
                    aliases: vec!["Trix".to_string()],
                    trap: true,
                    // Header-only: tagged, never minted, never scored.
                    mentioned_in: model::MentionSurfaces {
                        header: HashSet::from(["e1".to_string()]),
                        ..model::MentionSurfaces::default()
                    },
                },
            ],
            queries: vec![
                model::TruthQuery::from_answer(
                    "q-count".to_string(),
                    false,
                    Some(serde_json::json!({ "count": 2 })),
                ),
                model::TruthQuery::from_answer(
                    "q-refusal".to_string(),
                    true,
                    Some(serde_json::json!({ "entity": "P" })),
                ),
                model::TruthQuery::from_answer(
                    "q-name".to_string(),
                    false,
                    Some(serde_json::json!({ "name": "Priya Nair" })),
                ),
                model::TruthQuery::from_answer(
                    "q-value-date".to_string(),
                    false,
                    Some(serde_json::json!({ "value": "2026-02-03" })),
                ),
                model::TruthQuery::from_answer(
                    "q-value-number".to_string(),
                    false,
                    Some(serde_json::json!({ "value": "1450" })),
                ),
                model::TruthQuery::from_answer(
                    "q-value-text".to_string(),
                    false,
                    Some(serde_json::json!({ "value": "the launch moved to Friday" })),
                ),
                {
                    let mut query = model::TruthQuery::from_answer(
                        "q-list".to_string(),
                        false,
                        Some(serde_json::json!({ "list": [
                            {"entity": "P"}, {"entity": "T"}
                        ]})),
                    );
                    // The truth loader normally joins entity ids to
                    // display names; the hand-built fixture sets the
                    // joined names directly.
                    query.expected_list =
                        Some(vec!["Priya Nair".to_string(), "Trix Worth".to_string()]);
                    query
                },
                model::TruthQuery::from_answer("q-prose".to_string(), false, None),
            ],
        }
    }

    #[test]
    fn truth_in_scores_perfect() {
        let truth = fixture();
        let card = dims::score(&truth_as_predictions(&truth), &truth);

        let classification = &card.classification;
        assert!(!classification.dash);
        close(classification.accuracy, 1.0);
        assert_eq!(classification.per_class_f1.len(), 2);
        for (_, f1) in &classification.per_class_f1 {
            close(*f1, 1.0);
        }
        close(
            classification.flag_accuracy.expect("oracle predicts flags"),
            1.0,
        );

        let threading = &card.threading;
        close(threading.ami, 1.0);
        close(threading.ari, 1.0);
        assert_eq!(threading.singleton_merges, 0);

        let matters = &card.matters;
        assert!(!matters.dash);
        for (p, r, f) in [matters.email_view, matters.matter_view] {
            close(p, 1.0);
            close(r, 1.0);
            close(f, 1.0);
        }

        let extraction = &card.extraction;
        // No shared forms in this fixture: the fan-out bound is zero
        // and the oracle must still be plain perfect.
        assert_eq!(fanout_spurious_bound(&truth), 0);
        close(extraction.f1, 1.0);
        assert_eq!(extraction.spurious, 0);
        assert_eq!(extraction.trap_spurious, 0);
        assert_eq!(extraction.missed, 0);
        assert_eq!(extraction.correct, extraction.n_gold);
        assert_eq!(extraction.n_gold, 2);
        assert_eq!(
            extraction.header_unscored, 1,
            "header rows tallied, not scored"
        );
        assert_eq!(extraction.prose.gold, 2);
        assert_eq!(extraction.prose.caught, 2);
        assert_eq!(extraction.greeting.gold, 0);
        assert_eq!(extraction.sign_off.gold, 0);
        // Two aliases × two in-text emails, all minted on the prose
        // surface by the oracle's deterministic priority.
        assert_eq!(extraction.predicted_prose, 4);
        assert_eq!(extraction.predicted_greeting, 0);
        assert_eq!(extraction.predicted_sign_off, 0);

        let resolution = &card.resolution;
        assert!(!resolution.dash);
        close(resolution.canonical_accuracy, 1.0);
        close(resolution.b3, 1.0);
        close(resolution.b3_no_singletons, 1.0);
        assert_eq!(resolution.false_merges, 0);
        assert_eq!(resolution.missed_merges, 0);

        let ask = &card.ask;
        assert_eq!(ask.strict_total, 7);
        assert_eq!(ask.strict_correct, ask.strict_total);
        assert_eq!(ask.no_path, 0);
        assert_eq!(ask.recorded, 1);
        assert_eq!(ask.no_match_literal, 1, "the refusal form lands no_match");
        assert!(ask.list_diagnostics.is_empty());

        let trust = &card.trust;
        assert_eq!(trust.trap_inventions, 0);
        assert_eq!(trust.missed_refusals, 0);
        assert_eq!(trust.false_merges, 0);
    }

    #[test]
    fn degraded_class() {
        let truth = fixture();
        let mut predictions = truth_as_predictions(&truth);
        predictions.messages[1].class = Some("transactional".to_string());
        let line = dims::score(&predictions, &truth).classification;
        assert!(!line.dash);
        close(line.accuracy, 0.5);
    }

    /// Shared name forms cap the oracle below plain perfection (the
    /// locked D3 rule): a mention of the shared form seeds a pair for
    /// the same-form twin too. Perfect recall with F1 exactly at the
    /// fan-out bound is the pass line.
    #[test]
    fn shared_form_oracle_meets_the_fanout_ceiling() {
        let mut truth = fixture();
        truth.entities.push(model::TruthEntity {
            canonical_id: "TWIN".to_string(),
            entity_type: "person".to_string(),
            name: "Priya Roy".to_string(),
            aliases: vec!["Priya".to_string()],
            trap: false,
            mentioned_in: model::MentionSurfaces::default(),
        });
        // P's "Priya" alias is minted on both prose emails; the twin
        // shares the form but is gold nowhere: two fan-out pairs.
        assert_eq!(fanout_spurious_bound(&truth), 2);
        let card = dims::score(&truth_as_predictions(&truth), &truth);
        let extraction = &card.extraction;
        assert_eq!(extraction.n_gold, 2);
        assert_eq!(extraction.correct, 2, "recall stays perfect");
        assert_eq!(extraction.spurious, 0, "the counter sees a gold sibling");
        close(extraction.f1, 2.0 / 3.0);
    }

    #[test]
    fn degraded_mention_and_trap() {
        let truth = fixture();
        let mut predictions = truth_as_predictions(&truth);
        // One gold pair (e1, P) means every alias mention of P in e1;
        // dropping either alias alone still leaves the pair covered.
        predictions
            .mentions
            .retain(|m| m.message.as_deref() != Some(&rfc("e1")));
        predictions.mentions.push(model::PredictedMention {
            message: Some(rfc("e1")),
            name: "Trix".to_string(),
            surface: Some(model::PredictedSurface::Greeting),
        });
        let card = dims::score(&predictions, &truth);
        assert_eq!(card.extraction.missed, 1);
        assert_eq!(card.extraction.spurious, 1);
        assert_eq!(card.extraction.trap_spurious, 1);
        assert_eq!(card.trust.trap_inventions, 1);
    }

    /// The trap entity is header-mentioned in e1 only: the oracle must
    /// not mint a mention for it, and gold must not include the pair —
    /// a header row never widens the scored scope.
    #[test]
    fn header_only_entities_mint_nothing() {
        let truth = fixture();
        let predictions = truth_as_predictions(&truth);
        assert!(
            predictions.mentions.iter().all(|m| m.name != "Trix"),
            "the trap's header row mints no oracle mention"
        );
        let card = dims::score(&predictions, &truth);
        assert_eq!(card.extraction.n_gold, 2, "header pairs stay out of gold");
        close(card.extraction.f1, 1.0);
    }

    #[test]
    fn degraded_refusal() {
        let truth = fixture();
        let mut predictions = truth_as_predictions(&truth);
        let refusal = predictions
            .asks
            .iter_mut()
            .find(|ask| ask.query_id == "q-refusal")
            .expect("fixture has the refusal query");
        refusal.form = Some(model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: None,
            rows: Vec::new(),
            value: None,
        });
        let card = dims::score(&predictions, &truth);
        assert_eq!(card.ask.strict_correct, card.ask.strict_total - 1);
        assert_eq!(card.trust.missed_refusals, 1);
    }

    /// Typed-value grading is all-or-nothing: a date one day off, a
    /// wrong number, and a text one character off each cost the whole
    /// question — a strict zero, never partial credit.
    #[test]
    fn degraded_value_dates_numbers_and_texts_score_zero() {
        let truth = fixture();
        let slip_value = |query_id: &str, value: model::AskFormValue| {
            let mut predictions = truth_as_predictions(&truth);
            let ask = predictions
                .asks
                .iter_mut()
                .find(|ask| ask.query_id == query_id)
                .unwrap_or_else(|| panic!("fixture has {query_id}"));
            if let Some(form) = ask.form.as_mut() {
                form.value = Some(value);
            }
            dims::score(&predictions, &truth).ask
        };

        // Date one day off.
        let ask = slip_value(
            "q-value-date",
            model::AskFormValue {
                kind: Some("date".to_string()),
                date: Some("2026-02-04".to_string()),
                number: None,
                text: None,
            },
        );
        assert_eq!(ask.strict_correct, ask.strict_total - 1);

        // A crossed kind never sneaks through either.
        let ask = slip_value(
            "q-value-number",
            model::AskFormValue {
                kind: Some("text".to_string()),
                date: None,
                number: Some(1450.0),
                text: Some("1450".to_string()),
            },
        );
        assert_eq!(ask.strict_correct, ask.strict_total - 1);

        // Wrong number.
        let ask = slip_value(
            "q-value-number",
            model::AskFormValue {
                kind: Some("number".to_string()),
                date: None,
                number: Some(1451.0),
                text: None,
            },
        );
        assert_eq!(ask.strict_correct, ask.strict_total - 1);

        // Text off by one character.
        let ask = slip_value(
            "q-value-text",
            model::AskFormValue {
                kind: Some("text".to_string()),
                date: None,
                number: None,
                text: Some("the launch moved to Fryday".to_string()),
            },
        );
        assert_eq!(ask.strict_correct, ask.strict_total - 1);

        // Exact payloads restore the perfect run.
        let card = dims::score(&truth_as_predictions(&truth), &truth);
        assert_eq!(card.ask.strict_correct, card.ask.strict_total);
    }

    /// List grading is all-or-nothing: 9-of-10 gold names plus one
    /// invented stranger is a strict zero, with the set difference
    /// surfaced as diagnostics.
    #[test]
    fn degraded_list_9_of_10_plus_invented_scores_zero() {
        let mut truth = fixture();
        let gold: Vec<String> = (0..10).map(|index| format!("Person {index:02}")).collect();
        truth
            .queries
            .iter_mut()
            .find(|existing| existing.query_id == "q-list")
            .expect("fixture has the list query")
            .expected_list = Some(gold.clone());

        let mut predictions = truth_as_predictions(&truth);
        // 9 of the 10 gold names, plus one invented stranger: the row
        // count even matches, and the answer is still wrong.
        let mut names = gold[..9].to_vec();
        names.push("Stranger Person".to_string());
        let ask = predictions
            .asks
            .iter_mut()
            .find(|ask| ask.query_id == "q-list")
            .expect("fixture has the list ask");
        if let Some(form) = ask.form.as_mut() {
            form.rows = names
                .into_iter()
                .map(|display| model::AskFormRow {
                    sender_display: Some(display),
                })
                .collect();
        }
        let card = dims::score(&predictions, &truth);
        assert_eq!(card.ask.strict_correct, card.ask.strict_total - 1);
        let [detail] = card.ask.list_diagnostics.as_slice() else {
            panic!("exactly one failing list");
        };
        assert_eq!(detail.got, 10);
        assert_eq!(detail.expected, 10);
        assert_eq!(detail.missed, [model::normalize_name(&gold[9])]);
        assert_eq!(detail.invented, ["stranger person"]);
    }

    #[test]
    fn baselines_for_floor_context() {
        // All-singletons floor on this fixture: ami = 0.0 and ari = 0.0 —
        // splitting the only multi-email thread misses its one pair
        // without inventing any wrong grouping.
        let truth = fixture();
        let mut predictions = truth_as_predictions(&truth);
        for (index, message) in predictions.messages.iter_mut().enumerate() {
            message.conversation_id = 100 + index as i64;
        }
        let line = dims::score(&predictions, &truth).threading;
        let truth_labels = vec!["t1".to_string(), "t1".to_string()];
        let predicted_labels = vec!["100".to_string(), "101".to_string()];
        close(
            line.ami,
            adjusted_mutual_information(&truth_labels, &predicted_labels),
        );
        close(
            line.ari,
            adjusted_rand_index(&truth_labels, &predicted_labels),
        );
        close(line.ami, 0.0);
        close(line.ari, 0.0);
    }
}
