//! The repeat runner: one fresh CLI child, temp dir, and store per
//! repeat; phases timed into the run record; every failure path
//! (error, timeout, panic) still cleans up its temp dir.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::record::{AskRecord, RepeatRecord};

use super::docs::{IngestDoc, LabelsDoc, PipelineStatusDoc, SeedDoc, StartedDoc};
use super::session::{CliSession, SessionError, SharedTail, StderrTail, POLL_INTERVAL};
use super::RepeatSpec;

const PIPELINE_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_WARMING: &str = "model warming";
/// The sibling file the emission stage writes the owner's sent mail
/// into, beside corpus.mbox.
const SENT_MBOX_NAME: &str = "sent.mbox";

/// Run `repeats` independent repeats sequentially, returning one
/// record per repeat (ok or failed). A panicking repeat becomes a
/// failed record — its temp-dir guard unwinds with the task — and the
/// next repeat still runs.
pub async fn run_all_repeats(spec: &RepeatSpec, repeats: usize) -> Vec<RepeatRecord> {
    let mut records = Vec::with_capacity(repeats);
    for index in 0..repeats {
        let handle = tokio::spawn(run_repeat(spec.clone(), index));
        let record = match handle.await {
            Ok(record) => record,
            Err(join_error) => RepeatRecord::failed(
                index,
                if join_error.is_panic() {
                    "repeat panicked"
                } else {
                    "repeat cancelled"
                }
                .to_string(),
            ),
        };
        println!("repeat {}: {}", index, record.status);
        records.push(record);
    }
    records
}

async fn run_repeat(spec: RepeatSpec, index: usize) -> RepeatRecord {
    let mut record = RepeatRecord::new(index);
    let Some(dir) = TempDirGuard::create(index) else {
        record.mark_failed("cannot create the repeat temp dir".to_string());
        return record;
    };
    let stderr_tail: SharedTail = Arc::new(Mutex::new(StderrTail::default()));
    let outcome = tokio::time::timeout(
        spec.timeouts.repeat,
        repeat_phases(&spec, dir.path(), stderr_tail.clone(), &mut record),
    )
    .await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => record.mark_failed(error),
        Err(_elapsed) => record.mark_failed("repeat timed out".to_string()),
    }
    if !record.is_ok() && record.stderr_tail.is_none() {
        if let Ok(tail) = stderr_tail.lock() {
            let text = tail.snapshot();
            if !text.is_empty() {
                record.stderr_tail = Some(text);
            }
        }
    }
    record
}

async fn repeat_phases(
    spec: &RepeatSpec,
    dir: &Path,
    stderr_tail: SharedTail,
    record: &mut RepeatRecord,
) -> Result<(), String> {
    let db_path = dir.join("store.db");

    let started = tokio::time::Instant::now();
    let session = CliSession::spawn(
        &spec.cli_path,
        &db_path,
        stderr_tail,
        spec.timeouts.handshake,
    )
    .await
    .map_err(|err| err.to_string())?;
    record.phases_ms.insert("spawn".into(), elapsed_ms(started));

    let result = phases(spec, &session, record).await;
    session.shutdown().await;
    result
}

