//! The versioned eval run record: what ran (config) and what was
//! observed (per-repeat CLI output). Expected answers from the
//! manifest never appear here — only observed ask answers do. All
//! maps are BTreeMaps / ordered structs so the JSON is stable.

use crate::client::docs::{
    AskFormDoc, HealthDoc, IngestDoc, LabelsDoc, PipelineStatusDoc, SeedDoc,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUN_RECORD_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunConfigRecord {
    pub cli_path: String,
    pub cli_absolute_path: String,
    pub repeats: usize,
    pub model_mode: String,
    /// Additive: how the engine obtained the model endpoint
    /// ("external" | "door-spawned" | "door-adopted"). Records from
    /// before the field decode with "".
    #[serde(default)]
    pub model_acquisition: String,
    pub timeout_secs: BTreeMap<String, u64>,
    /// Additive: the pipeline stall window in seconds (the resolved
    /// `--stall-window-secs`, default 900). Records from before the
    /// field decode with 0.
    #[serde(default)]
    pub stall_window_secs: u64,
    pub git_short_hash: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskRecord {
    pub query_id: String,
    pub question: String,
    pub answer: Option<String>,
    pub status: String,
    pub latency_ms: u64,
    /// The typed answer form when the CLI emitted one; absent (null in
    /// old records) for string-only envelopes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form: Option<AskFormDoc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepeatRecord {
    pub index: usize,
    /// "ok" | "failed".
    pub status: String,
    pub error: Option<String>,
    pub stderr_tail: Option<String>,
    pub phases_ms: BTreeMap<String, u64>,
    pub ingest: Option<IngestDoc>,
    /// The sent.mbox ingest when the scenario ships one; absent (and
    /// explained in `notes`) when it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_ingest: Option<IngestDoc>,
    /// The ground-truth seed result when a seed payload ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedDoc>,
    /// Environment notes (e.g. a skipped sent-mail ingest).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub health: Option<HealthDoc>,
    pub pipeline_status: Option<PipelineStatusDoc>,
    pub labels: Option<LabelsDoc>,
    pub asks: Vec<AskRecord>,
}

impl RepeatRecord {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            status: "ok".to_string(),
            error: None,
            stderr_tail: None,
            phases_ms: BTreeMap::new(),
            ingest: None,
            sent_ingest: None,
            seed: None,
            notes: Vec::new(),
            health: None,
            pipeline_status: None,
            labels: None,
            asks: Vec::new(),
        }
    }

    pub fn failed(index: usize, error: String) -> Self {
        let mut record = Self::new(index);
        record.mark_failed(error);
        record
    }

    pub fn mark_failed(&mut self, error: String) {
        self.status = "failed".to_string();
        self.error = Some(error);
    }

    pub fn is_ok(&self) -> bool {
        self.status == "ok"
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub schema_version: u32,
    pub scenario_id: String,
    pub world_hash: String,
    pub manifest_sha256: String,
    /// Additive: the corpus generation this run graded against (the
    /// manifest meta's bodies_vintage). Records from before the field
    /// decode as None and ride the legacy bucket in trend comparisons;
    /// a vintage boundary resets the trend arrows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corpus_vintage: Option<u64>,
    pub created_utc: String,
    /// Additive: wall-clock milliseconds from run start to record
    /// write. Records from before the field serialize without it;
    /// readers derive a fallback by summing the repeats' phases_ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub config: RunConfigRecord,
    pub repeats: Vec<RepeatRecord>,
}

impl RunRecord {
    pub fn any_repeat_ok(&self) -> bool {
        self.repeats.iter().any(RepeatRecord::is_ok)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitInfo {
    pub short_hash: String,
    pub dirty: bool,
    pub repo_root: Option<PathBuf>,
}

impl GitInfo {
    /// `git rev-parse --short HEAD` + `git status --porcelain` + the
    /// repo root. Any git failure degrades to "nogit" + dirty, so an
    /// eval outside a repo still records what it can.
    pub fn discover(dir: Option<&Path>) -> Self {
        let run = |args: &[&str], cwd: Option<&Path>| -> Option<String> {
            let mut cmd = Command::new("git");
            cmd.args(args);
            if let Some(cwd) = cwd {
                cmd.current_dir(cwd);
            }
            let output = cmd.output().ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        };
        let repo_root = run(&["rev-parse", "--show-toplevel"], dir)
            .or_else(|| run(&["rev-parse", "--show-toplevel"], None))
            .map(PathBuf::from);
        let cwd_for = repo_root.as_deref();
        match (
            run(&["rev-parse", "--short", "HEAD"], cwd_for),
            run(&["status", "--porcelain"], cwd_for),
        ) {
            (Some(short_hash), Some(status)) => GitInfo {
                short_hash,
                dirty: !status.is_empty(),
                repo_root,
            },
            _ => GitInfo {
                short_hash: "nogit".to_string(),
                dirty: true,
                repo_root,
            },
        }
    }
}

/// `<repo>/anymatter_eval/runs` when the repo root is known, else the
/// same path relative to the working directory.
///
/// Test-only seam: setting `ANYMATTER_EVAL_RUNS_DIR` on the eval
/// process redirects every record there, so integration tests never
/// pollute the real runs directory. No other behavior reads this var.
pub fn runs_dir(repo_root: Option<&Path>) -> PathBuf {
    if let Some(dir) = std::env::var_os("ANYMATTER_EVAL_RUNS_DIR") {
        return PathBuf::from(dir);
    }
    match repo_root {
        Some(root) => root.join("anymatter_eval").join("runs"),
        None => PathBuf::from("anymatter_eval").join("runs"),
    }
}

pub fn utc_stamp(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y%m%dT%H%M%SZ").to_string()
}

/// The scenario id lands verbatim in record and card filenames, so a
/// path-shaped id would escape the runs dir.
fn valid_scenario_id(scenario_id: &str) -> Result<(), String> {
    if scenario_id.is_empty()
        || scenario_id.contains('/')
        || scenario_id.contains('\\')
        || scenario_id.contains("..")
    {
        return Err(format!(
            "invalid scenario id {scenario_id:?}: it becomes a record filename, \
             so '/', '\\', and \"..\" are not allowed"
        ));
    }
    Ok(())
}

pub fn record_filename(
    scenario_id: &str,
    stamp: &str,
    git_short_hash: &str,
    dirty: bool,
) -> Result<String, String> {
    valid_scenario_id(scenario_id)?;
    Ok(if dirty {
        format!("{scenario_id}-{stamp}-{git_short_hash}-dirty.json")
    } else {
        format!("{scenario_id}-{stamp}-{git_short_hash}.json")
    })
}

/// The record's final path for a stamp, reserved against the runs dir
/// now. The reservation is an empty placeholder file created with
/// create_new: two same-second same-scenario starts can therefore
/// never mint the same path (an exists()-only check raced because the
/// record content lands only at run end). Runs that must publish
/// their record filename before the record exists (the run card's
/// run_id is the file stem) mint here at run start and write later
/// with [`write_record_at`], which overwrites the placeholder.
/// Record readers skip zero-length files, so the placeholder never
/// surfaces as an unreadable record. The runs dir is created here so
/// the minted promise stays writable; a dir that cannot be created
/// surfaces here as the error.
pub fn mint_record_path(
    runs_dir: &Path,
    scenario_id: &str,
    stamp: &str,
    git_short_hash: &str,
    dirty: bool,
) -> Result<PathBuf, String> {
    let base = record_filename(scenario_id, stamp, git_short_hash, dirty)?;
    std::fs::create_dir_all(runs_dir)
        .map_err(|err| format!("cannot create {}: {err}", runs_dir.display()))?;
    let stem = base.strip_suffix(".json").unwrap_or(base.as_str());
    let mut counter = 1u32;
    loop {
        let path = runs_dir.join(if counter == 1 {
            base.clone()
        } else {
            format!("{stem}-{counter}.json")
        });
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => counter += 1,
            Err(err) => return Err(format!("cannot reserve {}: {err}", path.display())),
        }
    }
}

pub fn write_record(runs_dir: &Path, record: &RunRecord) -> Result<PathBuf, String> {
    let stamp = utc_stamp(chrono::Utc::now());
    let path = mint_record_path(
        runs_dir,
        &record.scenario_id,
        &stamp,
        &record.config.git_short_hash,
        record.config.dirty,
    )?;
    write_record_at(&path, record)?;
    Ok(path)
}

/// Write the record to an exact, pre-minted path (atomic temp file +
/// rename, same as [`write_record`]).
pub fn write_record_at(path: &Path, record: &RunRecord) -> Result<(), String> {
    let json = serde_json::to_string_pretty(record)
        .map_err(|err| format!("cannot serialize the run record: {err}"))?;
    let temp = path.with_file_name(format!(
        "{}.tmp-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&temp, json)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::docs::AskEnvelope;

    fn sample_record() -> RunRecord {
        let ok_repeat = {
            let mut record = RepeatRecord::new(0);
            record.phases_ms.insert("spawn".into(), 120);
            record.phases_ms.insert("readiness".into(), 9_800);
            record.ingest = Some(IngestDoc {
                schema_version: 1,
                messages: 149,
                conversations: 42,
                bodies_ready: 149,
                bodies_unavailable: 0,
            });
            record.asks.push(AskRecord {
                query_id: "Q01".to_string(),
                question: "how many messages?".to_string(),
                answer: Some("observed answer text".to_string()),
                status: "ok".to_string(),
                latency_ms: 4_200,
                form: None,
            });
            record
        };
        let failed_repeat = {
            let mut record = RepeatRecord::new(1);
            record.mark_failed("pipeline failed: pipeline endpoint unavailable".to_string());
            record.stderr_tail =
                Some("[anymatter:cli] pipeline telemetry (extracted=3)".to_string());
            record
        };
        RunRecord {
            schema_version: RUN_RECORD_SCHEMA_VERSION,
            scenario_id: "northlight-machine".to_string(),
            world_hash: "0123456789abcdef".to_string(),
            manifest_sha256: "a".repeat(64),
            corpus_vintage: None,
            created_utc: "2026-09-14T00:00:00Z".to_string(),
            duration_ms: None,
            config: RunConfigRecord {
                cli_path: "anymatter-cli".to_string(),
                cli_absolute_path: "/usr/local/bin/anymatter-cli".to_string(),
                repeats: 2,
                model_mode: "base-url".to_string(),
                model_acquisition: "external".to_string(),
                timeout_secs: BTreeMap::from([("ask".to_string(), 150)]),
                stall_window_secs: 900,
                git_short_hash: "abc1234".to_string(),
                dirty: true,
            },
            repeats: vec![ok_repeat, failed_repeat],
        }
    }

    #[test]
    fn filename_carries_stamp_hash_and_dirty_suffix() {
        assert_eq!(
            record_filename("northlight-machine", "20260914T053000Z", "abc1234", false).unwrap(),
            "northlight-machine-20260914T053000Z-abc1234.json"
        );
        assert_eq!(
            record_filename("northlight-machine", "20260914T053000Z", "abc1234", true).unwrap(),
            "northlight-machine-20260914T053000Z-abc1234-dirty.json"
        );
    }

    /// Scenario ids become record filenames verbatim, so a
    /// path-shaped id would escape the runs dir — rejected with a
    /// clear error before anything is created.
    #[test]
    fn path_shaped_scenario_ids_are_rejected() {
        for bad in ["a/b", "a\\b", "..", "a/../b"] {
            let err = record_filename(bad, "20260914T053000Z", "abc1234", false).expect_err(bad);
            assert!(err.contains("invalid scenario id"), "{err}");
            let dir = std::env::temp_dir().join(format!(
                "anymatter-eval-record-reject-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let err =
                mint_record_path(&dir, bad, "20260914T053000Z", "abc1234", false).expect_err(bad);
            assert!(err.contains("invalid scenario id"), "{err}");
            assert!(!dir.exists(), "nothing is created for a rejected id");
        }
        assert!(
            record_filename("northlight-machine", "20260914T053000Z", "abc1234", false).is_ok()
        );
    }

    #[test]
    fn utc_stamp_formats_compact_utc() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-09-14T05:30:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(utc_stamp(at), "20260914T053000Z");
    }

    #[test]
    fn runs_dir_anchors_on_the_repo_root() {
        assert_eq!(
            runs_dir(Some(Path::new("/repo"))),
            PathBuf::from("/repo/anymatter_eval/runs")
        );
        assert_eq!(runs_dir(None), PathBuf::from("anymatter_eval/runs"));
    }

    #[test]
    fn serialized_record_carries_identity_not_expected_answers() {
        let record = sample_record();
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(&"a".repeat(64)), "manifest sha256 embedded");
        assert!(json.contains("0123456789abcdef"), "world hash embedded");
        assert!(
            json.contains("observed answer text"),
            "observed answers embedded"
        );

        let fixture = crate::expected::read(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db"),
        )
        .unwrap();
        for query in &fixture.queries {
            assert!(
                !json.contains(&query.answer_json),
                "expected answer of {} must not leak into the record",
                query.id
            );
        }
    }

    #[test]
    fn failed_repeat_shape_is_stable() {
        let record = sample_record();
        let failed = &record.repeats[1];
        assert_eq!(failed.status, "failed");
        assert!(failed.error.is_some());
        assert!(failed.stderr_tail.is_some());
        assert!(failed.asks.is_empty());
        let json: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&failed).unwrap()).unwrap();
        assert_eq!(json["status"], serde_json::json!("failed"));
        assert!(json["error"].is_string());
        assert!(json["stderr_tail"].is_string());
    }

    #[test]
    fn any_repeat_ok_reflects_repeat_statuses() {
        let record = sample_record();
        assert!(record.any_repeat_ok());
        let all_failed = RunRecord {
            repeats: vec![RepeatRecord::failed(0, "x".to_string())],
            ..sample_record()
        };
        assert!(!all_failed.any_repeat_ok());
    }

    /// The additive acquisition law: a stored config from before the
    /// field decodes (empty), a config with it round-trips verbatim.
    #[test]
    fn model_acquisition_round_trips_and_defaults_on_old_records() {
        let old: RunConfigRecord = serde_json::from_str(
            r#"{"cli_path":"anymatter-cli","cli_absolute_path":"/bin/anymatter-cli",
                "repeats":1,"model_mode":"base-url",
                "timeout_secs":{"ask":150},"git_short_hash":"abc1234","dirty":false}"#,
        )
        .unwrap();
        assert_eq!(
            old.model_acquisition, "",
            "old records decode with no acquisition"
        );
        let json = serde_json::to_string(&sample_record().config).unwrap();
        assert!(json.contains(r#""model_acquisition":"external""#), "{json}");
        let back: RunConfigRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.model_acquisition, "external");
    }

    /// duration_ms is additive: an old record serializes without it, a
    /// new record round-trips it verbatim.
    #[test]
    fn duration_ms_is_additive() {
        let old = serde_json::to_string(&sample_record()).unwrap();
        assert!(!old.contains("duration_ms"), "absent stays absent: {old}");
        let mut record = sample_record();
        record.duration_ms = Some(184_320);
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(r#""duration_ms":184320"#), "{json}");
    }

    /// corpus_vintage is additive the same way: a pre-vintage record
    /// serializes without it, a stamped record round-trips verbatim.
    #[test]
    fn corpus_vintage_is_additive() {
        let old = serde_json::to_string(&sample_record()).unwrap();
        assert!(
            !old.contains("corpus_vintage"),
            "absent stays absent: {old}"
        );
        let mut record = sample_record();
        record.corpus_vintage = Some(3);
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(r#""corpus_vintage":3"#), "{json}");
    }

    #[test]
    fn write_record_creates_dir_and_round_trips() {
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let record = sample_record();
        let path = write_record(&dir, &record).unwrap();
        assert!(path.is_file(), "record written: {}", path.display());
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("northlight-machine-"));
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["schema_version"], serde_json::json!(1));
        assert_eq!(written["repeats"].as_array().unwrap().len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two records written within the same second never overwrite
    /// each other: the second lands beside the first with a counter
    /// suffix.
    #[test]
    fn same_second_records_do_not_overwrite() {
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-record-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = write_record(&dir, &sample_record()).unwrap();
        let second = write_record(&dir, &sample_record()).unwrap();
        assert_ne!(first, second, "the collision gets a distinct name");
        assert!(first.is_file() && second.is_file(), "both records survive");
        let third = write_record(&dir, &sample_record()).unwrap();
        assert_ne!(third, first);
        assert_ne!(third, second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Minting up front and writing later lands the record exactly at
    /// the minted path: the mint reserves the name with an empty
    /// placeholder that write_record_at overwrites.
    #[test]
    fn minted_paths_write_where_they_promised() {
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-record-m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let minted = mint_record_path(
            &dir,
            "northlight-machine",
            "20261011T040000Z",
            "abc1234",
            false,
        )
        .unwrap();
        assert_eq!(
            minted,
            dir.join("northlight-machine-20261011T040000Z-abc1234.json")
        );
        assert!(minted.is_file(), "the mint reserves its name");
        assert_eq!(
            std::fs::metadata(&minted).unwrap().len(),
            0,
            "the reservation is an empty placeholder"
        );
        write_record_at(&minted, &sample_record()).unwrap();
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&minted).unwrap()).unwrap();
        assert_eq!(
            stored["scenario_id"],
            serde_json::json!("northlight-machine"),
            "the write overwrites the placeholder"
        );
        let second_mint = mint_record_path(
            &dir,
            "northlight-machine",
            "20261011T040000Z",
            "abc1234",
            false,
        )
        .unwrap();
        assert_ne!(second_mint, minted, "the written mint shifts the counter");
        assert!(second_mint.is_file(), "the second mint reserves too");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two runs started in the same second mint distinct paths: the
    /// second create_new fails with AlreadyExists and bumps the
    /// counter, so the later record can never overwrite the earlier
    /// one and the two runs keep separate run ids.
    #[test]
    fn same_second_mints_reserve_distinct_paths() {
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-record-d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = mint_record_path(
            &dir,
            "northlight-machine",
            "20261011T040000Z",
            "abc1234",
            false,
        )
        .unwrap();
        let second = mint_record_path(
            &dir,
            "northlight-machine",
            "20261011T040000Z",
            "abc1234",
            false,
        )
        .unwrap();
        assert_ne!(first, second);
        assert_eq!(
            second,
            dir.join("northlight-machine-20261011T040000Z-abc1234-2.json")
        );
        assert!(first.is_file() && second.is_file(), "both names are held");
        write_record_at(&first, &sample_record()).unwrap();
        write_record_at(&second, &sample_record()).unwrap();
        let first_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&first).unwrap()).unwrap();
        let second_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&second).unwrap()).unwrap();
        assert_eq!(first_json["schema_version"], serde_json::json!(1));
        assert_eq!(second_json["schema_version"], serde_json::json!(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ask_envelope_fields_flow_into_ask_records() {
        let envelope = AskEnvelope {
            schema_version: 1,
            answer: Some("text".to_string()),
            status: "ok".to_string(),
            model: Some("m".to_string()),
            extraction_version: 1,
            form: None,
            router: None,
        };
        let ask = AskRecord {
            query_id: "Q01".to_string(),
            question: "q".to_string(),
            answer: envelope.answer,
            status: envelope.status.clone(),
            latency_ms: 5,
            form: None,
        };
        assert_eq!(ask.status, "ok");
        assert_eq!(ask.answer.as_deref(), Some("text"));
    }

    /// The typed form's language tag rides the record verbatim — the
    /// per-query rendered language stays observable from a stored run.
    #[test]
    fn ask_form_lang_rides_the_record_serialization() {
        let ask = AskRecord {
            query_id: "Q09".to_string(),
            question: "Qui est Amélie Lavoie ?".to_string(),
            answer: Some("Amélie Lavoie — Fondation Rivière".to_string()),
            status: "ok".to_string(),
            latency_ms: 1,
            form: Some(AskFormDoc {
                outcome: "answered".to_string(),
                lang: Some("fr".to_string()),
                rows: Vec::new(),
                counts: None,
                value: None,
            }),
        };
        let json = serde_json::to_string(&ask).unwrap();
        assert!(json.contains("\"lang\":\"fr\""), "{json}");
    }
}
