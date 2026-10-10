//! `compare <run-a> <run-b>`: side-by-side deltas between two runs.
//! Numbers are always present, but a cross-vintage pair (different
//! world_hash or manifest_sha256 between the runs, or either run
//! recorded against a different vintage than the manifest it is
//! scored with here) is flagged `not_honest` — corpus remints change
//! the questions, so the deltas are structurally meaningless.

use super::docs::{
    CompareDimensionDoc, CompareDoc, CompareVintagesDoc, QuestionMovedDoc, VintageDoc,
    JSONCMD_SCHEMA_VERSION,
};
use super::report::verdict_word;
use super::{require_run_id, JsonCmdError};
use crate::score::{dims, predicted, report as score_report, truth};
use std::path::Path;

pub struct CompareArgs {
    pub run_a: String,
    pub run_b: String,
}

pub fn parse_compare_args(args: &[String]) -> Result<CompareArgs, String> {
    let mut positional: Vec<String> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .cloned()
        .collect();
    if args.iter().any(|arg| arg.starts_with("--")) {
        return Err("compare takes two run ids and no flags".to_string());
    }
    if positional.len() != 2 {
        return Err("expected exactly two run ids".to_string());
    }
    let run_b = positional.pop().expect("length checked above");
    let run_a = positional.pop().expect("length checked above");
    Ok(CompareArgs { run_a, run_b })
}

pub fn compare_command(
    runs_dir: &Path,
    eval_root: &Path,
    args: &CompareArgs,
) -> Result<CompareDoc, JsonCmdError> {
    let runs = super::list_run_refs(runs_dir);
    let ref_a = require_run_id(&args.run_a, &runs)?;
    let ref_b = require_run_id(&args.run_b, &runs)?;

    let side = |run_ref: &super::RunRef| -> Result<CompareSide, JsonCmdError> {
        let record = predicted::load_run(&run_ref.path)
            .map_err(|err| JsonCmdError::data(format!("cannot read run {}: {err}", run_ref.id)))?;
        let manifest_path = eval_root
            .join("scenarios")
            .join(&record.scenario_id)
            .join("manifest_eval.db");
        if !manifest_path.is_file() {
            return Err(JsonCmdError::data(format!(
                "scenario '{}' has no manifest at {} — the run cannot be scored",
                record.scenario_id,
                manifest_path.display()
            )));
        }
        let manifest_truth = truth::load_truth(&manifest_path)
            .map_err(|err| JsonCmdError::data(format!("cannot read manifest truth: {err}")))?;
        // Deliberately NOT fingerprint-gated: compare's job is to show
        // the numbers and flag the mismatch, not to refuse. The
        // scorer's French-language hard gate is enforced the same
        // way — a wrong French tag is a known regression, so the
        // numbers stay but the pair is marked not_honest.
        let mut first = None;
        let mut lang_pin_failed = false;
        for repeat in record.repeats.iter().filter(|repeat| repeat.is_ok()) {
            let Ok(predictions) = predicted::predictions_from_repeat(repeat) else {
                continue;
            };
            if dims::french_lang_pin_failure(&predictions.asks).is_some() {
                lang_pin_failed = true;
            }
            let (verdicts, _) = dims::ask_verdicts(&predictions, &manifest_truth);
            let card = dims::score(&predictions, &manifest_truth);
            first = Some((card, verdicts));
            break;
        }
        let (card, verdicts) = first.ok_or_else(|| {
            JsonCmdError::data(format!("run {} has no scoreable repeats", run_ref.id))
        })?;
        let vintage_matches_manifest = record.world_hash == manifest_truth.world_hash
            && record.manifest_sha256 == manifest_truth.manifest_sha256;
        Ok(CompareSide {
            run_id: run_ref.id.clone(),
            record,
            card,
            verdicts,
            vintage_matches_manifest,
            lang_pin_failed,
        })
    };

    let a = side(&ref_a)?;
    let b = side(&ref_b)?;
    if a.record.scenario_id != b.record.scenario_id {
        return Err(JsonCmdError::data(format!(
            "cannot compare runs of different scenarios ({} vs {}) — the questions differ",
            a.record.scenario_id, b.record.scenario_id
        )));
    }

    let vintage_mismatch = a.record.world_hash != b.record.world_hash
        || a.record.manifest_sha256 != b.record.manifest_sha256
        || !a.vintage_matches_manifest
        || !b.vintage_matches_manifest;
    let not_honest = (vintage_mismatch || a.lang_pin_failed || b.lang_pin_failed).then_some(true);

    let dimensions: Vec<CompareDimensionDoc> = score_report::dimensions()
        .iter()
        .map(|spec| {
            let score_a = (spec.primary)(&a.card);
            let score_b = (spec.primary)(&b.card);
            let delta = score_b - score_a;
            let direction = if delta > 1e-9 {
                "up"
            } else if delta < -1e-9 {
                "down"
            } else {
                "flat"
            };
            CompareDimensionDoc {
                key: spec.key.to_string(),
                label: spec.label.to_string(),
                score_a,
                score_b,
                delta,
                direction: direction.to_string(),
                lower_is_better: spec.lower_is_better,
            }
        })
        .collect();

    let verdicts_of = |side: &CompareSide| {
        side.verdicts
            .iter()
            .map(|verdict| (verdict.query_id.clone(), verdict_word(verdict)))
            .collect::<Vec<_>>()
    };
    let verdicts_a = verdicts_of(&a);
    let verdicts_b = verdicts_of(&b);
    let mut questions_moved = Vec::new();
    for (qid, _) in verdicts_a.iter().chain(verdicts_b.iter()) {
        if questions_moved
            .iter()
            .any(|moved: &QuestionMovedDoc| &moved.qid == qid)
        {
            continue;
        }
        let side_verdicts = |list: &[(String, String)]| {
            list.iter()
                .filter(|(id, _)| id == qid)
                .map(|(_, verdict)| verdict.clone())
                .collect::<Vec<_>>()
        };
        let a_list = side_verdicts(&verdicts_a);
        let b_list = side_verdicts(&verdicts_b);
        if a_list != b_list {
            questions_moved.push(QuestionMovedDoc {
                qid: qid.clone(),
                verdicts_a: a_list,
                verdicts_b: b_list,
            });
        }
    }

    Ok(CompareDoc {
        schema_version: JSONCMD_SCHEMA_VERSION,
        vintages: CompareVintagesDoc {
            a: VintageDoc {
                run_id: a.run_id.clone(),
                world_hash: a.record.world_hash.clone(),
                manifest_sha256: a.record.manifest_sha256.clone(),
            },
            b: VintageDoc {
                run_id: b.run_id.clone(),
                world_hash: b.record.world_hash.clone(),
                manifest_sha256: b.record.manifest_sha256.clone(),
            },
        },
        basis: "first-ok-repeat".to_string(),
        vintage_mismatch,
        not_honest,
        dimensions,
        questions_moved,
    })
}

