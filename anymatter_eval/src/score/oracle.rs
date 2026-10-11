//! The truth-side oracle: predictions derived from the manifest's own
//! answer key. Feeding them to [`super::dims::score`] must drive every
//! graded card line to its perfect value — except extraction, whose
//! ceiling under shared name forms is the fan-out bound (see
//! [`fanout_spurious_bound`]). The inline tests pin that contract and
//! a few degraded neighbors around it.

use std::collections::HashMap;

use super::dims::ws_normalize;
use super::model;
use crate::generate::{bare_month_day_forms, prose_dates};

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

    let mut facts = Vec::new();
    for row in &truth.fact_gold.rows {
        let Some(kind) = &row.kind else {
            continue;
        };
        let message = match rfc_of.get(row.email_id.as_str()) {
            Some(rfc) => (*rfc).to_string(),
            None => continue,
        };
        let evidence = match truth.fact_gold.bodies.get(row.email_id.as_str()) {
            Some(body) => match evidence_window(body, &row.gold) {
                Some((window, "token")) => {
                    eprintln!(
                        "anymatter_eval: oracle: gold row {}/{}/{}: anchored only through the \
                         token fallback — the evidence pins a word, not the value",
                        row.email_id, row.key, row.position
                    );
                    vec![window]
                }
                Some((window, _)) => vec![window],
                None => {
                    eprintln!(
                        "anymatter_eval: oracle: gold row {}/{}/{}: no anchor for the value in \
                         its corpus body — minting no evidence, the oracle cannot assume it",
                        row.email_id, row.key, row.position
                    );
                    Vec::new()
                }
            },
            None => vec![gold_surface_form(&row.gold)],
        };
        let (value, value_date, value_number) = match &row.gold {
            model::TypedGold::Date(day) => (day.clone(), Some(day.clone()), None),
            model::TypedGold::Number(number) => (
                canonical_number(*number),
                None,
                Some(canonical_number(*number)),
            ),
            model::TypedGold::Text(text) => (text.clone(), None, None),
        };
        facts.push(model::PredictedFact {
            message,
            kind: kind.clone(),
            value,
            value_date,
            value_number,
            evidence,
        });
    }

    model::Predictions {
        messages,
        mentions,
        matters,
        resolutions: Some(resolutions),
        asks,
        facts,
    }
}

/// The typed value's canonical text: integral numbers without a
/// trailing `.0`, dates ISO, text verbatim.
fn canonical_number(number: f64) -> String {
    if number.is_finite() && number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

/// The surface forms the corpus bodies render a gold value with:
/// prose/bare/ISO date forms, the canonical number, the verbatim text.
fn gold_surface_candidates(gold: &model::TypedGold) -> Vec<String> {
    match gold {
        model::TypedGold::Date(day) => {
            let mut forms = Vec::new();
            if let Ok(date) = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") {
                forms.extend(prose_dates(date));
                forms.extend(bare_month_day_forms(date));
            }
            forms.push(day.clone());
            forms
        }
        model::TypedGold::Number(number) => vec![canonical_number(*number)],
        model::TypedGold::Text(text) => vec![text.clone()],
    }
}

fn gold_surface_form(gold: &model::TypedGold) -> String {
    gold_surface_candidates(gold)
        .first()
        .cloned()
        .unwrap_or_default()
}

/// A verbatim substring window of `body` anchored on the value's
/// surface form, plus which anchor produced it: `"value"` when the
/// full value anchored (verbatim, then whitespace-normalized — the
/// same match the evidence audit runs) or `"token"` when only the
/// word-walk fallback hit. No anchor at all returns None: the oracle
/// mints no evidence rather than a window the value cannot be proven
/// against.
fn evidence_window(body: &str, gold: &model::TypedGold) -> Option<(String, &'static str)> {
    if let Some(window) = value_anchor(body, gold) {
        return Some((window, "value"));
    }
    token_anchor(body, gold).map(|window| (window, "token"))
}

/// The full value anchored in `body` — verbatim first, then
/// whitespace-normalized. This is the grounding bar the contract test
/// holds the frozen corpus to; the token fallback is not part of it.
fn value_anchor(body: &str, gold: &model::TypedGold) -> Option<String> {
    let candidates = gold_surface_candidates(gold);
    for needle in &candidates {
        if needle.is_empty() {
            continue;
        }
        if let Some(start) = body.find(needle.as_str()) {
            return Some(window_around(body, start, needle.len()));
        }
    }
    for needle in &candidates {
        if let Some((start, len)) = normalized_find(body, needle) {
            return Some(window_around(body, start, len));
        }
    }
    None
}

