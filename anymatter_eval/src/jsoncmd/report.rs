//! `report <run-id>`: the score card as structured data, computed by
//! the scoring pipeline's own internals (never re-implemented here).
//! `--questions-detail` joins the manifest's answer key AT READ TIME
//! to add expected answers and per-repeat observed answers. Expected
//! answers reach stdout through two doors and no third: the detail
//! JSON, and the text report's recorded-tier section (recorded
//! questions only — strict answers never leave the scoring path). They
//! never enter the run record.

use super::docs::{
    BaselineDoc, CoverageDoc, DimensionDoc, OracleDoc, QuestionDoc, ReportDoc, ReportRunDoc,
    TrustCountersDoc, JSONCMD_SCHEMA_VERSION,
};
use super::{require_run_id, JsonCmdError};
use crate::score::{dims, predicted, report as score_report, run as score_run, truth};
use std::path::Path;

pub struct ReportArgs {
    pub run_id: String,
    pub questions_detail: bool,
}

pub fn parse_report_args(args: &[String]) -> Result<ReportArgs, String> {
    let mut parsed = ReportArgs {
        run_id: String::new(),
        questions_detail: false,
    };
    for arg in args {
        match arg.as_str() {
            "--questions-detail" => parsed.questions_detail = true,
            run_id if !run_id.starts_with("--") => {
                if !parsed.run_id.is_empty() {
                    return Err("expected exactly one run id".to_string());
                }
                parsed.run_id = run_id.to_string();
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if parsed.run_id.is_empty() {
        return Err("a run id is required".to_string());
    }
    Ok(parsed)
}

pub fn report_command(
    runs_dir: &Path,
    eval_root: &Path,
    args: &ReportArgs,
) -> Result<ReportDoc, JsonCmdError> {
    let runs = super::list_run_refs(runs_dir);
    let run_ref = require_run_id(&args.run_id, &runs)?;
    let record = predicted::load_run(&run_ref.path)
        .map_err(|err| JsonCmdError::data(format!("cannot read run {}: {err}", run_ref.id)))?;
    let manifest_path = eval_root
        .join("scenarios")
        .join(&record.scenario_id)
        .join("manifest_eval.db");
    if !manifest_path.is_file() {
        return Err(JsonCmdError::data(format!(
            "scenario '{}' has no manifest at {} — the run cannot be re-scored",
            record.scenario_id,
            manifest_path.display()
        )));
    }
    let scored = score_run::score_run_structured(&run_ref.path, &manifest_path)
        .map_err(|err| JsonCmdError::data(format!("cannot score run {}: {err}", run_ref.id)))?;
    let manifest_truth = truth::load_truth(&manifest_path)
        .map_err(|err| JsonCmdError::data(format!("cannot read manifest truth: {err}")))?;

    let run = &scored.run;
    let first = &scored.repeats[0];
    let dims_table = score_report::dimensions();

    let dimensions: Vec<DimensionDoc> = dims_table
        .iter()
        .map(|spec| DimensionDoc {
            key: spec.key.to_string(),
            label: spec.label.to_string(),
            score: (spec.primary)(&first.card),
            per_repeat: scored
                .repeats
                .iter()
                .map(|scored_repeat| (spec.primary)(&scored_repeat.card))
                .collect(),
        })
        .collect();

    let questions: Vec<QuestionDoc> = first
        .ask_verdicts
        .iter()
        .enumerate()
        .map(|(verdict_index, first_verdict)| {
            let mut doc = QuestionDoc {
                qid: first_verdict.query_id.clone(),
                per_repeat_verdicts: scored
                    .repeats
                    .iter()
                    .map(|scored_repeat| {
                        verdict_word(
                            scored_repeat
                                .ask_verdicts
                                .get(verdict_index)
                                .expect("every repeat's verdicts follow the same truth order"),
                        )
                    })
                    .collect(),
                cause: first_verdict.cause.clone(),
                ..QuestionDoc::default()
            };
            if args.questions_detail {
                // THE JOIN: expected answers live in the manifest and
                // reach stdout here — nowhere else, never on disk.
                if let Some(query) = manifest_truth
                    .queries
                    .iter()
                    .find(|query| query.query_id == first_verdict.query_id)
                {
                    doc.expected_answer = query.answer_json.as_ref().map(|json| json.to_string());
                    doc.expected_refusal = Some(query.refusal);
                    doc.drawer = Some(query.drawer);
                }
                doc.per_repeat_answers = Some(
                    scored
                        .repeats
                        .iter()
                        .map(|scored_repeat| {
                            run.repeats
                                .iter()
                                .find(|repeat| repeat.index == scored_repeat.index)
                                .and_then(|repeat| {
                                    repeat
                                        .asks
                                        .iter()
                                        .find(|ask| ask.query_id == first_verdict.query_id)
                                        .and_then(|ask| ask.answer.clone())
                                })
                        })
                        .collect(),
                );
            }
            doc
        })
        .collect();

    let ask = &first.card.ask;
    let trust = &first.card.trust;
    Ok(ReportDoc {
        schema_version: JSONCMD_SCHEMA_VERSION,
        run: ReportRunDoc {
            id: run_ref.id.clone(),
            created: run.created_utc.clone(),
            scenario: manifest_truth.scenario_id.clone(),
            world_hash: run.world_hash.clone(),
            manifest_sha256: run.manifest_sha256.clone(),
            git_hash: format!(
                "{}{}",
                run.config.git_short_hash,
                if run.config.dirty { "-dirty" } else { "" }
            ),
            model_mode: run.config.model_mode.clone(),
            model_acquisition: run.config.model_acquisition.clone(),
            duration_ms: super::runs::effective_duration_ms(run),
            repeats_scored: scored.repeats.len() as u64,
            repeats_skipped: scored.skipped_repeats as u64,
        },
        dimensions,
        questions,
        coverage: CoverageDoc {
            strict: ask.strict_total as u64,
            strict_correct: ask.strict_correct as u64,
            recorded: ask.recorded as u64,
            no_path: ask.no_path as u64,
            no_match_literal: ask.no_match_literal as u64,
            total: ask.strict_total as u64 + ask.recorded as u64 + ask.no_path as u64,
        },
        trust: TrustCountersDoc {
            trap_inventions: trust.trap_inventions as u64,
            missed_refusals: trust.missed_refusals as u64,
            false_merges: trust.false_merges as u64,
        },
        oracle: OracleDoc {
            pass: scored.oracle_pass,
            baseline: score_run::baselines(&manifest_truth).map(
                |(singletons_ami, one_cluster_ari)| BaselineDoc {
                    singletons_ami,
                    one_cluster_ari,
                },
            ),
        },
    })
}

/// The report/compare vocabulary for one verdict: "no-path" wins over
/// grading, then correct/incorrect/recorded.
pub fn verdict_word(verdict: &dims::AskVerdict) -> String {
    if verdict.no_path {
        "no-path".to_string()
    } else {
        match verdict.graded {
            Some(true) => "correct".to_string(),
            Some(false) => "incorrect".to_string(),
            None => "recorded".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsoncmd::fixture;
    use crate::jsoncmd::REPORT_USAGE;

    fn report_args(run_id: &str, detail: bool) -> ReportArgs {
        ReportArgs {
            run_id: run_id.to_string(),
            questions_detail: detail,
        }
    }

    #[test]
    fn report_args_parse_the_detail_flag() {
        let parsed = parse_report_args(&["run-1".to_string()]).unwrap();
        assert_eq!(parsed.run_id, "run-1");
        assert!(!parsed.questions_detail);
        let parsed =
            parse_report_args(&["run-1".to_string(), "--questions-detail".to_string()]).unwrap();
        assert!(parsed.questions_detail);
        assert!(parse_report_args(&[]).is_err());
        assert!(parse_report_args(&["--questions-detail".to_string()]).is_err());
        assert!(parse_report_args(&["a".to_string(), "b".to_string()]).is_err());
        assert!(parse_report_args(&["a".to_string(), "--wat".to_string()]).is_err());
        assert!(REPORT_USAGE.contains("--questions-detail"));
    }

    /// The law, end to end on disk: the detail join puts the answer key
    /// in stdout JSON, the report's recorded section carries its
    /// expected side, and the run record never carries one — strict
    /// answers stay out of every stored artifact.
    #[test]
    fn detail_join_exposes_answers_in_json_only() {
        let eval_root = fixture::eval_root_with_scenario("detail");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        let record =
            fixture::scoreable_record(&manifest, "2026-10-01T00:00:00Z", 5, fixture::WORLD_HASH);
        let record_path =
            fixture::write_record(&runs_dir, "jsonfix-20261001T000000Z-abc1234", &record);

        let outcome = score_run::score_run(
            &record_path,
            &manifest,
            &score_run::ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap();
        let report_text = std::fs::read_to_string(&outcome.report_path).unwrap();
        let record_text = std::fs::read_to_string(&record_path).unwrap();

        let plain = report_command(&runs_dir, &eval_root, &report_args("jsonfix", false)).unwrap();
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(
            !plain_json.contains(r#""count":7"#) && !plain_json.contains("expected_answer"),
            "no expected answers without the detail flag: {plain_json}"
        );

        let detail = report_command(&runs_dir, &eval_root, &report_args("jsonfix", true)).unwrap();
        let detail_json = serde_json::to_string(&detail).unwrap();
        assert!(detail_json.contains(r#""expected_answer":"{\"count\":7}""#));
        assert!(detail_json.contains(r#""expected_answer":"{\"value\":\"2026-03-02\"}""#));
        assert!(
            detail_json.contains(r#"\"topic\":\"loft redesign\""#),
            "the prose expected answer joined: {detail_json}"
        );

        // The report's recorded section shows the recorded question's
        // expected answer beside the actual one; the strict count key
        // stays out of every stored artifact, and the run record never
        // carries any expected answer.
        assert!(
            report_text.contains("q_prose expected") && report_text.contains("loft redesign"),
            "the recorded section lists expected vs actual:\n{report_text}"
        );
        assert!(!report_text.contains(r#""count":7"#));
        assert!(!record_text.contains(r#""count":7"#));
        assert!(
            !record_text.contains(r#""topic""#),
            "the prose expected answer never reaches the run record"
        );

        let question = |qid: &str| {
            detail
                .questions
                .iter()
                .find(|question| question.qid == qid)
                .unwrap_or_else(|| panic!("missing {qid}"))
        };
        let count = question("q_count");
        assert_eq!(count.per_repeat_verdicts, vec!["incorrect".to_string()]);
        assert_eq!(count.cause, "count-form");
        assert_eq!(count.expected_answer.as_deref(), Some(r#"{"count":7}"#));
        assert_eq!(count.expected_refusal, Some(false));
        assert_eq!(
            count.per_repeat_answers.as_deref(),
            Some(&[Some("5 messages in your indexed mail.".to_string())][..])
        );
        let trap = question("q_trap");
        assert_eq!(trap.per_repeat_verdicts, vec!["correct".to_string()]);
        assert_eq!(trap.cause, "refusal-form");
        assert_eq!(trap.expected_refusal, Some(true));
        // The typed value survives the jsoncmd path end to end: the
        // envelope's date payload grades the question and the detail
        // doc carries the gold value string.
        let value = question("q_value");
        assert_eq!(value.per_repeat_verdicts, vec!["correct".to_string()]);
        assert_eq!(value.cause, "value-form");
        assert_eq!(
            value.expected_answer.as_deref(),
            Some(r#"{"value":"2026-03-02"}"#)
        );
        assert_eq!(value.expected_refusal, Some(false));
        let recorded = question("q_prose");
        assert_eq!(recorded.per_repeat_verdicts, vec!["recorded".to_string()]);
        assert_eq!(recorded.cause, "recorded");

        assert_eq!(
            detail
                .dimensions
                .iter()
                .map(|dimension| dimension.key.as_str())
                .collect::<Vec<_>>(),
            vec![
                "classification",
                "threading",
                "matters",
                "extraction",
                "resolution",
                "ask",
                "trust"
            ]
        );
        let ask = detail
            .dimensions
            .iter()
            .find(|dimension| dimension.key == "ask")
            .unwrap();
        assert!(
            (ask.score - 2.0 / 3.0).abs() < 1e-9,
            "2 of 3 strict correct"
        );
        assert_eq!(detail.run.repeats_scored, 1);
        assert_eq!(detail.coverage.strict, 3);
        assert_eq!(detail.coverage.recorded, 1);
        assert_eq!(detail.run.git_hash, "abc1234");
        assert_eq!(detail.run.scenario, fixture::SCENARIO);
        std::fs::remove_dir_all(&eval_root).unwrap();
    }

    #[test]
    fn report_resolves_run_id_prefixes_and_fails_with_lists() {
        let eval_root = fixture::eval_root_with_scenario("resolve");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        for (id, created) in [
            ("jsonfix-alpha-1", "2026-10-01T00:00:00Z"),
            ("jsonfix-alpha-2", "2026-10-02T00:00:00Z"),
        ] {
            let record = fixture::scoreable_record(&manifest, created, 5, fixture::WORLD_HASH);
            fixture::write_record(&runs_dir, id, &record);
        }

        let err = report_command(&runs_dir, &eval_root, &report_args("jsonfix-alpha", false))
            .unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(
            err.message.contains("jsonfix-alpha-1, jsonfix-alpha-2"),
            "ambiguous lists candidates: {}",
            err.message
        );

        let err = report_command(&runs_dir, &eval_root, &report_args("ghost", false)).unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(err
            .message
            .contains("available runs: jsonfix-alpha-1, jsonfix-alpha-2"));

        let doc = report_command(
            &runs_dir,
            &eval_root,
            &report_args("jsonfix-alpha-2", false),
        )
        .unwrap();
        assert_eq!(doc.run.id, "jsonfix-alpha-2", "exact id wins");
        std::fs::remove_dir_all(&eval_root).unwrap();
    }

    #[test]
    fn report_names_a_missing_scenario_manifest() {
        let eval_root = fixture::eval_root_with_scenario("missing-manifest");
        let runs_dir = eval_root.join("runs");
        let manifest = fixture::manifest_path(&eval_root);
        let record =
            fixture::scoreable_record(&manifest, "2026-10-01T00:00:00Z", 5, fixture::WORLD_HASH);
        fixture::write_record(&runs_dir, "jsonfix-1", &record);
        std::fs::remove_file(&manifest).unwrap();

        let err =
            report_command(&runs_dir, &eval_root, &report_args("jsonfix-1", false)).unwrap_err();
        assert_eq!(err.exit, 1);
        assert!(err.message.contains("no manifest"), "{}", err.message);
        std::fs::remove_dir_all(&eval_root).unwrap();
    }
}
