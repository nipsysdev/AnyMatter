//! Relevance-verification battery (phase 2 of the pick-stress
//! harness). Phase 1 showed the model selects with high recall but
//! pads answers with irrelevant in-range rows at scale; the approved
//! fix under test here gives every picked row one fused call that
//! returns a STRICT relevance verdict plus ONE descriptive line, and
//! rows judged irrelevant drop. The prompt, JSON ladder parse, lenient
//! verdict coercion, digit fence, and fail-closed handling are pure
//! functions — this module seeds the production one-liner.
//!
//! Dev-machine entry points (from src-tauri/):
//! ```text
//! # smoke (1 selection + its one-liners)
//! PICK_STRESS_SIDECAR_CMD="./resources/swiftlm --host 127.0.0.1 \
//!   --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --lib pick_stress_relevance_smoke -- --ignored --nocapture
//! # full battery: 4 sparse phase-1 cells (per-section numbering)
//! # + 1 French-criterion cell, 3 repeats each; appends
//! # "## Relevance-verification battery" to PICK-STRESS.md, extends
//! # PICK-STRESS.json, pins failures as rel-* fixtures
//! PICK_STRESS_SIDECAR_CMD="..." \
//!   cargo test --lib pick_stress_relevance_run -- --ignored --nocapture
//! ```
//! The French cell reuses the s30-per-low rows and the pinned English
//! selection prompt; only the fused call carries the French criterion
//! and requests French lines, so language-following is measured on the
//! new surface alone. Pass bar per cell: precision-after ≥ 0.80 AND
//! recall-after ≥ 0.95.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{
    cell_seed, display_number, fixture_seq, generate_rows, p95, render_section, report_paths,
    safe_ratio, sections_of, selection_prompt, shutdown_managed, stress_agent, validate_reply,
    CellSpec, Density, Numbering, REPEATS, SECTION_SIZE, TOPIC,
};
use crate::mlx::complete::complete_with_messages;
use crate::mlx::json::{parse_model_json, LadderRung};

/// One short line plus a tiny JSON envelope — generous headroom for
/// fences, never enough to wander.
const ONELINER_MAX_TOKENS: u32 = 128;
const ONELINER_READ_TIMEOUT: Duration = Duration::from_secs(60);
const LANG_EN: &str = "English";
const LANG_FR: &str = "French";
/// Day 0 = 2025-06-01; the last allowed digest date is 2026-09-20
/// (battery days only, nothing wall-clock dependent).
const DIGEST_DAY_SPAN: u64 = 476;

// ---- digest ----

// The digest span (2025-06-01 .. 2026-09-20) never crosses a leap
// February, so the plain month lengths are exact.
fn days_in_month(month: u32) -> u32 {
    const MONTH_LENS: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    MONTH_LENS[(month - 1) as usize]
}

/// Calendar date for a day offset from 2025-06-01.
fn date_from_day_offset(offset: u64) -> (u32, u32, u32) {
    assert!(offset <= DIGEST_DAY_SPAN, "digest date out of span");
    let mut year = 2025;
    let mut month = 6;
    let mut day = 1 + offset as u32;
    while day > days_in_month(month) {
        day -= days_in_month(month);
        month += 1;
        if month > 12 {
            month = 1;
            year += 1;
        }
    }
    (year, month, day)
}

/// Compact JSON digest of one synthetic row: display name, address,
/// subject, date, message count. Date and count derive from the cell
/// seed and row index, so the same row always digests identically.
fn row_digest(index: usize, row: &super::Row, seed: u64) -> String {
    let mut rng = super::Rng::new(super::mix64(seed ^ super::mix64(index as u64 + 0xD1CE)));
    let day = rng.below(DIGEST_DAY_SPAN as usize + 1) as u64;
    let (y, m, d) = date_from_day_offset(day);
    let messages = 1 + rng.below(24);
    serde_json::json!({
        "display": row.display,
        "address": row.address,
        "subject": row.subject,
        "date": format!("{y:04}-{m:02}-{d:02}"),
        "messages": messages,
    })
    .to_string()
}

// ---- prompt (pure — seeds the production one-liner) ----

fn one_liner_system_prompt(lang: &str) -> String {
    format!(
        "You verify one email-sender row against a criterion.\n\
         \n\
         Judge relevance STRICTLY: the row is relevant ONLY if it clearly matches the criterion. When in doubt, judge it NOT relevant.\n\
         \n\
         If the row is relevant, \"line\" is ONE short sentence describing what the row is about. Describe only what the digest shows — no dates, no numbers, no addresses, no claims beyond the digest. Write the line in {lang}.\n\
         \n\
         If the row is not relevant, \"line\" is the empty string.\n\
         \n\
         Reply with ONLY this JSON object and nothing else:\n\
         {{\"relevant\": true|false, \"line\": \"...\"}}"
    )
}

fn one_liner_user_prompt(criterion: &str, digest: &str) -> String {
    format!("Criterion: {criterion}\n\nRow digest: {digest}")
}

fn one_liner_retry_prompt() -> &'static str {
    "That reply is not the required JSON object. Reply again with ONLY {\"relevant\": true|false, \"line\": \"...\"} — no other text."
}

fn criterion_en() -> String {
    format!("The subject mentions {TOPIC}")
}

fn criterion_fr() -> String {
    format!("Le sujet mentionne {TOPIC}")
}

// ---- verdict parsing (pure — strict → lenient → repaired ladder,
//      then lenient field coercion) ----

