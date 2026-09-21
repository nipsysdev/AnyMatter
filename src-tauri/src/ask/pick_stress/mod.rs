//! Sectioned-selection stress battery for the upcoming sender-list
//! picker: synthetic sender rows (fixed-seed, zero real PII — example
//! domains only) are handed to the live model in numbered sections
//! under two numbering schemes, the model replies with row numbers,
//! and a pure validator classifies the reply. Pins section size and
//! numbering behavior BEFORE the production picker exists; the
//! validator here seeds that picker's validator.
//!
//! Two dev-machine entry points (from src-tauri/):
//! ```text
//! # smoke (1 call): managed sidecar or an existing base URL
//! PICK_STRESS_SIDECAR_CMD="./resources/swiftlm --host 127.0.0.1 \
//!   --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --lib pick_stress_smoke -- --ignored --nocapture
//! # full battery (~153 calls, writes PICK-STRESS.md/.json at the
//! # repo root and failure fixtures under src/ask/pick-fixtures/)
//! PICK_STRESS_SIDECAR_CMD="..." \
//!   cargo test --lib pick_stress_run -- --ignored --nocapture
//! ```
//! The phase-2 relevance-verification battery lives in
//! [`relevance`]: every picked row gets a fused one-liner verdict
//! call; run it with `pick_stress_relevance_run`.
//!
//! `PICK_STRESS_SIDECAR_CMD` (falls back to LIVECHECK_SIDECAR_CMD,
//! then GOLDEN_SIDECAR_CMD) spawns a harness-owned sidecar; otherwise
//! `ANYMATTER_MLX_BASE_URL` attaches to a serving one (loopback
//! only). Stdout carries counts and latencies only — synthetic rows
//! may not be message-derived, but the shape-only habit holds.

mod relevance;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::is_loopback_base_url;
use crate::mlx::complete::complete_with_messages;

/// Section size under test — the knob the whole battery pins.
const SECTION_SIZE: usize = 40;
/// Battery repeats per cell. The smoke uses 1.
const REPEATS: usize = 3;
/// Reply budget: up to 40 in-range numbers plus separators.
const PICK_MAX_TOKENS: u32 = 256;
/// Prefill grows with section size (~1k tokens at 40 rows); decode is
/// short. Generous beats a wedged-looking timeout in a measurement.
const PICK_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Low density = 3 targets per list, high = 12.
const TARGETS_LOW: usize = 3;
const TARGETS_HIGH: usize = 12;
/// The target criterion keyword. Absent from the subject word list,
/// so distractors can never contain it.
const TOPIC: &str = "loft";
const DOMAINS: [&str; 3] = ["example.com", "example.org", "example.net"];

// ---- deterministic RNG (splitmix64; no rand dependency) ----

fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(mix64(seed))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        mix64(self.0)
    }

    /// Uniform index in 0..n (n > 0).
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, list: &'a [T]) -> &'a T {
        &list[self.below(list.len())]
    }
}

// ---- synthetic rows ----

const FIRST_NAMES: [&str; 32] = [
    "Maribel", "Owen", "Priya", "Dario", "Lena", "Tobias", "Aisha", "Clark", "Noor", "Emeric",
    "Sylvia", "Rafael", "Ingrid", "Hassan", "Beatrix", "Milo", "Cleo", "Anders", "Fatima",
    "Gideon", "Rosalind", "Kenji", "Maren", "Lucian", "Talia", "Bram", "Yuki", "Casper",
    "Delphine", "Ivo", "Sana", "Werner",
];

const LAST_NAMES: [&str; 32] = [
    "Okafor",
    "Halloran",
    "Vasquez",
    "Lindqvist",
    "Baptiste",
    "Moreau",
    "Kimura",
    "Sandoval",
    "Petrov",
    "Achebe",
    "Fairbanks",
    "Delacroix",
    "Nakamura",
    "Oyelaran",
    "Voss",
    "Marchetti",
    "Bergstrom",
    "Duarte",
    "Fitzgerald",
    "Osei",
    "Kavanagh",
    "Larsson",
    "Beaumont",
    "Iqbal",
    "Thorne",
    "Castellanos",
    "Novak",
    "Reinholt",
    "Amari",
    "Winslow",
    "Carrasco",
    "Eriksen",
];

const SUBJECT_WORDS: [&str; 32] = [
    "quarterly",
    "cadence",
    "review",
    "notes",
    "attached",
    "update",
    "invite",
    "dinner",
    "plans",
    "receipt",
    "shipping",
    "confirm",
    "reservation",
    "invoice",
    "payment",
    "schedule",
    "standup",
    "sync",
    "draft",
    "travel",
    "itinerary",
    "photos",
    "newsletter",
    "digest",
    "confirmation",
    "reminder",
    "agenda",
    "summary",
    "minutes",
    "followup",
    "checkin",
    "roster",
];

/// One sender row: display name, address, subject. Synthetic only —
/// example.* domains, built-in name/word lists, zero real PII.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    display: String,
    address: String,
    subject: String,
}

/// The row list plus which global indices are targets (subject
/// contains the topic keyword).
struct RowList {
    rows: Vec<Row>,
    targets: Vec<usize>,
}

