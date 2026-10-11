//! The `run --json-events` live stream: one JSON object per line on
//! stdout while the human stream moves to stderr. Envelope law: every
//! event carries `schema_version` plus the `event` tag and its
//! payload fields; consumers ignore unknown future fields (serde's
//! default), and the stream is ephemeral — events are never persisted,
//! so the additive law covers extra fields only, not missing ones.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

pub const RUN_EVENT_SCHEMA_VERSION: u32 = 1;

/// The four stream events. `repeat` indices are zero-based, matching
/// the run record's `RepeatRecord::index`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RunEvent {
    /// Emitted once the resolved config is fully known (scenario,
    /// binary, model acquisition) and before the first repeat starts.
    RunStart {
        schema_version: u32,
        scenario: String,
        repeats: usize,
        /// Absolute path of the resolved anymatter-cli binary.
        cli_path: String,
        /// "debug" | "release" | "custom".
        cli_channel: String,
        /// Staleness label from the binary's mtime ("today", …).
        cli_built: String,
        model_mode: String,
        /// "external" | "door-spawned" | "door-adopted".
        model_acquisition: String,
        manifest_path: String,
        world_hash: String,
        manifest_sha256: String,
    },
    /// A throttled progress sample from inside a repeat. Pipeline
    /// samples carry the CLI's raw phase name (JSON-escaped by serde;
    /// unknown future phases pass through by design, unlike the human
    /// line which renders them as a fixed token) and its progress doc
    /// fields verbatim; ask samples carry `phase: "ask"` with the
    /// done/total ask counts and no rate or eta.
    Progress {
        schema_version: u32,
        repeat: usize,
        repeats: usize,
        phase: String,
        done: u64,
        total: u64,
        rate_per_sec: f64,
        eta_ms: Option<u64>,
        elapsed_ms: u64,
    },
    /// Emitted after each repeat closes, ok or failed.
    RepeatDone {
        schema_version: u32,
        repeat: usize,
        /// "ok" | "failed" — the record's status string.
        status: String,
        /// Wall-clock duration of the whole repeat.
        duration_ms: u64,
        /// Per-phase timings, the same map the run record stores.
        phases_ms: BTreeMap<String, u64>,
    },
    /// The final event: where the record (and report, when scoring
    /// produced one) landed, the scoring outcome, and the process's
    /// exit code.
    RunEnd {
        schema_version: u32,
        record_path: Option<String>,
        report_path: Option<String>,
        /// "ok" (card written, oracle self-test passed) | "skipped"
        /// (no scoreable repeats) | "failed" (scoring errored — retry
        /// command on stderr — or the oracle self-test failed) |
        /// "off" (--no-score). Lines from an emitter older than the
        /// field decode with "" — treat it as an unknown outcome.
        #[serde(default)]
        score: String,
        exit: u8,
    },
}

/// Shared, cloneable event sink. A disabled log drops every event —
/// the no-flag path pays one no-op branch per emission.
#[derive(Clone)]
pub struct RunEventLog {
    sink: Option<Arc<Mutex<dyn Write + Send>>>,
}

impl RunEventLog {
    pub fn disabled() -> Self {
        Self { sink: None }
    }

    /// A log writing to a caller-provided sink — the run card's tee
    /// uses this so --json-events lines also land in the card tail.
    pub fn with_sink(sink: Box<dyn Write + Send>) -> Self {
        Self {
            sink: Some(Arc::new(Mutex::new(sink))),
        }
    }

    /// One line per event on stdout, flushed immediately so a pipe
    /// reader observes each event as it happens.
    pub fn stdout() -> Self {
        Self::with_sink(Box::new(std::io::stdout()))
    }