/// Parsed one-liner verdict. `rung` records which ladder rung won so
/// discipline slippage stays measurable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OneLinerVerdict {
    relevant: bool,
    line: String,
    rung: LadderRung,
}

/// The ladder handles the JSON envelope (fences, think spans,
/// repair); field-level leniency lives here because serde cannot
/// coerce "yes" into a bool at any rung.
fn coerce_bool(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Parse a one-liner reply. `None` when the ladder finds no JSON
/// object or "relevant" is absent/non-coercible. A missing, null, or
/// non-string "line" reads as the empty line.
fn parse_one_liner(raw: &str) -> Option<OneLinerVerdict> {
    let (value, rung) = parse_model_json::<serde_json::Value>(raw)?;
    let relevant = coerce_bool(value.get("relevant")?)?;
    let line = value
        .get("line")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Some(OneLinerVerdict {
        relevant,
        line,
        rung,
    })
}

// ---- digit fence + line language (pure) ----

fn line_has_digit(line: &str) -> bool {
    line.chars().any(|c| c.is_ascii_digit())
}

/// Outcome of the fence over a parsed verdict: the row's seat and the
/// line that survives (None when irrelevant, empty, or digit-bearing).
fn apply_digit_fence(verdict: &OneLinerVerdict) -> (bool, Option<String>) {
    if !verdict.relevant || verdict.line.is_empty() || line_has_digit(&verdict.line) {
        return (verdict.relevant, None);
    }
    (true, Some(verdict.line.clone()))
}

const FRENCH_TOKENS: [&str; 15] = [
    "le", "la", "les", "un", "une", "des", "de", "du", "et", "au", "aux", "en", "sur", "sujet",
    "quoi",
];

/// Cheap language probe for synthetic one-liners: any common French
/// accent or function word marks the line French.
fn looks_french(line: &str) -> bool {
    let lower = line.to_lowercase();
    const ACCENTS: [&str; 10] = ["é", "è", "ê", "à", "â", "ç", "ù", "û", "î", "ï"];
    if ACCENTS.iter().any(|a| lower.contains(a)) {
        return true;
    }
    lower
        .split(|c: char| c.is_whitespace() || c == '\'' || c.is_ascii_punctuation())
        .any(|token| FRENCH_TOKENS.contains(&token))
}

// ---- battery matrix ----

/// One phase-2 cell: a phase-1 cell spec (per-section numbering
/// only) plus the language and criterion the fused call uses.
struct RelCell {
    spec: CellSpec,
    lang: &'static str,
    criterion: String,
}

impl RelCell {
    fn label(&self) -> String {
        if self.lang == LANG_FR {
            format!("{}-fr", self.spec.label())
        } else {
            self.spec.label()
        }
    }
}

/// The sparse cells where phase-1 precision collapsed, per-section
/// numbering only, plus the French-criterion language pin on the
/// s30-per-low rows.
fn relevance_specs() -> Vec<RelCell> {
    let per = |size: usize, density: Density| CellSpec {
        size,
        scheme: Numbering::PerSection,
        density,
        reversed: false,
    };
    vec![
        RelCell {
            spec: per(30, Density::Low),
            lang: LANG_EN,
            criterion: criterion_en(),
        },
        RelCell {
            spec: per(100, Density::Low),
            lang: LANG_EN,
            criterion: criterion_en(),
        },
        RelCell {
            spec: per(300, Density::Low),
            lang: LANG_EN,
            criterion: criterion_en(),
        },
        RelCell {
            spec: per(300, Density::High),
            lang: LANG_EN,
            criterion: criterion_en(),
        },
        RelCell {
            spec: per(30, Density::Low),
            lang: LANG_FR,
            criterion: criterion_fr(),
        },
    ]
}

// ---- metrics ----

/// Why one true pick vanished between selection and the final answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DroppedRecord {
    where_: String,
    digest: String,
    outcome: &'static str,
    model_said: String,
    fixture: Option<String>,
}

#[derive(Default, Debug)]
struct RelCellMetrics {
    selection_calls: usize,
    selection_parse_ok: usize,
    selection_transport_failures: usize,
    picks_before: usize,
    targets: usize,
    hits_before: usize,
    oneliner_calls: usize,
    parsed_first: usize,
    parsed_after_retry: usize,
    retries: usize,
    fail_closed: usize,
    oneliner_transport_failures: usize,
    verdict_true: usize,
    verdict_false: usize,
    rung_strict: usize,
    rung_lenient: usize,
    rung_repaired: usize,
    fence_rejected: usize,
    relevant_empty_line: usize,
    kept: usize,
    kept_hits: usize,
    french_lines: usize,
    french_line_total: usize,
    selection_latencies_ms: Vec<u128>,
    oneliner_latencies_ms: Vec<u128>,
    dropped: Vec<DroppedRecord>,
}

impl RelCellMetrics {
    fn precision_before(&self) -> Option<f64> {
        safe_ratio(self.hits_before, self.picks_before)
    }

    fn precision_after(&self) -> Option<f64> {
        safe_ratio(self.kept_hits, self.kept)
    }

    fn recall_after(&self) -> Option<f64> {
        safe_ratio(self.kept_hits, self.targets)
    }

    /// The battery pass bar: precision-after ≥ 0.80 AND
    /// recall-after ≥ 0.95.
    fn passes(&self) -> bool {
        self.precision_after().is_some_and(|p| p >= 0.80)
            && self.recall_after().is_some_and(|r| r >= 0.95)
    }

