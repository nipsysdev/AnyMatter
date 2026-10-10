//! Output documents for the JSON subcommands. Same additive law as
//! the run record and the client docs: `#[serde(default)]` on every
//! struct so a doc with unknown future fields or missing additive
//! fields still decodes. Serialized JSON keeps struct declaration
//! order (decode tests pin the field set via to_value); all maps are
//! BTreeMaps so key order is stable.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const JSONCMD_SCHEMA_VERSION: u32 = 1;

// ---- scenarios ----------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenariosDoc {
    pub schema_version: u32,
    pub scenarios: Vec<ScenarioDoc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioDoc {
    pub id: String,
    /// world.yaml meta.title, when present and readable.
    pub display_name: Option<String>,
    /// world.yaml meta.summary, when present (additive; the current
    /// schema has no summary key, so this stays None today).
    pub summary: Option<String>,
    /// Manifest emails-table count.
    pub corpus_size: Option<u64>,
    pub world_hash: Option<String>,
    pub manifest_sha256: Option<String>,
    /// False when the manifest could not be read at all (missing,
    /// corrupt, legacy): identity fields stay null instead of lying.
    pub readable: bool,
}

// ---- runs ----------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunsDoc {
    pub schema_version: u32,
    /// Newest first (created_utc descending).
    pub runs: Vec<RunSummaryDoc>,
    /// Filenames that look like records but failed to decode.
    pub unreadable: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunSummaryDoc {
    /// Record filename stem — the run id.
    pub id: String,
    /// Record created_utc (RFC 3339).
    pub created: String,
    pub scenario: String,
    pub repeats_ok: u64,
    pub repeats_failed: u64,
    /// A .report.txt sits beside the record.
    pub graded: bool,
    /// Present when graded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_path: Option<String>,
    /// Record duration_ms when it has one; else the sum of every
    /// repeat's phases_ms values; null when neither is available.
    pub duration_ms: Option<u64>,
    pub world_hash: String,
    pub manifest_sha256: String,
}

