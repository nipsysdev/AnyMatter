//! The ask section of the report card: the ask row body (headline,
//! list/value diagnostics, projection diagnostics, uncovered-class
//! lines, recorded items, class summary) and the ask-bar verdict line.
//! Pure formatting over already-scored cards; no I/O.

use std::collections::{HashMap, HashSet};

use crate::score::classes::{self, ClassifiedFailure};
use crate::score::dims::{display_line, AskLine, Card};
use crate::score::report::{FailureViews, EM_DASH, LABEL_WIDTH};
use crate::score::stats::wilson_interval;

/// The owner-approved ask pass bar: a run passes when the mean
/// strict-correct count across its repeats reaches 15 of the manifest's
/// deterministic questions.
const ASK_PASS_BAR_STRICT_CORRECT: usize = 15;

/// One failed strict projection's diagnostic view: the gold display
/// set beside the rows the answer form actually carried. The scoring
/// entry computes these from data the card struct does not carry.
/// Diagnostic only — never graded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionDiagnostic {
    pub query_id: String,
    pub expected: String,
    pub actual: String,
}

pub(crate) fn ask_body(line: &AskLine, repeat_count: usize, views: &FailureViews) -> String {
    let failure_classes = &views.failure_classes;
    let projection_diagnostics = &views.projection_diagnostics;
    let recorded_failure_ids = &views.recorded_failure_ids;
    let mut body = format!(
        "{}/{} deterministic answers correct · recorded {} (ungraded) · no-path {} · no-match literals {}",
        line.strict_correct, line.strict_total, line.recorded, line.no_path, line.no_match_literal
    );
    let class_of: HashMap<&str, &ClassifiedFailure> = failure_classes
        .iter()
        .map(|failure| (failure.query_id.as_str(), failure))
        .collect();
    // Failing list questions surface their set difference as
    // diagnostics — never credit: the verdict is already 0.
    let mut covered: Vec<&str> = Vec::new();
    for detail in &line.list_diagnostics {
        let mut item = format!(
            "  {id} list mismatch: got {got}/{expected} · missed: {missed} · invented: {invented}",
            id = detail.query_id,
            got = detail.got,
            expected = detail.expected,
            missed = display_cap(&detail.missed),
            invented = display_cap(&detail.invented),
        );
        if let Some(failure) = class_of.get(detail.query_id.as_str()) {
            covered.push(detail.query_id.as_str());
            item.push_str(&format!(" · {}", failure.class));
        }
        body.push_str(&format!("\n{:width$}{item}", "", width = LABEL_WIDTH));
    }
    // Failing value questions get the same treatment: gold kind and
    // payload beside what the form actually carried.
    for detail in &line.value_diagnostics {
        let observed = detail.observed.as_deref().unwrap_or("no typed value");
        let mut item = format!(
            "  {id} value mismatch: expected {expected} · got {observed}",
            id = detail.query_id,
            expected = detail.expected,
            observed = observed,
        );
        if let Some(failure) = class_of.get(detail.query_id.as_str()) {
            covered.push(detail.query_id.as_str());
            item.push_str(&format!(" · {}", failure.class));
        }
        body.push_str(&format!("\n{:width$}{item}", "", width = LABEL_WIDTH));
    }
    // Failed strict projections answered with wrong or extra rows get
    // the gold display beside the rows the form carried, so no failed
    // deterministic question stays silent.
    for detail in projection_diagnostics {
        covered.push(detail.query_id.as_str());
        let actual = match detail.actual.is_empty() {
            true => EM_DASH.to_string(),
            false => display_line(&detail.actual),
        };
        body.push_str(&format!(
            "\n{:width$}  {id} projection mismatch: expected {expected} · got {actual}",
            "",
            id = detail.query_id,
            expected = detail.expected,
            actual = actual,
            width = LABEL_WIDTH
        ));
    }
    // Classified failures without their own diagnostic line (counts,
    // projections) each get one, so every classed question is visible.
    for failure in failure_classes {
        if covered.contains(&failure.query_id.as_str()) {
            continue;
        }
        let detail = failure
            .detail
            .as_deref()
            .map(|detail| format!(" · {detail}"))
            .unwrap_or_default();
        body.push_str(&format!(
            "\n{:width$}  {id} {class}{detail}",
            "",
            id = failure.query_id,
            class = failure.class,
            detail = detail,
            width = LABEL_WIDTH
        ));
    }
    for item in &line.recorded_items {
        let actual = item.actual.as_deref().unwrap_or(EM_DASH);
        body.push_str(&format!(
            "\n{:width$}  {} expected {} · actual {}",
            "",
            item.query_id,
            item.expected,
            actual,
            width = LABEL_WIDTH
        ));
    }
    // The three-line class summary: a run's failure shape at a glance.
    // A class spanning both grading tiers splits its counts — a
    // recorded-tier question contributes nothing to the strict score —
    // while an all-strict class keeps the bare count. The counts come
    // from the first scored repeat only, so a multi-repeat card says
    // so; a single-repeat card keeps the bare header.
    let recorded: HashSet<&str> = recorded_failure_ids.iter().map(String::as_str).collect();
    let counts = classes::count(failure_classes);
    if !failure_classes.is_empty() {
        let header = if repeat_count > 1 {
            "Failure classes (repeat 1):"
        } else {
            "Failure classes:"
        };
        body.push_str(&format!("\n{:width$}{header}", "", width = LABEL_WIDTH));
        for (name, total) in [
            (classes::PEOPLE_MEMORY_MISS, counts.people_memory_miss),
            (classes::COUNTING_DISAGREEMENT, counts.counting_disagreement),
            (
                classes::DATA_PRESENT_ANSWER_MISSED,
                counts.data_present_answer_missed,
            ),
        ] {
            let summary = match failure_classes
                .iter()
                .filter(|failure| {
                    failure.class == name && recorded.contains(failure.query_id.as_str())
                })
                .count()
            {
                0 => format!("{total}"),
                recorded_count => {
                    // The recorded set partitions the class list, so the
                    // strict remainder can never go negative; saturate and
                    // assert in case a caller builds the two lists
                    // independently.
                    debug_assert!(
                        recorded_count <= total,
                        "recorded-tier count {recorded_count} exceeds class total {total} for {name}"
                    );
                    format!(
                        "{} strict + {recorded_count} recorded",
                        total.saturating_sub(recorded_count)
                    )
                }
            };
            body.push_str(&format!(
                "\n{:width$}{name}: {summary}",
                "",
                width = LABEL_WIDTH
            ));
        }
    }
    body
}