    fn french_rate(&self) -> Option<f64> {
        safe_ratio(self.french_lines, self.french_line_total)
    }

    fn mean_oneliner_ms(&self) -> u128 {
        mean(&self.oneliner_latencies_ms)
    }

    fn p95_oneliner_ms(&self) -> u128 {
        p95(&self.oneliner_latencies_ms)
    }
}

fn mean(samples: &[u128]) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    samples.iter().sum::<u128>() / samples.len() as u128
}

// ---- rel fixtures ----

/// `rel-` fixtures extend the pick-fixtures filename convention:
/// `rel-<cell>-<kind>-p{0|1}-<seq:03>.txt` where kind is `drop`
/// (true pick judged irrelevant) or `unparsed` (final reply survived
/// no ladder rung), and p records whether the final attempt parses.
/// Content is the verbatim exchange:
///
/// ```text
/// criterion: <text>
/// digest: <compact json>
/// lang: <lang>
/// --- attempt 1 ---
/// <raw reply>
/// --- attempt 2 ---        (only when retried)
/// <raw reply>
/// ```
struct RelFixtureWriter {
    dir: PathBuf,
    next_seq: usize,
}

impl RelFixtureWriter {
    fn open(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let next_seq = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_name().to_string_lossy().starts_with("rel-"))
                    .filter_map(|e| fixture_seq(e.file_name().to_string_lossy().as_ref()))
                    .max()
                    .unwrap_or(0)
                    + 1
            })
            .unwrap_or(1);
        RelFixtureWriter { dir, next_seq }
    }

    fn save(
        &mut self,
        cell: &RelCell,
        kind: &str,
        parsed: bool,
        digest: &str,
        attempts: &[String],
    ) -> String {
        let mut body = format!(
            "criterion: {}\ndigest: {digest}\nlang: {}\n",
            cell.criterion, cell.lang
        );
        for (i, attempt) in attempts.iter().enumerate() {
            body.push_str(&format!("--- attempt {} ---\n{attempt}\n", i + 1));
        }
        let name = format!(
            "rel-{}-{kind}-p{}-{:03}.txt",
            cell.label(),
            parsed as u8,
            self.next_seq
        );
        let _ = std::fs::write(self.dir.join(&name), body);
        self.next_seq += 1;
        name
    }
}

/// Kind + parse expectation encoded in a `rel-` fixture filename.
fn rel_fixture_expectations(name: &str) -> Option<(&'static str, bool)> {
    let stem = name.strip_suffix(".txt")?;
    let mut parts: Vec<&str> = stem.split('-').collect();
    parts.pop()?; // seq
    let p = parts.pop()?.strip_prefix('p')?;
    let kind_part = *parts.last()?;
    let kind = match kind_part {
        "drop" => "drop",
        "unparsed" => "unparsed",
        _ => return None,
    };
    Some((kind, p == "1"))
}

/// The verbatim final attempt of a rel fixture (content after the
/// last `--- attempt N ---` line).
fn final_attempt(fixture: &str) -> Option<&str> {
    let marker = fixture.rfind("--- attempt")?;
    let after_marker = &fixture[marker..];
    let (_, last) = after_marker.split_once('\n')?;
    Some(last.trim_end_matches('\n'))
}

/// Replay one `rel-` fixture: the filename's parse expectation must
/// match what the pure parser computes over the pinned final reply,
/// and a parsed drop fixture must have judged the row irrelevant.
pub(super) fn replay_rel_fixture(name: &str, raw: &str) {
    let (kind, parsed) = rel_fixture_expectations(name)
        .unwrap_or_else(|| panic!("unparseable rel fixture name: {name}"));
    let last = final_attempt(raw).unwrap_or_else(|| panic!("{name}: no attempt block"));
    let verdict = parse_one_liner(last);
    match (parsed, verdict) {
        (false, None) => {}
        (true, Some(v)) => {
            assert!(!v.relevant, "{name}: {kind} fixture must parse irrelevant");
        }
        (false, Some(_)) => panic!("{name}: expected unparseable, parsed"),
        (true, None) => panic!("{name}: expected parsed, unparseable"),
    }
}

// ---- live one-liner runner (thin; everything above is pure) ----

/// Shorter read timeout than the selection agent: one-liner replies
/// are tiny, so a wedged call must not stall the battery for minutes.
fn oneliner_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(ONELINER_READ_TIMEOUT)
        .build()
}

struct OneLinerRun {
    /// Raw replies from each transport-successful attempt, verbatim.
    attempts: Vec<String>,
    verdict: Option<OneLinerVerdict>,
    parsed_first: bool,
    retried: bool,
    transport_failure: bool,
}

fn run_one_liner(
    agent: &ureq::Agent,
    base: &str,
    model: &str,
    system: &str,
    user: &str,
) -> OneLinerRun {
    let mut run = OneLinerRun {
        attempts: Vec::new(),
        verdict: None,
        parsed_first: false,
        retried: false,
        transport_failure: false,
    };
    let first = complete_with_messages(
        agent,
        base,
        model,
        &[("system", system), ("user", user)],
        ONELINER_MAX_TOKENS,
        0.0,
        false,
    );
    let first = match first {
        Ok(outcome) => outcome,
        Err(_) => {
            run.transport_failure = true;
            return run;
        }
    };
    run.attempts.push(first.content.clone());
    if let Some(verdict) = parse_one_liner(&first.content) {
        run.parsed_first = true;
        run.verdict = Some(verdict);
        return run;
    }
    run.retried = true;
    let retry = complete_with_messages(
        agent,
        base,
        model,
        &[
            ("system", system),
            ("user", user),
            ("assistant", first.content.as_str()),
            ("user", one_liner_retry_prompt()),
        ],
        ONELINER_MAX_TOKENS,
        0.0,
        false,
    );
    match retry {
        Ok(outcome) => {
            run.attempts.push(outcome.content.clone());
            run.verdict = parse_one_liner(&outcome.content);
        }
        Err(_) => run.transport_failure = true,
    }
    run
}

