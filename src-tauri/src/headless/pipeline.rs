//! Extraction drain for the headless CLI: a background std thread
//! looping the layer-1 `extraction_tick` over the store until idle,
//! stopped, or transport-dead. The LLM is injected as a boxed closure
//! so tests drain with fakes; the CLI injects the complete()-based
//! network adapter ([`network_llm`]).
//!
//! The tick already has per-message streak logic (3 retryables on one
//! message trip a transport terminal); the runner adds a coarser
//! guard so a dead endpoint cannot walk the whole mirror stamping
//! transport terminals: [`TRANSPORT_STREAK_LIMIT`] consecutive
//! transport-failure outcomes (Retryable or TransportTerminal) stop
//! the drain with a fixed error code.
//!
//! PRIVACY: state and logs carry counts and fixed codes only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::mlx::complete::complete_with_messages;
use crate::store::facts::extraction::{
    extraction_tick, TickOutcome, EXTRACTION_MAX_TOKENS, EXTRACTION_READ_TIMEOUT,
    EXTRACTION_TEMPERATURE,
};
use crate::store::facts::layer1::{
    completion_to_llm_result, extraction_messages, request_messages, ExtractionInput,
    ExtractionTelemetry, LlmCallError,
};
use crate::store::Store;

const TRANSPORT_STREAK_LIMIT: u32 = 10;

pub(crate) type PipelineLlm =
    dyn FnMut(&ExtractionInput, Option<&str>) -> Result<String, LlmCallError> + Send + 'static;

#[derive(Clone, Debug, Default, Serialize)]
pub struct PipelineState {
    pub running: bool,
    pub processed: u64,
    pub extracted: u64,
    pub terminal_failed: u64,
    pub retryable: u64,
    pub idle_done: bool,
    pub last_error: Option<String>,
}

pub struct PipelineRunner {
    store: Arc<Store>,
    state: Arc<Mutex<PipelineState>>,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PipelineRunner {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            state: Arc::new(Mutex::new(PipelineState::default())),
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }

    /// Start a drain run. Counts reset per run; a still-live worker
    /// from a previous run rejects the call. The LLM is injected so
    /// tests drain with fakes.
    pub(crate) fn start(
        &self,
        model_id: Option<String>,
        llm: Box<PipelineLlm>,
    ) -> Result<(), &'static str> {
        let mut worker = self.worker.lock().unwrap();
        if worker.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return Err("pipeline already running");
        }
        *self.state.lock().unwrap() = PipelineState {
            running: true,
            ..PipelineState::default()
        };
        self.stop.store(false, Ordering::Release);
        let store = self.store.clone();
        let state = self.state.clone();
        let stop = self.stop.clone();
        *worker = Some(thread::spawn(move || {
            drain(store, state, stop, model_id, llm)
        }));
        Ok(())
    }

    /// Start a drain run against the real model endpoint: builds the
    /// complete()-based network LLM and defers to [`start`]. This is
    /// the CLI-facing entry point.
    pub fn start_network(&self, base_url: &str, model: &str) -> Result<(), &'static str> {
        self.start(
            Some(model.to_string()),
            network_llm(base_url.to_string(), model.to_string()),
        )
    }

    pub fn stop_and_join(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }

    pub fn snapshot(&self) -> PipelineState {
        self.state.lock().unwrap().clone()
    }
}

fn drain(
    store: Arc<Store>,
    state: Arc<Mutex<PipelineState>>,
    stop: Arc<AtomicBool>,
    model_id: Option<String>,
    mut llm: Box<PipelineLlm>,
) {
    let mut telemetry = ExtractionTelemetry::default();
    let mut transport_streak = 0u32;
    while !stop.load(Ordering::Acquire) {
        // SAFETY: a panic anywhere in one tick must not kill this
        // thread — nothing was committed, so the next tick re-claims
        // the same message (same containment contract as the app's
        // extraction loop).
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            extraction_tick(
                &store,
                model_id.as_deref(),
                &mut llm,
                &mut telemetry,
                now_unix_ms(),
            )
        }));
        let outcome = match tick {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => {
                finish(&state, Some("pipeline store error"));
                return;
            }
            Err(_) => {
                finish(&state, Some("pipeline panic"));
                return;
            }
        };
        let mut g = state.lock().unwrap();
        match outcome {
            TickOutcome::Extracted => {
                g.extracted += 1;
                transport_streak = 0;
            }
            TickOutcome::TerminalLength | TickOutcome::TerminalParse => {
                g.terminal_failed += 1;
                transport_streak = 0;
            }
            TickOutcome::TransportTerminal => {
                g.terminal_failed += 1;
                transport_streak += 1;
            }
            TickOutcome::Retryable => {
                g.retryable += 1;
                transport_streak += 1;
            }
            TickOutcome::Idle => {
                g.idle_done = true;
                g.running = false;
                return;
            }
        }
        g.processed = g.extracted + g.terminal_failed;
        if transport_streak >= TRANSPORT_STREAK_LIMIT {
            g.last_error = Some("pipeline endpoint unavailable".to_string());
            g.running = false;
            return;
        }
    }
    finish(&state, None);
}

