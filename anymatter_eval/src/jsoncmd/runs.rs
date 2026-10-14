//! `runs`: newest-first summary over the runs directory. Records are
//! read through the scoring layer's tolerant loader, so additive
//! record fields never break the listing; files that still fail to
//! decode surface in `unreadable` instead of vanishing, while
//! zero-length files are the reservations a running hold mints at
//! start and are skipped outright — a record being written is not an
//! unreadable one.

use super::docs::{RunSummaryDoc, RunsDoc, JSONCMD_SCHEMA_VERSION};
use super::{list_run_refs, report_path_of, JsonCmdError};
use crate::record::RunRecord;
use crate::score::predicted;
use std::path::Path;

pub fn runs_command(runs_dir: &Path) -> Result<RunsDoc, JsonCmdError> {
    let mut summaries = Vec::new();
    let mut unreadable = Vec::new();
    for run_ref in list_run_refs(runs_dir) {
        let reserved = std::fs::metadata(&run_ref.path)
            .map(|meta| meta.len() == 0)
            .unwrap_or(false);
        if reserved {
            continue;
        }
        match predicted::load_run(&run_ref.path) {
            Ok(record) => summaries.push(run_summary(&run_ref.id, &run_ref.path, &record)),
            Err(_) => unreadable.push(run_ref.id),
        }
    }
    summaries.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
    Ok(RunsDoc {
        schema_version: JSONCMD_SCHEMA_VERSION,
        runs: summaries,
        unreadable,
    })
}

fn run_summary(id: &str, path: &Path, record: &RunRecord) -> RunSummaryDoc {
    let report_path = report_path_of(path);
    let graded = report_path.is_file();
    RunSummaryDoc {
        id: id.to_string(),
        created: record.created_utc.clone(),
        scenario: record.scenario_id.clone(),
        repeats_ok: record.repeats.iter().filter(|r| r.is_ok()).count() as u64,
        repeats_failed: record.repeats.iter().filter(|r| !r.is_ok()).count() as u64,
        report_path: graded.then(|| report_path.to_string_lossy().into_owned()),
        duration_ms: effective_duration_ms(record),
        world_hash: record.world_hash.clone(),
        manifest_sha256: record.manifest_sha256.clone(),
        graded,
    }
}

/// New records carry a wall-clock `duration_ms`; records from before
/// the field derive one by summing every repeat's phases_ms values.
/// Neither source available → null.
pub fn effective_duration_ms(record: &RunRecord) -> Option<u64> {
    if let Some(measured) = record.duration_ms {
        return Some(measured);
    }
    let derived: u64 = record
        .repeats
        .iter()
        .flat_map(|repeat| repeat.phases_ms.values().copied())
        .sum();
    (derived > 0).then_some(derived)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{RepeatRecord, RunConfigRecord};
    use std::collections::BTreeMap;

    fn record_with(created: &str, duration: Option<u64>, phases: &[(&str, u64)]) -> RunRecord {
        let mut repeat = RepeatRecord::new(0);
        for (phase, ms) in phases {
            repeat.phases_ms.insert(phase.to_string(), *ms);
        }
        RunRecord {
            schema_version: 1,
            scenario_id: "north".to_string(),
            world_hash: "w".to_string(),
            manifest_sha256: "m".to_string(),
            corpus_vintage: None,
            created_utc: created.to_string(),
            duration_ms: duration,
            config: RunConfigRecord {
                cli_path: "cli".to_string(),
                cli_absolute_path: "/cli".to_string(),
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

    fn write_records(dir: &std::path::Path, records: &[(&str, RunRecord)]) {
        std::fs::create_dir_all(dir).unwrap();
        for (name, record) in records {
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_string_pretty(record).unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn duration_prefers_the_recorded_field() {
        let record = record_with("2026-10-01T00:00:00Z", Some(9_000), &[("spawn", 100)]);
        assert_eq!(effective_duration_ms(&record), Some(9_000));
    }

    #[test]
    fn duration_derives_from_phases_when_the_field_is_absent() {
        let record = record_with(
            "2026-10-01T00:00:00Z",
            None,
            &[("spawn", 120), ("readiness", 9_800)],
        );
        assert_eq!(effective_duration_ms(&record), Some(9_920));
    }

    #[test]
    fn duration_stays_null_with_no_evidence() {
        let record = record_with("2026-10-01T00:00:00Z", None, &[]);
        assert_eq!(effective_duration_ms(&record), None);
    }

    #[test]
    fn runs_list_newest_first_with_grading_flags() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-runs-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        write_records(
            &dir,
            &[
                (
                    "north-old",
                    record_with("2026-09-01T00:00:00Z", None, &[("ask", 500)]),
                ),
                (
                    "north-new",
                    record_with("2026-10-02T00:00:00Z", Some(2_000), &[]),
                ),
            ],
        );
        std::fs::write(dir.join("garbage.json"), b"not json").unwrap();
        std::fs::write(dir.join("north-new.report.txt"), b"card").unwrap();

        let doc = runs_command(&dir).unwrap();
        assert_eq!(doc.schema_version, 1);
        assert_eq!(
            doc.runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["north-new", "north-old"],
            "newest first"
        );
        let new = &doc.runs[0];
        assert!(new.graded);
        assert!(new
            .report_path
            .as_deref()
            .is_some_and(|p| p.ends_with("north-new.report.txt")));
        assert_eq!(new.duration_ms, Some(2_000));
        assert_eq!(new.repeats_ok, 1);
        assert_eq!(new.repeats_failed, 0);
        let old = &doc.runs[1];
        assert!(!old.graded);
        assert_eq!(old.report_path, None);
        assert_eq!(old.duration_ms, Some(500), "derived from phases_ms");
        assert_eq!(doc.unreadable, vec!["garbage".to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A zero-length file is the empty placeholder a run reserves at
    /// mint; it must not surface as a run row or an unreadable error
    /// while the run is in flight.
    #[test]
    fn reserved_placeholders_are_skipped_not_unreadable() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-runs-placeholder-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("north-inflight.json"), b"").unwrap();

        let doc = runs_command(&dir).unwrap();
        assert!(doc.runs.is_empty());
        assert!(doc.unreadable.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_runs_dir_lists_empty() {
        let doc = runs_command(Path::new("/nonexistent/anymatter-eval-runs")).unwrap();
        assert!(doc.runs.is_empty());
        assert!(doc.unreadable.is_empty());
    }
}