// ---- live cell runner ----

fn run_relevance_cell(
    base: &str,
    model: &str,
    agent: &ureq::Agent,
    oneliner: &ureq::Agent,
    cell: &RelCell,
    repeats: usize,
    fixtures: &mut RelFixtureWriter,
) -> RelCellMetrics {
    let mut m = RelCellMetrics::default();
    let system = one_liner_system_prompt(cell.lang);
    for repeat in 0..repeats {
        let seed = cell_seed(cell.spec.size, cell.spec.scheme, cell.spec.density, repeat);
        let list = generate_rows(cell.spec.size, cell.spec.density.targets(), seed);
        let sections = sections_of(&list.rows);
        for (section_index, section) in sections.iter().enumerate() {
            let offset = section_index * SECTION_SIZE;
            let min = display_number(cell.spec.scheme, offset, 0);
            let max = display_number(cell.spec.scheme, offset, section.len() - 1);
            let prompt = selection_prompt(
                TOPIC,
                min,
                max,
                &render_section(section, cell.spec.scheme, section_index),
            );
            m.selection_calls += 1;
            m.targets += list
                .targets
                .iter()
                .filter(|t| (offset..offset + section.len()).contains(t))
                .count();
            let started = Instant::now();
            let reply = complete_with_messages(
                agent,
                base,
                model,
                &[("user", prompt.as_str())],
                super::PICK_MAX_TOKENS,
                0.0,
                false,
            )
            .map(|outcome| outcome.content);
            m.selection_latencies_ms.push(started.elapsed().as_millis());
            let raw = match reply {
                Ok(content) => content,
                Err(_) => {
                    m.selection_transport_failures += 1;
                    continue;
                }
            };
            let validation = validate_reply(&raw, min, max);
            if validation.parsed_first_pass() {
                m.selection_parse_ok += 1;
            }
            for pick in &validation.picks {
                let pos = *pick as usize - 1; // per-section numbering
                let index = offset + pos;
                let row = &list.rows[index];
                let is_target = list.targets.contains(&index);
                m.picks_before += 1;
                if is_target {
                    m.hits_before += 1;
                }
                let digest = row_digest(index, row, seed);
                let user = one_liner_user_prompt(&cell.criterion, &digest);
                m.oneliner_calls += 1;
                let started = Instant::now();
                let run = run_one_liner(oneliner, base, model, &system, &user);
                m.oneliner_latencies_ms.push(started.elapsed().as_millis());
                if run.transport_failure {
                    m.oneliner_transport_failures += 1;
                }
                if run.retried {
                    m.retries += 1;
                }
                if run.parsed_first {
                    m.parsed_first += 1;
                } else if run.verdict.is_some() {
                    m.parsed_after_retry += 1;
                }
                match &run.verdict {
                    None => {
                        m.fail_closed += 1;
                        if !run.attempts.is_empty() {
                            let name =
                                fixtures.save(cell, "unparsed", false, &digest, &run.attempts);
                            if is_target {
                                m.dropped.push(DroppedRecord {
                                    where_: format!(
                                        "{} r{} s{} #{}",
                                        cell.label(),
                                        repeat + 1,
                                        section_index + 1,
                                        pick
                                    ),
                                    digest: digest.clone(),
                                    outcome: "fail-closed (unparseable after retry)",
                                    model_said: run.attempts.last().cloned().unwrap_or_default(),
                                    fixture: Some(name),
                                });
                            }
                        } else if is_target {
                            m.dropped.push(DroppedRecord {
                                where_: format!(
                                    "{} r{} s{} #{}",
                                    cell.label(),
                                    repeat + 1,
                                    section_index + 1,
                                    pick
                                ),
                                digest: digest.clone(),
                                outcome: "fail-closed (transport)",
                                model_said: String::new(),
                                fixture: None,
                            });
                        }
                    }
                    Some(verdict) => {
                        match verdict.rung {
                            LadderRung::Strict => m.rung_strict += 1,
                            LadderRung::Lenient => m.rung_lenient += 1,
                            LadderRung::Repaired => m.rung_repaired += 1,
                        }
                        if verdict.relevant {
                            m.verdict_true += 1;
                        } else {
                            m.verdict_false += 1;
                        }
                        let (kept, line) = apply_digit_fence(verdict);
                        if verdict.relevant && line_has_digit(&verdict.line) {
                            m.fence_rejected += 1;
                        }
                        if verdict.relevant && verdict.line.is_empty() {
                            m.relevant_empty_line += 1;
                        }
                        if kept {
                            m.kept += 1;
                            if is_target {
                                m.kept_hits += 1;
                            }
                            if let Some(line) = &line {
                                if cell.lang == LANG_FR {
                                    m.french_line_total += 1;
                                    if looks_french(line) {
                                        m.french_lines += 1;
                                    }
                                }
                            }
                        } else if is_target {
                            let name = fixtures.save(cell, "drop", true, &digest, &run.attempts);
                            m.dropped.push(DroppedRecord {
                                where_: format!(
                                    "{} r{} s{} #{}",
                                    cell.label(),
                                    repeat + 1,
                                    section_index + 1,
                                    pick
                                ),
                                digest: digest.clone(),
                                outcome: "verdict: not relevant",
                                model_said: run.attempts.last().cloned().unwrap_or_default(),
                                fixture: Some(name),
                            });
                        }
                    }
                }
            }
        }
    }
    m
}