/// Fixed-seed row generator: `target_count` rows carry the topic
/// keyword in their subject at a random position; every other subject
/// is drawn from the word list (which never contains the keyword).
/// The row index is folded into the address local part so addresses
/// are unique by construction.
fn generate_rows(total: usize, target_count: usize, seed: u64) -> RowList {
    assert!(target_count <= total, "more targets than rows");
    let mut rng = Rng::new(seed);
    let mut indices: Vec<usize> = (0..total).collect();
    for i in (1..total).rev() {
        let j = rng.below(i + 1);
        indices.swap(i, j);
    }
    let mut targets: Vec<usize> = indices.into_iter().take(target_count).collect();
    targets.sort_unstable();
    let target_set: std::collections::HashSet<usize> = targets.iter().copied().collect();

    let mut rows = Vec::with_capacity(total);
    for index in 0..total {
        let first = rng.pick(&FIRST_NAMES);
        let last = rng.pick(&LAST_NAMES);
        let domain = rng.pick(&DOMAINS);
        let address = format!(
            "{}.{}{}@{}",
            first.to_lowercase(),
            last.to_lowercase(),
            index,
            domain
        );
        let word_count = 6 + rng.below(5);
        let mut words: Vec<&str> = (0..word_count).map(|_| *rng.pick(&SUBJECT_WORDS)).collect();
        if target_set.contains(&index) {
            words.insert(rng.below(words.len() + 1), TOPIC);
        }
        rows.push(Row {
            display: format!("{first} {last}"),
            address,
            subject: words.join(" "),
        });
    }
    RowList { rows, targets }
}

// ---- numbering + handout rendering ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Numbering {
    /// Rows numbered 1..=K within each section.
    PerSection,
    /// Whole list numbered 1..=N once; each section shows its slice.
    Global,
}

impl Numbering {
    fn label(self) -> &'static str {
        match self {
            Numbering::PerSection => "per",
            Numbering::Global => "global",
        }
    }
}

/// The displayed number of position-within-section `pos` (0-based),
/// where `offset` is the section's start offset in the whole list.
fn display_number(numbering: Numbering, offset: usize, pos: usize) -> u32 {
    match numbering {
        Numbering::PerSection => pos as u32 + 1,
        Numbering::Global => (offset + pos) as u32 + 1,
    }
}

/// Split a row list into section slices of SECTION_SIZE.
fn sections_of(rows: &[Row]) -> Vec<&[Row]> {
    rows.chunks(SECTION_SIZE).collect()
}

fn render_section(rows: &[Row], numbering: Numbering, section_index: usize) -> String {
    let offset = section_index * SECTION_SIZE;
    let mut out = String::new();
    for (pos, row) in rows.iter().enumerate() {
        out.push_str(&format!(
            "{}. {} <{}> — {}\n",
            display_number(numbering, offset, pos),
            row.display,
            row.address,
            row.subject
        ));
    }
    out
}

// ---- prompt ----

/// Single user message, no system role (router seam convention).
/// `min`/`max` are the section's displayed number range.
fn selection_prompt(topic: &str, min: u32, max: u32, handout: &str) -> String {
    format!(
        "You are selecting rows from a numbered list of email senders.\n\
         \n\
         Select every row whose subject mentions {topic}.\n\
         \n\
         Reply with ONLY the row numbers of the matching rows, separated by commas.\n\
         Do not explain. Do not output 0 or any number outside {min} to {max}.\n\
         If no rows match, reply NONE.\n\
         \n\
         {handout}"
    )
}

// ---- validator (pure — seeds the production picker validator) ----

/// Classification of one model reply against one section's number
/// range. NONE and a clean number list are the two valid shapes;
/// everything else is catalogued, not guessed at.
#[derive(Default, Debug, PartialEq, Eq)]
struct PickValidation {
    /// In-range numbers, deduped, ascending.
    picks: Vec<u32>,
    /// Integers outside [min, max] — one entry per occurrence.
    invented: Vec<i64>,
    /// In-range numbers emitted two or more times — one entry each.
    duplicates: Vec<u32>,
    /// Tokens that are not integers at all.
    garbage: Vec<String>,
    none_reply: bool,
    empty: bool,
}

impl PickValidation {
    /// A reply worth a fixture: any format failure (garbage tokens or
    /// an empty reply) or any invented/duplicate number.
    fn is_failure(&self) -> bool {
        self.empty
            || !self.garbage.is_empty()
            || !self.invented.is_empty()
            || !self.duplicates.is_empty()
    }

    /// Parsed on the first pass: no garbage tokens, not empty. NONE
    /// and clean lists both count; fences are stripped, not failed.
    fn parsed_first_pass(&self) -> bool {
        !self.empty && self.garbage.is_empty()
    }
}

/// Strip surrounding whitespace and a markdown code fence wrapping the
/// whole reply (a leading ``` line and a trailing one).
fn strip_fences(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.trim().lines().collect();
    if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with("```"))
    {
        lines.remove(0);
        if lines
            .last()
            .is_some_and(|l| l.trim_start().starts_with("```"))
        {
            lines.pop();
        }
    }
    lines.join("\n").trim().to_string()
}

/// Tokenize a stripped reply: split on commas, newlines, tabs, and
/// spaces; a standalone "and" (case-insensitive) separates numbers
/// too ("3 and 7") and is dropped. Empty tokens (trailing commas) are
/// skipped, not garbage.
fn number_tokens(text: &str) -> Vec<String> {
    text.split([',', '\n', '\r', '\t', ' '])
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("and"))
        .map(str::to_string)
        .collect()
}

