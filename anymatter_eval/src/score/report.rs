//! Plain-text report card: fixed-width rows for one repeat's scored
//! card, cross-run statistics appended per row when several repeats
//! were scored, an optional paired version-comparison section, and the
//! standing footer caveats. Pure formatting over already-scored cards;
//! no I/O.

use crate::score::classes::{self, ClassifiedFailure};
use crate::score::dims::{
    display_line, AskLine, Card, ClassificationLine, ExtractionLine, FactsLine, MattersLine,
    ResolutionLine, ThreadingLine, TrustLine,
};
use crate::score::stats::wilson_interval;

const EM_DASH: &str = "—";
const EN_DASH: &str = "–";
const MINUS_SIGN: &str = "−";

/// Label column width: every row label is padded to this width so the
/// row bodies align (longest label is "Email Classification:").
const LABEL_WIDTH: usize = 22;

/// The owner-approved ask pass bar: a run passes when the mean
/// strict-correct count across its repeats reaches 15 of the manifest's
/// deterministic questions.
const ASK_PASS_BAR_STRICT_CORRECT: usize = 15;

/// One version-comparison line, already computed from paired
/// bootstrap re-draws by the caller. A plain view so this module does
/// not depend on the stats implementation.
pub struct ComparisonView {
    pub line: &'static str,
    pub win_rate: f64,
    pub delta_p05: f64,
    pub delta_p95: f64,
    pub strict_survivor: bool,
}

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

pub struct ReportMeta {
    pub scenario_id: String,
    pub corpus_label: String,
    pub model_label: String,
    pub version_stamps: Vec<String>,
    pub git_hash: String,
    /// Ok-status repeats whose labels could not be adapted; surfaced so a
    /// partially corrupt record cannot look healthier than it is.
    pub skipped_repeats: usize,
}

pub struct ReportInput {
    pub meta: ReportMeta,
    pub cards: Vec<Card>,
    /// The first scored repeat's failure-class labels; the card's
    /// per-question diagnostics render beside them.
    pub failure_classes: Vec<ClassifiedFailure>,
    /// The first scored repeat's failed strict projections — one
    /// diagnostic line each, so none stays silent on the card.
    pub projection_diagnostics: Vec<ProjectionDiagnostic>,
    /// Query ids of `failure_classes` entries in the recorded tier
    /// (ungraded): the class summary splits strict from recorded.
    pub recorded_failure_ids: Vec<String>,
    pub oracle_pass: bool,
    pub baseline_note: String,
    pub comparison: Option<(usize, Vec<ComparisonView>)>,
}

pub fn render(input: &ReportInput) -> String {
    let meta = &input.meta;
    let mut out = String::new();
    out.push_str("=== AnyMatter Pipeline Eval v0.1 ===\n");
    out.push_str(&format!(
        "[scenario: {}, {}]\n",
        meta.scenario_id, meta.corpus_label
    ));
    out.push_str(&format!("model: {}\n", meta.model_label));
    out.push_str(&format!("versions: {}\n", meta.version_stamps.join(" · ")));
    out.push_str(&format!("git: {}\n", meta.git_hash));
    if meta.skipped_repeats > 0 {
        out.push_str(&format!(
            "repeats: {} scored · {} skipped (labels failed to adapt)\n",
            input.cards.len(),
            meta.skipped_repeats
        ));
    }
    out.push('\n');
    out.push_str(&dimension_rows(
        &input.cards,
        &input.failure_classes,
        &input.projection_diagnostics,
        &input.recorded_failure_ids,
    ));
    if let Some((draws, lines)) = &input.comparison {
        out.push('\n');
        out.push_str(&format!(
            "Version comparison ({draws} paired re-draws, B {MINUS_SIGN} A):\n"
        ));
        for view in lines {
            let marker = if view.strict_survivor {
                "survives strict threshold"
            } else {
                "suggestive only"
            };
            out.push_str(&format!(
                "{}: B wins {} of draws · Δ range [{}, {}] · {}\n",
                view.line,
                two(view.win_rate),
                two(view.delta_p05),
                two(view.delta_p95),
                marker
            ));
        }
    }
    out.push('\n');
    out.push_str(&format!(
        "Averages are plain means over scored items {EM_DASH} not size-weighted.\n"
    ));
    out.push_str(
        "Completeness: every recall above is measured against the full answer key for this corpus.\n",
    );
    let oracle = if input.oracle_pass { "PASS" } else { "FAIL" };
    out.push_str(&format!(
        "[oracle self-test: {oracle} · {}]\n",
        input.baseline_note
    ));
    out
}

/// One scored dimension's identity and primary number: the single
/// value the card's cross-run stats (and every machine reader) track
/// for that row.
pub struct DimensionSpec {
    /// Stable machine key (never renamed once shipped).
    pub key: &'static str,
    /// The card's human label, without the trailing colon.
    pub label: &'static str,
    pub primary: fn(&Card) -> f64,
    /// True when a lower primary is the better result (trust events).
    pub lower_is_better: bool,
}

/// The seven scored dimensions in card order. JSON-facing readers
/// (jsoncmd) and the text card both derive their rows from this table
/// so the two surfaces cannot drift.
pub fn dimensions() -> [DimensionSpec; 7] {
    [
        DimensionSpec {
            key: "classification",
            label: "Email Classification",
            primary: classification_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "threading",
            label: "Thread Grouping",
            primary: threading_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "matters",
            label: "Matter Detection",
            primary: matters_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "extraction",
            label: "Entity Extraction",
            primary: extraction_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "resolution",
            label: "Entity Resolution",
            primary: resolution_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "ask",
            label: "Ask Answers",
            primary: ask_primary,
            lower_is_better: false,
        },
        DimensionSpec {
            key: "trust",
            label: "Never invents",
            primary: trust_primary,
            lower_is_better: true,
        },
    ]
}

