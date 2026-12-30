//! The scoring pipeline entry point: loads a run record plus the manifest's truth, fingerprint-checks them
//! against each other, runs the oracle self-test, scores every ok repeat, optionally compares a second run
//! version with paired re-draws, and renders + writes the plain-text report card. Deterministic: no clock, and
//! the only randomness is the fixed comparison seed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::metrics::{adjusted_mutual_information, adjusted_rand_index};
use super::{classes, dims, model, oracle, predicted, report, stats, truth};
use crate::record::RunRecord;

/// Fixed seed for the paired comparison so the same inputs always produce the same report, byte for byte.
const COMPARE_SEED: u64 = 0x5EED_000C;

pub struct ScoreOptions {
    /// Paired re-draw count when comparing versions.
    pub draws: usize,
    /// Second run record (version B) to compare against this run (A).
    pub compare: Option<RunRecord>,
    /// Report file override; defaults next to the run record.
    pub out_path: Option<PathBuf>,
}

#[derive(Debug)]
pub struct ScoreOutcome {
    pub report: String,
    pub report_path: PathBuf,
    pub oracle_pass: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ScoreError {
    #[error("cannot load the run record: {0}")]
    RecordLoad(#[source] predicted::PredictedError),
    #[error("cannot load the manifest truth: {0}")]
    TruthLoad(#[source] truth::TruthError),
    #[error("world_hash mismatch: run says {run}, manifest says {manifest}")]
    WorldHashMismatch { run: String, manifest: String },
    #[error("manifest_sha256 mismatch: run says {run}, manifest file hashes to {manifest}")]
    ManifestShaMismatch { run: String, manifest: String },
    #[error("no scoreable repeats: every repeat failed or carried no labels")]
    NoScoreableRepeats,
    #[error(
        "repeat {repeat}: the French query ({query}) must carry lang \"{want}\" in its answer form \
         but says {got:?} — live language tagging regressed"
    )]
    FrenchLangPin {
        repeat: usize,
        query: &'static str,
        want: &'static str,
        got: String,
    },
    #[error("the comparison run has no scoreable repeats")]
    NoScoreableComparisonRepeats,
    #[error("cannot write the report to {path}")]
    ReportWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// One scored repeat: the card plus the per-question ask verdicts the card's counters aggregate,
/// and the failure-class labels over those verdicts.
pub struct ScoredRepeat {
    /// The repeat's index inside the run record.
    pub index: usize,
    pub card: dims::Card,
    pub ask_verdicts: Vec<dims::AskVerdict>,
    pub failure_classes: Vec<classes::ClassifiedFailure>,
}

/// The loaded record, one card per scoreable ok repeat, the oracle verdict, and the version
/// stamps + predictions of the first scoreable repeat. The text card renderer and the JSON
/// readers both build from this so their numbers cannot drift.
pub struct ScoredRun {
    pub run: RunRecord,
    pub repeats: Vec<ScoredRepeat>,
    /// Ok-status repeats whose labels could not be adapted.
    pub skipped_repeats: usize,
    pub oracle_pass: bool,
    pub first_versions: crate::client::docs::Versions,
    /// The first scoreable repeat's predictions (compare baseline).
    pub first_predictions: model::Predictions,
}

/// No rendering, no writes — the structured half of [`score_run`].
pub fn score_run_structured(
    record_path: &Path,
    manifest_path: &Path,
) -> Result<ScoredRun, ScoreError> {
    let run = predicted::load_run(record_path).map_err(ScoreError::RecordLoad)?;
    let truth = truth::load_truth(manifest_path).map_err(ScoreError::TruthLoad)?;
    verify_fingerprints(&run, &truth)?;

    let oracle_card = dims::score(&oracle::truth_as_predictions(&truth), &truth);
    let oracle_pass = oracle_passes(&oracle_card, &truth);

    let mut repeats = Vec::new();
    let mut skipped_repeats = 0usize;
    let mut first_versions = crate::client::docs::Versions::default();
    let mut first_predictions = None;
    for repeat in run.repeats.iter().filter(|repeat| repeat.is_ok()) {
        // A repeat whose labels cannot be adapted is skipped, not fatal:
        // the report covers every repeat that did score.
        let Ok(predictions) = predicted::predictions_from_repeat(repeat) else {
            skipped_repeats += 1;
            continue;
        };
        // The French-language pin is a hard gate, not a graded line: a wrong tag is a live
        // regression, so scoring fails before any report could soften it.
        if let Some(got) = dims::french_lang_pin_failure(&predictions.asks) {
            return Err(ScoreError::FrenchLangPin {
                repeat: repeat.index,
                query: dims::FRENCH_QUERY_ID,
                want: dims::FRENCH_LANG,
                got,
            });
        }
        if first_predictions.is_none() {
            first_versions = repeat
                .labels
                .as_ref()
                .map(|labels| labels.versions)
                .unwrap_or_default();
            first_predictions = Some(predictions.clone());
        }
        let (ask_verdicts, _) = dims::ask_verdicts(&predictions, &truth);
        let failure_classes = classes::classify_failures(&truth, &predictions, &ask_verdicts);
        let card = dims::score(&predictions, &truth);
        repeats.push(ScoredRepeat {
            index: repeat.index,
            card,
            ask_verdicts,
            failure_classes,
        });
    }
    let Some(first_predictions) = first_predictions else {
        return Err(ScoreError::NoScoreableRepeats);
    };

    Ok(ScoredRun {
        run,
        repeats,
        skipped_repeats,
        oracle_pass,
        first_versions,
        first_predictions,
    })
}

/// Load, verify, self-test, score, optionally compare versions, render the report, and write it
/// next to the run record (or `out_path`).
pub fn score_run(
    record_path: &Path,
    manifest_path: &Path,
    opts: &ScoreOptions,
) -> Result<ScoreOutcome, ScoreError> {
    let scored = score_run_structured(record_path, manifest_path)?;
    let truth = truth::load_truth(manifest_path).map_err(ScoreError::TruthLoad)?;
    let run = &scored.run;

    let comparison = match &opts.compare {
        Some(compare_run) => {
            verify_fingerprints(compare_run, &truth)?;
            let b_predictions = compare_run
                .repeats
                .iter()
                .filter(|repeat| repeat.is_ok())
                .find_map(|repeat| predicted::predictions_from_repeat(repeat).ok())
                .ok_or(ScoreError::NoScoreableComparisonRepeats)?;
            let paired = stats::compare_versions(
                &scored.first_predictions,
                &b_predictions,
                &truth,
                opts.draws,
                COMPARE_SEED,
            );
            Some((
                paired.draws,
                paired
                    .lines
                    .into_iter()
                    .map(|line| report::ComparisonView {
                        line: line.line,
                        win_rate: line.win_rate,
                        delta_p05: line.delta_p05,
                        delta_p95: line.delta_p95,
                        strict_survivor: line.strict_survivor,
                    })
                    .collect(),
            ))
        }
        None => None,
    };

    let meta = report::ReportMeta {
        // The verified manifest names the scenario; the record's own label
        // is untrusted input until the fingerprint check has passed.
        scenario_id: truth.scenario_id.clone(),
        corpus_label: format!(
            "manifest sha {}",
            run.manifest_sha256.chars().take(8).collect::<String>()
        ),
        model_label: run.config.model_mode.clone(),
        version_stamps: version_stamps(&scored.first_versions),
        git_hash: format!(
            "{}{}",
            run.config.git_short_hash,
            if run.config.dirty { "-dirty" } else { "" }
        ),
        skipped_repeats: scored.skipped_repeats,
    };

    // The three ask-failure views travel as one bundle so no render
    // path can transpose them.
    let failure_views = report::FailureViews {
        failure_classes: scored
            .repeats
            .first()
            .map(|repeat| repeat.failure_classes.clone())
            .unwrap_or_default(),
        projection_diagnostics: scored
            .repeats
            .first()
            .map(|repeat| {
                projection_diagnostics(
                    &truth,
                    &scored.first_predictions,
                    &repeat.ask_verdicts,
                    &repeat.failure_classes,
                )
            })
            .unwrap_or_default(),
        recorded_failure_ids: scored
            .repeats
            .first()
            .map(recorded_failure_ids)
            .unwrap_or_default(),
    };
    let report_text = report::render(&report::ReportInput {
        meta,
        cards: scored.repeats.iter().map(|r| r.card.clone()).collect(),
        failure_views,
        oracle_pass: scored.oracle_pass,
        baseline_note: baseline_note(&truth),
        comparison,
    });

    let report_path = opts
        .out_path
        .clone()
        .unwrap_or_else(|| default_report_path(record_path));
    write_report(&report_path, &report_text)?;

    Ok(ScoreOutcome {
        report: report_text,
        report_path,
        oracle_pass: scored.oracle_pass,
    })
}

/// A run may only be scored against the truth it was generated from:
/// both fingerprints must match, or scoring stops before it starts.
fn verify_fingerprints(run: &RunRecord, truth: &model::Truth) -> Result<(), ScoreError> {
    if run.world_hash != truth.world_hash {
        return Err(ScoreError::WorldHashMismatch {
            run: run.world_hash.clone(),
            manifest: truth.world_hash.clone(),
        });
    }
    if run.manifest_sha256 != truth.manifest_sha256 {
        return Err(ScoreError::ManifestShaMismatch {
            run: run.manifest_sha256.clone(),
            manifest: truth.manifest_sha256.clone(),
        });
    }
    Ok(())
}

fn oracle_passes(card: &dims::Card, truth: &model::Truth) -> bool {
    let perfect = |value: f64| (value - 1.0).abs() < 1e-9;
    // Extraction's ceiling is not perfection: shared name forms fan out to every same-form
    // entity (the locked D3 rule), so the oracle's F1 tops out below 1 whenever a shared form
    // carries in-text gold; perfect recall, zero traps, and F1 exactly at the fan-out bound is
    // the pass line.
    let gold = card.extraction.n_gold;
    let bound = oracle::fanout_spurious_bound(truth) as f64;
    let expected_f1 = if gold == 0 {
        1.0
    } else {
        2.0 * gold as f64 / (2.0 * gold as f64 + bound)
    };
    let extraction_ceiling = (card.extraction.f1 - expected_f1).abs() < 1e-9
        && card.extraction.correct == gold
        && card.extraction.trap_spurious == 0;
    perfect(card.classification.accuracy)
        && perfect(card.threading.ami)
        && perfect(card.threading.ari)
        && extraction_ceiling
        && !card.matters.dash
        && perfect(card.matters.email_view.2)
        && !card.resolution.dash
        && perfect(card.resolution.canonical_accuracy)
        && card.ask.strict_correct == card.ask.strict_total
        && card.trust.trap_inventions == 0
        && card.trust.missed_refusals == 0
        && card.trust.false_merges == 0
        && (truth.fact_gold.rows.is_empty() || dims::facts_perfect(&card.facts))
}

fn version_stamps(versions: &crate::client::docs::Versions) -> Vec<String> {
    vec![
        format!("extraction {}", versions.extraction_version),
        format!("layer0 {}", versions.layer0_version),
        format!("bodies {}", versions.bodies_derivation_version),
        format!("typed {}", versions.typed_facts),
    ]
}

/// How the laziest clusterings would score over all truth emails — (singletons AMI, one-cluster
/// ARI); None when truth is too small to mean anything.
pub fn baselines(truth: &model::Truth) -> Option<(f64, f64)> {
    if truth.emails.len() < 2 {
        return None;
    }
    let truth_labels: Vec<String> = truth
        .emails
        .iter()
        .map(|email| email.thread_id.clone())
        .collect();
    let singleton_labels: Vec<String> = (0..truth_labels.len())
        .map(|index| format!("singleton-{index}"))
        .collect();
    let one_cluster_labels: Vec<String> =
        std::iter::repeat_n("one".to_string(), truth_labels.len()).collect();
    Some((
        adjusted_mutual_information(&truth_labels, &singleton_labels),
        adjusted_rand_index(&truth_labels, &one_cluster_labels),
    ))
}

fn baseline_note(truth: &model::Truth) -> String {
    match baselines(truth) {
        Some((singleton_ami, one_cluster_ari)) => format!(
            "baselines: singletons AMI {singleton_ami:.2} · one-cluster ARI {one_cluster_ari:.2}"
        ),
        None => "baselines: n/a".to_string(),
    }
}

/// The failed strict projections' diagnostic views for one repeat, in
/// truth-query order: the gold display beside the rows the answer form
/// carried. Projections the failure classes already label stay out —
/// their class line is their diagnostic, and the card never prints
/// one question twice.
fn projection_diagnostics(
    truth: &model::Truth,
    predictions: &model::Predictions,
    verdicts: &[dims::AskVerdict],
    failure_classes: &[classes::ClassifiedFailure],
) -> Vec<report::ProjectionDiagnostic> {
    let classed: HashSet<&str> = failure_classes
        .iter()
        .map(|failure| failure.query_id.as_str())
        .collect();
    let ask_of_query: HashMap<&str, &model::PredictedAsk> = predictions
        .asks
        .iter()
        .map(|ask| (ask.query_id.as_str(), ask))
        .collect();
    truth
        .queries
        .iter()
        .filter(|query| query.is_projection() && !classed.contains(query.query_id.as_str()))
        .filter_map(|query| {
            let verdict = verdicts
                .iter()
                .find(|verdict| verdict.query_id == query.query_id)?;
            if verdict.graded != Some(false) {
                return None;
            }
            let form = ask_of_query.get(query.query_id.as_str())?.form.as_ref()?;
            Some(report::ProjectionDiagnostic {
                query_id: query.query_id.clone(),
                expected: expected_projection_display(query),
                actual: actual_rows_display(form),
            })
        })
        .collect()
}

/// The gold side of a projection diagnostic: the expected name
/// and/or organization display, routed through the shared card
/// display rule so corpus-controlled gold text stays one neutralized
/// line.
fn expected_projection_display(query: &model::TruthQuery) -> String {
    let mut displays: Vec<String> = Vec::new();
    if let Some(name) = &query.expected_name {
        displays.push(dims::display_line(name));
    }
    if let Some(org) = &query.expected_org {
        displays.push(dims::display_line(org));
    }
    displays.join(", ")
}

/// The actual side of a projection diagnostic: the rows' distinct
/// sender displays in first-appearance order — grading compares
/// sets, so duplicates carry no information.
fn actual_rows_display(form: &model::AskForm) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut displays: Vec<String> = Vec::new();
    for row in &form.rows {
        let Some(display) = row.sender_display.as_deref() else {
            continue;
        };
        if seen.insert(model::normalize_name(display)) {
            displays.push(display.to_string());
        }
    }
    displays.join(", ")
}

/// The failure-classed queries in the recorded tier: the class
/// summary splits strict from recorded counts over these.
fn recorded_failure_ids(repeat: &ScoredRepeat) -> Vec<String> {
    let strict_of: HashMap<&str, bool> = repeat
        .ask_verdicts
        .iter()
        .map(|verdict| (verdict.query_id.as_str(), verdict.strict))
        .collect();
    repeat
        .failure_classes
        .iter()
        .filter(|failure| strict_of.get(failure.query_id.as_str()) == Some(&false))
        .map(|failure| failure.query_id.clone())
        .collect()
}

/// `foo.json` → `foo.report.txt` (the extension is replaced, so the report never shadows the record).
fn default_report_path(record_path: &Path) -> PathBuf {
    let mut path = record_path.to_path_buf();
    path.set_extension("report.txt");
    path
}

/// Atomic write mirroring the run-record pattern: write a temp file beside the target, then rename over it.
fn write_report(path: &Path, text: &str) -> Result<(), ScoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| ScoreError::ReportWrite {
                path: path.to_path_buf(),
                source,
            })?;
        }
    }
    let temp = path.with_file_name(format!(
        "{}.tmp-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|source| ScoreError::ReportWrite {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::docs::{
        AskFormDoc, ClassificationLabel, FactLabel, LabelsDoc, MessageLabel, Versions,
    };
    use crate::manifest::DDL;
    use crate::record::{AskRecord, RepeatRecord, RunConfigRecord, RUN_RECORD_SCHEMA_VERSION};
    use crate::score::oracle;
    use rusqlite::{params, Connection};
    use std::collections::{BTreeMap, HashSet};

    const SCENARIO: &str = "run-fixture";
    const WORLD_HASH: &str = "0123456789abcdef";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anymatter-score-run-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_manifest(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(DDL).unwrap();
        let mut email = conn
            .prepare(
                "INSERT INTO emails
                    (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                     from_addr, to_addrs, subject, date_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .unwrap();
        email
            .execute(params![
                "E1",
                "personal",
                0,
                0,
                0,
                "t1",
                "sarah@north.example",
                "bob@client.example",
                "Re: Draft",
                "2026-01-02T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E2",
                "transactional",
                0,
                1,
                0,
                "t1",
                "alerts@bank.example",
                "sarah@north.example",
                "Re: Draft",
                "2026-01-01T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E3",
                "newsletter",
                1,
                0,
                1,
                "t2",
                "news@list.example",
                "sarah@north.example",
                "Weekly digest",
                "2026-01-03T09:00:00+00:00"
            ])
            .unwrap();

        conn.execute(
            "INSERT INTO matters (id, name) VALUES ('m1', 'Engagement draft')",
            [],
        )
        .unwrap();
        for (email_id, is_primary) in [("E1", 1), ("E2", 0), ("E3", 0)] {
            conn.execute(
                "INSERT INTO matter_emails (matter_id, email_id, is_primary) VALUES ('m1', ?1, ?2)",
                params![email_id, is_primary],
            )
            .unwrap();
        }
        for thread_id in ["t1", "t2"] {
            conn.execute(
                "INSERT INTO matter_threads (matter_id, thread_id) VALUES ('m1', ?1)",
                params![thread_id],
            )
            .unwrap();
        }

        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p2', 'Bob Reyes', 'person')",
            [],
        )
        .unwrap();
        let aliases = [
            ("p1", "Sarah Chen", None::<&str>),
            ("p1", "S. Chen", Some("E1")),
            ("p1", "S. Chen", Some("E2")),
            ("p2", "Bob Reyes", Some("E3")),
        ];
        for (entity_id, alias, source) in aliases {
            conn.execute(
                "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
                params![entity_id, alias, source],
            )
            .unwrap();
        }
        //  Gold mentions come only from email_mentions: p1 in-text on two surfaces, the trap p2 header-only.
        for (email_id, entity_id, surface) in [
            ("E1", "p1", "prose"),
            ("E2", "p1", "greeting"),
            ("E3", "p2", "header"),
        ] {
            conn.execute(
                "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES (?1, ?2, ?3)",
                params![email_id, entity_id, surface],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO traps (entity_id, note) VALUES ('p2', 'expected_refusal target')",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_count', 'How many emails name S. Chen?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_trap', 'Who is Bob Reyes?', '[]', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_count', '{\"count\": 2}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_trap', '{\"entity\": \"p2\"}', 1)",
            [],
        )
        .unwrap();

        for (key, value) in [
            ("scenario_id", SCENARIO),
            ("world_hash", WORLD_HASH),
            ("schema_version", "1"),
            ("generator", "anymatter_eval render"),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
        }
    }

    fn id_set<const N: usize>(ids: [&str; N]) -> HashSet<String> {
        ids.into_iter().map(str::to_owned).collect()
    }

    /// Built in code so the record's predictions derive from it without touching I/O.
    fn fixture_truth(manifest_path: &Path) -> model::Truth {
        let none = model::Flags {
            is_mailing_list: false,
            is_otp: false,
            spam: false,
        };
        model::Truth {
            scenario_id: SCENARIO.to_string(),
            world_hash: WORLD_HASH.to_string(),
            manifest_sha256: crate::expected::manifest_sha256(manifest_path).unwrap(),
            emails: vec![
                model::TruthEmail {
                    id: "E1".to_string(),
                    rfc_message_id: crate::expected::expected_rfc_message_id_bare(
                        "E1",
                        SCENARIO,
                        "sarah@north.example",
                        false,
                        false,
                        "2026-01-02T09:00:00+00:00",
                    )
                    .unwrap(),
                    class: "personal".to_string(),
                    flags: none.clone(),
                    thread_id: "t1".to_string(),
                },
                model::TruthEmail {
                    id: "E2".to_string(),
                    rfc_message_id: crate::expected::expected_rfc_message_id_bare(
                        "E2",
                        SCENARIO,
                        "alerts@bank.example",
                        false,
                        false,
                        "2026-01-01T09:00:00+00:00",
                    )
                    .unwrap(),
                    class: "transactional".to_string(),
                    flags: model::Flags {
                        is_mailing_list: false,
                        is_otp: true,
                        spam: false,
                    },
                    thread_id: "t1".to_string(),
                },
                model::TruthEmail {
                    id: "E3".to_string(),
                    rfc_message_id: crate::expected::expected_rfc_message_id_bare(
                        "E3",
                        SCENARIO,
                        "news@list.example",
                        false,
                        true,
                        "2026-01-03T09:00:00+00:00",
                    )
                    .unwrap(),
                    class: "newsletter".to_string(),
                    flags: model::Flags {
                        is_mailing_list: true,
                        is_otp: false,
                        spam: true,
                    },
                    thread_id: "t2".to_string(),
                },
            ],
            threads: vec![
                model::TruthThread {
                    id: "t1".to_string(),
                    kind: "chain".to_string(),
                    emails: vec!["E2".to_string(), "E1".to_string()],
                },
                model::TruthThread {
                    id: "t2".to_string(),
                    kind: "singleton".to_string(),
                    emails: vec!["E3".to_string()],
                },
            ],
            matters: vec![model::TruthMatter {
                id: "m1".to_string(),
                emails: id_set(["E1", "E2", "E3"]),
            }],
            entities: vec![
                model::TruthEntity {
                    canonical_id: "p1".to_string(),
                    entity_type: "person".to_string(),
                    name: "Sarah Chen".to_string(),
                    aliases: vec!["Sarah Chen".to_string(), "S. Chen".to_string()],
                    trap: false,
                    mentioned_in: model::MentionSurfaces {
                        prose: id_set(["E1"]),
                        greeting: id_set(["E2"]),
                        ..model::MentionSurfaces::default()
                    },
                },
                model::TruthEntity {
                    canonical_id: "p2".to_string(),
                    entity_type: "person".to_string(),
                    name: "Bob Reyes".to_string(),
                    aliases: vec!["Bob Reyes".to_string()],
                    trap: true,
                    mentioned_in: model::MentionSurfaces {
                        header: id_set(["E3"]),
                        ..model::MentionSurfaces::default()
                    },
                },
            ],
            queries: vec![
                model::TruthQuery::from_answer(
                    "q_count".to_string(),
                    false,
                    Some(serde_json::json!({ "count": 2 })),
                ),
                model::TruthQuery::from_answer(
                    "q_trap".to_string(),
                    true,
                    Some(serde_json::json!({ "entity": "p2" })),
                ),
            ],
            fact_gold: model::FactGold::default(),
        }
    }

    /// Serialized through the record types the way the app writes them: classes go out as
    /// app-vocabulary categories (the adapter's inverse), so the scored record is as perfect as
    /// the vocabulary allows — gold spam flags can never round-trip.
    fn record_for(truth: &model::Truth) -> RunRecord {
        let predictions = oracle::truth_as_predictions(truth);
        let internal_of_rfc: std::collections::HashMap<&str, i64> = predictions
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| (message.rfc_message_id.as_str(), -(index as i64) - 1))
            .collect();

        let messages: Vec<MessageLabel> = predictions
            .messages
            .iter()
            .map(|message| MessageLabel {
                rfc_message_id: Some(format!("<{}>", message.rfc_message_id)),
                message_id: internal_of_rfc[message.rfc_message_id.as_str()],
                conversation_id: Some(message.conversation_id),
                classification: message.class.as_ref().map(|class| {
                    let flags = message
                        .flags
                        .as_ref()
                        .expect("oracle predictions carry flags");
                    ClassificationLabel {
                        category: app_category_for(class, flags),
                        source: "model".to_string(),
                    }
                }),
                ..MessageLabel::default()
            })
            .collect();

        let facts: Vec<FactLabel> = predictions
            .mentions
            .iter()
            .filter_map(|mention| {
                let rfc = mention.message.as_deref()?;
                Some(FactLabel {
                    kind: "salutation_name".to_string(),
                    predicate: "mention".to_string(),
                    value: mention.name.clone(),
                    status: "candidate".to_string(),
                    source: "model".to_string(),
                    message_id: Some(*internal_of_rfc.get(rfc)?),
                    ..FactLabel::default()
                })
            })
            .collect();

        let asks: Vec<AskRecord> = predictions
            .asks
            .iter()
            .map(|ask| AskRecord {
                query_id: ask.query_id.clone(),
                question: "question".to_string(),
                answer: ask.answer.clone(),
                status: "ok".to_string(),
                latency_ms: 1,
                form: None,
            })
            .collect();

        let mut repeat = RepeatRecord::new(0);
        repeat.labels = Some(LabelsDoc {
            schema_version: 1,
            versions: Versions {
                extraction_version: 3,
                layer0_version: 2,
                bodies_derivation_version: 4,
                typed_facts: 1,
            },
            messages,
            conversations: Vec::new(),
            facts,
            // This fixture predates KB sections; the new fields stay
            // None exactly as older stored records decode.
            ..LabelsDoc::default()
        });
        repeat.asks = asks;

        RunRecord {
            schema_version: RUN_RECORD_SCHEMA_VERSION,
            scenario_id: truth.scenario_id.clone(),
            world_hash: truth.world_hash.clone(),
            manifest_sha256: truth.manifest_sha256.clone(),
            corpus_vintage: None,
            created_utc: "2026-09-18T00:00:00Z".to_string(),
            duration_ms: None,
            config: RunConfigRecord {
                cli_path: "anymatter-cli".to_string(),
                cli_absolute_path: "/usr/local/bin/anymatter-cli".to_string(),
                repeats: 1,
                model_mode: "base-url".to_string(),
                model_acquisition: "external".to_string(),
                timeout_secs: BTreeMap::new(),
                stall_window_secs: 900,
                git_short_hash: "abc1234".to_string(),
                dirty: false,
            },
            repeats: vec![repeat],
        }
    }

    /// The app-vocabulary category that adapts back to a corpus class +
    /// flag pair (spam is unreachable by design and ignored here).
    fn app_category_for(class: &str, flags: &model::Flags) -> String {
        match (class, flags.is_mailing_list, flags.is_otp) {
            ("personal", _, _) => "personal",
            ("newsletter", true, _) => "mailing-list",
            ("newsletter", false, _) => "newsletter",
            ("transactional", _, true) => "verification-code",
            ("transactional", _, false) => "receipt",
            ("automated", _, _) => "auto-reply",
            ("notification", _, _) => "notification",
            ("calendar", _, _) => "calendar",
            _ => panic!("fixture class {class} has no app category"),
        }
        .to_string()
    }

    fn write_record(dir: &Path, record: &RunRecord, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_string_pretty(record).unwrap()).unwrap();
        path
    }

    fn setup(tag: &str) -> (PathBuf, PathBuf, PathBuf, model::Truth) {
        let dir = temp_dir(tag);
        let manifest = dir.join("manifest_eval.db");
        write_manifest(&manifest);
        let truth = fixture_truth(&manifest);
        let record_path = write_record(&dir, &record_for(&truth), "run.json");
        (dir, record_path, manifest, truth)
    }

    /// A variant of the perfect record with the first (or every)
    /// classification flipped to a class truth never uses.
    fn write_degraded(dir: &Path, truth: &model::Truth, every_email: bool) -> PathBuf {
        let mut record = record_for(truth);
        let labels = record.repeats[0].labels.as_mut().unwrap();
        for (index, message) in labels.messages.iter_mut().enumerate() {
            if every_email || index == 0 {
                if let Some(classification) = message.classification.as_mut() {
                    classification.category = "wrong-class".to_string();
                }
            }
        }
        write_record(
            dir,
            &record,
            if every_email {
                "degraded-all.json"
            } else {
                "degraded-one.json"
            },
        )
    }

    #[test]
    fn perfect_run_renders_and_saves() {
        let (dir, record_path, manifest, _truth) = setup("perfect");
        let outcome = score_run(
            &record_path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap();

        assert!(outcome.oracle_pass, "oracle must self-test clean");
        assert!(outcome.report.contains("[oracle self-test: PASS"));
        assert!(outcome.report.contains("scenario: run-fixture"));
        assert!(outcome
            .report
            .contains("versions: extraction 3 · layer0 2 · bodies 4 · typed 1"));
        assert!(outcome.report.contains("git: abc1234"));
        assert!(
            outcome.report.contains("acc 1.00"),
            "the oracle-derived repeat scores a perfect classification: {}",
            outcome.report
        );
        assert!(outcome.report.contains("2/2 deterministic answers correct"));

        let expected_path = dir.join("run.report.txt");
        assert_eq!(outcome.report_path, expected_path);
        assert!(expected_path.is_file(), "report written beside the record");
        assert_eq!(
            std::fs::read_to_string(&expected_path).unwrap(),
            outcome.report
        );
    }

    #[test]
    fn fingerprint_mismatch_rejected() {
        let (dir, record_path, manifest, _truth) = setup("mismatch");
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record_path).unwrap()).unwrap();
        json["world_hash"] = serde_json::json!("ffffffffffffffff");
        std::fs::write(&record_path, serde_json::to_string(&json).unwrap()).unwrap();

        let err = score_run(
            &record_path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap_err();
        let text = err.to_string();
        assert!(
            matches!(err, ScoreError::WorldHashMismatch { .. }),
            "wrong variant: {err}"
        );
        assert!(
            text.contains("ffffffffffffffff"),
            "names the run side: {text}"
        );
        assert!(text.contains(WORLD_HASH), "names the manifest side: {text}");
        assert!(
            !dir.join("run.report.txt").exists(),
            "no report may be written for a mismatched run"
        );
    }

    #[test]
    fn deterministic() {
        let (dir, record_path, manifest, truth) = setup("determinism");
        let perfect = predicted::load_run(&record_path).unwrap();
        let degraded = write_degraded(&dir, &truth, true);

        let first = score_run(
            &degraded,
            &manifest,
            &ScoreOptions {
                draws: 25,
                compare: Some(perfect.clone()),
                out_path: Some(dir.join("first.report.txt")),
            },
        )
        .unwrap();
        let second = score_run(
            &degraded,
            &manifest,
            &ScoreOptions {
                draws: 25,
                compare: Some(perfect),
                out_path: Some(dir.join("second.report.txt")),
            },
        )
        .unwrap();

        assert_eq!(first.report, second.report);
        assert_eq!(first.oracle_pass, second.oracle_pass);
    }

    #[test]
    fn comparison_included() {
        let (dir, record_path, manifest, truth) = setup("compare");
        let perfect = predicted::load_run(&record_path).unwrap();

        let one_wrong = write_degraded(&dir, &truth, false);
        let outcome = score_run(
            &one_wrong,
            &manifest,
            &ScoreOptions {
                draws: 50,
                compare: Some(perfect.clone()),
                out_path: None,
            },
        )
        .unwrap();
        assert!(outcome.report.contains("Version comparison"));
        assert!(
            outcome.report.contains("suggestive only")
                || outcome.report.contains("survives strict threshold")
        );
        assert!(
            outcome.report.contains("classification-accuracy: B wins"),
            "at least one comparison row: {}",
            outcome.report
        );

        let all_wrong = write_degraded(&dir, &truth, true);
        let outcome = score_run(
            &all_wrong,
            &manifest,
            &ScoreOptions {
                draws: 50,
                compare: Some(perfect),
                out_path: None,
            },
        )
        .unwrap();
        assert!(outcome.report.contains("Version comparison"));
        assert!(
            outcome.report.contains("survives strict threshold"),
            "a B that wins every email every draw survives strict: {}",
            outcome.report
        );
    }

    #[test]
    fn no_scoreable_repeats_is_an_error() {
        let (dir, _record_path, manifest, truth) = setup("no-scoreable");
        let mut record = record_for(&truth);
        record.repeats[0].labels = None;
        let path = write_record(&dir, &record, "labels-less.json");
        let err = score_run(
            &path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, ScoreError::NoScoreableRepeats), "{err}");
        assert!(!dir.join("labels-less.report.txt").exists());
    }

    /// The pin is a hard gate, so no report is written to soften the regression.
    #[test]
    fn french_lang_pin_fails_a_wrongly_tagged_repeat() {
        let (dir, _record_path, manifest, truth) = setup("fr-pin-fail");
        let mut record = record_for(&truth);
        record.repeats[0].asks.push(french_ask(Some("en")));
        let path = write_record(&dir, &record, "fr-pin-fail.json");
        let err = score_run(
            &path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ScoreError::FrenchLangPin { repeat: 0, .. }),
            "{err}"
        );
        let text = err.to_string();
        assert!(text.contains(dims::FRENCH_QUERY_ID), "{text}");
        assert!(text.contains("\"fr\""), "{text}");
        assert!(text.contains("\"en\""), "{text}");
        assert!(!dir.join("fr-pin-fail.report.txt").exists());
    }

    /// The pinned tag passing changes nothing else: the report renders
    /// exactly as it would without the French query.
    #[test]
    fn french_lang_pin_passes_on_fr_and_scores_normally() {
        let (dir, _record_path, manifest, truth) = setup("fr-pin-pass");
        let mut record = record_for(&truth);
        record.repeats[0].asks.push(french_ask(Some("fr")));
        let path = write_record(&dir, &record, "fr-pin-pass.json");
        let outcome = score_run(
            &path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap();
        assert!(outcome.oracle_pass);
        assert!(
            outcome.report.contains("2/2 deterministic answers correct"),
            "{}",
            outcome.report
        );
    }

    /// Only a present-but-wrong tag is a regression; an absent lang field passes the pin and scores normally.
    #[test]
    fn french_lang_pin_tolerates_a_form_without_lang() {
        let (dir, _record_path, manifest, truth) = setup("fr-pin-absent");
        let mut record = record_for(&truth);
        record.repeats[0].asks.push(french_ask(None));
        let path = write_record(&dir, &record, "fr-pin-absent.json");
        let outcome = score_run(
            &path,
            &manifest,
            &ScoreOptions {
                draws: 0,
                compare: None,
                out_path: None,
            },
        )
        .unwrap();
        assert!(outcome.oracle_pass, "{}", outcome.report);
        assert!(dir.join("fr-pin-absent.report.txt").exists());
    }

    /// The record's French-query ask carrying the pinned form.
    fn french_ask(lang: Option<&str>) -> AskRecord {
        AskRecord {
            query_id: dims::FRENCH_QUERY_ID.to_string(),
            question: "Qui est Amélie Lavoie ?".to_string(),
            answer: Some("Amélie Lavoie — Fondation Rivière".to_string()),
            status: "ok".to_string(),
            latency_ms: 1,
            form: Some(AskFormDoc {
                outcome: "answered".to_string(),
                lang: lang.map(str::to_string),
                rows: Vec::new(),
                counts: None,
                value: None,
            }),
        }
    }

    #[test]
    fn tampered_manifest_sha_rejected_for_compare_run() {
        let (dir, record_path, manifest, truth) = setup("compare-mismatch");
        let mut other = record_for(&truth);
        other.manifest_sha256 = "b".repeat(64);
        let err = score_run(
            &record_path,
            &manifest,
            &ScoreOptions {
                draws: 10,
                compare: Some(other),
                out_path: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ScoreError::ManifestShaMismatch { .. }),
            "{err}"
        );
        assert!(!dir.join("run.report.txt").exists());
    }
}