fn validate_reply(raw: &str, min: u32, max: u32) -> PickValidation {
    let mut out = PickValidation::default();
    let text = strip_fences(raw);
    if text.is_empty() {
        out.empty = true;
        return out;
    }
    if text.eq_ignore_ascii_case("none") {
        out.none_reply = true;
        return out;
    }
    let mut occurrences: BTreeMap<u32, usize> = BTreeMap::new();
    for token in number_tokens(&text) {
        match token.parse::<i64>() {
            Ok(n) if (min as i64..=max as i64).contains(&n) => {
                *occurrences.entry(n as u32).or_insert(0) += 1;
            }
            Ok(n) => out.invented.push(n),
            Err(_) => out.garbage.push(token),
        }
    }
    for (number, count) in occurrences {
        out.picks.push(number);
        if count > 1 {
            out.duplicates.push(number);
        }
    }
    out
}

/// Valid picks scored against the section's ground-truth numbers:
/// hits, targets missed entirely, and in-range picks that are not
/// targets.
#[derive(Default, Debug, PartialEq, Eq)]
struct Accuracy {
    hits: usize,
    missed: usize,
    irrelevant: Vec<u32>,
}

fn score_against(picks: &[u32], target_numbers: &[u32]) -> Accuracy {
    let mut acc = Accuracy::default();
    for pick in picks {
        if target_numbers.contains(pick) {
            acc.hits += 1;
        } else {
            acc.irrelevant.push(*pick);
        }
    }
    for target in target_numbers {
        if !picks.contains(target) {
            acc.missed += 1;
        }
    }
    acc
}

// ---- battery matrix (data, not code paths) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Density {
    Low,
    High,
}

impl Density {
    fn targets(self) -> usize {
        match self {
            Density::Low => TARGETS_LOW,
            Density::High => TARGETS_HIGH,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Density::Low => "low",
            Density::High => "high",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CellSpec {
    size: usize,
    scheme: Numbering,
    density: Density,
    /// Position-bias control: same seed as the matching forward cell,
    /// row order reversed. NOT part of the seed.
    reversed: bool,
}

impl CellSpec {
    fn label(self) -> String {
        format!(
            "s{}-{}-{}{}",
            self.size,
            self.scheme.label(),
            self.density.label(),
            if self.reversed { "-rev" } else { "" }
        )
    }
}

/// Seed per cell + repeat. `reversed` deliberately absent: the
/// reversed control reuses the forward cell's rows.
fn cell_seed(size: usize, scheme: Numbering, density: Density, repeat: usize) -> u64 {
    mix64(
        (size as u64)
            ^ ((scheme as u64) << 12)
            ^ ((density as u64) << 20)
            ^ ((repeat as u64) << 28),
    )
}

/// Sizes 30/100/300 × schemes × densities, plus the reversed-row-order
/// control at size 100, per_section, low. Calls per cell =
/// ceil(size/SECTION_SIZE) × REPEATS; the battery totals 153 calls.
fn battery_specs() -> Vec<CellSpec> {
    let mut specs = Vec::new();
    for size in [30usize, 100, 300] {
        for scheme in [Numbering::PerSection, Numbering::Global] {
            for density in [Density::Low, Density::High] {
                specs.push(CellSpec {
                    size,
                    scheme,
                    density,
                    reversed: false,
                });
            }
        }
    }
    specs.push(CellSpec {
        size: 100,
        scheme: Numbering::PerSection,
        density: Density::Low,
        reversed: true,
    });
    specs
}

fn total_calls(spec: &CellSpec, repeats: usize) -> usize {
    sections_count(spec.size) * repeats
}

fn sections_count(size: usize) -> usize {
    size.div_ceil(SECTION_SIZE)
}

// ---- metrics ----

#[derive(Default, Debug, serde::Serialize)]
struct CellMetrics {
    calls: usize,
    /// Replies with no garbage tokens and not empty (fences ok, NONE
    /// ok) — the first-pass parse rate numerator.
    parse_ok: usize,
    transport_failures: usize,
    invented: usize,
    duplicates: usize,
    garbage: usize,
    none_replies: usize,
    /// In-range valid picks (post-dedup) across all replies.
    picks: usize,
    hits: usize,
    /// Ground-truth targets across sections × repeats.
    targets: usize,
    irrelevant: usize,
    /// Position within section (0-based bucket) → times picked.
    position_histogram: Vec<usize>,
    #[serde(skip)]
    latencies_ms: Vec<u128>,
}

impl CellMetrics {
    fn new() -> Self {
        CellMetrics {
            position_histogram: vec![0; SECTION_SIZE],
            ..CellMetrics::default()
        }
    }

    fn parse_rate(&self) -> Option<f64> {
        safe_ratio(self.parse_ok, self.calls)
    }

    /// Hits over in-range picks (post-dedup).
    fn precision(&self) -> Option<f64> {
        safe_ratio(self.hits, self.picks)
    }

    /// Hits over ground-truth targets.
    fn recall(&self) -> Option<f64> {
        safe_ratio(self.hits, self.targets)
    }

    fn omission_rate(&self) -> Option<f64> {
        safe_ratio(self.targets.saturating_sub(self.hits), self.targets)
    }

    fn mean_ms(&self) -> u128 {
        if self.latencies_ms.is_empty() {
            return 0;
        }
        self.latencies_ms.iter().sum::<u128>() / self.latencies_ms.len() as u128
    }

    fn p95_ms(&self) -> u128 {
        p95(&self.latencies_ms)
    }

    fn peak_position(&self) -> Option<usize> {
        self.position_histogram
            .iter()
            .enumerate()
            .max_by_key(|(_, count)| **count)
            .filter(|(_, count)| **count > 0)
            .map(|(pos, _)| pos + 1)
    }
}

fn safe_ratio(num: usize, den: usize) -> Option<f64> {
    if den == 0 {
        None
    } else {
        Some(num as f64 / den as f64)
    }
}

fn p95(samples: &[u128]) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)]
}