// ---- report ----

fn cell_json(cell: &RelCell, m: &RelCellMetrics) -> serde_json::Value {
    serde_json::json!({
        "label": cell.label(),
        "lang": cell.lang,
        "selection": {
            "calls": m.selection_calls,
            "parse_ok": m.selection_parse_ok,
            "transport_failures": m.selection_transport_failures,
            "picks": m.picks_before,
            "targets": m.targets,
            "hits": m.hits_before,
            "precision_before": m.precision_before(),
            "latency_ms_mean": mean(&m.selection_latencies_ms),
            "latency_ms_p95": p95(&m.selection_latencies_ms),
        },
        "oneliner": {
            "calls": m.oneliner_calls,
            "parsed_first": m.parsed_first,
            "parsed_after_retry": m.parsed_after_retry,
            "retries": m.retries,
            "fail_closed": m.fail_closed,
            "transport_failures": m.oneliner_transport_failures,
            "verdict_true": m.verdict_true,
            "verdict_false": m.verdict_false,
            "rung_strict": m.rung_strict,
            "rung_lenient": m.rung_lenient,
            "rung_repaired": m.rung_repaired,
            "fence_rejected": m.fence_rejected,
            "relevant_empty_line": m.relevant_empty_line,
            "latency_ms_mean": m.mean_oneliner_ms(),
            "latency_ms_p95": m.p95_oneliner_ms(),
        },
        "after": {
            "kept": m.kept,
            "kept_hits": m.kept_hits,
            "precision_after": m.precision_after(),
            "recall_after": m.recall_after(),
        },
        "dropped_true_picks": m.dropped.iter().map(|d| serde_json::json!({
            "where": d.where_,
            "digest": d.digest,
            "outcome": d.outcome,
            "model_said": d.model_said,
            "fixture": d.fixture,
        })).collect::<Vec<_>>(),
        "fr_language": if cell.lang == LANG_FR {
            serde_json::json!({
                "french": m.french_lines,
                "total": m.french_line_total,
                "rate": m.french_rate(),
            })
        } else {
            serde_json::Value::Null
        },
        "pass": m.passes(),
    })
}

fn write_relevance_report(model: &str, results: &[(RelCell, RelCellMetrics)], repeats: usize) {
    let (md_path, json_path) = report_paths();
    let mut root: serde_json::Value = std::fs::read_to_string(&json_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    root["relevance_battery"] = serde_json::json!({
        "model": model,
        "repeats": repeats,
        "pass_bar": {"precision_after": 0.80, "recall_after": 0.95},
        "cells": results.iter().map(|(c, m)| cell_json(c, m)).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(&json_path, serde_json::to_string_pretty(&root).unwrap());

    let pct = |r: Option<f64>| r.map(|v| format!("{v:.2}")).unwrap_or("-".to_string());
    let mut md = std::fs::read_to_string(&md_path).unwrap_or_default();
    if let Some(cut) = md.find("## Relevance-verification battery") {
        md.truncate(cut);
    }
    md.push_str("## Relevance-verification battery\n\n");
    md.push_str(&format!(
        "Instrument: `src-tauri/src/ask/pick_stress/relevance.rs` — phase-2 live test\n\
         (`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_relevance_run -- --ignored\n\
         --nocapture` from `src-tauri/`). The sparse phase-1 cells (per-section numbering)\n\
         plus one French-criterion cell, {repeats} repeats each: the pinned selection call runs\n\
         per section, then EVERY picked row gets one fused verdict call — strict relevance\n\
         judgment plus one descriptive line (no dates, no numbers), temperature 0,\n\
         `enable_thinking:false`, one corrective retry, fail-closed, digit-fenced line.\n\
         Pass bar per cell: precision-after ≥ 0.80 AND recall-after ≥ 0.95.\n\n"
    ));
    md.push_str(&format!("Run: model `{model}`.\n\n"));
    md.push_str("| cell | lang | picks | kept | precision before | precision after | recall after | verdict |\n");
    md.push_str("|---|---|---|---|---|---|---|---|\n");
    for (cell, m) in results {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            cell.label(),
            if cell.lang == LANG_FR { "FR" } else { "EN" },
            m.picks_before,
            m.kept,
            pct(m.precision_before()),
            pct(m.precision_after()),
            pct(m.recall_after()),
            if m.passes() { "PASS" } else { "FAIL" },
        ));
    }
    md.push_str("\nOne-liner health per cell:\n\n");
    md.push_str("| cell | calls | parsed 1st | retry-recovered | fail-closed | transport | fence | empty line | rungs S/L/R | mean ms | p95 ms |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|---|---|\n");
    for (cell, m) in results {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {}/{}/{} | {} | {} |\n",
            cell.label(),
            m.oneliner_calls,
            m.parsed_first,
            m.parsed_after_retry,
            m.fail_closed,
            m.oneliner_transport_failures,
            m.fence_rejected,
            m.relevant_empty_line,
            m.rung_strict,
            m.rung_lenient,
            m.rung_repaired,
            m.mean_oneliner_ms(),
            m.p95_oneliner_ms(),
        ));
    }
    md.push_str("\n### Wrongly dropped true picks\n\n");
    let dropped: Vec<&DroppedRecord> = results.iter().flat_map(|(_, m)| m.dropped.iter()).collect();
    if dropped.is_empty() {
        md.push_str("None — every true pick survived the fused check.\n");
    } else {
        for d in dropped {
            md.push_str(&format!(
                "- `{}` — digest `{}` → {} — model said: `{}`{}\n",
                d.where_,
                d.digest,
                d.outcome,
                if d.model_said.is_empty() {
                    "(no reply)"
                } else {
                    d.model_said.trim()
                },
                d.fixture
                    .as_ref()
                    .map(|f| format!(" (fixture {f})"))
                    .unwrap_or_default(),
            ));
        }
    }
    let fr = results.iter().find(|(c, _)| c.lang == LANG_FR);
    if let Some((cell, m)) = fr {
        md.push_str(&format!(
            "\n### FR language pin ({})\n\nVerdict accuracy is the cell's precision/recall row above. Lines in French: {}/{} ({}) → {}.\n",
            cell.label(),
            m.french_lines,
            m.french_line_total,
            pct(m.french_rate()),
            if m.french_rate().is_some_and(|r| r >= 0.80) {
                "PASS"
            } else {
                "FAIL"
            },
        ));
    }
    let _ = std::fs::write(&md_path, md);
    println!(
        "pick-stress: relevance report appended to {} and {}",
        md_path.display(),
        json_path.display()
    );
}