async fn phases(
    spec: &RepeatSpec,
    session: &CliSession,
    record: &mut RepeatRecord,
) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let health = session
        .wait_ready(spec.timeouts.readiness)
        .await
        .map_err(|err| err.to_string())?;
    record.health = Some(health);
    record
        .phases_ms
        .insert("readiness".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    let ingest: IngestDoc = session
        .call_doc(
            "ingest",
            "ingest_corpus",
            Some(path_arg("mbox_path", &spec.corpus_path, "archive")),
            spec.timeouts.ingest,
        )
        .await
        .map_err(|err| err.to_string())?;
    record.ingest = Some(ingest);

    // The owner's sent mail lives in a fixed sibling file. Render
    // writes it unconditionally, so an owner-less scenario yields a
    // zero-byte sent.mbox whose ingest would fail with NoMessages;
    // absent (legacy shape) and empty are both skips, not failures.
    let sent_path = spec.corpus_path.with_file_name(SENT_MBOX_NAME);
    if let Some(note) = sent_skip_note(&sent_path) {
        record.notes.push(note);
    } else {
        let sent_ingest: IngestDoc = session
            .call_doc(
                "ingest",
                "ingest_corpus",
                Some(path_arg("mbox_path", &sent_path, "sent")),
                spec.timeouts.ingest,
            )
            .await
            .map_err(|err| err.to_string())?;
        record.sent_ingest = Some(sent_ingest);
    }
    record
        .phases_ms
        .insert("ingest".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    pipeline_phase(session, spec.timeouts.pipeline, record).await?;
    record
        .phases_ms
        .insert("pipeline".into(), elapsed_ms(started));

    // Ground-truth sender classes land AFTER the pipeline drain: the
    // canonical newest-fact-wins precedence then makes the seeds
    // override the model's classifications, deterministically. Labels
    // and asks run after the seeds so both observe the seeded view.
    if !spec.seeds.is_empty() {
        let seed_started = tokio::time::Instant::now();
        let seed: SeedDoc = session
            .call_doc(
                "seed",
                "seed_sender_facts",
                Some(seed_args(&spec.seeds)),
                PIPELINE_CALL_TIMEOUT,
            )
            .await
            .map_err(|err| err.to_string())?;
        record.seed = Some(seed);
        record
            .phases_ms
            .insert("seed".into(), elapsed_ms(seed_started));
    }

    let started = tokio::time::Instant::now();
    let labels: LabelsDoc = session
        .call_doc("labels", "eval_labels", None, spec.timeouts.labels)
        .await
        .map_err(|err| err.to_string())?;
    record.labels = Some(labels);
    record
        .phases_ms
        .insert("labels".into(), elapsed_ms(started));

    let started = tokio::time::Instant::now();
    for query in &spec.queries {
        let ask_started = tokio::time::Instant::now();
        let envelope = session
            .ask(&query.question, spec.timeouts.ask)
            .await
            .map_err(|err| err.to_string())?;
        record.asks.push(AskRecord {
            query_id: query.id.clone(),
            question: query.question.clone(),
            answer: envelope.answer,
            status: envelope.status,
            latency_ms: elapsed_ms(ask_started),
            form: envelope.form,
        });
    }
    record.phases_ms.insert("asks".into(), elapsed_ms(started));

    Ok(())
}

/// Start the pipeline (retrying the CLI's retryable "model warming"
/// error within the budget) and poll status until the terminal state;
/// success requires idle_done with a null last_error. The terminal
/// status doc is recorded on both the success and failure paths.
async fn pipeline_phase(
    session: &CliSession,
    budget: Duration,
    record: &mut RepeatRecord,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        match session
            .call_doc::<StartedDoc>("pipeline", "run_pipeline", None, PIPELINE_CALL_TIMEOUT)
            .await
        {
            Ok(started) => {
                if !started.started {
                    return Err("run_pipeline did not start the pipeline".to_string());
                }
                break;
            }
            Err(SessionError::Tool { code, .. }) if code == MODEL_WARMING => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(
                        "run_pipeline still 'model warming' after the pipeline budget".to_string(),
                    );
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    loop {
        let status = session
            .call_doc::<PipelineStatusDoc>(
                "pipeline",
                "pipeline_status",
                None,
                PIPELINE_CALL_TIMEOUT,
            )
            .await
            .map_err(|err| err.to_string())?;
        if !status.running {
            record.pipeline_status = Some(status.clone());
            if status.succeeded() {
                return Ok(());
            }
            let code = status
                .last_error
                .unwrap_or_else(|| "pipeline finished without idle_done".to_string());
            return Err(format!("pipeline failed: {code}"));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("pipeline did not reach a terminal state within the budget".to_string());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn elapsed_ms(started: tokio::time::Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Why the sent-mail ingest is skipped, or None when it should run:
/// the sibling file is absent (a legacy scenario shape) or exists but
/// carries no messages (render writes sent.mbox unconditionally, so
/// an owner-less scenario produces a zero-byte file). Either way an
/// ingest call would fail with NoMessages and kill the repeat.
fn sent_skip_note(path: &Path) -> Option<String> {
    let is_empty_file = std::fs::metadata(path)
        .ok()
        .filter(|meta| meta.is_file())
        .is_some_and(|meta| meta.len() == 0);
    if is_empty_file {
        Some(format!("{SENT_MBOX_NAME} empty; sent-mail ingest skipped"))
    } else if path.is_file() {
        None
    } else {
        Some(format!("{SENT_MBOX_NAME} absent; sent-mail ingest skipped"))
    }
}

fn path_arg(
    key: &str,
    value: &Path,
    mailbox_kind: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert(
        key.to_string(),
        serde_json::Value::String(value.to_string_lossy().into_owned()),
    );
    map.insert(
        "mailbox_kind".to_string(),
        serde_json::Value::String(mailbox_kind.to_string()),
    );
    map
}

fn seed_args(
    seeds: &[super::seeds::SenderClassSeed],
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert(
        "seeds".to_string(),
        serde_json::to_value(seeds).expect("seed payload serializes"),
    );
    map
}

/// Fresh repeat workspace under the system temp dir; removal runs on
/// Drop — success, error, timeout, and panic alike.
struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn create(index: usize) -> Option<Self> {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-run-{}-r{index}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok().map(|()| Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_guard_creates_and_drop_removes() {
        let observed = {
            let guard = TempDirGuard::create(0).expect("create guard");
            let path = guard.path().to_path_buf();
            assert!(path.is_dir());
            path
        };
        assert!(!observed.exists(), "Drop removed the repeat temp dir");
    }

    #[test]
    fn guard_reuses_a_stale_directory_name() {
        let first = TempDirGuard::create(1).expect("first guard");
        let stale = first.path().join("stale.txt");
        std::fs::write(&stale, "leftover").unwrap();
        drop(first);
        let second = TempDirGuard::create(1).expect("second guard");
        assert!(
            !second.path().join("stale.txt").exists(),
            "stale dir cleared"
        );
    }

    #[test]
    fn sent_skip_note_distinguishes_absent_empty_and_ingestable() {
        let guard = TempDirGuard::create(2).expect("create guard");
        let absent = guard.path().join("sent.mbox");
        assert_eq!(
            sent_skip_note(&absent),
            Some("sent.mbox absent; sent-mail ingest skipped".to_string())
        );

        let empty = guard.path().with_file_name("sent-empty.mbox");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            sent_skip_note(&empty),
            Some("sent.mbox empty; sent-mail ingest skipped".to_string())
        );

        let populated = guard.path().with_file_name("sent-full.mbox");
        std::fs::write(&populated, b"From a@example.test\n\nbody\n").unwrap();
        assert_eq!(sent_skip_note(&populated), None, "a real mbox ingests");

        let directory = guard.path().join("sent-dir.mbox");
        std::fs::create_dir_all(&directory).unwrap();
        assert_eq!(
            sent_skip_note(&directory),
            Some("sent.mbox absent; sent-mail ingest skipped".to_string()),
            "a non-file is not ingestable"
        );
    }
}