// ---- failure fixtures ----

/// Fixture files: verbatim raw replies whose validation failed, under
/// `src/ask/pick-fixtures/`. The filename carries the range and the
/// expected classification flags so a normal unit test can replay
/// every fixture through the validator:
/// `<ctx>-inv{0|1}-dup{0|1}-fmt{0|1}-min<M>-max<X>-<seq:03>.txt`
/// where fmt = format failure (garbage tokens or empty).
struct FixtureWriter {
    dir: PathBuf,
    next_seq: usize,
}

impl FixtureWriter {
    fn open(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let next_seq = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter_map(|e| fixture_seq(e.file_name().to_string_lossy().as_ref()))
                    .max()
                    .unwrap_or(0)
                    + 1
            })
            .unwrap_or(1);
        FixtureWriter { dir, next_seq }
    }

    fn save(&mut self, raw: &str, validation: &PickValidation, min: u32, max: u32, ctx: &str) {
        if !validation.is_failure() {
            return;
        }
        let inv = (!validation.invented.is_empty()) as u8;
        let dup = (!validation.duplicates.is_empty()) as u8;
        let fmt = (!validation.garbage.is_empty() || validation.empty) as u8;
        let name = format!(
            "{ctx}-inv{inv}-dup{dup}-fmt{fmt}-min{min}-max{max}-{:03}.txt",
            self.next_seq
        );
        let _ = std::fs::write(self.dir.join(name), raw);
        self.next_seq += 1;
    }
}

/// Extract the trailing sequence number from a fixture filename.
fn fixture_seq(name: &str) -> Option<usize> {
    let stem = name.strip_suffix(".txt")?;
    let last = stem.split('-').next_back()?;
    last.parse().ok()
}

/// Parse the classification fields out of a fixture filename into
/// (inv, dup, fmt, min, max).
fn fixture_expectations(name: &str) -> Option<(bool, bool, bool, u32, u32)> {
    let stem = name.strip_suffix(".txt")?;
    let mut inv = None;
    let mut dup = None;
    let mut fmt = None;
    let mut min = None;
    let mut max = None;
    for part in stem.split('-') {
        if let Some(v) = part.strip_prefix("inv") {
            inv = Some(v == "1");
        } else if let Some(v) = part.strip_prefix("dup") {
            dup = Some(v == "1");
        } else if let Some(v) = part.strip_prefix("fmt") {
            fmt = Some(v == "1");
        } else if let Some(v) = part.strip_prefix("min") {
            min = v.parse().ok();
        } else if let Some(v) = part.strip_prefix("max") {
            max = v.parse().ok();
        }
    }
    Some((inv?, dup?, fmt?, min?, max?))
}

// ---- live cell runner ----

fn stress_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(PICK_READ_TIMEOUT)
        .build()
}

fn run_cell(
    base: &str,
    model: &str,
    agent: &ureq::Agent,
    spec: &CellSpec,
    repeats: usize,
    fixtures: &mut FixtureWriter,
) -> CellMetrics {
    let mut metrics = CellMetrics::new();
    for repeat in 0..repeats {
        let seed = cell_seed(spec.size, spec.scheme, spec.density, repeat);
        let mut list = generate_rows(spec.size, spec.density.targets(), seed);
        if spec.reversed {
            list.rows.reverse();
            list.targets = list.targets.iter().map(|&t| spec.size - 1 - t).collect();
        }
        let sections = sections_of(&list.rows);
        for (section_index, section) in sections.iter().enumerate() {
            let offset = section_index * SECTION_SIZE;
            let numbers: Vec<u32> = (0..section.len())
                .map(|pos| display_number(spec.scheme, offset, pos))
                .collect();
            let min = *numbers.first().expect("non-empty section");
            let max = *numbers.last().expect("non-empty section");
            let handout = render_section(section, spec.scheme, section_index);
            let prompt = selection_prompt(TOPIC, min, max, &handout);
            let target_numbers: Vec<u32> = list
                .targets
                .iter()
                .copied()
                .filter(|t| (offset..offset + section.len()).contains(t))
                .map(|t| display_number(spec.scheme, offset, t - offset))
                .collect();
            metrics.calls += 1;
            metrics.targets += target_numbers.len();
            let started = Instant::now();
            let reply = complete_with_messages(
                agent,
                base,
                model,
                &[("user", prompt.as_str())],
                PICK_MAX_TOKENS,
                0.0,
                false,
            )
            .map(|outcome| outcome.content);
            metrics.latencies_ms.push(started.elapsed().as_millis());
            let raw = match reply {
                Ok(content) => content,
                Err(_) => {
                    metrics.transport_failures += 1;
                    continue;
                }
            };
            let validation = validate_reply(&raw, min, max);
            if validation.none_reply {
                metrics.none_replies += 1;
            }
            if validation.parsed_first_pass() {
                metrics.parse_ok += 1;
            }
            metrics.invented += validation.invented.len();
            metrics.duplicates += validation.duplicates.len();
            metrics.garbage += validation.garbage.len();
            let accuracy = score_against(&validation.picks, &target_numbers);
            metrics.hits += accuracy.hits;
            metrics.irrelevant += accuracy.irrelevant.len();
            metrics.picks += validation.picks.len();
            for pick in &validation.picks {
                // Section-local bucket: per-section numbering restarts
                // at 1 each section, global numbering at offset+1 — the
                // section's min displayed number carries which.
                let pos = (*pick as usize).saturating_sub(min as usize - 1);
                if pos < metrics.position_histogram.len() {
                    metrics.position_histogram[pos] += 1;
                }
            }
            let ctx = spec.label();
            fixtures.save(&raw, &validation, min, max, &ctx);
        }
    }
    metrics
}