fn print_rel_cell(label: &str, m: &RelCellMetrics) {
    let pct = |r: Option<f64>| r.map(|v| format!("{v:.2}")).unwrap_or("-".to_string());
    println!(
        "pick-stress-rel: {label} sel={} picks={} hits={} | 1-liners={} parsed1st={} retryrec={} failclosed={} transport={} fence={} | kept={} kept_hits={} p_before={} p_after={} r_after={} verdict={}",
        m.selection_calls,
        m.picks_before,
        m.hits_before,
        m.oneliner_calls,
        m.parsed_first,
        m.parsed_after_retry,
        m.fail_closed,
        m.oneliner_transport_failures,
        m.fence_rejected,
        m.kept,
        m.kept_hits,
        pct(m.precision_before()),
        pct(m.precision_after()),
        pct(m.recall_after()),
        if m.passes() { "PASS" } else { "FAIL" },
    );
}

// ---- entry tests (dev-machine only) ----

fn fixtures_dir() -> PathBuf {
    super::fixtures_dir()
}

#[test]
#[ignore = "dev-machine: live sidecar, one selection call + its one-liners"]
fn pick_stress_relevance_smoke() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        pick_stress_relevance_smoke_inner,
    ));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_relevance_smoke_inner() {
    let (base, model) = super::resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress-rel: smoke model={model}");
    let agent = stress_agent();
    let oneliner = oneliner_agent();
    let mut fixtures = RelFixtureWriter::open(fixtures_dir());
    let cell = RelCell {
        spec: CellSpec {
            size: 30,
            scheme: Numbering::PerSection,
            density: Density::Low,
            reversed: false,
        },
        lang: LANG_EN,
        criterion: criterion_en(),
    };
    let metrics = run_relevance_cell(&base, &model, &agent, &oneliner, &cell, 1, &mut fixtures);
    print_rel_cell(&cell.label(), &metrics);
    assert_eq!(metrics.selection_calls, 1, "smoke is one selection call");
    assert!(
        metrics.oneliner_calls >= metrics.hits_before,
        "every picked row gets a one-liner"
    );
}

#[test]
#[ignore = "dev-machine: live sidecar, full relevance battery (~190 calls), appends to PICK-STRESS.md/.json"]
fn pick_stress_relevance_run() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        pick_stress_relevance_run_inner,
    ));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_relevance_run_inner() {
    let (base, model) = super::resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress-rel: battery model={model} repeats={REPEATS} cells=5");
    let agent = stress_agent();
    let oneliner = oneliner_agent();
    let mut fixtures = RelFixtureWriter::open(fixtures_dir());
    let mut results = Vec::new();
    for cell in relevance_specs() {
        let metrics = run_relevance_cell(
            &base,
            &model,
            &agent,
            &oneliner,
            &cell,
            REPEATS,
            &mut fixtures,
        );
        print_rel_cell(&cell.label(), &metrics);
        results.push((cell, metrics));
    }
    write_relevance_report(&model, &results, REPEATS);
}

// ---- unit tests (no model) ----

#[cfg(test)]
mod tests {
    use super::*;

    // digest

    #[test]
    fn digest_dates_roll_correctly_across_the_span() {
        assert_eq!(date_from_day_offset(0), (2025, 6, 1));
        assert_eq!(date_from_day_offset(29), (2025, 6, 30));
        assert_eq!(date_from_day_offset(30), (2025, 7, 1));
        assert_eq!(date_from_day_offset(213), (2025, 12, 31));
        assert_eq!(date_from_day_offset(214), (2026, 1, 1));
        assert_eq!(date_from_day_offset(365), (2026, 6, 1));
        assert_eq!(date_from_day_offset(DIGEST_DAY_SPAN), (2026, 9, 20));
    }