/// One row per dimension, values from the first card; when several
/// cards were scored each row carries the cross-run stats of its
/// primary number.
fn dimension_rows(
    cards: &[Card],
    failure_classes: &[ClassifiedFailure],
    projection_diagnostics: &[ProjectionDiagnostic],
    recorded_failure_ids: &[String],
) -> String {
    let Some(card) = cards.first() else {
        return String::new();
    };
    let dims = dimensions();
    let mut out = String::new();
    let bodies = [
        classification_body(&card.classification),
        threading_body(&card.threading),
        matters_body(&card.matters),
        extraction_body(&card.extraction),
        resolution_body(&card.resolution),
        ask_body(
            &card.ask,
            cards.len(),
            failure_classes,
            projection_diagnostics,
            recorded_failure_ids,
        ),
        trust_body(&card.trust),
    ];
    let suffixes = [
        repeat_suffix(cards, Some(classification_primary)),
        repeat_suffix(cards, Some(threading_primary)),
        repeat_suffix(cards, Some(matters_primary)),
        repeat_suffix(cards, Some(extraction_primary)),
        repeat_suffix(cards, Some(resolution_primary)),
        repeat_suffix(cards, Some(ask_primary)),
        repeat_suffix(cards, Some(trust_primary)),
    ];
    for ((spec, body), suffix) in dims.iter().zip(bodies).zip(suffixes) {
        push_row(&mut out, &format!("{}:", spec.label), &body, &suffix);
        // The ask section's verdict row follows the complete ask row
        // (headline, diagnostics, class block).
        if spec.key == "ask" {
            if let Some(bar) = ask_bar_line(cards) {
                push_row(&mut out, "Ask bar:", &bar, "");
            }
        }
    }
    push_row(
        &mut out,
        "Typed facts:",
        &facts_body(&card.facts),
        &repeat_suffix(cards, None),
    );
    push_row(
        &mut out,
        "Capability coverage:",
        &coverage_body(&card.ask),
        &repeat_suffix(cards, None),
    );
    out
}

fn push_row(out: &mut String, label: &str, body: &str, suffix: &str) {
    out.push_str(&format!(
        "{label:<width$}{body}{suffix}\n",
        width = LABEL_WIDTH
    ));
}

/// ` · over {k} runs: mean {m}, spread {s}, min–max {min}–{max}` over
/// the row's primary number, or empty for single runs and rows without
/// a primary.
fn repeat_suffix(cards: &[Card], primary: Option<fn(&Card) -> f64>) -> String {
    let Some(primary) = primary else {
        return String::new();
    };
    if cards.len() < 2 {
        return String::new();
    }
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0;
    for value in cards.iter().map(primary) {
        min = min.min(value);
        max = max.max(value);
        sum += value;
    }
    let runs = cards.len();
    format!(
        " · over {runs} runs: mean {}, spread {}, min{EN_DASH}max {}{EN_DASH}{}",
        two(sum / runs as f64),
        two(max - min),
        two(min),
        two(max)
    )
}