/// Last-resort anchor: the value's words, longest-first. A window
/// minted here pins one word, never the value — the gold-grounding
/// contract test treats a value that only token-anchors as unanchored.
fn token_anchor(body: &str, gold: &model::TypedGold) -> Option<String> {
    let surface = gold_surface_form(gold);
    let mut tokens: Vec<&str> = surface.split_whitespace().collect();
    tokens.sort_unstable_by_key(|token| std::cmp::Reverse(token.chars().count()));
    for token in tokens {
        if token.chars().count() < 3 {
            continue;
        }
        if let Some(start) = body.find(token) {
            return Some(window_around(body, start, token.len()));
        }
    }
    None
}

/// The first whitespace-normalized occurrence of `needle` in `body`,
/// as an original-body (byte offset, byte length) pair. The match is
/// exactly the evidence audit's: runs of whitespace collapse to one
/// space on both sides.
fn normalized_find(body: &str, needle: &str) -> Option<(usize, usize)> {
    let target = ws_normalize(needle);
    if target.is_empty() {
        return None;
    }
    let (normalized, map) = normalized_with_map(body);
    let start = normalized.find(&target)?;
    let end = start + target.len();
    let origin = map[start];
    Some((origin, map[end - 1] + 1 - origin))
}

/// The whitespace-normalized body, plus one original byte offset per
/// normalized byte (a multi-byte char fills its own bytes; a folded
/// whitespace run maps to the run's first byte).
fn normalized_with_map(body: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map: Vec<usize> = Vec::new();
    let mut pending_space = false;
    let mut pending_at = 0;
    for (index, ch) in body.char_indices() {
        if ch.is_whitespace() {
            if !pending_space {
                pending_space = true;
                pending_at = index;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            map.push(pending_at);
            pending_space = false;
        }
        out.push(ch);
        for offset in 0..ch.len_utf8() {
            map.push(index + offset);
        }
    }
    (out, map)
}

fn window_around(body: &str, start: usize, needle_len: usize) -> String {
    let begin = start.saturating_sub(40);
    let begin = body
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= begin)
        .last()
        .unwrap_or(0);
    let end = (start + needle_len + 40).min(body.len());
    let end = body
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= end)
        .last()
        .unwrap_or(body.len());
    body[begin..end].to_string()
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
    use std::collections::{BTreeMap, HashSet};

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
            fact_gold: model::FactGold::default(),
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

    /// Fact gold mints a perfect fact set: typed values equal to gold,
    /// evidence windows that are real body substrings, one fact per
    /// graded gold row — the facts card must hit perfect on it.
    #[test]
    fn fact_gold_oracle_is_perfect() {
        let mut truth = fixture();
        truth.fact_gold = model::FactGold {
            rows: vec![
                model::TruthFactGold {
                    email_id: "e1".to_string(),
                    thread_id: "t1".to_string(),
                    position: 2,
                    key: "deadline".to_string(),
                    kind: Some("deadline".to_string()),
                    gold: model::TypedGold::Date("2026-02-03".to_string()),
                },
                model::TruthFactGold {
                    email_id: "e1".to_string(),
                    thread_id: "t1".to_string(),
                    position: 1,
                    key: "balance".to_string(),
                    kind: Some("amount".to_string()),
                    gold: model::TypedGold::Number(490.0),
                },
                model::TruthFactGold {
                    email_id: "e2".to_string(),
                    thread_id: "t1".to_string(),
                    position: 1,
                    key: "promise".to_string(),
                    kind: Some("promise".to_string()),
                    gold: model::TypedGold::Text(
                        "the launch will move to Friday".to_string(),
                    ),
                },
                model::TruthFactGold {
                    email_id: "e2".to_string(),
                    thread_id: "t1".to_string(),
                    position: 2,
                    key: "status".to_string(),
                    kind: Some("status".to_string()),
                    gold: model::TypedGold::Text("design approved".to_string()),
                },
                model::TruthFactGold {
                    email_id: "e1".to_string(),
                    thread_id: "t1".to_string(),
                    position: 0,
                    key: "account".to_string(),
                    kind: None,
                    gold: model::TypedGold::Text("NL-04412".to_string()),
                },
            ],
            bodies: BTreeMap::from([
                (
                    "e1".to_string(),
                    "Hi,\n\nThe balance on your account is 490 and the first draft is due 3 February 2026.\n\nBye".to_string(),
                ),
                (
                    "e2".to_string(),
                    "Hello,\n\nThe launch will move to Friday once design approved lands.\n\nBye".to_string(),
                ),
            ]),
        };

        let predictions = truth_as_predictions(&truth);
        assert_eq!(
            predictions.facts.len(),
            4,
            "the unmapped account row mints nothing"
        );
        let deadline = &predictions.facts[0];
        assert_eq!(deadline.kind, "deadline");
        assert_eq!(deadline.value_date.as_deref(), Some("2026-02-03"));
        assert!(
            truth.fact_gold.bodies["e1"].contains(deadline.evidence[0].as_str()),
            "the evidence window is a verbatim body substring"
        );
        assert!(deadline.evidence[0].contains("3 February 2026"));

        let card = dims::score(&predictions, &truth);
        let facts = &card.facts;
        assert!(!facts.dash);
        for (name, line) in [
            ("deadline", &facts.deadline),
            ("amount", &facts.amount),
            ("promise", &facts.promise),
            ("status", &facts.status),
        ] {
            assert_eq!(line.gold, 1, "{name}");
            assert_eq!(line.recall_hits, 1, "{name}");
            assert_eq!(line.exact_value, 1, "{name}");
            assert_eq!(line.evidence_ok, 1, "{name}");
            assert_eq!(
                line.recall_miss + line.structure + line.value_miss + line.evidence_miss,
                0,
                "{name}"
            );
        }
        assert_eq!(facts.extraneous, 0);
    }

    /// The whitespace-normalized anchor maps back to exact original
    /// body windows: a needle straddling a hard \n wrap rejoins, byte
    /// offsets stay true next to multi-byte chars, and matches anchor
    /// at both edges of the body.
    #[test]
    fn normalized_find_maps_back_to_exact_original_windows() {
        let body = "due by 8 May\n2026 at noon";
        let (start, len) = normalized_find(body, "8 May 2026").expect("wrapped match");
        assert_eq!(&body[start..start + len], "8 May\n2026");

        let body = "coût €980€ net";
        let (start, len) = normalized_find(body, "980").expect("multi-byte neighbors");
        assert_eq!(&body[start..start + len], "980");

        let body = "980 due now";
        let (start, len) = normalized_find(body, "980").unwrap();
        assert_eq!((start, len), (0, 3));

        let body = "balance is 980";
        let (start, len) = normalized_find(body, "980").unwrap();
        assert_eq!(start + len, body.len());
        assert_eq!(&body[start..start + len], "980");

        let (normalized, map) = normalized_with_map("a  b\n\tc");
        assert_eq!(normalized, "a b c");
        assert_eq!(map.len(), normalized.len());
    }

    /// A gold row whose body carries no candidate form mints the fact
    /// with no evidence at all: the oracle never fabricates a window
    /// the value cannot be proven against.
    #[test]
    fn unanchorable_gold_mints_empty_evidence() {
        let mut truth = fixture();
        truth.fact_gold = model::FactGold {
            rows: vec![model::TruthFactGold {
                email_id: "e1".to_string(),
                thread_id: "t1".to_string(),
                position: 1,
                key: "status".to_string(),
                kind: Some("status".to_string()),
                gold: model::TypedGold::Text("quantum ledger settled".to_string()),
            }],
            bodies: BTreeMap::from([(
                "e1".to_string(),
                "Hi,\n\nNothing about this here.\n\nBye".to_string(),
            )]),
        };
        let predictions = truth_as_predictions(&truth);
        assert_eq!(predictions.facts.len(), 1);
        assert!(predictions.facts[0].evidence.is_empty());
    }

    /// The frozen corpus's gold-grounding contract: every mapped
    /// fact_gold row's value must anchor in its own email's body
    /// through the value chain the oracle uses (prose date forms, bare
    /// month-day, ISO, canonical number, verbatim text — verbatim
    /// first, then whitespace-normalized, matching the evidence
    /// audit's semantics on RFC 5322 hard-wrapped bodies). The token
    /// and window fallbacks are forbidden here: a row that cannot
    /// anchor its value means the corpus gold does not prove itself,
    /// and the failure is reported, never papered over.
    #[test]
    fn frozen_corpus_fact_gold_anchors_through_the_oracle_chain() {
        let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("scenarios/northlight-machine/manifest_eval.db");
        let truth = crate::score::truth::load_truth(&manifest).unwrap();
        let mapped: Vec<_> = truth
            .fact_gold
            .rows
            .iter()
            .filter(|row| row.kind.is_some())
            .collect();
        assert_eq!(mapped.len(), 6, "the frozen corpus's mapped gold rows");
        let mut unanchored = Vec::new();
        for row in &mapped {
            let body = truth
                .fact_gold
                .bodies
                .get(row.email_id.as_str())
                .unwrap_or_else(|| {
                    panic!(
                        "gold row {}/{}/{} has no corpus body",
                        row.email_id, row.key, row.position
                    )
                });
            let display = match &row.gold {
                model::TypedGold::Date(day) => day.clone(),
                model::TypedGold::Number(number) => canonical_number(*number),
                model::TypedGold::Text(text) => text.clone(),
            };
            let anchored = value_anchor(body, &row.gold);
            match anchored {
                Some(window) => assert!(
                    body.contains(window.as_str()),
                    "{}/{}/{}: the minted anchor is not a verbatim body substring",
                    row.email_id,
                    row.key,
                    row.position
                ),
                None => unanchored.push(format!(
                    "{}/{}/{} ({display})",
                    row.email_id, row.key, row.position
                )),
            }
        }
        assert!(
            unanchored.is_empty(),
            "gold rows with no anchor in their body: {unanchored:#?}"
        );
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