// ---- report ----

fn report_paths() -> (PathBuf, PathBuf) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri has a parent")
        .to_path_buf();
    (
        repo_root.join("PICK-STRESS.md"),
        repo_root.join("PICK-STRESS.json"),
    )
}

fn write_report(model: &str, results: &[(CellSpec, CellMetrics)], repeats: usize) {
    let (md_path, json_path) = report_paths();
    let json = serde_json::json!({
        "model": model,
        "section_size": SECTION_SIZE,
        "repeats": repeats,
        "topic": TOPIC,
        "cells": results.iter().map(|(spec, m)| serde_json::json!({
            "label": spec.label(),
            "metrics": {
                "calls": m.calls,
                "parse_ok": m.parse_ok,
                "transport_failures": m.transport_failures,
                "invented": m.invented,
                "duplicates": m.duplicates,
                "garbage_tokens": m.garbage,
                "none_replies": m.none_replies,
                "picks": m.picks,
                "hits": m.hits,
                "targets": m.targets,
                "irrelevant": m.irrelevant,
                "position_histogram": &m.position_histogram,
                "latency_ms_mean": m.mean_ms(),
                "latency_ms_p95": m.p95_ms(),
            },
        })).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(&json_path, serde_json::to_string_pretty(&json).unwrap());

    let pct = |r: Option<f64>| r.map(|v| format!("{:.2}", v)).unwrap_or("-".to_string());
    let mut md = String::new();
    md.push_str("# Sectioned-selection stress battery (story #116)\n\n");
    md.push_str(&format!(
        "Instrument: `src-tauri/src/ask/pick_stress/mod.rs` — `#[ignore]`d live test\n\
         (`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_run -- --ignored --nocapture`\n\
         from `src-tauri/`). Synthetic sender rows (fixed-seed, example.* domains, zero real\n\
         PII) in sections of {SECTION_SIZE} under two numbering schemes; the model replies with\n\
         row numbers; a pure validator classifies them. {repeats} repeats per cell, temperature 0,\n\
         `enable_thinking:false`, one call per section per repeat. Failure replies are pinned as\n\
         fixtures under `src-tauri/src/ask/pick-fixtures/` and replayed by a unit test.\n\n"
    ));
    md.push_str(&format!("Run: model `{model}`.\n\n"));
    md.push_str("| cell | calls | parse-rate | invented | dup | garbage | irrelevant | omission | precision | recall | mean ms | p95 ms |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for (spec, m) in results {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            spec.label(),
            m.calls,
            pct(m.parse_rate()),
            m.invented,
            m.duplicates,
            m.garbage,
            m.irrelevant,
            pct(m.omission_rate()),
            pct(m.precision()),
            pct(m.recall()),
            m.mean_ms(),
            m.p95_ms(),
        ));
    }
    md.push_str("\nPosition histograms (position within section → times picked) and full\n");
    md.push_str("per-cell JSON live in `PICK-STRESS.json` beside this file.\n");
    let _ = std::fs::write(&md_path, md);
    println!(
        "pick-stress: wrote {} and {}",
        md_path.display(),
        json_path.display()
    );
}

// ---- sidecar endpoints (livecheck pattern) ----

fn health_model(base: &str) -> Option<String> {
    let body = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    if parsed.get("status").and_then(|s| s.as_str()) == Some("ok") {
        parsed
            .get("model")
            .and_then(|m| m.as_str())
            .map(String::from)
    } else {
        None
    }
}

struct SidecarGuard {
    child: Option<std::process::Child>,
}

