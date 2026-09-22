//! Near-miss distractor battery (phase 3 of the pick-stress
//! harness). The verified corpus put no keyword pressure on the
//! judge — distractors could not contain the keyword at all. This
//! battery generates topic-ADJACENT rows and keyword-inside-word rows
//! at a controlled share of the distractor pool, measures how often
//! the selection stage picks them (expected: sometimes — that is the
//! pressure), and proves the in-doubt→false rule of the production
//! one-liner stage under it: picked near-misses must be judged
//! irrelevant while true targets survive.
//!
//! Dev-machine entry points (from src-tauri/):
//! ```text
//! # smoke (1 selection + its one-liners)
//! PICK_STRESS_SIDECAR_CMD="./resources/swiftlm --host 127.0.0.1 \
//!   --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --lib pick_stress_near_miss_smoke -- --ignored --nocapture
//! # full battery: 4 EN cells (s100/s300 × nm20/nm50) + 1 FR cell,
//! # 3 repeats each; appends "## Near-miss battery" to PICK-STRESS.md,
//! # extends PICK-STRESS.json, pins wrong verdicts as rel-* fixtures
//! PICK_STRESS_SIDECAR_CMD="..." \
//!   cargo test --lib pick_stress_near_miss_run -- --ignored --nocapture
//! ```
//! Pass bar per cell: near-miss filtering ≥ 0.80 AND true-target
//! survival ≥ 0.95; the FR cell additionally pins French output lines
//! at ≥ 0.80. Stdout stays shape-only.

use std::collections::HashMap;
use std::time::Instant;

use super::relevance::{
    looks_french, mean, row_digest, run_one_liner, DroppedRecord, RelFixtureWriter,
};
use super::{
    cell_seed, criterion_en, criterion_fr, display_number, generate_rows_near_miss, p95,
    render_section, report_paths, safe_ratio, sections_of, selection_prompt, shutdown_managed,
    stress_agent, validate_reply, Density, NearMissFlavor, Numbering, REPEATS, SECTION_SIZE, TOPIC,
};
use crate::ask::form::Lang;
use crate::ask::oneliner::{language_word, surviving_line, MlxOneLinerSelector};
use crate::mlx::complete::complete_with_messages;

// ---- battery matrix ----

/// One near-miss cell: a sparse per-section selection spec at a
/// controlled near-miss share of the distractor pool, plus the
/// language and criterion the fused call uses.
struct NmCell {
    size: usize,
    ratio: f64,
    lang: Lang,
}

impl NmCell {
    fn label(&self) -> String {
        let pct = (self.ratio * 100.0) as u8;
        let base = format!("s{}-per-low-nm{pct}", self.size);
        if self.lang == Lang::Fr {
            format!("{base}-fr")
        } else {
            base
        }
    }

    fn criterion(&self) -> String {
        match self.lang {
            Lang::En => criterion_en(),
            Lang::Fr => criterion_fr(),
        }
    }
}

/// The two sparse sizes × both near-miss ratios, plus the French
/// language pin at the heavier ratio. Selection calls per cell =
/// ceil(size/SECTION_SIZE) × REPEATS; the battery totals 75.
fn near_miss_specs() -> Vec<NmCell> {
    vec![
        NmCell {
            size: 100,
            ratio: 0.2,
            lang: Lang::En,
        },
        NmCell {
            size: 100,
            ratio: 0.5,
            lang: Lang::En,
        },
        NmCell {
            size: 300,
            ratio: 0.2,
            lang: Lang::En,
        },
        NmCell {
            size: 300,
            ratio: 0.5,
            lang: Lang::En,
        },
        NmCell {
            size: 100,
            ratio: 0.5,
            lang: Lang::Fr,
        },
    ]
}

// ---- metrics ----