/// The ask section's verdict line: the mean strict-correct across the
/// run's repeats against the pass bar, the run shape named, and the
/// Wilson 95% interval beside the verdict. None for a card without
/// deterministic questions.
pub(crate) fn ask_bar_line(cards: &[Card]) -> Option<String> {
    let total = cards.first()?.ask.strict_total;
    if total == 0 {
        return None;
    }
    let repeats = cards.len();
    let sum: usize = cards.iter().map(|card| card.ask.strict_correct).sum();
    let mean = sum as f64 / repeats as f64;
    // Integer arithmetic avoids float rounding at the boundary: the mean
    // clears the bar exactly when the sum clears bar × repeats.
    let verdict = if sum >= ASK_PASS_BAR_STRICT_CORRECT * repeats {
        "PASS"
    } else {
        "FAIL"
    };
    // Repeats rescore the same graded questions, so they are not
    // independent Bernoulli trials: the interval keeps the graded
    // question count and feeds it the mean proportion instead of pooling
    // repeats into pseudo-trials, which would overstate confidence.
    let interval = wilson_interval(mean, total);
    let runs = if repeats == 1 {
        "single run".to_string()
    } else {
        format!("over {repeats} repeats")
    };
    Some(format!(
        "{mean_display}/{total} strict correct - {verdict} · {runs} · Wilson 95% CI [{low_pct:.2}%, {high_pct:.2}%]",
        mean_display = whole_or_two(mean),
        low_pct = interval.low * 100.0,
        high_pct = interval.high * 100.0,
    ))
}

/// Integral means print as bare integers ("15"), fractional ones with two
/// decimals ("14.50"), matching the card's number style.
fn whole_or_two(value: f64) -> String {
    if (value - value.trunc()).abs() < 1e-9 {
        format!("{}", value.trunc() as usize)
    } else {
        format!("{value:.2}")
    }
}

/// Diagnostic name lists cap at five entries with the remainder
/// counted — the card stays one line per question.
fn display_cap(names: &[String]) -> String {
    if names.is_empty() {
        return "—".to_string();
    }
    let shown: Vec<&str> = names.iter().take(5).map(String::as_str).collect();
    let remainder = names.len() - shown.len();
    if remainder > 0 {
        format!("{}… (+{} more)", shown.join(", "), remainder)
    } else {
        shown.join(", ")
    }
}