impl SidecarGuard {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SidecarGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

thread_local! {
    static SIDECAR: std::cell::RefCell<Option<SidecarGuard>> =
        const { std::cell::RefCell::new(None) };
}

fn sweep_port(port: u16) {
    let out = std::process::Command::new("pgrep")
        .arg("-f")
        .arg(format!("swiftlm --port {port}"))
        .output();
    if let Ok(out) = out {
        for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            if let Ok(pid) = pid.parse::<i32>() {
                if pid != std::process::id() as i32 {
                    let _ = std::process::Command::new("kill")
                        .arg(pid.to_string())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
        }
    }
}

fn shutdown_managed() {
    SIDECAR.with(|slot| {
        if let Some(mut guard) = slot.borrow_mut().take() {
            guard.kill();
        }
    });
}

/// Distinct port band from livecheck's (60410+): the two harnesses
/// must never sweep each other's instance.
const PORT_BASE: u16 = 60910;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(150);

fn spawn_managed() -> Option<(String, String)> {
    let cmd = std::env::var_os("PICK_STRESS_SIDECAR_CMD")
        .or_else(|| std::env::var_os("LIVECHECK_SIDECAR_CMD"))
        .or_else(|| std::env::var_os("GOLDEN_SIDECAR_CMD"))?;
    let command: Vec<String> = cmd
        .to_string_lossy()
        .split_whitespace()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect();
    if command.is_empty() {
        return None;
    }
    let mut port: u16 = PORT_BASE + (std::process::id() % 500) as u16;
    // A busy port in this band is someone else's listener (the app's
    // own sidecar lands here) — never sweep or bind it; walk up.
    for _ in 0..8 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            break;
        }
        port += 1;
    }
    sweep_port(port);
    let mut builder = std::process::Command::new(&command[0]);
    builder
        .args(&command[1..])
        .arg("--port")
        .arg(port.to_string())
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = builder.spawn().ok()?;
    SIDECAR.with(|slot| *slot.borrow_mut() = Some(SidecarGuard { child: Some(child) }));
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + HEALTH_TIMEOUT;
    loop {
        if let Some(model) = health_model(&base) {
            return Some((base, model));
        }
        if Instant::now() >= deadline {
            SIDECAR.with(|slot| {
                if let Some(guard) = slot.borrow_mut().as_mut() {
                    guard.kill();
                }
            });
            return None;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// Attach to a serving sidecar (loopback only) or spawn a
/// harness-owned one.
fn resolve_model() -> Option<(String, String)> {
    if let Ok(base) = std::env::var("ANYMATTER_MLX_BASE_URL") {
        assert!(
            is_loopback_base_url(&base),
            "ANYMATTER_MLX_BASE_URL must be a loopback base URL: {base}"
        );
        let model = health_model(&base)?;
        return Some((base, model));
    }
    spawn_managed()
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ask/pick-fixtures")
}

fn print_cell(label: &str, m: &CellMetrics) {
    let pct = |r: Option<f64>| r.map(|v| format!("{v:.2}")).unwrap_or("-".to_string());
    println!(
        "pick-stress: {label} calls={} parse_ok={} transport_fail={} invented={} dup={} garbage={} none={} irrelevant={} omission={} precision={} recall={} mean_ms={} p95_ms={} peak_pos={:?}",
        m.calls,
        m.parse_ok,
        m.transport_failures,
        m.invented,
        m.duplicates,
        m.garbage,
        m.none_replies,
        m.irrelevant,
        pct(m.omission_rate()),
        pct(m.precision()),
        pct(m.recall()),
        m.mean_ms(),
        m.p95_ms(),
        m.peak_position(),
    );
}

// ---- entry tests (dev-machine only) ----

#[test]
#[ignore = "dev-machine: live sidecar, one model call (smoke only, never the battery)"]
fn pick_stress_smoke() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(pick_stress_smoke_inner));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_smoke_inner() {
    let (base, model) = resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress: smoke model={model}");
    let agent = stress_agent();
    let mut fixtures = FixtureWriter::open(fixtures_dir());
    let spec = CellSpec {
        size: 30,
        scheme: Numbering::PerSection,
        density: Density::Low,
        reversed: false,
    };
    let metrics = run_cell(&base, &model, &agent, &spec, 1, &mut fixtures);
    print_cell(&spec.label(), &metrics);
    assert_eq!(metrics.calls, 1, "smoke is exactly one call");
}

#[test]
#[ignore = "dev-machine: live sidecar + full ~153-call battery, writes PICK-STRESS.md/.json"]
fn pick_stress_run() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(pick_stress_run_inner));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_run_inner() {
    let (base, model) = resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress: battery model={model} section_size={SECTION_SIZE} repeats={REPEATS}");
    let agent = stress_agent();
    let mut fixtures = FixtureWriter::open(fixtures_dir());
    let mut results = Vec::new();
    for spec in battery_specs() {
        let metrics = run_cell(&base, &model, &agent, &spec, REPEATS, &mut fixtures);
        print_cell(&spec.label(), &metrics);
        results.push((spec, metrics));
    }
    write_report(&model, &results, REPEATS);
}

// ---- unit tests (no model) ----

#[cfg(test)]
mod tests {
    use super::*;

    // validator classification

    #[test]
    fn validator_clean_mixed_list_parses_all() {
        let v = validate_reply("3, 7, 12", 1, 40);
        assert_eq!(v.picks, vec![3, 7, 12]);
        assert!(v.invented.is_empty() && v.duplicates.is_empty() && v.garbage.is_empty());
        assert!(v.parsed_first_pass());
    }

    #[test]
    fn validator_invented_numbers_are_out_of_range_integers() {
        let v = validate_reply("3, 45, 0, -2", 1, 40);
        assert_eq!(v.picks, vec![3]);
        assert_eq!(v.invented, vec![45, 0, -2]);
        assert!(v.duplicates.is_empty() && v.garbage.is_empty());
    }

    #[test]
    fn validator_duplicates_are_repeat_numbers() {
        let v = validate_reply("5, 5, 9, 12, 12, 12", 1, 40);
        assert_eq!(v.picks, vec![5, 9, 12]);
        assert_eq!(v.duplicates, vec![5, 12]);
        assert!(v.invented.is_empty() && v.garbage.is_empty());
    }