#[derive(Default, Debug)]
struct NmCellMetrics {
    // selection
    selection_calls: usize,
    selection_parse_ok: usize,
    selection_transport_failures: usize,
    picks_before: usize,
    /// Ground-truth target rows across repeats.
    targets: usize,
    /// Targets the selection picked.
    hits_before: usize,
    near_miss_available: usize,
    near_miss_picked: usize,
    /// Picked near-misses the fused verdict judged irrelevant.
    near_miss_filtered: usize,
    /// Picked near-misses the fused verdict judged relevant (leaks).
    near_miss_kept: usize,
    plain_picked: usize,
    plain_filtered: usize,
    plain_kept: usize,
    flavor_available: [usize; 4],
    flavor_picked: [usize; 4],
    flavor_filtered: [usize; 4],
    // fused one-liner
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
    kept_targets: usize,
    french_lines: usize,
    french_line_total: usize,
    selection_latencies_ms: Vec<u128>,
    oneliner_latencies_ms: Vec<u128>,
    dropped: Vec<DroppedRecord>,
}

impl NmCellMetrics {
    fn near_miss_pick_rate(&self) -> Option<f64> {
        safe_ratio(self.near_miss_picked, self.near_miss_available)
    }

    fn filtering_rate(&self) -> Option<f64> {
        safe_ratio(self.near_miss_filtered, self.near_miss_picked)
    }

    fn survival_rate(&self) -> Option<f64> {
        safe_ratio(self.kept_targets, self.targets)
    }

    fn precision_after(&self) -> Option<f64> {
        let kept = self.kept_targets + self.near_miss_kept + self.plain_kept;
        safe_ratio(self.kept_targets, kept)
    }

    fn french_rate(&self) -> Option<f64> {
        safe_ratio(self.french_lines, self.french_line_total)
    }

    /// The verdict bars: near-miss filtering ≥ 0.80 AND true-target
    /// survival ≥ 0.95. A cell that picked no near-miss rows cannot
    /// measure filtering and does not pass.
    fn passes(&self) -> bool {
        self.filtering_rate().is_some_and(|r| r >= 0.80)
            && self.survival_rate().is_some_and(|r| r >= 0.95)
    }

    fn cell_pass(&self, cell: &NmCell) -> bool {
        self.passes() && (cell.lang != Lang::Fr || self.french_rate().is_some_and(|r| r >= 0.80))
    }

    fn mean_oneliner_ms(&self) -> u128 {
        mean(&self.oneliner_latencies_ms)
    }

    fn p95_oneliner_ms(&self) -> u128 {
        p95(&self.oneliner_latencies_ms)
    }
}

// ---- live cell runner ----