fn finish(state: &Arc<Mutex<PipelineState>>, error: Option<&str>) {
    let mut g = state.lock().unwrap();
    if let Some(code) = error {
        g.last_error = Some(code.to_string());
    }
    g.running = false;
}

/// The real LLM adapter: layer1's own prompt pieces over
/// `complete_with_messages`, identical to the app worker's network
/// call. Owned agent + endpoint so the box is Send + 'static.
pub(crate) fn network_llm(base_url: String, model: String) -> Box<PipelineLlm> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();
    Box::new(move |input, retry| {
        let (system, fewshots, document, extra) = extraction_messages(input, retry);
        let messages = request_messages(system, fewshots, &document, extra.as_deref());
        completion_to_llm_result(complete_with_messages(
            &agent,
            &base_url,
            &model,
            &messages,
            EXTRACTION_MAX_TOKENS,
            EXTRACTION_TEMPERATURE,
            false,
        ))
    })
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::scratch;
    use rusqlite::params;

    const GOOD_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;

    fn crafted(tag: &str) -> (Arc<Store>, std::path::PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
                     VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        (Arc::new(store), dir)
    }

    fn ready_row(store: &Store, rowid: i64, message_id: i64, body: &str) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, subject,
                        body_text, body_state, body_version)
                     VALUES (?1, 1, ?2, 'someone@example.test', 'A subject',
                        ?3, 'ready', 1)",
                    params![rowid, message_id, body],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn wait_until_done(runner: &PipelineRunner) -> PipelineState {
        let deadline = std::time::SystemTime::now() + Duration::from_secs(5);
        loop {
            let state = runner.snapshot();
            if !state.running {
                return state;
            }
            if std::time::SystemTime::now() > deadline {
                panic!("pipeline did not finish within 5s: {state:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn drain_extracts_all_messages_then_goes_idle() {
        let (store, dir) = crafted("pipeline-idle");
        ready_row(&store, 1, 101, "Hello,\n\nOne.");
        ready_row(&store, 2, 102, "Hello,\n\nTwo.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                Some("test-model".to_string()),
                Box::new(|_, _| Ok(GOOD_JSON.to_string())),
            )
            .unwrap();
        let state = wait_until_done(&runner);
        assert!(state.idle_done);
        assert_eq!(state.extracted, 2);
        assert_eq!(state.terminal_failed, 0);
        assert_eq!(state.processed, 2);
        assert_eq!(state.retryable, 0);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stop_flag_halts_before_idle() {
        let (store, dir) = crafted("pipeline-stop");
        for rowid in 1..=20 {
            ready_row(&store, rowid, 100 + rowid, "Hello,\n\nBody.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(20));
                    Ok(GOOD_JSON.to_string())
                }),
            )
            .unwrap();
        thread::sleep(Duration::from_millis(60));
        runner.stop_and_join();
        let state = runner.snapshot();
        assert!(!state.running);
        assert!(!state.idle_done);
        assert_eq!(state.last_error, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dead_endpoint_stops_at_the_transport_streak_limit() {
        let (store, dir) = crafted("pipeline-dead");
        for rowid in 1..=4 {
            ready_row(&store, rowid, 100 + rowid, "Body.");
        }
        let runner = PipelineRunner::new(store);
        runner
            .start(None, Box::new(|_, _| Err(LlmCallError::Retryable)))
            .unwrap();
        let state = wait_until_done(&runner);
        assert_eq!(
            state.last_error.as_deref(),
            Some("pipeline endpoint unavailable")
        );
        assert!(!state.idle_done);
        // Each message burns two retryables before its transport
        // terminal; the streak trips at ten, one retryable into the
        // fourth message.
        assert_eq!(state.retryable, 7);
        assert_eq!(state.terminal_failed, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_start_while_running_is_rejected() {
        let (store, dir) = crafted("pipeline-double");
        ready_row(&store, 1, 101, "Body.");
        let runner = PipelineRunner::new(store);
        runner
            .start(
                None,
                Box::new(|_, _| {
                    thread::sleep(Duration::from_millis(20));
                    Ok(GOOD_JSON.to_string())
                }),
            )
            .unwrap();
        let err = runner
            .start(None, Box::new(|_, _| Ok(GOOD_JSON.to_string())))
            .unwrap_err();
        assert_eq!(err, "pipeline already running");
        runner.stop_and_join();
        assert!(runner
            .start(None, Box::new(|_, _| Ok(GOOD_JSON.to_string())))
            .is_ok());
        runner.stop_and_join();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