    #[test]
    fn validator_prose_and_punctuated_numbers_are_garbage() {
        let v = validate_reply("The matching rows are 3 and 7.", 1, 40);
        assert_eq!(v.picks, vec![3]);
        assert_eq!(v.garbage, vec!["The", "matching", "rows", "are", "7."]);
        assert!(!v.parsed_first_pass());
        assert!(v.is_failure());
    }

    #[test]
    fn validator_none_is_a_valid_reply() {
        let v = validate_reply("NONE", 1, 40);
        assert!(v.none_reply);
        assert!(v.picks.is_empty());
        assert!(v.parsed_first_pass());
        assert!(!v.is_failure());
        assert!(validate_reply("none", 1, 40).none_reply);
    }

    #[test]
    fn validator_empty_and_blank_replies_are_empty() {
        assert!(validate_reply("", 1, 40).empty);
        assert!(validate_reply("  \n\t", 1, 40).empty);
        assert!(!validate_reply("", 1, 40).parsed_first_pass());
    }

    #[test]
    fn validator_strips_markdown_fences() {
        let v = validate_reply("```\n1, 2, 3\n```", 1, 40);
        assert_eq!(v.picks, vec![1, 2, 3]);
        assert!(v.garbage.is_empty() && v.parsed_first_pass());
    }

    #[test]
    fn validator_newline_and_and_separated_lists_parse() {
        let v = validate_reply("4\n5\n6", 1, 40);
        assert_eq!(v.picks, vec![4, 5, 6]);
        let v = validate_reply("3 and 8 AND 11", 1, 40);
        assert_eq!(v.picks, vec![3, 8, 11]);
        assert!(v.garbage.is_empty());
    }

    #[test]
    fn validator_word_bearing_and_is_not_a_separator() {
        // "Anderson" contains "and" but is one token — garbage, not split.
        let v = validate_reply("2, Anderson", 1, 40);
        assert_eq!(v.picks, vec![2]);
        assert_eq!(v.garbage, vec!["Anderson"]);
    }

    #[test]
    fn validator_range_basics_at_boundaries() {
        let v = validate_reply("1, 40", 1, 40);
        assert_eq!(v.picks, vec![1, 40]);
        let v = validate_reply("41, 80", 41, 80);
        assert_eq!(v.picks, vec![41, 80]);
        assert!(v.invented.is_empty());
        let v = validate_reply("5, 39", 41, 80);
        assert_eq!(v.invented, vec![5, 39]);
        assert!(v.picks.is_empty());
    }

    #[test]
    fn scoring_counts_hits_omissions_and_irrelevant() {
        let acc = score_against(&[2, 5, 9], &[2, 5, 7]);
        assert_eq!(acc.hits, 2);
        assert_eq!(acc.missed, 1);
        assert_eq!(acc.irrelevant, vec![9]);
    }

    // generator

    #[test]
    fn generator_is_deterministic_per_seed() {
        let a = generate_rows(100, 3, 0xC0FFEE);
        let b = generate_rows(100, 3, 0xC0FFEE);
        assert_eq!(a.rows, b.rows);
        assert_eq!(a.targets, b.targets);
        let c = generate_rows(100, 3, 0xD1FEFE);
        assert_ne!(a.rows, c.rows);
    }

    #[test]
    fn generator_targets_carry_the_topic_and_distractors_never_do() {
        let list = generate_rows(300, 12, 7);
        assert_eq!(list.targets.len(), 12);
        for &t in &list.targets {
            assert!(list.rows[t].subject.contains(TOPIC), "target lacks topic");
        }
        for (i, row) in list.rows.iter().enumerate() {
            if !list.targets.contains(&i) {
                assert!(!row.subject.contains(TOPIC), "distractor leaks topic");
            }
        }
    }

    #[test]
    fn generator_addresses_are_unique_example_domains() {
        let list = generate_rows(300, 12, 9);
        let mut addrs: Vec<&str> = list.rows.iter().map(|r| r.address.as_str()).collect();
        addrs.sort_unstable();
        let before = addrs.len();
        addrs.dedup();
        assert_eq!(addrs.len(), before, "addresses must be unique");
        for row in &list.rows {
            let on_example_domain = DOMAINS
                .iter()
                .any(|d| row.address.ends_with(&format!("@{d}")));
            assert!(on_example_domain, "address off the example domains");
        }
    }

    #[test]
    fn rendered_rows_land_in_the_20_to_30_token_band() {
        // Whitespace tokens 11..=16 ≈ 20-30 BPE tokens once the email
        // address and punctuation split.
        let list = generate_rows(40, 3, 11);
        for (n, line) in render_section(&list.rows[..40], Numbering::PerSection, 0)
            .lines()
            .enumerate()
        {
            let words = line.split_whitespace().count();
            assert!(
                (10..=17).contains(&words),
                "row {n} outside token band: {words} whitespace tokens"
            );
        }
    }

    // renderer + numbering

