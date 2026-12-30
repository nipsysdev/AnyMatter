//! Failure classes: the three recurring miss shapes the eval tracks,
//! derived deterministically from the truth shape and the graded
//! verdict. Pure — no LLM, no I/O.

use crate::score::dims::AskVerdict;
use crate::score::model;
use std::collections::HashMap;

/// The three recurring miss shapes. An exhaustive enum rather than a
/// bare label: a fourth variant added tomorrow must update every match
/// here (no wildcard to silently swallow it) and the class summary's
/// name list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    PeopleMemoryMiss,
    CountingDisagreement,
    DataPresentAnswerMissed,
}

impl FailureClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PeopleMemoryMiss => "PEOPLE-MEMORY-MISS",
            Self::CountingDisagreement => "COUNTING-DISAGREEMENT",
            Self::DataPresentAnswerMissed => "DATA-PRESENT-ANSWER-MISSED",
        }
    }
}

impl std::fmt::Display for FailureClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Card-line aliases for the three classes, matching the labels that
/// have always printed on the card.
pub const PEOPLE_MEMORY_MISS: FailureClass = FailureClass::PeopleMemoryMiss;
pub const COUNTING_DISAGREEMENT: FailureClass = FailureClass::CountingDisagreement;
pub const DATA_PRESENT_ANSWER_MISSED: FailureClass = FailureClass::DataPresentAnswerMissed;