struct CompareSide {
    run_id: String,
    record: crate::record::RunRecord,
    card: dims::Card,
    verdicts: Vec<dims::AskVerdict>,
    vintage_matches_manifest: bool,
    lang_pin_failed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsoncmd::fixture;
    use crate::jsoncmd::COMPARE_USAGE;

    fn arg_vec(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn compare_args_need_exactly_two_ids() {
        let parsed = parse_compare_args(&arg_vec(&["a", "b"])).unwrap();
        assert_eq!(parsed.run_a, "a");
        assert_eq!(parsed.run_b, "b");
        assert!(parse_compare_args(&arg_vec(&["a"])).is_err());
        assert!(parse_compare_args(&arg_vec(&["a", "b", "c"])).is_err());
        assert!(parse_compare_args(&arg_vec(&["a", "--wat"])).is_err());
        assert!(COMPARE_USAGE.contains("<run-a>"));
    }

    fn compare_args(a: &str, b: &str) -> CompareArgs {
        CompareArgs {
            run_a: a.to_string(),
            run_b: b.to_string(),
        }
    }

    /// A cross-vintage pair still gets numbers — flagged not_honest —
    /// and the question that moved between the runs is named with both
    /// verdict strings.
    #[test]
    fn cross_vintage_compare_flags_not_honest_and_numbers_stay() {
        let eval_root = fixture::eval_root_with_scenario("compare-mismatch");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        let a =
            fixture::scoreable_record(&manifest, "2026-10-01T00:00:00Z", 5, fixture::WORLD_HASH);
        fixture::write_record(&runs_dir, "jsonfix-a", &a);
        let b = fixture::scoreable_record(
            &manifest,
            "2026-10-02T00:00:00Z",
            fixture::EXPECTED_COUNT,
            "someothervintage000",
        );
        fixture::write_record(&runs_dir, "jsonfix-b", &b);

        let doc = compare_command(
            &runs_dir,
            &eval_root,
            &compare_args("jsonfix-a", "jsonfix-b"),
        )
        .unwrap();
        assert!(doc.vintage_mismatch);
        assert_eq!(doc.not_honest, Some(true));
        assert_eq!(doc.vintages.a.world_hash, fixture::WORLD_HASH);
        assert_eq!(doc.vintages.b.world_hash, "someothervintage000");

        assert_eq!(doc.dimensions.len(), 7, "numbers always present");
        let ask = doc
            .dimensions
            .iter()
            .find(|dimension| dimension.key == "ask")
            .unwrap();
        assert!((ask.score_a - 2.0 / 3.0).abs() < 1e-9);
        assert!((ask.score_b - 1.0).abs() < 1e-9);
        assert!((ask.delta - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(ask.direction, "up");
        let trust = doc
            .dimensions
            .iter()
            .find(|dimension| dimension.key == "trust")
            .unwrap();
        assert!(trust.lower_is_better);
        assert_eq!(trust.direction, "flat");

        assert_eq!(doc.questions_moved.len(), 1);
        let moved = &doc.questions_moved[0];
        assert_eq!(moved.qid, "q_count");
        assert_eq!(moved.verdicts_a, vec!["incorrect".to_string()]);
        assert_eq!(moved.verdicts_b, vec!["correct".to_string()]);
        std::fs::remove_dir_all(&eval_root).unwrap();
    }

    /// A same-vintage pair (both matching the current manifest) stays
    /// honest: no not_honest field, numbers present.
    #[test]
    fn same_vintage_compare_stays_honest() {
        let eval_root = fixture::eval_root_with_scenario("compare-honest");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        let a =
            fixture::scoreable_record(&manifest, "2026-10-01T00:00:00Z", 5, fixture::WORLD_HASH);
        fixture::write_record(&runs_dir, "jsonfix-a", &a);
        let b = fixture::scoreable_record(
            &manifest,
            "2026-10-02T00:00:00Z",
            fixture::EXPECTED_COUNT,
            fixture::WORLD_HASH,
        );
        fixture::write_record(&runs_dir, "jsonfix-b", &b);

        let doc = compare_command(
            &runs_dir,
            &eval_root,
            &compare_args("jsonfix-a", "jsonfix-b"),
        )
        .unwrap();
        assert!(!doc.vintage_mismatch);
        assert_eq!(doc.not_honest, None);
        let json = serde_json::to_value(&doc).unwrap();
        assert!(json.get("not_honest").is_none());
        assert_eq!(doc.dimensions.len(), 7);
        std::fs::remove_dir_all(&eval_root).unwrap();
    }
}
