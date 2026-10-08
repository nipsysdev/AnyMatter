//! `trend <scenario>`: per-dimension score series over the last N
//! graded runs. Verdicts are not stored in records, so every point is
//! re-scored on the fly against the scenario's current manifest —
//! runs from older vintages cannot be re-scored and land in `skipped`
//! (named, never silently dropped).

use super::docs::{TrendDoc, TrendPointDoc, TrendSkippedDoc, JSONCMD_SCHEMA_VERSION};
use super::{list_run_refs, report_path_of, JsonCmdError};
use crate::discovery::{self, Selection};
use crate::score::{dims, model, predicted, report as score_report, truth};
use std::collections::BTreeMap;
use std::path::Path;

pub const DEFAULT_LAST: usize = 20;
pub const MAX_LAST: usize = 20;

pub struct TrendArgs {
    pub scenario: String,
    pub last: usize,
}

pub fn parse_trend_args(args: &[String]) -> Result<TrendArgs, String> {
    let mut scenario = String::new();
    let mut last: Option<usize> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--last" => {
                last = Some(
                    args.next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .ok_or("--last needs a positive whole number")?,
                );
            }
            scenario_arg if !scenario_arg.starts_with("--") => {
                if !scenario.is_empty() {
                    return Err("expected exactly one scenario".to_string());
                }
                scenario = scenario_arg.to_string();
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if scenario.is_empty() {
        return Err("a scenario id is required".to_string());
    }
    let last = match last {
        Some(0) => return Err("--last needs a positive whole number".to_string()),
        Some(value) => value.min(MAX_LAST),
        None => DEFAULT_LAST,
    };
    Ok(TrendArgs { scenario, last })
}

pub fn trend_command(
    eval_root: &Path,
    runs_dir: &Path,
    args: &TrendArgs,
) -> Result<TrendDoc, JsonCmdError> {
    let scenarios = discovery::discover_scenarios(eval_root);
    let scenario = match discovery::resolve_selection(&args.scenario, &scenarios) {
        Selection::Matched(entry) => entry,
        Selection::ExactDir(dir) => discovery::ScenarioEntry {
            id: dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| args.scenario.clone()),
            dir,
        },
        Selection::NoMatches => {
            let ids: Vec<&str> = scenarios.iter().map(|s| s.id.as_str()).collect();
            let mut message = format!("error: no scenario matches '{}'", args.scenario);
            if !ids.is_empty() {
                message.push_str(&format!("\navailable scenarios: {}", ids.join(", ")));
            }
            return Err(JsonCmdError::usage(message));
        }
        Selection::Ambiguous(matches) => {
            let ids: Vec<&str> = matches.iter().map(|s| s.id.as_str()).collect();
            return Err(JsonCmdError::usage(format!(
                "error: '{}' matches several scenarios: {}",
                args.scenario,
                ids.join(", ")
            )));
        }
    };
    let scenario_id = scenario.id.clone();
    let manifest_path = scenario.dir.join("manifest_eval.db");
    let manifest_truth = truth::load_truth(&manifest_path).map_err(|err| {
        JsonCmdError::data(format!(
            "cannot read manifest {}: {err}",
            manifest_path.display()
        ))
    })?;

    // Graded runs of this scenario, newest first, then windowed to the
    // requested size and reversed into chronological order.
    let mut graded: Vec<(String, std::path::PathBuf, String)> = Vec::new();
    for run_ref in list_run_refs(runs_dir) {
        let Ok(record) = predicted::load_run(&run_ref.path) else {
            continue;
        };
        if record.scenario_id != scenario_id || !report_path_of(&run_ref.path).is_file() {
            continue;
        }
        graded.push((run_ref.id.clone(), run_ref.path, record.created_utc.clone()));
    }
    graded.sort_by(|a, b| b.2.cmp(&a.2).then(b.0.cmp(&a.0)));
    graded.truncate(args.last);

    let mut points = Vec::new();
    let mut skipped = Vec::new();
    for (run_id, path, created) in graded.into_iter().rev() {
        match score_against(&path, &manifest_truth) {
            Ok(rescored) => points.push(TrendPointDoc {
                run_id,
                created,
                world_hash: rescored.world_hash,
                corpus_vintage: rescored.corpus_vintage,
                scores: rescored.scores,
            }),
            Err(reason) => skipped.push(TrendSkippedDoc { run_id, reason }),
        }
    }

    Ok(TrendDoc {
        schema_version: JSONCMD_SCHEMA_VERSION,
        scenario: scenario_id,
        last: args.last as u64,
        basis: "mean-of-ok-repeats".to_string(),
        points,
        skipped,
    })
}