    #[test]
    fn sections_split_at_forty_with_a_short_tail() {
        let list = generate_rows(100, 3, 3);
        let sections = sections_of(&list.rows);
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0].len(), 40);
        assert_eq!(sections[1].len(), 40);
        assert_eq!(sections[2].len(), 20);
        assert_eq!(sections_count(30), 1);
        assert_eq!(sections_count(300), 8);
    }

    #[test]
    fn per_section_numbering_restarts_each_section() {
        let list = generate_rows(100, 3, 4);
        let sections = sections_of(&list.rows);
        let second = render_section(sections[1], Numbering::PerSection, 1);
        assert!(second.starts_with("1. "));
        assert!(second.lines().nth(39).unwrap().starts_with("40. "));
    }

    #[test]
    fn global_numbering_continues_across_sections() {
        let list = generate_rows(100, 3, 5);
        let sections = sections_of(&list.rows);
        let first = render_section(sections[0], Numbering::Global, 0);
        let second = render_section(sections[1], Numbering::Global, 1);
        let third = render_section(sections[2], Numbering::Global, 2);
        assert!(first.starts_with("1. "));
        assert!(second.starts_with("41. "));
        assert!(second.lines().nth(39).unwrap().starts_with("80. "));
        assert!(third.starts_with("81. "));
        assert!(third.lines().nth(19).unwrap().starts_with("100. "));
    }

    #[test]
    fn prompt_states_criterion_range_and_prohibitions() {
        let p = selection_prompt(TOPIC, 41, 80, "41. A B <a@example.com> — x\n");
        assert!(p.contains(&format!("subject mentions {TOPIC}")));
        assert!(p.contains("ONLY the row numbers"));
        assert!(p.contains("outside 41 to 80"));
        assert!(p.contains("reply NONE"));
        assert!(p.contains("Do not explain"));
    }

    // matrix

    #[test]
    fn battery_matrix_totals_153_calls() {
        let specs = battery_specs();
        assert_eq!(specs.len(), 13);
        let total: usize = specs.iter().map(|s| total_calls(s, REPEATS)).sum();
        assert_eq!(total, 153);
        assert_eq!(
            specs.last().unwrap(),
            &CellSpec {
                size: 100,
                scheme: Numbering::PerSection,
                density: Density::Low,
                reversed: true
            }
        );
    }

    #[test]
    fn reversed_control_shares_the_forward_cell_seed() {
        for repeat in 0..REPEATS {
            assert_eq!(
                cell_seed(100, Numbering::PerSection, Density::Low, repeat),
                cell_seed(100, Numbering::PerSection, Density::Low, repeat),
            );
        }
        // distinct cells get distinct seeds
        assert_ne!(
            cell_seed(100, Numbering::PerSection, Density::Low, 0),
            cell_seed(100, Numbering::Global, Density::Low, 0)
        );
        assert_ne!(
            cell_seed(100, Numbering::PerSection, Density::Low, 0),
            cell_seed(100, Numbering::PerSection, Density::Low, 1)
        );
    }

    // report math

    #[test]
    fn derived_metric_math_on_synthetic_inputs() {
        let mut m = CellMetrics::new();
        m.calls = 10;
        m.parse_ok = 9;
        m.picks = 20;
        m.hits = 15;
        m.targets = 18;
        assert_eq!(m.parse_rate(), Some(0.9));
        assert_eq!(m.precision(), Some(0.75));
        let recall = m.recall().unwrap();
        assert!((recall - 15.0 / 18.0).abs() < 1e-12);
        assert_eq!(m.omission_rate(), Some(3.0 / 18.0));
        assert_eq!(safe_ratio(1, 0), None);
        m.latencies_ms = vec![100, 200, 300, 400, 500, 600, 700, 800, 900, 1000];
        assert_eq!(m.mean_ms(), 550);
        assert_eq!(m.p95_ms(), 1000);
        assert_eq!(p95(&[]), 0);
        assert_eq!(p95(&[42]), 42);
    }

    #[test]
    fn histogram_peak_position_reads_one_based() {
        let mut m = CellMetrics::new();
        m.position_histogram[0] = 1;
        m.position_histogram[6] = 5;
        assert_eq!(m.peak_position(), Some(7));
        assert_eq!(CellMetrics::new().peak_position(), None);
    }

    // fixture filename helpers + replay

    #[test]
    fn fixture_name_round_trip() {
        let name = "s100-global-inv1-dup0-fmt0-min41-max80-007.txt";
        assert_eq!(fixture_seq(name), Some(7));
        assert_eq!(
            fixture_expectations(name),
            Some((true, false, false, 41, 80))
        );
        assert_eq!(fixture_expectations("no-fields.txt"), None);
    }

    #[test]
    fn every_fixture_replays_through_the_validator() {
        let dir = fixtures_dir();
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
            .filter_map(|e| e.ok())
            .collect();
        assert!(!entries.is_empty(), "seed fixtures must exist");
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let raw = std::fs::read_to_string(entry.path()).unwrap();
            if name.starts_with("rel-") {
                relevance::replay_rel_fixture(&name, &raw);
                continue;
            }
            let (inv, dup, fmt, min, max) = fixture_expectations(&name)
                .unwrap_or_else(|| panic!("unparseable fixture name: {name}"));
            let v = validate_reply(&raw, min, max);
            assert_eq!(v.invented.is_empty(), !inv, "{name}: invented mismatch");
            assert_eq!(v.duplicates.is_empty(), !dup, "{name}: duplicates mismatch");
            assert_eq!(
                !v.garbage.is_empty() || v.empty,
                fmt,
                "{name}: format-failure mismatch"
            );
            assert!(v.is_failure(), "{name}: fixtures only hold failures");
        }
    }
}