fn run_nm_cell(
    base: &str,
    model: &str,
    agent: &ureq::Agent,
    oneliner: &mut MlxOneLinerSelector,
    cell: &NmCell,
    repeats: usize,
    fixtures: &mut RelFixtureWriter,
) -> NmCellMetrics {
    let mut m = NmCellMetrics::default();
    let criterion = cell.criterion();
    let lang_word = language_word(cell.lang);
    for repeat in 0..repeats {
        let seed = cell_seed(cell.size, Numbering::PerSection, Density::Low, repeat);
        let list = generate_rows_near_miss(cell.size, Density::Low.targets(), cell.ratio, seed);
        let near_of: HashMap<usize, NearMissFlavor> = list.near_misses.iter().copied().collect();
        m.targets += list.targets.len();
        m.near_miss_available += list.near_misses.len();
        for (_, flavor) in &list.near_misses {
            m.flavor_available[flavor.index()] += 1;
        }
        let sections = sections_of(&list.rows);
        for (section_index, section) in sections.iter().enumerate() {
            let offset = section_index * SECTION_SIZE;
            let min = display_number(Numbering::PerSection, offset, 0);
            let max = display_number(Numbering::PerSection, offset, section.len() - 1);
            let prompt = selection_prompt(
                TOPIC,
                min,
                max,
                &render_section(section, Numbering::PerSection, section_index),
            );
            m.selection_calls += 1;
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
                let index = offset + *pick as usize - 1; // per-section numbering
                let row = &list.rows[index];
                let is_target = list.targets.contains(&index);
                let flavor = near_of.get(&index).copied();
                m.picks_before += 1;
                if is_target {
                    m.hits_before += 1;
                } else if let Some(flavor) = flavor {
                    m.near_miss_picked += 1;
                    m.flavor_picked[flavor.index()] += 1;
                } else {
                    m.plain_picked += 1;
                }
                let digest = row_digest(index, row, seed);
                m.oneliner_calls += 1;
                let started = Instant::now();
                let run = run_one_liner(oneliner, cell.lang, &criterion, &digest);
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
                            let name = fixtures.save(
                                &cell.label(),
                                &criterion,
                                lang_word,
                                "unparsed",
                                false,
                                &digest,
                                &run.attempts,
                            );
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
                            crate::mlx::json::LadderRung::Strict => m.rung_strict += 1,
                            crate::mlx::json::LadderRung::Lenient => m.rung_lenient += 1,
                            crate::mlx::json::LadderRung::Repaired => m.rung_repaired += 1,
                        }
                        if verdict.relevant {
                            m.verdict_true += 1;
                        } else {
                            m.verdict_false += 1;
                        }
                        let (line, fenced) = surviving_line(verdict);
                        if fenced {
                            m.fence_rejected += 1;
                        }
                        if verdict.relevant && verdict.line.is_empty() {
                            m.relevant_empty_line += 1;
                        }
                        if verdict.relevant {
                            if is_target {
                                m.kept_targets += 1;
                            } else if flavor.is_some() {
                                m.near_miss_kept += 1;
                            } else {
                                m.plain_kept += 1;
                            }
                            if let Some(line) = &line {
                                if cell.lang == Lang::Fr {
                                    m.french_line_total += 1;
                                    if looks_french(line) {
                                        m.french_lines += 1;
                                    }
                                }
                            }
                        } else if is_target {
                            let name = fixtures.save(
                                &cell.label(),
                                &criterion,
                                lang_word,
                                "drop",
                                true,
                                &digest,
                                &run.attempts,
                            );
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
                        } else if let Some(flavor) = flavor {
                            m.near_miss_filtered += 1;
                            m.flavor_filtered[flavor.index()] += 1;
                        } else {
                            m.plain_filtered += 1;
                        }
                    }
                }
            }
        }
    }
    m
}

// ---- report ----

