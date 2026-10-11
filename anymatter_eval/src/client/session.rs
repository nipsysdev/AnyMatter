//! One anymatter-cli child session: spawn with a deterministic env,
//! piped stderr drained into a bounded tail, the readiness poll, and
//! every tool call as a cancellable rmcp request carrying a phase
//! budget.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientRequest, ContentBlock,
    ServerResult,
};
use rmcp::service::{PeerRequestOptions, RoleClient, RunningService, ServiceError};
use rmcp::transport::TokioChildProcess;
use rmcp::ServiceExt;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::apply_child_env;
use super::docs::{AskEnvelope, HealthDoc};

pub const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Per-call timeout for polling calls (health, pipeline_status,
/// run_pipeline) — individual calls are quick; the phase budget lives
/// in the caller's poll loop.
const POLL_CALL_TIMEOUT: Duration = Duration::from_secs(30);

const STDERR_TAIL_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("spawn failed: {0}")]
    Spawn(String),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("{phase} timed out")]
    PhaseTimeout { phase: &'static str },
    #[error("{phase}: CLI error '{code}'")]
    Tool { phase: &'static str, code: String },
    #[error("{phase}: connection lost")]
    Connection { phase: &'static str },
    #[error("{phase}: unexpected response type")]
    UnexpectedResponse { phase: &'static str },
    #[error("{phase}: bad result payload: {detail}")]
    Decode { phase: &'static str, detail: String },
    #[error(
        "model never became ready (configured={configured} warming={warming} healthy={healthy})"
    )]
    NotReady {
        configured: bool,
        warming: bool,
        healthy: bool,
    },
}

pub type SharedTail = Arc<Mutex<StderrTail>>;

/// Bounded stderr tail (whole lines, last ~64 KiB) for failure
/// diagnostics. The CLI's stderr is fixed codes only — safe to keep.
#[derive(Debug, Default)]
pub struct StderrTail {
    lines: VecDeque<String>,
    bytes: usize,
}

impl StderrTail {
    /// The last `n` whole lines, oldest first.
    pub fn recent(&self, n: usize) -> Vec<&str> {
        let skip = self.lines.len().saturating_sub(n);
        self.lines.iter().skip(skip).map(String::as_str).collect()
    }

    fn push(&mut self, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.bytes > STDERR_TAIL_MAX_BYTES {
            match self.lines.pop_front() {
                Some(front) => self.bytes -= front.len() + 1,
                None => break,
            }
        }
    }

    pub fn snapshot(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

pub struct CliSession {
    service: RunningService<RoleClient, ()>,
    stderr_tail: SharedTail,
}

impl CliSession {
    pub async fn spawn(
        cli_path: &Path,
        db_path: &Path,
        resolved_base_url: Option<&str>,
        fixed_now: Option<&str>,
        stderr_tail: SharedTail,
        handshake_timeout: Duration,
    ) -> Result<Self, SessionError> {
        let mut cmd = tokio::process::Command::new(cli_path);
        cmd.arg("--db").arg(db_path);
        apply_child_env(&mut cmd, resolved_base_url, fixed_now);
        let (transport, stderr) = TokioChildProcess::builder(cmd)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| SessionError::Spawn(err.to_string()))?;
        if let Some(stderr) = stderr {
            tokio::spawn(drain_stderr(stderr, stderr_tail.clone()));
        }
        // serve() runs the initialize handshake; a child that dies
        // before answering surfaces here.
        let service = tokio::time::timeout(handshake_timeout, ().serve(transport))
            .await
            .map_err(|_| SessionError::Handshake("handshake timed out".to_string()))?
            .map_err(|err| SessionError::Handshake(err.to_string()))?;
        Ok(CliSession {
            service,
            stderr_tail,
        })
    }

    pub async fn shutdown(self) {
        // cancel() drives transport close: stdin EOF lets the CLI exit
        // cleanly; a lingering child is killed after a bounded wait.
        let _ = self.service.cancel().await;
    }

    pub fn stderr_tail(&self) -> &SharedTail {
        &self.stderr_tail
    }

    /// Poll health until the model is ready (configured AND not
    /// warming AND healthy — `configured` alone stays true throughout
    /// warming) or the budget runs out.
    pub async fn wait_ready(&self, budget: Duration) -> Result<HealthDoc, SessionError> {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let health = self.health().await?;
            if health.ready() {
                return Ok(health);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(SessionError::NotReady {
                    configured: health.model.configured,
                    warming: health.model.warming,
                    healthy: health.model.healthy,
                });
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    pub async fn health(&self) -> Result<HealthDoc, SessionError> {
        self.call_doc("readiness", "health", None, POLL_CALL_TIMEOUT)
            .await
    }

    /// ask_query never sets is_error: failure arrives as
    /// `envelope.status != "ok"`, so no is_error check here.
    pub async fn ask(
        &self,
        question: &str,
        timeout: Duration,
    ) -> Result<AskEnvelope, SessionError> {
        let result = self
            .call_tool(
                "ask",
                "ask_query",
                Some(single_arg("question", question)),
                timeout,
            )
            .await?;
        let text = single_text(&result, "ask")?;
        serde_json::from_str(text).map_err(|err| SessionError::Decode {
            phase: "ask",
            detail: err.to_string(),
        })
    }

    /// Call a tool whose result is a JSON document: is_error is
    /// checked first and surfaces the CLI's fixed error string.
    pub async fn call_doc<T: DeserializeOwned + Send>(
        &self,
        phase: &'static str,
        tool: &str,
        arguments: Option<Map<String, Value>>,
        timeout: Duration,
    ) -> Result<T, SessionError> {
        let result = self.call_tool(phase, tool, arguments, timeout).await?;
        if result.is_error.unwrap_or(false) {
            return Err(SessionError::Tool {
                phase,
                code: first_text(&result),
            });
        }
        let text = single_text(&result, phase)?;
        serde_json::from_str(text).map_err(|err| SessionError::Decode {
            phase,
            detail: err.to_string(),
        })
    }

    /// The single funnel for every tool call: a cancellable request so
    /// a timeout sends server-side cancellation instead of abandoning
    /// the future with the server still working.
    async fn call_tool(
        &self,
        phase: &'static str,
        tool: &str,
        arguments: Option<Map<String, Value>>,
        timeout: Duration,
    ) -> Result<CallToolResult, SessionError> {
        let mut params = CallToolRequestParams::new(tool.to_string());
        if let Some(map) = arguments {
            params = params.with_arguments(map);
        }
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let handle = self
            .service
            .peer()
            .send_cancellable_request(request, PeerRequestOptions::with_timeout(timeout))
            .await
            .map_err(|_| SessionError::Connection { phase })?;
        let result = handle.await_response().await.map_err(|err| match err {
            ServiceError::Timeout { .. } => SessionError::PhaseTimeout { phase },
            _ => SessionError::Connection { phase },
        })?;
        match result {
            ServerResult::CallToolResult(result) => Ok(result),
            _ => Err(SessionError::UnexpectedResponse { phase }),
        }
    }
}

/// Unparsed stderr left in the pipe deadlocks the child on a full
/// buffer, so the drain runs for the child's entire lifetime.
async fn drain_stderr(stderr: tokio::process::ChildStderr, tail: SharedTail) {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(mut tail) = tail.lock() {
            tail.push(line);
        }
    }
}

fn single_text<'a>(
    result: &'a CallToolResult,
    phase: &'static str,
) -> Result<&'a str, SessionError> {
    match result.content.first() {
        Some(ContentBlock::Text(text)) => Ok(&text.text),
        _ => Err(SessionError::Decode {
            phase,
            detail: "expected one text block".to_string(),
        }),
    }
}

fn first_text(result: &CallToolResult) -> String {
    match result.content.first() {
        Some(ContentBlock::Text(text)) => text.text.clone(),
        _ => String::new(),
    }
}

fn single_arg(key: &str, value: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(key.to_string(), Value::String(value.to_string()));
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_tail_keeps_only_the_bounded_last_lines() {
        let mut tail = StderrTail::default();
        for i in 0..10_000 {
            tail.push(format!(
                "[anymatter:cli] line {i:05} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
            ));
        }
        let snapshot = tail.snapshot();
        let total: usize = snapshot.lines().map(|line| line.len() + 1).sum();
        assert!(
            total <= STDERR_TAIL_MAX_BYTES + 64,
            "roughly bounded: {total}"
        );
        assert!(snapshot.contains("line 09999"));
        assert!(!snapshot.contains("line 00000"), "oldest lines dropped");
    }

    #[test]
    fn empty_tail_snapshots_empty() {
        assert!(StderrTail::default().snapshot().is_empty());
        assert!(StderrTail::default().is_empty());
    }
}