fn classification_body(line: &ClassificationLine) -> String {
    if line.dash {
        return format!("{EM_DASH} (not yet writable by the pipeline)");
    }
    let flags = match line.flag_accuracy {
        Some(value) => two(value),
        None => EM_DASH.to_string(),
    };
    let per_class = line
        .per_class_f1
        .iter()
        .map(|(name, f1)| format!("{name}={}", two(*f1)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "acc {} · flags {flags} · per-class F1 {per_class} (n={})",
        two(line.accuracy),
        line.n
    )
}

fn threading_body(line: &ThreadingLine) -> String {
    format!(
        "{} AMI · {} ARI · clusters {} (mean size {}) · singletons wrongly merged: {} (n={})",
        two(line.ami),
        two(line.ari),
        line.cluster_count,
        two(line.mean_cluster_size),
        line.singleton_merges,
        line.n_emails
    )
}

fn matters_body(line: &MattersLine) -> String {
    if line.dash {
        return format!("{EM_DASH} (pipeline emits no matters)");
    }
    let (ep, er, ef) = line.email_view;
    let (mp, mr, mf) = line.matter_view;
    format!(
        "email-view P/R/F1 {}/{}/{} · matter-view P/R/F1 {}/{}/{} (n={} matters) \
         · singletons wrongly merged: {} (n={}) · cross-matter fusions: {} (n={})",
        two(ep),
        two(er),
        two(ef),
        two(mp),
        two(mr),
        two(mf),
        line.n_matters,
        line.singleton_merges,
        line.n_singletons,
        line.cross_fusions,
        line.n_fusable
    )
}

fn extraction_body(line: &ExtractionLine) -> String {
    format!(
        "{} F1 · correct {}/{} · missed {} · spurious {} ({} were traps) (n={})\n\
         {:<width$}surfaces: prose {}/{} · greeting {}/{} · sign_off {}/{} · header unscored \
         ({}) · mentions: prose {} · greeting {} · sign_off {} · pairs {}/{}",
        two(line.f1),
        line.correct,
        line.n_gold,
        line.missed,
        line.spurious,
        line.trap_spurious,
        line.n_gold,
        "",
        line.prose.caught,
        line.prose.gold,
        line.greeting.caught,
        line.greeting.gold,
        line.sign_off.caught,
        line.sign_off.gold,
        line.header_unscored,
        line.predicted_prose,
        line.predicted_greeting,
        line.predicted_sign_off,
        line.correct,
        line.n_predicted,
        width = LABEL_WIDTH,
    )
}

fn resolution_body(line: &ResolutionLine) -> String {
    if line.dash {
        return format!("{EM_DASH} (person book pending)");
    }
    format!(
        "canonical-ID {} · B³ {} (w/o singletons {}) · false merges: {} [CONFIDENTIALITY INCIDENTS] · missed merges: {} (n={})",
        two(line.canonical_accuracy),
        two(line.b3),
        two(line.b3_no_singletons),
        line.false_merges,
        line.missed_merges,
        line.n
    )
}

fn ask_body(
    line: &AskLine,
    repeat_count: usize,
    failure_classes: &[ClassifiedFailure],
    projection_diagnostics: &[ProjectionDiagnostic],
    recorded_failure_ids: &[String],
) -> String {
    let mut body = format!(
        "{}/{} deterministic answers correct · recorded {} (ungraded) · no-path {} · no-match literals {}",
        line.strict_correct, line.strict_total, line.recorded, line.no_path, line.no_match_literal
    );
    let class_of: std::collections::HashMap<&str, &ClassifiedFailure> = failure_classes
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
    let recorded: std::collections::HashSet<&str> =
        recorded_failure_ids.iter().map(String::as_str).collect();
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
fn ask_bar_line(cards: &[Card]) -> Option<String> {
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
    let (low, high) = wilson_interval(mean, total);
    let runs = if repeats == 1 {
        "single run".to_string()
    } else {
        format!("over {repeats} repeats")
    };
    Some(format!(
        "{mean_display}/{total} strict correct - {verdict} · {runs} · Wilson 95% CI [{low_pct:.2}%, {high_pct:.2}%]",
        mean_display = whole_or_two(mean),
        low_pct = low * 100.0,
        high_pct = high * 100.0,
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

/// The typed-fact agreement row: aggregate recall/exact/evidence over
/// every graded gold row, the extraneous diagnostic count, and one
/// continuation line per kind with its failure buckets. Dashed when
/// the manifest carries no fact gold.
fn facts_body(line: &FactsLine) -> String {
    if line.dash {
        return format!("{EM_DASH} (manifest carries no fact gold)");
    }
    let mut out = String::new();
    if let Some(error) = &line.grading_error {
        out.push_str(&format!("GRADING ERROR — {error}\n"));
    }
    let kinds = [
        ("deadline", &line.deadline),
        ("amount", &line.amount),
        ("promise", &line.promise),
        ("status", &line.status),
    ];
    let gold: usize = kinds.iter().map(|(_, kind)| kind.gold).sum();
    let recall: usize = kinds.iter().map(|(_, kind)| kind.recall_hits).sum();
    let exact: usize = kinds.iter().map(|(_, kind)| kind.exact_value).sum();
    let evidence: usize = kinds.iter().map(|(_, kind)| kind.evidence_ok).sum();
    out.push_str(&format!(
        "recall {recall}/{gold} · exact {exact}/{gold} · evidence {evidence}/{gold} · \
         extraneous {} (diagnostic)",
        line.extraneous
    ));
    for (name, kind) in kinds {
        out.push_str(&format!(
            "\n{:width$}{name}: recall {}/{} · exact {}/{} · evidence {}/{} · \
             structure {} · value {} · evidence-miss {}",
            "",
            kind.recall_hits,
            kind.gold,
            kind.exact_value,
            kind.gold,
            kind.evidence_ok,
            kind.gold,
            kind.structure,
            kind.value_miss,
            kind.evidence_miss,
            width = LABEL_WIDTH
        ));
    }
    out
}

fn trust_body(line: &TrustLine) -> String {
    let total = line.trap_inventions + line.missed_refusals + line.false_merges;
    format!(
        "{total} events {EM_DASH} trap inventions {} · missed refusals {} · false merges {} [confidentiality incidents]",
        line.trap_inventions, line.missed_refusals, line.false_merges
    )
}

fn coverage_body(line: &AskLine) -> String {
    let total = line.strict_total + line.recorded + line.no_path;
    format!(
        "{} deterministic · {} recorded (ungraded) · {} no-path · {total} total queries",
        line.strict_total, line.recorded, line.no_path
    )
}

// The single number each row's cross-run stats track.
pub fn classification_primary(card: &Card) -> f64 {
    card.classification.accuracy
}

pub fn threading_primary(card: &Card) -> f64 {
    card.threading.ami
}

pub fn matters_primary(card: &Card) -> f64 {
    card.matters.email_view.2
}

pub fn extraction_primary(card: &Card) -> f64 {
    card.extraction.f1
}

pub fn resolution_primary(card: &Card) -> f64 {
    card.resolution.canonical_accuracy
}

pub fn ask_primary(card: &Card) -> f64 {
    ratio(card.ask.strict_correct, card.ask.strict_total)
}

pub fn trust_primary(card: &Card) -> f64 {
    (card.trust.trap_inventions + card.trust.missed_refusals + card.trust.false_merges) as f64
}

fn two(value: f64) -> String {
    format!("{value:.2}")
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::score::dims::{
        facts_perfect, FactKindLine, ListDiagnostic, RecordedAsk, SurfaceRecall, ValueDiagnostic,
    };

    fn row_str(label: &str, rest: &str) -> String {
        format!("{label:<width$}{rest}", width = LABEL_WIDTH)
    }

    fn meta() -> ReportMeta {
        ReportMeta {
            scenario_id: "northlight-machine".to_string(),
            corpus_label: "corpus frozen 2026-09-08".to_string(),
            model_label: "Qwen3.5-4B-4bit (thinking off)".to_string(),
            version_stamps: vec!["extraction v3".to_string(), "layer0 v2".to_string()],
            git_hash: "abc1234".to_string(),
            skipped_repeats: 0,
        }
    }

    fn input(cards: Vec<Card>) -> ReportInput {
        ReportInput {
            meta: meta(),
            cards,
            failure_classes: Vec::new(),
            projection_diagnostics: Vec::new(),
            recorded_failure_ids: Vec::new(),
            oracle_pass: true,
            baseline_note: String::new(),
            comparison: None,
        }
    }

    fn perfect_card() -> Card {
        Card {
            classification: ClassificationLine {
                dash: false,
                per_class_f1: vec![
                    ("personal".to_string(), 1.0),
                    ("newsletter".to_string(), 1.0),
                ],
                accuracy: 1.0,
                flag_accuracy: Some(1.0),
                n: 10,
            },
            threading: ThreadingLine {
                ami: 1.0,
                ari: 1.0,
                cluster_count: 4,
                mean_cluster_size: 2.5,
                singleton_merges: 0,
                n_emails: 10,
            },
            matters: MattersLine {
                dash: false,
                email_view: (1.0, 1.0, 1.0),
                matter_view: (1.0, 1.0, 1.0),
                n_matters: 3,
                singleton_merges: 0,
                n_singletons: 2,
                cross_fusions: 0,
                n_fusable: 1,
            },
            extraction: ExtractionLine {
                f1: 1.0,
                correct: 12,
                missed: 0,
                spurious: 0,
                trap_spurious: 0,
                n_gold: 12,
                n_predicted: 12,
                prose: SurfaceRecall { gold: 6, caught: 6 },
                greeting: SurfaceRecall { gold: 4, caught: 4 },
                sign_off: SurfaceRecall { gold: 2, caught: 2 },
                header_unscored: 3,
                predicted_prose: 0,
                predicted_greeting: 4,
                predicted_sign_off: 2,
            },
            resolution: ResolutionLine {
                dash: false,
                canonical_accuracy: 1.0,
                b3: 1.0,
                b3_no_singletons: 1.0,
                false_merges: 0,
                missed_merges: 0,
                n: 8,
            },
            ask: AskLine {
                strict_total: 4,
                strict_correct: 4,
                recorded: 5,
                no_path: 1,
                no_match_literal: 0,
                recorded_items: Vec::new(),
                list_diagnostics: Vec::new(),
                value_diagnostics: Vec::new(),
            },
            trust: TrustLine {
                trap_inventions: 0,
                missed_refusals: 0,
                false_merges: 0,
            },
            facts: FactsLine {
                deadline: FactKindLine {
                    gold: 2,
                    recall_hits: 2,
                    exact_value: 2,
                    evidence_ok: 2,
                    ..FactKindLine::default()
                },
                amount: FactKindLine {
                    gold: 1,
                    recall_hits: 1,
                    exact_value: 1,
                    evidence_ok: 1,
                    ..FactKindLine::default()
                },
                promise: FactKindLine {
                    gold: 1,
                    recall_hits: 1,
                    exact_value: 1,
                    evidence_ok: 1,
                    ..FactKindLine::default()
                },
                status: FactKindLine {
                    gold: 1,
                    recall_hits: 1,
                    exact_value: 1,
                    evidence_ok: 1,
                    ..FactKindLine::default()
                },
                ..FactsLine::default()
            },
        }
    }

    fn degraded_card() -> Card {
        Card {
            classification: ClassificationLine {
                dash: true,
                ..ClassificationLine::default()
            },
            threading: ThreadingLine {
                ami: 0.31,
                ari: 0.12,
                cluster_count: 7,
                mean_cluster_size: 1.43,
                singleton_merges: 2,
                n_emails: 10,
            },
            matters: MattersLine {
                dash: true,
                ..MattersLine::default()
            },
            extraction: ExtractionLine {
                f1: 0.5,
                correct: 6,
                missed: 6,
                spurious: 2,
                trap_spurious: 1,
                n_gold: 12,
                n_predicted: 9,
                prose: SurfaceRecall { gold: 6, caught: 3 },
                greeting: SurfaceRecall { gold: 4, caught: 2 },
                sign_off: SurfaceRecall { gold: 2, caught: 1 },
                header_unscored: 3,
                predicted_prose: 0,
                predicted_greeting: 3,
                predicted_sign_off: 1,
            },
            resolution: ResolutionLine {
                dash: false,
                canonical_accuracy: 0.5,
                b3: 2.0 / 3.0,
                b3_no_singletons: 2.0 / 3.0,
                false_merges: 1,
                missed_merges: 2,
                n: 8,
            },
            ask: AskLine {
                strict_total: 4,
                strict_correct: 2,
                recorded: 3,
                no_path: 1,
                no_match_literal: 1,
                recorded_items: Vec::new(),
                list_diagnostics: Vec::new(),
                value_diagnostics: Vec::new(),
            },
            trust: TrustLine {
                trap_inventions: 1,
                missed_refusals: 1,
                false_merges: 1,
            },
            facts: FactsLine {
                deadline: FactKindLine {
                    gold: 2,
                    recall_hits: 1,
                    exact_value: 0,
                    structure: 1,
                    value_miss: 0,
                    evidence_miss: 0,
                    evidence_ok: 0,
                    recall_miss: 1,
                },
                amount: FactKindLine {
                    gold: 1,
                    recall_hits: 1,
                    exact_value: 0,
                    value_miss: 1,
                    ..FactKindLine::default()
                },
                promise: FactKindLine {
                    gold: 1,
                    recall_hits: 1,
                    exact_value: 1,
                    evidence_ok: 0,
                    evidence_miss: 1,
                    ..FactKindLine::default()
                },
                status: FactKindLine {
                    gold: 1,
                    recall_miss: 1,
                    ..FactKindLine::default()
                },
                extraneous: 3,
                ..FactsLine::default()
            },
        }
    }

    #[test]
    fn classification_dash_row() {
        let out = render(&input(vec![degraded_card()]));
        assert!(out.contains(&format!(
            "Email Classification: {EM_DASH} (not yet writable by the pipeline)"
        )));
        assert!(out.contains(&row_str(
            "Matter Detection:",
            &format!("{EM_DASH} (pipeline emits no matters)")
        )));
    }

    #[test]
    fn matters_scored_row_prints_named_counters() {
        let out = render(&input(vec![perfect_card()]));
        assert!(out.contains(&row_str(
            "Matter Detection:",
            "email-view P/R/F1 1.00/1.00/1.00 · matter-view P/R/F1 1.00/1.00/1.00 (n=3 matters) \
             · singletons wrongly merged: 0 (n=2) · cross-matter fusions: 0 (n=1)"
        )));
    }

    #[test]
    fn resolution_scored_row_marks_confidentiality_incidents() {
        let out = render(&input(vec![degraded_card()]));
        assert!(out.contains(&row_str(
            "Entity Resolution:",
            "canonical-ID 0.50 · B³ 0.67 (w/o singletons 0.67) \
             · false merges: 1 [CONFIDENTIALITY INCIDENTS] · missed merges: 2 (n=8)"
        )));
    }

    #[test]
    fn extraction_row_prints_headline_plus_surface_breakdown() {
        let out = render(&input(vec![degraded_card()]));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&row_str(
            "Entity Extraction:",
            &format!(
                "0.50 F1 · correct 6/12 · missed 6 · spurious 2 (1 were traps) (n=12)\n\
                 {continuation}surfaces: prose 3/6 · greeting 2/4 · sign_off 1/2 \
                 · header unscored (3) · mentions: prose 0 · greeting 3 · sign_off 1 \
                 · pairs 6/9"
            )
        )));
    }

    #[test]
    fn never_invents_zero_events_row() {
        let out = render(&input(vec![perfect_card()]));
        assert!(out.contains(&row_str(
            "Never invents:",
            &format!(
                "0 events {EM_DASH} trap inventions 0 · missed refusals 0 \
                 · false merges 0 [confidentiality incidents]"
            )
        )));
    }

    /// The typed-facts card row: aggregate headline plus one
    /// continuation line per kind, printed before Capability coverage.
    #[test]
    fn typed_facts_row_prints_headline_and_per_kind_lines() {
        let out = render(&input(vec![perfect_card()]));
        assert!(out.contains(&row_str(
            "Typed facts:",
            "recall 5/5 · exact 5/5 · evidence 5/5 · extraneous 0 (diagnostic)"
        )));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}deadline: recall 2/2 · exact 2/2 · evidence 2/2 · \
             structure 0 · value 0 · evidence-miss 0"
        )));
        assert!(out.contains(&format!(
            "{continuation}amount: recall 1/1 · exact 1/1 · evidence 1/1 · \
             structure 0 · value 0 · evidence-miss 0"
        )));
        assert!(
            out.find("Typed facts:").unwrap() < out.find("Capability coverage:").unwrap(),
            "the facts row precedes Capability coverage"
        );
    }

    /// A manifest without fact gold dashes the row — old manifests
    /// keep scoring unchanged.
    #[test]
    fn typed_facts_row_dashes_without_gold() {
        let mut card = perfect_card();
        card.facts = FactsLine {
            dash: true,
            ..FactsLine::default()
        };
        let out = render(&input(vec![card]));
        assert!(out.contains(&row_str(
            "Typed facts:",
            &format!("{EM_DASH} (manifest carries no fact gold)")
        )));
    }

    /// The failure buckets surface per kind: structure/value/
    /// evidence-miss/absent counts beside the headline ratios.
    #[test]
    fn typed_facts_row_shows_failure_buckets() {
        let out = render(&input(vec![degraded_card()]));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&row_str(
            "Typed facts:",
            "recall 3/5 · exact 1/5 · evidence 0/5 · extraneous 3 (diagnostic)"
        )));
        assert!(out.contains(&format!(
            "{continuation}deadline: recall 1/2 · exact 0/2 · evidence 0/2 · \
             structure 1 · value 0 · evidence-miss 0"
        )));
        assert!(out.contains(&format!(
            "{continuation}promise: recall 1/1 · exact 1/1 · evidence 0/1 · \
             structure 0 · value 0 · evidence-miss 1"
        )));
    }

    /// A set grading error blocks facts_perfect even on an otherwise
    /// perfect line and renders as its own GRADING ERROR line: a
    /// card that could not grade as specified can never look healthy.
    #[test]
    fn grading_error_blocks_perfect_and_renders_the_error_line() {
        let mut card = perfect_card();
        card.facts.grading_error = Some(
            "gold row e1/deadline/1 has no corpus body — the evidence audit cannot run".to_string(),
        );
        assert!(!facts_perfect(&card.facts));
        let out = render(&input(vec![card]));
        assert!(out.contains(
            "GRADING ERROR — gold row e1/deadline/1 has no corpus body — the evidence audit \
             cannot run"
        ));
    }

    #[test]
    fn repeats_row_reports_mean_spread_min_max() {
        let mut second = perfect_card();
        second.classification.accuracy = 0.5;
        second.ask.strict_correct = 2;
        let out = render(&input(vec![perfect_card(), second]));
        assert!(out.contains(&row_str(
            "Email Classification:",
            &format!(
                "acc 1.00 · flags 1.00 · per-class F1 personal=1.00, newsletter=1.00 (n=10) \
                 · over 2 runs: mean 0.75, spread 0.50, min{EN_DASH}max 0.50{EN_DASH}1.00"
            )
        )));
        assert!(out.contains(&row_str(
            "Ask Answers:",
            &format!(
                "4/4 deterministic answers correct · recorded 5 (ungraded) · no-path 1 · no-match literals 0 \
                 · over 2 runs: mean 0.75, spread 0.50, min{EN_DASH}max 0.50{EN_DASH}1.00"
            )
        )));
    }

    /// A failing graded list question surfaces its set difference as
    /// diagnostic-only detail lines under the ask row.
    #[test]
    fn list_mismatch_lines_show_the_set_difference() {
        let mut card = perfect_card();
        card.ask.strict_correct -= 1;
        card.ask.list_diagnostics = vec![ListDiagnostic {
            query_id: "Q30".to_string(),
            got: 10,
            expected: 10,
            missed: vec!["pierre faisal".to_string()],
            invented: (0..7).map(|index| format!("stranger {index}")).collect(),
        }];
        let out = render(&input(vec![card]));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}  Q30 list mismatch: got 10/10 · missed: pierre faisal · invented: stranger 0, stranger 1, stranger 2, stranger 3, stranger 4… (+2 more)"
        )));
    }

    /// A failing graded value question surfaces gold vs observed as a
    /// diagnostic-only detail line under the ask row, mirroring the
    /// list mismatch lines.
    #[test]
    fn value_mismatch_line_shows_expected_vs_observed() {
        let mut card = perfect_card();
        card.ask.strict_correct -= 1;
        card.ask.value_diagnostics = vec![
            ValueDiagnostic {
                query_id: "Q41".to_string(),
                expected: "date 2026-03-02".to_string(),
                observed: Some("number 1450".to_string()),
            },
            ValueDiagnostic {
                query_id: "Q44".to_string(),
                expected: "text 490".to_string(),
                observed: None,
            },
        ];
        let out = render(&input(vec![card]));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}  Q41 value mismatch: expected date 2026-03-02 · got number 1450"
        )));
        assert!(out.contains(&format!(
            "{continuation}  Q44 value mismatch: expected text 490 · got no typed value"
        )));
    }

    /// The recorded tier's section: every recorded question shows its
    /// expected answer beside the repeat's actual text, indented under
    /// the count row.
    #[test]
    fn recorded_section_lists_expected_and_actual_side_by_side() {
        let mut card = perfect_card();
        card.ask.recorded_items = vec![
            RecordedAsk {
                query_id: "Q20".to_string(),
                expected: "490".to_string(),
                actual: Some("You still owe 490, due 8 May.".to_string()),
            },
            RecordedAsk {
                query_id: "Q25".to_string(),
                expected: "42 items: P02, P03, P04, P09, P13…".to_string(),
                actual: None,
            },
        ];
        let out = render(&input(vec![card]));
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}  Q20 expected 490 · actual You still owe 490, due 8 May."
        )));
        assert!(out.contains(&format!(
            "{continuation}  Q25 expected 42 items: P02, P03, P04, P09, P13… · actual {EM_DASH}"
        )));
    }

    /// The failure classes surface three ways: the class label rides
    /// the value/list mismatch lines, classed questions without their
    /// own diagnostic line get one, and the three-line summary block
    /// closes the ask section.
    #[test]
    fn failure_classes_render_on_lines_and_as_a_summary_block() {
        let mut card = perfect_card();
        card.ask.strict_correct = 1;
        card.ask.value_diagnostics = vec![ValueDiagnostic {
            query_id: "Q41".to_string(),
            expected: "text 490".to_string(),
            observed: None,
        }];
        let failures = vec![
            classes::ClassifiedFailure {
                query_id: "Q41".to_string(),
                class: classes::DATA_PRESENT_ANSWER_MISSED,
                detail: None,
            },
            classes::ClassifiedFailure {
                query_id: "Q12".to_string(),
                class: classes::PEOPLE_MEMORY_MISS,
                detail: None,
            },
            classes::ClassifiedFailure {
                query_id: "Q30".to_string(),
                class: classes::COUNTING_DISAGREEMENT,
                detail: Some("expected 19 · got 13".to_string()),
            },
        ];
        let mut report_input = input(vec![card]);
        report_input.failure_classes = failures;
        let out = render(&report_input);
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}  Q41 value mismatch: expected text 490 · got no typed value · \
             {DATA_PRESENT}",
            DATA_PRESENT = classes::DATA_PRESENT_ANSWER_MISSED
        )));
        assert!(out.contains(&format!(
            "{continuation}  Q12 {}",
            classes::PEOPLE_MEMORY_MISS
        )));
        assert!(out.contains(&format!(
            "{continuation}  Q30 {} · expected 19 · got 13",
            classes::COUNTING_DISAGREEMENT
        )));
        assert!(out.contains(&format!(
            "{continuation}Failure classes:\n{continuation}{}: 1\n{continuation}{}: 1\n\
             {continuation}{}: 1",
            classes::PEOPLE_MEMORY_MISS,
            classes::COUNTING_DISAGREEMENT,
            classes::DATA_PRESENT_ANSWER_MISSED
        )));
        assert!(
            !out.contains("Failure classes (repeat 1):"),
            "a single-repeat card keeps the bare header"
        );
        assert!(
            out.find("Ask Answers:").unwrap() < out.find("Failure classes:").unwrap(),
            "the class block closes the ask section"
        );
    }

    /// The class summary counts the first scored repeat, so a
    /// multi-repeat card names that scope in its header; the counts
    /// themselves are unchanged.
    #[test]
    fn class_summary_names_the_repeat_scope_on_multi_repeat_cards() {
        let mut card = perfect_card();
        card.ask.strict_correct = 1;
        let mut report_input = input(vec![card, perfect_card()]);
        report_input.failure_classes = vec![classes::ClassifiedFailure {
            query_id: "Q12".to_string(),
            class: classes::PEOPLE_MEMORY_MISS,
            detail: None,
        }];
        let out = render(&report_input);
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}Failure classes (repeat 1):\n{continuation}{}: 1",
            classes::PEOPLE_MEMORY_MISS
        )));
        assert!(!out.contains("Failure classes:\n"));
    }

    /// A failed strict projection answered with wrong or extra rows
    /// (the Q15 shape: expected the sole name, actual rows carrying it
    /// plus strangers) prints its own diagnostic line — no failed
    /// deterministic question stays silent — capped like the recorded
    /// section's actual side so the card stays one line per question.
    #[test]
    fn projection_mismatch_line_shows_expected_vs_actual_rows() {
        let mut card = perfect_card();
        card.ask.strict_correct -= 1;
        let mut report_input = input(vec![card]);
        report_input.projection_diagnostics = vec![
            ProjectionDiagnostic {
                query_id: "Q15".to_string(),
                expected: "Marc Tremblay".to_string(),
                actual: "Sarah Chen, Marc Tremblay, S. C., M. T.".to_string(),
            },
            ProjectionDiagnostic {
                query_id: "Q29".to_string(),
                expected: "Amélie Lavoie".to_string(),
                actual: (0..30).map(|index| format!("sender {index}")).collect(),
            },
        ];
        let out = render(&report_input);
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}  Q15 projection mismatch: expected Marc Tremblay · \
             got Sarah Chen, Marc Tremblay, S. C., M. T."
        )));
        let capped = out
            .lines()
            .find(|line| line.contains("Q29 projection mismatch"))
            .expect("the projection line renders");
        assert!(
            capped.ends_with('…'),
            "the capped line ends in an ellipsis: {capped}"
        );
        assert!(
            !capped.contains("sender 29"),
            "past-cap rows stay out: {capped}"
        );
    }

    /// A sender_display carrying terminal escapes (CWE-150) renders
    /// neutralized on the projection line: control characters are
    /// stripped, the visible text keeps its spacing, and no ESC byte
    /// reaches the card.
    #[test]
    fn projection_line_neutralizes_control_characters() {
        let mut card = perfect_card();
        card.ask.strict_correct -= 1;
        let mut report_input = input(vec![card]);
        report_input.projection_diagnostics = vec![ProjectionDiagnostic {
            query_id: "Q15".to_string(),
            expected: "Marc Tremblay".to_string(),
            actual: "Marc\x1b[31m Tremblay\x1b[0m".to_string(),
        }];
        let out = render(&report_input);
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(
            out.chars().all(|ch| !ch.is_control() || ch.is_whitespace()),
            "no control character survives onto the card: {out:?}"
        );
        assert!(out.contains(&format!(
            "{continuation}  Q15 projection mismatch: expected Marc Tremblay · got Marc[31m Tremblay[0m"
        )));
    }

    /// The class summary separates strict-graded from recorded-tier
    /// counts: a class spanning both tiers prints the split, an
    /// all-strict class keeps the bare total.
    #[test]
    fn class_summary_splits_strict_from_recorded_counts() {
        let mut card = perfect_card();
        card.ask.strict_correct = 1;
        let failure = |query_id: &str| classes::ClassifiedFailure {
            query_id: query_id.to_string(),
            class: classes::DATA_PRESENT_ANSWER_MISSED,
            detail: None,
        };
        let mut report_input = input(vec![card]);
        report_input.failure_classes = vec![
            failure("Q20"),
            failure("Q21"),
            failure("Q12"),
            classes::ClassifiedFailure {
                query_id: "Q06".to_string(),
                class: classes::PEOPLE_MEMORY_MISS,
                detail: None,
            },
        ];
        report_input.recorded_failure_ids = vec!["Q12".to_string()];
        let out = render(&report_input);
        let continuation = format!("{:<width$}", "", width = LABEL_WIDTH);
        assert!(out.contains(&format!(
            "{continuation}{}: 2 strict + 1 recorded",
            classes::DATA_PRESENT_ANSWER_MISSED
        )));
        assert!(out.contains(&format!("{continuation}{}: 1", classes::PEOPLE_MEMORY_MISS)));
        assert!(
            !out.contains(&format!("{} strict", classes::PEOPLE_MEMORY_MISS)),
            "an all-strict class keeps the bare count"
        );
    }

    /// A clean run carries no class block at all.
    #[test]
    fn no_failure_classes_no_summary_block() {
        let out = render(&input(vec![perfect_card()]));
        assert!(!out.contains("Failure classes:"));
        assert!(!out.contains(classes::PEOPLE_MEMORY_MISS.as_str()));
    }

    /// A card over a 29-question ask gold with the given strict-correct
    /// count, for the bar-line variants.
    fn card_with_ask(correct: usize, total: usize) -> Card {
        let mut card = perfect_card();
        card.ask.strict_total = total;
        card.ask.strict_correct = correct;
        card
    }

    /// The verdict line at the bar on a single run: PASS with the Wilson
    /// interval beside it in the [low%, high%] shape.
    #[test]
    fn ask_bar_line_passes_at_the_bar_on_a_single_run() {
        let out = render(&input(vec![card_with_ask(15, 29)]));
        assert!(out.contains(&row_str(
            "Ask bar:",
            "15/29 strict correct - PASS · single run · Wilson 95% CI [34.43%, 68.61%]"
        )));
    }

    /// Below the bar the verdict flips to FAIL; nothing else on the card
    /// moves.
    #[test]
    fn ask_bar_line_fails_below_the_bar_on_a_single_run() {
        let out = render(&input(vec![card_with_ask(5, 29)]));
        assert!(out.contains(&row_str(
            "Ask bar:",
            "5/29 strict correct - FAIL · single run · Wilson 95% CI [7.60%, 34.55%]"
        )));
    }

    /// Multi-repeat runs score the mean against the bar and name the
    /// repeat count; the fractional mean renders with the card's number
    /// style and the interval feeds on the mean proportion.
    #[test]
    fn ask_bar_line_uses_the_mean_over_repeats() {
        let out = render(&input(vec![card_with_ask(15, 29), card_with_ask(14, 29)]));
        assert!(out.contains(&row_str(
            "Ask bar:",
            "14.50/29 strict correct - FAIL · over 2 repeats · Wilson 95% CI [32.90%, 67.10%]"
        )));

        // A mean that clears the bar exactly passes.
        let out = render(&input(vec![card_with_ask(16, 29), card_with_ask(14, 29)]));
        assert!(out.contains(&row_str(
            "Ask bar:",
            "15/29 strict correct - PASS · over 2 repeats · Wilson 95% CI [34.43%, 68.61%]"
        )));
    }

    /// The verdict row follows the complete ask row (headline,
    /// diagnostics, class block) and precedes the typed-facts row.
    #[test]
    fn ask_bar_row_follows_the_ask_row_and_precedes_typed_facts() {
        let mut card = card_with_ask(15, 29);
        card.ask.value_diagnostics = vec![ValueDiagnostic {
            query_id: "Q41".to_string(),
            expected: "text 490".to_string(),
            observed: None,
        }];
        let out = render(&input(vec![card]));
        let headline = out.find("Ask Answers:").unwrap();
        let diagnostic = out.find("Q41 value mismatch").unwrap();
        let bar = out.find("Ask bar:").unwrap();
        let facts = out.find("Typed facts:").unwrap();
        assert!(headline < diagnostic && diagnostic < bar && bar < facts);
    }

    #[test]
    fn footer_lines_and_oracle_verdict() {
        let mut report_input = input(vec![perfect_card()]);
        report_input.baseline_note =
            "baselines: singletons AMI 0.12 · one-cluster ARI 0.00".to_string();
        let out = render(&report_input);
        assert!(out.contains(&format!(
            "Averages are plain means over scored items {EM_DASH} not size-weighted."
        )));
        assert!(out.contains(
            "Completeness: every recall above is measured against the full answer key for this corpus."
        ));
        assert!(out.contains(
            "[oracle self-test: PASS · baselines: singletons AMI 0.12 · one-cluster ARI 0.00]"
        ));
    }

    #[test]
    fn comparison_line_marks_strict_survivors() {
        let mut report_input = input(vec![perfect_card()]);
        report_input.comparison = Some((
            1000,
            vec![
                ComparisonView {
                    line: "Thread Grouping",
                    win_rate: 0.72,
                    delta_p05: 0.01,
                    delta_p95: 0.09,
                    strict_survivor: true,
                },
                ComparisonView {
                    line: "Entity Extraction",
                    win_rate: 0.58,
                    delta_p05: -0.02,
                    delta_p95: 0.03,
                    strict_survivor: false,
                },
            ],
        ));
        let out = render(&report_input);
        assert!(out.contains(&format!(
            "Version comparison (1000 paired re-draws, B {MINUS_SIGN} A):"
        )));
        assert!(out.contains(
            "Thread Grouping: B wins 0.72 of draws · Δ range [0.01, 0.09] · survives strict threshold"
        ));
        assert!(out.contains(
            "Entity Extraction: B wins 0.58 of draws · Δ range [-0.02, 0.03] · suggestive only"
        ));
    }
}