    /// Test seam: capture emissions in a shared buffer.
    pub fn to_buffer() -> (Self, Arc<Mutex<Vec<u8>>>) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                sink: Some(buffer.clone()),
            },
            buffer,
        )
    }

    pub fn emit(&self, event: &RunEvent) {
        let Some(sink) = &self.sink else { return };
        // Poison recovery matches ProgressOut's: a panicking writer
        // must not silence run_end for the rest of the run.
        let mut sink = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = serde_json::to_writer(&mut *sink, event);
        let _ = sink.write_all(b"\n");
        let _ = sink.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_start_round_trips_with_the_envelope_first() {
        let event = RunEvent::RunStart {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            scenario: "northlight-machine".to_string(),
            repeats: 3,
            cli_path: "/repo/src-tauri/target/debug/anymatter-cli".to_string(),
            cli_channel: "debug".to_string(),
            cli_built: "today".to_string(),
            model_mode: "sidecar".to_string(),
            model_acquisition: "door-adopted".to_string(),
            manifest_path: "/repo/anymatter_eval/scenarios/northlight-machine/manifest_eval.db"
                .to_string(),
            world_hash: "0123456789abcdef".to_string(),
            manifest_sha256: "a".repeat(64),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(
            json,
            format!(
                "{{\"event\":\"run_start\",\"schema_version\":1,\
                 \"scenario\":\"northlight-machine\",\"repeats\":3,\
                 \"cli_path\":\"/repo/src-tauri/target/debug/anymatter-cli\",\
                 \"cli_channel\":\"debug\",\"cli_built\":\"today\",\
                 \"model_mode\":\"sidecar\",\"model_acquisition\":\"door-adopted\",\
                 \"manifest_path\":\"/repo/anymatter_eval/scenarios/northlight-machine/manifest_eval.db\",\
                 \"world_hash\":\"0123456789abcdef\",\"manifest_sha256\":\"{}\"}}",
                "a".repeat(64)
            ),
            "field order: tag, then payload in declaration order"
        );
        assert_eq!(serde_json::from_str::<RunEvent>(&json).unwrap(), event);
    }

    #[test]
    fn progress_round_trips_with_pipeline_fields() {
        let event = RunEvent::Progress {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            repeat: 0,
            repeats: 3,
            phase: "extracting".to_string(),
            done: 34,
            total: 149,
            rate_per_sec: 2.1,
            eta_ms: Some(90_000),
            elapsed_ms: 12_000,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(
            json,
            "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":0,\"repeats\":3,\
             \"phase\":\"extracting\",\"done\":34,\"total\":149,\"rate_per_sec\":2.1,\
             \"eta_ms\":90000,\"elapsed_ms\":12000}"
        );
        assert_eq!(serde_json::from_str::<RunEvent>(&json).unwrap(), event);
    }

    /// The warm-up shape: eta null. Ask samples reuse it with
    /// `phase: "ask"`, zero rate, and zero elapsed.
    #[test]
    fn progress_decodes_the_warmup_and_ask_shapes() {
        let warmup: RunEvent = serde_json::from_str(
            "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":2,\"repeats\":3,\
             \"phase\":\"extracting\",\"done\":3,\"total\":149,\"rate_per_sec\":0.6,\
             \"eta_ms\":null,\"elapsed_ms\":4000}",
        )
        .unwrap();
        assert_eq!(
            warmup,
            RunEvent::Progress {
                schema_version: 1,
                repeat: 2,
                repeats: 3,
                phase: "extracting".to_string(),
                done: 3,
                total: 149,
                rate_per_sec: 0.6,
                eta_ms: None,
                elapsed_ms: 4_000,
            }
        );
        let ask: RunEvent = serde_json::from_str(
            "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":0,\"repeats\":1,\
             \"phase\":\"ask\",\"done\":4,\"total\":10,\"rate_per_sec\":0.0,\
             \"eta_ms\":null,\"elapsed_ms\":0}",
        )
        .unwrap();
        assert_eq!(
            ask,
            RunEvent::Progress {
                schema_version: 1,
                repeat: 0,
                repeats: 1,
                phase: "ask".to_string(),
                done: 4,
                total: 10,
                rate_per_sec: 0.0,
                eta_ms: None,
                elapsed_ms: 0,
            }
        );
    }

    #[test]
    fn repeat_done_round_trips_with_the_phase_map() {
        let event = RunEvent::RepeatDone {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            repeat: 0,
            status: "ok".to_string(),
            duration_ms: 1_264_000,
            phases_ms: BTreeMap::from([
                ("asks".to_string(), 9_000),
                ("ingest".to_string(), 64_000),
                ("pipeline".to_string(), 1_080_000),
            ]),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(
            json,
            "{\"event\":\"repeat_done\",\"schema_version\":1,\"repeat\":0,\"status\":\"ok\",\
             \"duration_ms\":1264000,\
             \"phases_ms\":{\"asks\":9000,\"ingest\":64000,\"pipeline\":1080000}}",
            "BTreeMap keeps the phase map's key order stable"
        );
        assert_eq!(serde_json::from_str::<RunEvent>(&json).unwrap(), event);
    }

    #[test]
    fn run_end_round_trips_and_tolerates_null_paths() {
        let graded = RunEvent::RunEnd {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            record_path: Some("/runs/northlight-machine-x.json".to_string()),
            report_path: Some("/runs/northlight-machine-x.report.txt".to_string()),
            score: "ok".to_string(),
            exit: 0,
        };
        let json = serde_json::to_string(&graded).unwrap();
        assert_eq!(
            json,
            "{\"event\":\"run_end\",\"schema_version\":1,\
             \"record_path\":\"/runs/northlight-machine-x.json\",\
             \"report_path\":\"/runs/northlight-machine-x.report.txt\",\
             \"score\":\"ok\",\"exit\":0}"
        );
        assert_eq!(serde_json::from_str::<RunEvent>(&json).unwrap(), graded);

        let ungraded: RunEvent = serde_json::from_str(
            "{\"event\":\"run_end\",\"schema_version\":1,\"record_path\":null,\
              \"report_path\":null,\"score\":\"failed\",\"exit\":1}",
        )
        .unwrap();
        assert_eq!(
            ungraded,
            RunEvent::RunEnd {
                schema_version: 1,
                record_path: None,
                report_path: None,
                score: "failed".to_string(),
                exit: 1,
            }
        );

        // A line from an emitter older than the score field decodes
        // with the empty default instead of breaking the consumer.
        let old_shape: RunEvent = serde_json::from_str(
            "{\"event\":\"run_end\",\"schema_version\":1,\"record_path\":null,\
              \"report_path\":null,\"exit\":2}",
        )
        .unwrap();
        assert_eq!(
            old_shape,
            RunEvent::RunEnd {
                schema_version: 1,
                record_path: None,
                report_path: None,
                score: String::new(),
                exit: 2,
            }
        );
    }

    /// Additive law: a consumer decoding a stream from a newer engine
    /// ignores fields it does not know yet.
    #[test]
    fn unknown_future_fields_still_decode() {
        let decoded: RunEvent = serde_json::from_str(
            "{\"event\":\"progress\",\"schema_version\":1,\"repeat\":0,\"repeats\":3,\
             \"phase\":\"embedding\",\"done\":1,\"total\":2,\"rate_per_sec\":1.0,\
             \"eta_ms\":1000,\"elapsed_ms\":500,\"future_field\":{\"nested\":true}}",
        )
        .unwrap();
        match decoded {
            RunEvent::Progress { phase, .. } => assert_eq!(phase, "embedding"),
            other => panic!("wrong variant decoded: {other:?}"),
        }
    }

    #[test]
    fn an_unknown_event_name_rejects_instead_of_guessing() {
        assert!(serde_json::from_str::<RunEvent>(
            "{\"event\":\"run_middle\",\"schema_version\":1}"
        )
        .is_err());
    }

    #[test]
    fn a_disabled_log_drops_events_and_a_buffered_one_captures_lines() {
        RunEventLog::disabled().emit(&RunEvent::RunEnd {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            record_path: None,
            report_path: None,
            score: "off".to_string(),
            exit: 2,
        });
        let (log, buffer) = RunEventLog::to_buffer();
        log.emit(&RunEvent::RunEnd {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            record_path: None,
            report_path: None,
            score: "off".to_string(),
            exit: 2,
        });
        log.emit(&RunEvent::Progress {
            schema_version: RUN_EVENT_SCHEMA_VERSION,
            repeat: 0,
            repeats: 1,
            phase: "ask".to_string(),
            done: 1,
            total: 10,
            rate_per_sec: 0.0,
            eta_ms: None,
            elapsed_ms: 0,
        });
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per event:\n{text}");
        assert!(lines[0].starts_with("{\"event\":\"run_end\""));
        assert!(lines[1].starts_with("{\"event\":\"progress\""));
        assert!(
            text.ends_with('\n'),
            "every event line is newline-terminated"
        );
    }
}