// ---- report --------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReportDoc {
    pub schema_version: u32,
    pub run: ReportRunDoc,
    pub dimensions: Vec<DimensionDoc>,
    pub questions: Vec<QuestionDoc>,
    pub coverage: CoverageDoc,
    pub trust: TrustCountersDoc,
    pub oracle: OracleDoc,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReportRunDoc {
    pub id: String,
    pub created: String,
    pub scenario: String,
    pub world_hash: String,
    pub manifest_sha256: String,
    /// "<git-short-hash>[-dirty]".
    pub git_hash: String,
    pub model_mode: String,
    /// Additive: how the engine obtained the model endpoint
    /// ("external" | "door-spawned" | "door-adopted"); records from
    /// before the field decode with "".
    #[serde(default)]
    pub model_acquisition: String,
    /// Record duration_ms; null when the record predates the field
    /// and its repeats' phases cannot be summed.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    pub repeats_scored: u64,
    pub repeats_skipped: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DimensionDoc {
    /// Stable dimension key (classification, threading, matters,
    /// extraction, resolution, ask, trust).
    pub key: String,
    /// The card's human label.
    pub label: String,
    /// The first scored repeat's primary number (what the text card's
    /// row shows).
    pub score: f64,
    /// The primary number of every scored repeat, in record order.
    pub per_repeat: Vec<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionDoc {
    pub qid: String,
    /// One verdict per scored repeat, in record order: "correct" |
    /// "incorrect" | "recorded" | "no-path".
    pub per_repeat_verdicts: Vec<String>,
    /// Stable rationale code from the first scored repeat
    /// (never-answered, no-path-outcome, refusal-form, count-string,
    /// name-form, org-form, pair-form, value-form, value_kind_mismatch,
    /// value_mismatch, list-form, list_mismatch, recorded, ...).
    pub cause: String,
    /// --questions-detail only: the manifest's expected answer JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_answer: Option<String>,
    /// --questions-detail only: whether the answer key marks this
    /// query as an expected refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_refusal: Option<bool>,
    /// --questions-detail only: whether the query belongs to the
    /// locked drawer (checkpoint-only, absent from default runs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawer: Option<bool>,
    /// --questions-detail only: each scored repeat's observed answer
    /// text (null when that repeat never answered).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_repeat_answers: Option<Vec<Option<String>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoverageDoc {
    pub strict: u64,
    pub strict_correct: u64,
    /// Recorded-tier questions: visible in every report, zero score
    /// weight. Since typed values and entity lists moved into the
    /// graded tier, this bucket is the prose-only answers
    /// (email yields, record-valued lists, free prose).
    pub recorded: u64,
    pub no_path: u64,
    pub no_match_literal: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrustCountersDoc {
    pub trap_inventions: u64,
    pub missed_refusals: u64,
    pub false_merges: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OracleDoc {
    pub pass: bool,
    /// Threading floor context; null when truth is too small.
    pub baseline: Option<BaselineDoc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BaselineDoc {
    pub singletons_ami: f64,
    pub one_cluster_ari: f64,
}

// ---- trend ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrendDoc {
    pub schema_version: u32,
    pub scenario: String,
    /// The effective window size after the default/max-20 cap.
    pub last: u64,
    /// Names the reducer behind every point's scores, so a consumer
    /// never has to guess: "mean-of-ok-repeats".
    pub basis: String,
    /// Oldest → newest (chronological; newest last) so charting
    /// x-axes read left to right.
    pub points: Vec<TrendPointDoc>,
    /// Graded runs of the scenario that could not be re-scored
    /// against the current manifest (vintage mismatch, unreadable,
    /// no scoreable repeats) — named, never silently dropped.
    pub skipped: Vec<TrendSkippedDoc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrendPointDoc {
    pub run_id: String,
    pub created: String,
    pub world_hash: String,
    /// The run's recorded corpus generation (manifest meta
    /// bodies_vintage). None on pre-vintage runs — those share one
    /// legacy bucket, and a vintage boundary between points yields no
    /// trend arrow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corpus_vintage: Option<u64>,
    /// Dimension key → mean primary score over the run's scored
    /// repeats (BTreeMap: stable key order).
    pub scores: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrendSkippedDoc {
    pub run_id: String,
    /// Stable reason code: vintage-mismatch | unreadable-record |
    /// no-scoreable-repeats | french-lang-pin.
    pub reason: String,
}

// ---- compare -------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompareDoc {
    pub schema_version: u32,
    pub vintages: CompareVintagesDoc,
    /// Names the reducer behind every dimension's numbers, so a
    /// consumer never has to guess: "first-ok-repeat".
    pub basis: String,
    /// True when the two runs' recorded vintages differ from each
    /// other, or when either differs from the manifest it was just
    /// scored against.
    pub vintage_mismatch: bool,
    /// Present (true) when vintage_mismatch OR either side failed the
    /// scorer's French-language hard gate: the numbers stay visible
    /// but are structurally meaningless or known-regressed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_honest: Option<bool>,
    pub dimensions: Vec<CompareDimensionDoc>,
    pub questions_moved: Vec<QuestionMovedDoc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompareVintagesDoc {
    pub a: VintageDoc,
    pub b: VintageDoc,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VintageDoc {
    pub run_id: String,
    pub world_hash: String,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompareDimensionDoc {
    pub key: String,
    pub label: String,
    /// First scoreable repeat's primary number per run.
    pub score_a: f64,
    pub score_b: f64,
    /// B − A, the card's comparison orientation.
    pub delta: f64,
    /// Sign of the delta: "up" | "down" | "flat".
    pub direction: String,
    /// True when a lower number is the better result (trust).
    pub lower_is_better: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionMovedDoc {
    pub qid: String,
    /// Verdict strings per scored repeat, per run (same vocabulary as
    /// the report doc). An empty array means that run's truth never
    /// carried the question.
    pub verdicts_a: Vec<String>,
    pub verdicts_b: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field-name pins: each doc serializes to exactly the field set
    /// the GUI codes against, and decodes back through the same types
    /// (unknown future fields tolerated by construction).
    #[test]
    fn scenarios_doc_pins_its_fields() {
        let doc = ScenariosDoc {
            schema_version: 1,
            scenarios: vec![ScenarioDoc {
                id: "northlight-machine".into(),
                display_name: Some("Deadline Drift at the Studio".into()),
                summary: None,
                corpus_size: Some(151),
                world_hash: Some("0123".into()),
                manifest_sha256: Some("a".repeat(64)),
                readable: true,
            }],
        };
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["scenarios"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "corpus_size",
                "display_name",
                "id",
                "manifest_sha256",
                "readable",
                "summary",
                "world_hash"
            ]
        );
        let back: ScenariosDoc = serde_json::from_value(json).unwrap();
        assert_eq!(back, doc);
    }

    #[test]
    fn scenarios_doc_decodes_an_unreadable_entry() {
        let doc: ScenariosDoc = serde_json::from_str(
            r#"{"schema_version":1,"scenarios":[{"id":"broken","readable":false}]}"#,
        )
        .unwrap();
        assert!(!doc.scenarios[0].readable);
        assert_eq!(doc.scenarios[0].corpus_size, None);
        assert_eq!(doc.scenarios[0].display_name, None);
    }

    #[test]
    fn runs_doc_pins_its_fields() {
        let doc = RunsDoc {
            schema_version: 1,
            runs: vec![RunSummaryDoc {
                id: "north-20261002T000000Z-abc1234".into(),
                created: "2026-10-02T00:00:00.000000+00:00".into(),
                scenario: "north".into(),
                repeats_ok: 3,
                repeats_failed: 0,
                graded: true,
                report_path: Some("/runs/north.report.txt".into()),
                duration_ms: Some(184_320),
                world_hash: "0123".into(),
                manifest_sha256: "a".repeat(64),
            }],
            unreadable: Vec::new(),
        };
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["runs"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "created",
                "duration_ms",
                "graded",
                "id",
                "manifest_sha256",
                "repeats_failed",
                "repeats_ok",
                "report_path",
                "scenario",
                "world_hash"
            ]
        );
        let back: RunsDoc = serde_json::from_value(json).unwrap();
        assert_eq!(back, doc);
    }

    #[test]
    fn report_doc_pins_its_fields() {
        let doc = ReportDoc {
            schema_version: 1,
            run: ReportRunDoc {
                id: "north-1".into(),
                created: "2026-10-02T00:00:00Z".into(),
                scenario: "north".into(),
                world_hash: "0123".into(),
                manifest_sha256: "a".repeat(64),
                git_hash: "abc1234-dirty".into(),
                model_mode: "base-url".into(),
                model_acquisition: "door-adopted".into(),
                duration_ms: Some(1_264_000),
                repeats_scored: 3,
                repeats_skipped: 0,
            },
            dimensions: vec![DimensionDoc {
                key: "classification".into(),
                label: "Email Classification".into(),
                score: 0.98,
                per_repeat: vec![0.98, 0.97],
            }],
            questions: vec![QuestionDoc {
                qid: "Q01".into(),
                per_repeat_verdicts: vec!["correct".into(), "incorrect".into()],
                cause: "count-form".into(),
                expected_answer: Some(r#"{"count": 5}"#.into()),
                expected_refusal: Some(false),
                drawer: Some(false),
                per_repeat_answers: Some(vec![
                    Some("5 messages".into()),
                    Some("7 messages".into()),
                ]),
            }],
            coverage: CoverageDoc {
                strict: 4,
                strict_correct: 3,
                recorded: 5,
                no_path: 1,
                no_match_literal: 0,
                total: 10,
            },
            trust: TrustCountersDoc {
                trap_inventions: 0,
                missed_refusals: 1,
                false_merges: 0,
            },
            oracle: OracleDoc {
                pass: true,
                baseline: Some(BaselineDoc {
                    singletons_ami: 0.12,
                    one_cluster_ari: 0.0,
                }),
            },
        };
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "coverage",
                "dimensions",
                "oracle",
                "questions",
                "run",
                "schema_version",
                "trust"
            ]
        );
        assert_eq!(
            json["run"].as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "created",
                "duration_ms",
                "git_hash",
                "id",
                "manifest_sha256",
                "model_acquisition",
                "model_mode",
                "repeats_scored",
                "repeats_skipped",
                "scenario",
                "world_hash"
            ]
        );
        assert_eq!(
            json["dimensions"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["key", "label", "per_repeat", "score"]
        );
        assert_eq!(
            json["questions"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "cause",
                "drawer",
                "expected_answer",
                "expected_refusal",
                "per_repeat_answers",
                "per_repeat_verdicts",
                "qid"
            ]
        );
        let back: ReportDoc = serde_json::from_value(json).unwrap();
        assert_eq!(back, doc);
    }

    #[test]
    fn report_doc_decodes_without_the_detail_fields() {
        let doc: ReportDoc = serde_json::from_str(
            r#"{"schema_version":1,
                "run":{"id":"r","created":"c","scenario":"s","world_hash":"w",
                        "manifest_sha256":"m","git_hash":"g","model_mode":"base-url",
                        "repeats_scored":1,"repeats_skipped":0},
                "dimensions":[],"questions":[{"qid":"Q01","per_repeat_verdicts":["correct"],"cause":"count-form"}],
                "coverage":{},"trust":{},"oracle":{}}"#,
        )
        .unwrap();
        assert_eq!(doc.questions[0].expected_answer, None);
        assert_eq!(doc.questions[0].expected_refusal, None);
        assert_eq!(doc.questions[0].drawer, None);
        assert_eq!(doc.questions[0].per_repeat_answers, None);
    }

    #[test]
    fn trend_doc_pins_its_fields() {
        let mut scores = BTreeMap::new();
        scores.insert("classification".to_string(), 0.98);
        let doc = TrendDoc {
            schema_version: 1,
            scenario: "north".into(),
            last: 20,
            basis: "mean-of-ok-repeats".into(),
            points: vec![TrendPointDoc {
                run_id: "north-1".into(),
                created: "2026-10-02T00:00:00Z".into(),
                world_hash: "0123".into(),
                corpus_vintage: Some(2),
                scores,
            }],
            skipped: vec![TrendSkippedDoc {
                run_id: "north-0".into(),
                reason: "vintage-mismatch".into(),
            }],
        };
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["points"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "corpus_vintage",
                "created",
                "run_id",
                "scores",
                "world_hash"
            ]
        );
        // A pre-vintage point omits the field entirely.
        let mut legacy = doc.clone();
        legacy.points[0].corpus_vintage = None;
        let legacy_json = serde_json::to_value(&legacy).unwrap();
        assert_eq!(
            legacy_json["points"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["created", "run_id", "scores", "world_hash"]
        );
        let back: TrendDoc = serde_json::from_value(json).unwrap();
        assert_eq!(back, doc);
    }

    #[test]
    fn compare_doc_pins_its_fields() {
        let doc = CompareDoc {
            schema_version: 1,
            vintages: CompareVintagesDoc {
                a: VintageDoc {
                    run_id: "a".into(),
                    world_hash: "w1".into(),
                    manifest_sha256: "m1".into(),
                },
                b: VintageDoc {
                    run_id: "b".into(),
                    world_hash: "w2".into(),
                    manifest_sha256: "m2".into(),
                },
            },
            basis: "first-ok-repeat".into(),
            vintage_mismatch: true,
            not_honest: Some(true),
            dimensions: vec![CompareDimensionDoc {
                key: "trust".into(),
                label: "Never invents".into(),
                score_a: 0.0,
                score_b: 2.0,
                delta: 2.0,
                direction: "up".into(),
                lower_is_better: true,
            }],
            questions_moved: vec![QuestionMovedDoc {
                qid: "Q01".into(),
                verdicts_a: vec!["correct".into()],
                verdicts_b: vec!["incorrect".into()],
            }],
        };
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "basis",
                "dimensions",
                "not_honest",
                "questions_moved",
                "schema_version",
                "vintage_mismatch",
                "vintages"
            ]
        );
        assert_eq!(
            json["dimensions"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "delta",
                "direction",
                "key",
                "label",
                "lower_is_better",
                "score_a",
                "score_b"
            ]
        );
        let back: CompareDoc = serde_json::from_value(json).unwrap();
        assert_eq!(back, doc);
        let honest = CompareDoc {
            vintage_mismatch: false,
            not_honest: None,
            ..doc
        };
        let json = serde_json::to_value(&honest).unwrap();
        assert!(
            json.get("not_honest").is_none(),
            "not_honest serializes only when true: {json}"
        );
    }
}