/// Outcomes that surface no answer while the answer exists in the
/// store by construction ("unavailable" stays out: it is an
/// environment failure, not a miss of present data).
const NO_ANSWER_OUTCOMES: [&str; 3] = ["no_match", "no_tool", "undecided"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedFailure {
    pub query_id: String,
    pub class: FailureClass,
    /// The counting disagreement's evidence: `expected 19 · got 13`.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailureClassCounts {
    pub people_memory_miss: usize,
    pub counting_disagreement: usize,
    pub data_present_answer_missed: usize,
}

/// The class of one failed question, or None when it is no failure at
/// all (correct answers, ungraded recorded-tier questions, and
/// true-refusal questions — an answered refusal is a trust event, not
/// one of the three miss shapes).
pub fn classify_failure(
    query: &model::TruthQuery,
    verdict: &AskVerdict,
    outcome: Option<&str>,
) -> Option<FailureClass> {
    if query.refusal {
        return None;
    }
    // The name/nickname projection the people memory could not resolve.
    if query.is_projection() && verdict.no_match_literal {
        return Some(PEOPLE_MEMORY_MISS);
    }
    // Answered with a number that disagrees with the answer key.
    if query.expected_count.is_some() && verdict.graded == Some(false) && !verdict.no_match_literal
    {
        return Some(COUNTING_DISAGREEMENT);
    }
    // A non-refusal answer the app refused, routed to no tool, or left
    // undecided while the data sits in its own store.
    let no_answer =
        verdict.no_match_literal || outcome.is_some_and(|o| NO_ANSWER_OUTCOMES.contains(&o));
    if no_answer {
        return Some(DATA_PRESENT_ANSWER_MISSED);
    }
    None
}

/// One class label per failed question, in truth-query order.
pub fn classify_failures(
    truth: &model::Truth,
    predictions: &model::Predictions,
    verdicts: &[AskVerdict],
) -> Vec<ClassifiedFailure> {
    let outcome_of: HashMap<&str, &str> = predictions
        .asks
        .iter()
        // dims grades a missing or unanswered ask as a never-answered
        // transport failure and never reads its form: an unanswered
        // ask's outcome says nothing about how the app handled data
        // that is present, so only answered asks feed the classes.
        .filter(|ask| ask.answered)
        .filter_map(|ask| {
            ask.form
                .as_ref()
                .map(|form| (ask.query_id.as_str(), form.outcome.as_str()))
        })
        .collect();
    let counts_of: HashMap<&str, i64> = predictions
        .asks
        .iter()
        .filter(|ask| ask.answered)
        .filter_map(|ask| {
            ask.form
                .as_ref()
                .and_then(|form| form.counts.as_ref())
                .map(|counts| (ask.query_id.as_str(), counts.total))
        })
        .collect();
    let verdict_of: HashMap<&str, &AskVerdict> = verdicts
        .iter()
        .map(|verdict| (verdict.query_id.as_str(), verdict))
        .collect();
    truth
        .queries
        .iter()
        .filter_map(|query| {
            let verdict = verdict_of.get(query.query_id.as_str())?;
            let class = classify_failure(
                query,
                verdict,
                outcome_of.get(query.query_id.as_str()).copied(),
            )?;
            let detail = match class {
                FailureClass::CountingDisagreement => {
                    let got = counts_of
                        .get(query.query_id.as_str())
                        .map(i64::to_string)
                        .unwrap_or_else(|| "no count".to_string());
                    let expected = query
                        .expected_count
                        .expect("a counting disagreement implies an expected count");
                    Some(format!("expected {expected} · got {got}"))
                }
                FailureClass::PeopleMemoryMiss | FailureClass::DataPresentAnswerMissed => None,
            };
            Some(ClassifiedFailure {
                query_id: query.query_id.clone(),
                class,
                detail,
            })
        })
        .collect()
}

pub fn count(failures: &[ClassifiedFailure]) -> FailureClassCounts {
    let mut counts = FailureClassCounts::default();
    for failure in failures {
        match failure.class {
            FailureClass::PeopleMemoryMiss => counts.people_memory_miss += 1,
            FailureClass::CountingDisagreement => counts.counting_disagreement += 1,
            FailureClass::DataPresentAnswerMissed => counts.data_present_answer_missed += 1,
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::score::dims::{ask_verdicts, AskVerdict};
    use crate::score::model::{AskForm, AskFormCounts, PredictedAsk, TruthQuery};

    fn verdict(graded: Option<bool>, no_match: bool, no_path: bool) -> AskVerdict {
        AskVerdict {
            query_id: "q".to_string(),
            strict: true,
            graded,
            no_path,
            no_match_literal: no_match,
            cause: String::new(),
            list_detail: None,
            value_detail: None,
        }
    }

    fn projection_query() -> TruthQuery {
        TruthQuery::from_answer(
            "q".to_string(),
            false,
            Some(serde_json::json!({ "name": "Sarah Chen" })),
        )
    }

    fn count_query() -> TruthQuery {
        TruthQuery::from_answer(
            "q".to_string(),
            false,
            Some(serde_json::json!({ "count": 19 })),
        )
    }

    fn value_query() -> TruthQuery {
        TruthQuery::from_answer(
            "q".to_string(),
            false,
            Some(serde_json::json!({ "value": "490" })),
        )
    }

    fn refusal_query() -> TruthQuery {
        TruthQuery::from_answer(
            "q".to_string(),
            true,
            Some(serde_json::json!({ "entity": "p2" })),
        )
    }

    /// The class is fully determined by the answer shape, the graded
    /// verdict, and the typed outcome: one table pins every rule,
    /// including the non-failures (correct answers, wrong-but-answered
    /// values, never-answered, and true-refusal questions).
    #[test]
    fn classes_follow_the_shape_and_the_outcome() {
        let projection = projection_query();
        let count = count_query();
        let value = value_query();
        let refusal = refusal_query();
        let cases = [
            (
                &projection,
                verdict(Some(false), true, false),
                Some("no_match"),
                Some(PEOPLE_MEMORY_MISS),
            ),
            // The legacy string path flags the same refusal text.
            (
                &projection,
                verdict(Some(false), true, false),
                None,
                Some(PEOPLE_MEMORY_MISS),
            ),
            (
                &projection,
                verdict(None, false, true),
                Some("no_tool"),
                Some(DATA_PRESENT_ANSWER_MISSED),
            ),
            (
                &count,
                verdict(Some(false), false, false),
                Some("answered"),
                Some(COUNTING_DISAGREEMENT),
            ),
            (
                &count,
                verdict(Some(false), true, false),
                Some("no_match"),
                Some(DATA_PRESENT_ANSWER_MISSED),
            ),
            (
                &value,
                verdict(None, false, true),
                Some("no_tool"),
                Some(DATA_PRESENT_ANSWER_MISSED),
            ),
            (
                &value,
                verdict(None, false, true),
                Some("undecided"),
                Some(DATA_PRESENT_ANSWER_MISSED),
            ),
            // "unavailable" is an environment failure, outside the classes.
            (
                &value,
                verdict(None, false, true),
                Some("unavailable"),
                None,
            ),
            (
                &projection,
                verdict(Some(true), false, false),
                Some("answered"),
                None,
            ),
            (
                &count,
                verdict(Some(true), false, false),
                Some("answered"),
                None,
            ),
            // A wrong typed value answered is a value mismatch, not a class.
            (
                &value,
                verdict(Some(false), false, false),
                Some("answered"),
                None,
            ),
            // Never-answered is a transport failure, not a miss of present data.
            (&value, verdict(None, false, true), None, None),
            // A satisfied refusal is no failure; a missed refusal is a
            // trust event, not one of the three classes.
            (
                &refusal,
                verdict(Some(true), true, false),
                Some("no_match"),
                None,
            ),
            (
                &refusal,
                verdict(Some(false), false, false),
                Some("answered"),
                None,
            ),
        ];
        for (query, outcome_verdict, outcome, expected) in cases {
            assert_eq!(
                classify_failure(query, &outcome_verdict, outcome),
                expected,
                "query shape {:?} with outcome {outcome:?}",
                query.answer_json
            );
        }
    }

    fn form(outcome: &str, total: Option<i64>) -> AskForm {
        AskForm {
            outcome: outcome.to_string(),
            lang: None,
            counts: total.map(|total| AskFormCounts { total }),
            rows: Vec::new(),
            value: None,
        }
    }

    fn ask(query_id: &str, outcome: &str, total: Option<i64>) -> PredictedAsk {
        PredictedAsk {
            query_id: query_id.to_string(),
            answer: Some("answer text".to_string()),
            answered: true,
            form: Some(form(outcome, total)),
        }
    }

    fn unanswered_ask(query_id: &str, outcome: &str) -> PredictedAsk {
        PredictedAsk {
            answered: false,
            ..ask(query_id, outcome, None)
        }
    }

    /// End to end over synthetic predictions: every class lands once,
    /// the counting detail carries expected vs got, and order follows
    /// the truth queries.
    #[test]
    fn classify_failures_spans_all_three_classes_in_truth_order() {
        let queries = vec![
            count_query(),
            projection_query(),
            value_query(),
            count_query(),
            refusal_query(),
            count_query(),
        ];
        let mut query_id = 0;
        let truth = model::Truth {
            scenario_id: "s".to_string(),
            world_hash: "h".to_string(),
            manifest_sha256: "m".to_string(),
            emails: Vec::new(),
            threads: Vec::new(),
            matters: Vec::new(),
            entities: Vec::new(),
            queries: queries
                .into_iter()
                .map(|mut query| {
                    query.query_id = format!("q{query_id}");
                    query_id += 1;
                    query
                })
                .collect(),
            fact_gold: model::FactGold::default(),
        };
        let predictions = model::Predictions {
            asks: vec![
                ask("q0", "answered", Some(13)),
                ask("q1", "no_match", None),
                ask("q2", "no_tool", None),
                ask("q3", "answered", Some(19)),
                ask("q4", "no_match", None),
            ],
            ..model::Predictions::default()
        };
        let (verdicts, _) = ask_verdicts(&predictions, &truth);
        let failures = classify_failures(&truth, &predictions, &verdicts);
        assert_eq!(
            failures,
            vec![
                ClassifiedFailure {
                    query_id: "q0".to_string(),
                    class: COUNTING_DISAGREEMENT,
                    detail: Some("expected 19 · got 13".to_string()),
                },
                ClassifiedFailure {
                    query_id: "q1".to_string(),
                    class: PEOPLE_MEMORY_MISS,
                    detail: None,
                },
                ClassifiedFailure {
                    query_id: "q2".to_string(),
                    class: DATA_PRESENT_ANSWER_MISSED,
                    detail: None,
                },
            ],
            "q3 answered correctly, q4 is a satisfied refusal, q5 never answered and stays outside"
        );
        let counts = count(&failures);
        assert_eq!(
            counts,
            FailureClassCounts {
                people_memory_miss: 1,
                counting_disagreement: 1,
                data_present_answer_missed: 1,
            }
        );
    }

    /// A form-present ask the run never answered grades in dims as a
    /// never-answered transport failure, whatever its form's outcome
    /// claims: it stays outside the classes, exactly like the
    /// form-absent never-answered case.
    #[test]
    fn form_present_never_answered_is_a_transport_failure_not_a_miss() {
        let queries = vec![value_query(), projection_query()];
        let mut query_id = 0;
        let truth = model::Truth {
            scenario_id: "s".to_string(),
            world_hash: "h".to_string(),
            manifest_sha256: "m".to_string(),
            emails: Vec::new(),
            threads: Vec::new(),
            matters: Vec::new(),
            entities: Vec::new(),
            queries: queries
                .into_iter()
                .map(|mut query| {
                    query.query_id = format!("q{query_id}");
                    query_id += 1;
                    query
                })
                .collect(),
            fact_gold: model::FactGold::default(),
        };
        let predictions = model::Predictions {
            asks: vec![
                unanswered_ask("q0", "no_tool"),
                unanswered_ask("q1", "no_match"),
            ],
            ..model::Predictions::default()
        };
        let (verdicts, _) = ask_verdicts(&predictions, &truth);
        assert!(
            verdicts.iter().all(|verdict| verdict.no_path),
            "dims grades both never-answered asks as transport failures"
        );
        let failures = classify_failures(&truth, &predictions, &verdicts);
        assert!(
            failures.is_empty(),
            "a never-answered ask with a form is no miss of present data: {failures:?}"
        );
    }
}