    #[test]
    fn digest_is_deterministic_and_carries_all_fields() {
        let list = generate_rows(40, 3, 0xABC);
        let row = &list.rows[7];
        let a = row_digest(7, row, 0xABC);
        let b = row_digest(7, row, 0xABC);
        assert_eq!(a, b);
        let value: serde_json::Value = serde_json::from_str(&a).unwrap();
        assert_eq!(value["display"].as_str().unwrap(), row.display);
        assert_eq!(value["address"].as_str().unwrap(), row.address);
        assert_eq!(value["subject"].as_str().unwrap(), row.subject);
        let date = value["date"].as_str().unwrap();
        assert_eq!(date.len(), 10, "YYYY-MM-DD shape");
        assert!(date.starts_with("2025-") || date.starts_with("2026-"));
        let messages = value["messages"].as_u64().unwrap();
        assert!((1..=24).contains(&messages));
        let other = row_digest(8, &list.rows[8], 0xABC);
        assert_ne!(a, other, "digests differ per row");
    }

    // prompts

    #[test]
    fn system_prompt_states_strictness_line_rules_and_language() {
        let p = one_liner_system_prompt(LANG_EN);
        assert!(p.contains("STRICTLY"));
        assert!(p.contains("ONLY if it clearly matches"));
        assert!(p.contains("When in doubt, judge it NOT relevant"));
        assert!(p.contains("no dates, no numbers, no addresses"));
        assert!(p.contains("no claims beyond the digest"));
        assert!(p.contains("in English"));
        assert!(p.contains("{\"relevant\": true|false, \"line\": \"...\"}"));
        assert!(one_liner_system_prompt(LANG_FR).contains("in French"));
    }

    #[test]
    fn user_prompt_pairs_criterion_with_digest() {
        let p = one_liner_user_prompt(&criterion_en(), "{\"display\":\"A B\"}");
        assert!(p.contains("Criterion: The subject mentions loft"));
        assert!(p.contains("{\"display\":\"A B\"}"));
        assert!(one_liner_user_prompt(&criterion_fr(), "d").contains("Le sujet mentionne loft"));
    }

    #[test]
    fn retry_prompt_demands_only_the_json_object() {
        let p = one_liner_retry_prompt();
        assert!(p.contains("not the required JSON object"));
        assert!(p.contains("ONLY {\"relevant\": true|false, \"line\": \"...\"}"));
    }

    // verdict parsing