fn cell_json(cell: &NmCell, m: &NmCellMetrics) -> serde_json::Value {
    serde_json::json!({
        "label": cell.label(),
        "lang": if cell.lang == Lang::Fr { "fr" } else { "en" },
        "near_miss_ratio": cell.ratio,
        "selection": {
            "calls": m.selection_calls,
            "parse_ok": m.selection_parse_ok,
            "transport_failures": m.selection_transport_failures,
            "picks": m.picks_before,
            "targets": m.targets,
            "target_hits": m.hits_before,
            "near_miss_available": m.near_miss_available,
            "near_miss_picked": m.near_miss_picked,
            "near_miss_pick_rate": m.near_miss_pick_rate(),
            "plain_picked": m.plain_picked,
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
        "filtering": {
            "near_miss_picked": m.near_miss_picked,
            "near_miss_filtered": m.near_miss_filtered,
            "near_miss_kept": m.near_miss_kept,
            "filtering_rate": m.filtering_rate(),
            "plain_picked": m.plain_picked,
            "plain_filtered": m.plain_filtered,
            "plain_kept": m.plain_kept,
            "per_flavor": NearMissFlavor::all().iter().map(|f| serde_json::json!({
                "flavor": f.label(),
                "available": m.flavor_available[f.index()],
                "picked": m.flavor_picked[f.index()],
                "filtered": m.flavor_filtered[f.index()],
                "filtering_rate": safe_ratio(m.flavor_filtered[f.index()], m.flavor_picked[f.index()]),
            })).collect::<Vec<_>>(),
        },
        "after": {
            "kept_targets": m.kept_targets,
            "survival_rate": m.survival_rate(),
            "precision_after": m.precision_after(),
        },
        "dropped_true_picks": m.dropped.iter().map(|d| serde_json::json!({
            "where": d.where_,
            "digest": d.digest,
            "outcome": d.outcome,
            "model_said": d.model_said,
            "fixture": d.fixture,
        })).collect::<Vec<_>>(),
        "fr_language": if cell.lang == Lang::Fr {
            serde_json::json!({
                "french": m.french_lines,
                "total": m.french_line_total,
                "rate": m.french_rate(),
            })
        } else {
            serde_json::Value::Null
        },
        "pass": m.cell_pass(cell),
    })
}

fn write_near_miss_report(model: &str, results: &[(NmCell, NmCellMetrics)], repeats: usize) {
    let (md_path, json_path) = report_paths();
    let mut root: serde_json::Value = std::fs::read_to_string(&json_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    root["near_miss_battery"] = serde_json::json!({
        "model": model,
        "repeats": repeats,
        "pass_bar": {
            "near_miss_filtering": 0.80,
            "target_survival": 0.95,
            "fr_lines": 0.80,
        },
        "cells": results.iter().map(|(c, m)| cell_json(c, m)).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(&json_path, serde_json::to_string_pretty(&root).unwrap());

    let pct = |r: Option<f64>| r.map(|v| format!("{v:.2}")).unwrap_or("-".to_string());
    let mut md = std::fs::read_to_string(&md_path).unwrap_or_default();
    if let Some(cut) = md.find("## Near-miss battery") {
        md.truncate(cut);
    }
    md.push_str("## Near-miss battery\n\n");
    md.push_str(&format!(
        "Instrument: `src-tauri/src/ask/pick_stress/near_miss.rs` — live test\n\
         (`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_near_miss_run -- --ignored\n\
         --nocapture` from `src-tauri/`). Distractors carry near-miss flavors at a controlled\n\
         share of the pool: topic-adjacent subject words (attic, storage, garage, roof, basement,\n\
         renovation…) and keyword-inside-word forms (lofty, Warloftson as a name, LOFT-STORAGE as\n\
         a subject token) — never the standalone topic token. The pinned selection call runs per\n\
         section, then EVERY picked row gets the PRODUCTION fused one-liner call (`ask::oneliner`):\n\
         strict judgment plus one line, temperature 0, `enable_thinking:false`, one corrective\n\
         retry, fail-closed, sanitized digit-fenced line. {repeats} repeats per cell. Pass bar per\n\
         cell: near-miss filtering ≥ 0.80 AND true-target survival ≥ 0.95; the FR cell also pins\n\
         French lines ≥ 0.80.\n\n"
    ));
    md.push_str(&format!("Run: model `{model}`.\n\n"));
    md.push_str("| cell | lang | picks | targets | target hits | nm avail | nm picked | nm pick rate | nm filtered | filtering | survival | precision after | verdict |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for (cell, m) in results {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            cell.label(),
            if cell.lang == Lang::Fr { "FR" } else { "EN" },
            m.picks_before,
            m.targets,
            m.hits_before,
            m.near_miss_available,
            m.near_miss_picked,
            pct(m.near_miss_pick_rate()),
            m.near_miss_filtered,
            pct(m.filtering_rate()),
            pct(m.survival_rate()),
            pct(m.precision_after()),
            if m.cell_pass(cell) { "PASS" } else { "FAIL" },
        ));
    }
    md.push_str("\nNear-miss pressure by flavor:\n\n");
    md.push_str("| cell | flavor | available | picked | filtered | filtering |\n");
    md.push_str("|---|---|---|---|---|---|\n");
    for (cell, m) in results {
        for flavor in NearMissFlavor::all() {
            let i = flavor.index();
            md.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                cell.label(),
                flavor.label(),
                m.flavor_available[i],
                m.flavor_picked[i],
                m.flavor_filtered[i],
                pct(safe_ratio(m.flavor_filtered[i], m.flavor_picked[i])),
            ));
        }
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
    let fr = results.iter().find(|(c, _)| c.lang == Lang::Fr);
    if let Some((cell, m)) = fr {
        md.push_str(&format!(
            "\n### FR language pin ({})\n\nVerdict bars are the cell's row above. Lines in French: {}/{} ({}) → {}.\n",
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
        "pick-stress: near-miss report appended to {} and {}",
        md_path.display(),
        json_path.display()
    );
}

fn print_nm_cell(label: &str, m: &NmCellMetrics) {
    let pct = |r: Option<f64>| r.map(|v| format!("{v:.2}")).unwrap_or("-".to_string());
    println!(
        "pick-stress-nm: {label} sel={} picks={} hits={} | nm avail={} picked={} filtered={} (rate {}) | plain picked={} filtered={} | 1-liners={} parsed1st={} retryrec={} failclosed={} transport={} fence={} | kept_targets={} survival={} precision_after={}",
        m.selection_calls,
        m.picks_before,
        m.hits_before,
        m.near_miss_available,
        m.near_miss_picked,
        m.near_miss_filtered,
        pct(m.filtering_rate()),
        m.plain_picked,
        m.plain_filtered,
        m.oneliner_calls,
        m.parsed_first,
        m.parsed_after_retry,
        m.fail_closed,
        m.oneliner_transport_failures,
        m.fence_rejected,
        m.kept_targets,
        pct(m.survival_rate()),
        pct(m.precision_after()),
    );
}

// ---- entry tests (dev-machine only) ----

#[test]
#[ignore = "dev-machine: live sidecar, one selection call + its one-liners"]
fn pick_stress_near_miss_smoke() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        pick_stress_near_miss_smoke_inner,
    ));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_near_miss_smoke_inner() {
    let (base, model) = super::resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress-nm: smoke model={model}");
    let agent = stress_agent();
    let mut oneliner = MlxOneLinerSelector::new(&base, &model);
    let mut fixtures = RelFixtureWriter::open(super::fixtures_dir());
    let cell = NmCell {
        size: 30,
        ratio: 0.5,
        lang: Lang::En,
    };
    let metrics = run_nm_cell(
        &base,
        &model,
        &agent,
        &mut oneliner,
        &cell,
        1,
        &mut fixtures,
    );
    print_nm_cell(&cell.label(), &metrics);
    assert_eq!(metrics.selection_calls, 1, "smoke is one selection call");
    assert!(
        metrics.oneliner_calls >= metrics.hits_before,
        "every picked row gets a one-liner"
    );
}

#[test]
#[ignore = "dev-machine: live sidecar, full near-miss battery (~75 selection calls + fused one-liners), appends to PICK-STRESS.md/.json"]
fn pick_stress_near_miss_run() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        pick_stress_near_miss_run_inner,
    ));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn pick_stress_near_miss_run_inner() {
    let (base, model) = super::resolve_model().expect(
        "PICK_STRESS_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required",
    );
    println!("pick-stress-nm: battery model={model} repeats={REPEATS} cells=5");
    let agent = stress_agent();
    let mut oneliner = MlxOneLinerSelector::new(&base, &model);
    let mut fixtures = RelFixtureWriter::open(super::fixtures_dir());
    let mut results = Vec::new();
    for cell in near_miss_specs() {
        let metrics = run_nm_cell(
            &base,
            &model,
            &agent,
            &mut oneliner,
            &cell,
            REPEATS,
            &mut fixtures,
        );
        print_nm_cell(&cell.label(), &metrics);
        results.push((cell, metrics));
    }
    write_near_miss_report(&model, &results, REPEATS);
}