/// Re-score one record against the loaded truth (fingerprint-checked)
/// and reduce it to dimension-key → mean primary over its scored
/// repeats, returning the record's own world_hash and corpus vintage
/// alongside (the point's vintage fields must be what the run
/// recorded, not what the manifest says). Err carries the stable
/// reason code for `skipped`.
struct RescoredPoint {
    scores: BTreeMap<String, f64>,
    world_hash: String,
    corpus_vintage: Option<u64>,
}

fn score_against(path: &Path, manifest_truth: &model::Truth) -> Result<RescoredPoint, String> {
    let record = predicted::load_run(path).map_err(|_| "unreadable-record".to_string())?;
    if record.world_hash != manifest_truth.world_hash
        || record.manifest_sha256 != manifest_truth.manifest_sha256
    {
        return Err("vintage-mismatch".to_string());
    }
    let mut sums: BTreeMap<String, (f64, u64)> = BTreeMap::new();
    let mut scored = 0u64;
    for repeat in record.repeats.iter().filter(|repeat| repeat.is_ok()) {
        let predictions = predicted::predictions_from_repeat(repeat)
            .map_err(|_| "no-scoreable-repeats".to_string())?;
        // Same hard gate as the scorer: a wrong French tag is a live
        // regression, not a data point.
        if dims::french_lang_pin_failure(&predictions.asks).is_some() {
            return Err("french-lang-pin".to_string());
        }
        let card = dims::score(&predictions, manifest_truth);
        for spec in score_report::dimensions() {
            let entry = sums.entry(spec.key.to_string()).or_default();
            entry.0 += (spec.primary)(&card);
            entry.1 += 1;
        }
        scored += 1;
    }
    if scored == 0 {
        return Err("no-scoreable-repeats".to_string());
    }
    Ok(RescoredPoint {
        scores: sums
            .into_iter()
            .map(|(key, (sum, count))| (key, sum / count as f64))
            .collect(),
        world_hash: record.world_hash.clone(),
        corpus_vintage: record.corpus_vintage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsoncmd::TREND_USAGE;
    use crate::jsoncmd::{fixture, report_path_of};

    #[test]
    fn trend_args_default_and_cap_the_window() {
        let parsed = parse_trend_args(&["north".to_string()]).unwrap();
        assert_eq!(parsed.scenario, "north");
        assert_eq!(parsed.last, 20, "default window");
        let parsed =
            parse_trend_args(&["north".to_string(), "--last".to_string(), "5".to_string()])
                .unwrap();
        assert_eq!(parsed.last, 5);
        let parsed =
            parse_trend_args(&["north".to_string(), "--last".to_string(), "500".to_string()])
                .unwrap();
        assert_eq!(parsed.last, 20, "capped at the max");
        assert!(
            parse_trend_args(&["north".to_string(), "--last".to_string(), "0".to_string()])
                .is_err()
        );
        assert!(parse_trend_args(&["north".to_string(), "--last".to_string()]).is_err());
        assert!(parse_trend_args(&[]).is_err());
        assert!(TREND_USAGE.contains("--last"));
    }

    #[test]
    fn trend_orders_chronologically_caps_the_window_and_names_skips() {
        let eval_root = fixture::eval_root_with_scenario("trend");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        for (suffix, created, count) in [
            ("old", "2026-09-01T00:00:00Z", 1),
            ("mid", "2026-09-15T00:00:00Z", 3),
            ("new", "2026-10-01T00:00:00Z", 7),
        ] {
            let record = fixture::scoreable_record(&manifest, created, count, fixture::WORLD_HASH);
            let path = fixture::write_record(&runs_dir, &format!("jsonfix-{suffix}"), &record);
            std::fs::write(report_path_of(&path), "graded").unwrap();
        }
        // A graded run from another vintage: in the window, skipped
        // with a reason instead of silently dropped.
        let mismatch =
            fixture::scoreable_record(&manifest, "2026-10-02T00:00:00Z", 7, "someothervintage000");
        let mismatch_path = fixture::write_record(&runs_dir, "jsonfix-mismatch", &mismatch);
        std::fs::write(report_path_of(&mismatch_path), "graded").unwrap();
        // An ungraded run of the same scenario: invisible to trend.
        let ungraded =
            fixture::scoreable_record(&manifest, "2026-10-03T00:00:00Z", 7, fixture::WORLD_HASH);
        fixture::write_record(&runs_dir, "jsonfix-ungraded", &ungraded);
        // A graded run of another scenario: invisible to this trend.
        let mut other =
            fixture::scoreable_record(&manifest, "2026-10-04T00:00:00Z", 7, fixture::WORLD_HASH);
        other.scenario_id = "elsewhere".to_string();
        let other_path = fixture::write_record(&runs_dir, "elsewhere-1", &other);
        std::fs::write(report_path_of(&other_path), "graded").unwrap();

        let doc = trend_command(
            &eval_root,
            &runs_dir,
            &TrendArgs {
                scenario: "jsonfix".to_string(),
                last: 20,
            },
        )
        .unwrap();
        assert_eq!(doc.scenario, "jsonfix");
        assert_eq!(doc.last, 20);
        assert_eq!(
            doc.points
                .iter()
                .map(|point| point.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["jsonfix-old", "jsonfix-mid", "jsonfix-new"],
            "graded runs of the scenario, oldest → newest"
        );
        assert_eq!(doc.skipped.len(), 1);
        assert_eq!(doc.skipped[0].run_id, "jsonfix-mismatch");
        assert_eq!(doc.skipped[0].reason, "vintage-mismatch");
        let newest = &doc.points[2];
        assert_eq!(
            newest.scores.keys().collect::<Vec<_>>(),
            vec![
                "ask",
                "classification",
                "extraction",
                "matters",
                "resolution",
                "threading",
                "trust"
            ],
            "BTreeMap key order"
        );
        let ask = newest.scores["ask"];
        assert!(
            doc.points[0].scores["ask"] < ask,
            "ask improves as the count answer approaches the key"
        );

        let capped = trend_command(
            &eval_root,
            &runs_dir,
            &TrendArgs {
                scenario: "jsonfix".to_string(),
                last: 2,
            },
        )
        .unwrap();
        assert_eq!(
            capped
                .points
                .iter()
                .map(|point| point.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["jsonfix-new"],
            "--last 2 keeps only the newest two graded runs; one of them is the skip"
        );
        assert_eq!(capped.skipped.len(), 1);
        assert_eq!(capped.skipped[0].run_id, "jsonfix-mismatch");
        std::fs::remove_dir_all(&eval_root).unwrap();
    }

    /// Each point carries the corpus vintage its own run recorded —
    /// pre-vintage runs stay None, stamped runs ride their number —
    /// so the GUI can partition arrows by vintage.
    #[test]
    fn trend_points_carry_the_runs_corpus_vintage() {
        let eval_root = fixture::eval_root_with_scenario("trend-vintage");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        for (suffix, created, vintage) in [
            ("legacy", "2026-09-01T00:00:00Z", None),
            ("stamped", "2026-10-01T00:00:00Z", Some(3)),
        ] {
            let mut record = fixture::scoreable_record(&manifest, created, 7, fixture::WORLD_HASH);
            record.corpus_vintage = vintage;
            let path = fixture::write_record(&runs_dir, &format!("jsonfix-{suffix}"), &record);
            std::fs::write(report_path_of(&path), "graded").unwrap();
        }
        let doc = trend_command(
            &eval_root,
            &runs_dir,
            &TrendArgs {
                scenario: "jsonfix".to_string(),
                last: 20,
            },
        )
        .unwrap();
        let vintages: Vec<Option<u64>> = doc.points.iter().map(|p| p.corpus_vintage).collect();
        assert_eq!(vintages, vec![None, Some(3)], "oldest → newest");
        std::fs::remove_dir_all(&eval_root).unwrap();
    }
}