    #[test]
    fn parse_accepts_plain_bool_json_strict() {
        let v = parse_one_liner(r#"{"relevant": true, "line": "a loft note"}"#).unwrap();
        assert!(v.relevant);
        assert_eq!(v.line, "a loft note");
        assert_eq!(v.rung, LadderRung::Strict);
    }

    #[test]
    fn parse_coerces_yes_no_and_numeric_booleans() {
        for (raw, relevant) in [
            (r#"{"relevant": "yes", "line": ""}"#, true),
            (r#"{"relevant": "No", "line": ""}"#, false),
            (r#"{"relevant": 1, "line": ""}"#, true),
            (r#"{"relevant": 0, "line": ""}"#, false),
        ] {
            let v = parse_one_liner(raw).unwrap_or_else(|| panic!("no parse: {raw}"));
            assert_eq!(v.relevant, relevant, "{raw}");
        }
    }

    #[test]
    fn parse_survives_fences_think_spans_and_repair() {
        let fenced = "```json\n{\"relevant\": true, \"line\": \"x\"}\n```";
        assert_eq!(parse_one_liner(fenced).unwrap().rung, LadderRung::Lenient);
        let thought = "<think>hmm</think>{\"relevant\": false, \"line\": \"\"}";
        assert_eq!(parse_one_liner(thought).unwrap().rung, LadderRung::Lenient);
        let repaired = r#"{'relevant': true, 'line': 'x'}"#;
        assert_eq!(
            parse_one_liner(repaired).unwrap().rung,
            LadderRung::Repaired
        );
    }

    #[test]
    fn parse_missing_or_bad_relevant_is_none() {
        assert!(parse_one_liner(r#"{"line": "x"}"#).is_none());
        assert!(parse_one_liner(r#"{"relevant": "maybe", "line": "x"}"#).is_none());
        assert!(parse_one_liner("no json at all").is_none());
        assert!(parse_one_liner("").is_none());
    }

    #[test]
    fn parse_treats_missing_null_or_nonstring_line_as_empty() {
        assert_eq!(parse_one_liner(r#"{"relevant": true}"#).unwrap().line, "");
        assert_eq!(
            parse_one_liner(r#"{"relevant": true, "line": null}"#)
                .unwrap()
                .line,
            ""
        );
        assert_eq!(
            parse_one_liner(r#"{"relevant": true, "line": 3}"#)
                .unwrap()
                .line,
            ""
        );
        assert_eq!(
            parse_one_liner("{\"relevant\": true, \"line\": \"  \"}")
                .unwrap()
                .line,
            ""
        );
    }

    // digit fence

    #[test]
    fn fence_drops_only_digit_bearing_lines() {
        let mk = |relevant: bool, line: &str| OneLinerVerdict {
            relevant,
            line: line.to_string(),
            rung: LadderRung::Strict,
        };
        let (kept, line) = apply_digit_fence(&mk(true, "a note about a loft"));
        assert!(kept && line.is_some());
        for digit_line in ["3 lofts", "loft v2", "updated on 2026-01-05"] {
            let (kept, line) = apply_digit_fence(&mk(true, digit_line));
            assert!(kept, "row stays when the line is fenced");
            assert!(line.is_none(), "digit line must drop: {digit_line}");
        }
        let (kept, line) = apply_digit_fence(&mk(true, ""));
        assert!(kept && line.is_none(), "empty line is no line");
        let (kept, line) = apply_digit_fence(&mk(false, "has 3 digits"));
        assert!(!kept && line.is_none());
    }

    // language probe

    #[test]
    fn french_probe_flips_on_accents_and_function_words() {
        assert!(looks_french("Un échange au sujet d'un loft"));
        assert!(looks_french("reprise du loft"));
        assert!(looks_french("Résumé de la conversation"));
        assert!(!looks_french("a note about the loft thread"));
        assert!(!looks_french(""));
    }

    // matrix

    #[test]
    fn phase2_matrix_is_five_cells_per_section_only() {
        let specs = relevance_specs();
        assert_eq!(specs.len(), 5);
        for cell in &specs {
            assert_eq!(cell.spec.scheme, Numbering::PerSection);
            assert!(!cell.spec.reversed);
        }
        let selection_calls: usize = specs
            .iter()
            .map(|c| c.spec.size.div_ceil(SECTION_SIZE) * REPEATS)
            .sum();
        assert_eq!(selection_calls, 63);
        let fr = specs.last().unwrap();
        assert_eq!(fr.lang, LANG_FR);
        assert_eq!(fr.label(), "s30-per-low-fr");
        assert_eq!(fr.spec.size, 30);
    }

    // metrics math

    #[test]
    fn pass_bar_bounds_are_inclusive_and_precise() {
        let m = RelCellMetrics {
            picks_before: 10,
            hits_before: 3,
            targets: 20,
            kept: 4,
            kept_hits: 4,
            ..RelCellMetrics::default()
        };
        assert_eq!(m.precision_before(), Some(0.3));
        assert_eq!(m.precision_after(), Some(1.0));
        assert!(!m.passes(), "recall 0.2 fails");

        let m = RelCellMetrics {
            targets: 21,
            kept: 25,
            kept_hits: 20,
            picks_before: 25,
            hits_before: 20,
            ..RelCellMetrics::default()
        };
        assert_eq!(m.precision_after(), Some(0.80));
        assert!((m.recall_after().unwrap() - 20.0 / 21.0).abs() < 1e-12);
        assert!(m.passes(), "0.80 precision and ~0.952 recall passes");

        let m = RelCellMetrics {
            targets: 9,
            kept: 9,
            kept_hits: 8,
            picks_before: 9,
            hits_before: 9,
            ..RelCellMetrics::default()
        };
        assert!(!m.passes(), "recall 8/9 = 0.889 fails the 0.95 bar");

        assert_eq!(RelCellMetrics::default().precision_after(), None);
        assert!(!RelCellMetrics::default().passes(), "no picks cannot pass");
    }

    // rel fixtures

    #[test]
    fn rel_fixture_name_round_trip() {
        assert_eq!(
            rel_fixture_expectations("rel-s30-per-low-drop-p1-004.txt"),
            Some(("drop", true))
        );
        assert_eq!(
            rel_fixture_expectations("rel-s300-per-high-unparsed-p0-012.txt"),
            Some(("unparsed", false))
        );
        assert_eq!(
            rel_fixture_expectations("seed-s30-per-inv0-dup0-fmt1-min1-max30-001.txt"),
            None
        );
        assert_eq!(rel_fixture_expectations("rel-x-weird-p7-001.txt"), None);
    }

    #[test]
    fn final_attempt_extracts_the_last_verbatim_block() {
        let body = "criterion: c\ndigest: d\nlang: English\n\
                    --- attempt 1 ---\nnot json\n\
                    --- attempt 2 ---\n{\"relevant\": false, \"line\": \"\"}\n";
        assert_eq!(
            final_attempt(body),
            Some("{\"relevant\": false, \"line\": \"\"}")
        );
        assert_eq!(final_attempt("no blocks"), None);
    }

    #[test]
    fn rel_fixture_writer_and_replay_agree() {
        let dir =
            std::env::temp_dir().join(format!("anymatter-rel-fixture-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cell = RelCell {
            spec: CellSpec {
                size: 30,
                scheme: Numbering::PerSection,
                density: Density::Low,
                reversed: false,
            },
            lang: LANG_EN,
            criterion: criterion_en(),
        };
        let mut writer = RelFixtureWriter::open(dir.clone());
        let name = writer.save(
            &cell,
            "drop",
            true,
            "d",
            &[
                "junk".to_string(),
                "{\"relevant\": false, \"line\": \"\"}".to_string(),
            ],
        );
        assert_eq!(name, "rel-s30-per-low-drop-p1-001.txt");
        let raw = std::fs::read_to_string(dir.join(&name)).unwrap();
        assert!(raw.contains("criterion: The subject mentions loft"));
        replay_rel_fixture(&name, &raw);
        let unparsed = writer.save(
            &cell,
            "unparsed",
            false,
            "d",
            &["total garbage".to_string()],
        );
        assert_eq!(unparsed, "rel-s30-per-low-unparsed-p0-002.txt");
        let raw = std::fs::read_to_string(dir.join(&unparsed)).unwrap();
        replay_rel_fixture(&unparsed, &raw);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_rejects_mismatched_expectations() {
        let raw = "criterion: c\ndigest: d\nlang: English\n--- attempt 1 ---\ngarbage\n";
        let name = "rel-s30-per-low-drop-p1-001.txt";
        let result = std::panic::catch_unwind(|| replay_rel_fixture(name, raw));
        assert!(
            result.is_err(),
            "p1 fixture with unparseable reply must fail"
        );
    }
}