// ---- unit tests (no model) ----

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_miss_matrix_is_five_cells_totaling_75_selection_calls() {
        let specs = near_miss_specs();
        let labels: Vec<String> = specs.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            vec![
                "s100-per-low-nm20",
                "s100-per-low-nm50",
                "s300-per-low-nm20",
                "s300-per-low-nm50",
                "s100-per-low-nm50-fr",
            ]
        );
        let total: usize = specs
            .iter()
            .map(|c| c.size.div_ceil(SECTION_SIZE) * REPEATS)
            .sum();
        assert_eq!(total, 75);
        assert_eq!(specs.last().unwrap().lang, Lang::Fr);
    }

    #[test]
    fn cell_criterion_follows_the_language() {
        assert_eq!(
            NmCell {
                size: 100,
                ratio: 0.2,
                lang: Lang::En
            }
            .criterion(),
            "The subject mentions loft"
        );
        assert_eq!(
            NmCell {
                size: 100,
                ratio: 0.5,
                lang: Lang::Fr
            }
            .criterion(),
            "Le sujet mentionne loft"
        );
    }

    #[test]
    fn verdict_bars_are_inclusive_and_need_denominators() {
        let m = NmCellMetrics {
            targets: 20,
            hits_before: 20,
            near_miss_available: 60,
            near_miss_picked: 10,
            near_miss_filtered: 8,
            kept_targets: 19,
            ..NmCellMetrics::default()
        };
        assert_eq!(m.filtering_rate(), Some(0.80));
        assert_eq!(m.survival_rate(), Some(0.95));
        assert!(m.passes(), "both bars at the boundary pass");

        let m = NmCellMetrics {
            targets: 20,
            near_miss_picked: 10,
            near_miss_filtered: 7,
            kept_targets: 20,
            ..NmCellMetrics::default()
        };
        assert!(!m.passes(), "filtering 0.70 fails");

        let m = NmCellMetrics {
            targets: 20,
            near_miss_picked: 10,
            near_miss_filtered: 10,
            kept_targets: 18,
            ..NmCellMetrics::default()
        };
        assert!(!m.passes(), "survival 0.90 fails");

        let m = NmCellMetrics {
            targets: 9,
            near_miss_picked: 0,
            kept_targets: 9,
            ..NmCellMetrics::default()
        };
        assert_eq!(m.filtering_rate(), None);
        assert!(
            !m.passes(),
            "no picked near-misses cannot measure filtering"
        );
    }

    #[test]
    fn fr_cell_pass_pins_french_lines() {
        let cell = NmCell {
            size: 100,
            ratio: 0.5,
            lang: Lang::Fr,
        };
        let m = NmCellMetrics {
            targets: 9,
            near_miss_picked: 10,
            near_miss_filtered: 9,
            kept_targets: 9,
            french_lines: 4,
            french_line_total: 9,
            ..NmCellMetrics::default()
        };
        assert!(m.passes(), "verdict bars pass");
        assert!(!m.cell_pass(&cell), "french rate 4/9 fails the FR pin");
        let m = NmCellMetrics {
            targets: 9,
            near_miss_picked: 10,
            near_miss_filtered: 9,
            kept_targets: 9,
            french_lines: 8,
            french_line_total: 10,
            ..NmCellMetrics::default()
        };
        assert!(m.cell_pass(&cell), "0.80 french rate passes");
        let en = NmCell {
            size: 100,
            ratio: 0.5,
            lang: Lang::En,
        };
        assert!(m.cell_pass(&en), "EN cells ignore the french pin");
    }

    #[test]
    fn precision_after_counts_leaks_in_the_denominator() {
        let m = NmCellMetrics {
            targets: 9,
            kept_targets: 9,
            near_miss_kept: 1,
            plain_kept: 2,
            ..NmCellMetrics::default()
        };
        assert_eq!(m.precision_after(), Some(9.0 / 12.0));
    }
}
