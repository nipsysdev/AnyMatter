//! MLX server lifecycle + localhost HTTP.
//!
//! The Rust backend owns the SwiftLM child process (a native Swift MLX server;
//! start on launch, kill on quit), polls `{base}/health` to know when the model
//! is ready, and proxies chat calls to `/v1/chat/completions`. Routing HTTP
//! through Rust (not the webview) keeps us CORS-immune and prod-safe (no
//! mixed-content risk from the `tauri://` origin). The spawned server is bound
//! to loopback; SwiftLM runs with auth disabled.
//!
//! Runtime resolution (env-driven, so dev is fast and prod is self-contained):
//!   ANYMATTER_MLX_BASE_URL -> reuse an already-running server (no spawn).   [dev]
//!   ANYMATTER_MLX_SIDECAR -> spawn this SwiftLM binary instead of the bundle. [dev]
//!   ANYMATTER_MLX_MODEL   -> override the model id.                        [both]
//!   (none set)            -> spawn the bundled SwiftLM sidecar.            [prod]
//!
//! Submodules:
//!   chat      — chat streaming: SSE event types + SSE line parsing.
//!   complete  — one-shot non-streaming chat completion (router-style calls).
//!   health    — /health probing: one-shot checks + the readiness poll loop.
//!   json      — shared strict→lenient→repair parse ladder for model output.
//!   lifecycle — SwiftLM child process: spawn, pidfile adoption, group kill.
//!   runtime   — runtime resolution (external vs sidecar) + resource lookup.

pub mod chat;
// One-shot completion: ask flows call complete; ingest extraction (and
// the golden harness) call complete_with_messages.
pub(crate) mod complete;
pub mod health;
pub(crate) mod json;
pub mod lifecycle;
pub mod runtime;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

pub use self::chat::ChatEvent;
use self::chat::{feed_sse_line, SseStep};
use self::health::wait_healthy;
use self::lifecycle::{kill_group, spawn_server, try_adopt, KILL_GRACE};
use self::runtime::{free_port, resolve_sidecar, runtime_config, Runtime};

const STATUS_EVENT: &str = "mlx://status";

/// Server lifecycle phase — serialized snake_case on the wire, matching the
/// frontend `Phase` union in src/modules/mlx/store.ts.
#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MlxPhase {
    NotStarted,
    Starting,
    Ready,
    Failed,
}

/// Flat, frontend-friendly snapshot of the server state.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MlxStatus {
    pub ready: bool,
    pub base_url: Option<String>,
    pub phase: MlxPhase,
    pub detail: String,
}

struct MlxInner {
    child: Option<Child>,
    /// Pid of an ADOPTED server (recovered from a crashed prior app's
    /// pidfile). No `Child` handle exists for it — on quit we kill its
    /// process group by pid instead (see `kill`).
    adopted_pid: Option<i32>,
    base_url: Option<String>,
    model: Option<String>,
    ready: bool,
    phase: MlxPhase,
    detail: String,
    pidfile: PathBuf,
}

/// User-facing asks in flight. The second field is deliberately
/// outside the state mutex: ask threads set/clear it with atomics, so
/// neither an ask nor the extraction worker ever blocks the other.
pub struct MlxServer(Mutex<MlxInner>, AtomicUsize);

/// RAII hold on the user-ask flag: constructed by
/// [`MlxServer::yield_guard`], released on drop — including the
/// unwinding drop of a panicking ask, so the flag can never leak.
pub(crate) struct YieldGuard<'a> {
    depth: &'a AtomicUsize,
}

impl<'a> YieldGuard<'a> {
    fn acquire(depth: &'a AtomicUsize) -> Self {
        depth.fetch_add(1, Ordering::AcqRel);
        Self { depth }
    }
}

impl Drop for YieldGuard<'_> {
    fn drop(&mut self) {
        self.depth.fetch_sub(1, Ordering::AcqRel);
    }
}

impl MlxServer {
    pub fn new(pidfile: PathBuf) -> Self {
        Self(
            Mutex::new(MlxInner {
                child: None,
                adopted_pid: None,
                base_url: None,
                model: None,
                ready: false,
                phase: MlxPhase::NotStarted,
                detail: "Initializing".into(),
                pidfile,
            }),
            AtomicUsize::new(0),
        )
    }

    fn snapshot(&self) -> MlxStatus {
        let g = self.0.lock().unwrap();
        MlxStatus {
            ready: g.ready,
            base_url: g.base_url.clone(),
            phase: g.phase.clone(),
            detail: g.detail.clone(),
        }
    }

    fn pidfile(&self) -> PathBuf {
        self.0.lock().unwrap().pidfile.clone()
    }
    pub(crate) fn base_url(&self) -> Option<String> {
        self.0.lock().unwrap().base_url.clone()
    }
    pub(crate) fn model(&self) -> Option<String> {
        self.0.lock().unwrap().model.clone()
    }
    pub(crate) fn is_ready(&self) -> bool {
        self.0.lock().unwrap().ready
    }
    /// True while at least one user-facing ask is generating — the
    /// extraction worker skips its tick so the interactive path keeps
    /// the local model to itself.
    pub(crate) fn extraction_yield(&self) -> bool {
        self.1.load(Ordering::Acquire) > 0
    }
    /// Counted hold: overlapping (or nested) asks keep the flag set
    /// until the last guard drops.
    pub(crate) fn yield_guard(&self) -> YieldGuard<'_> {
        YieldGuard::acquire(&self.1)
    }
    fn has_child(&self) -> bool {
        self.0.lock().unwrap().child.is_some()
    }

    /// True if our spawned child is still running. External mode (no child)
    /// reports true so readiness is decided purely by the health probe.
    fn child_alive(&self) -> bool {
        let mut g = self.0.lock().unwrap();
        match g.child.as_mut() {
            Some(c) => c.try_wait().map(|s| s.is_none()).unwrap_or(false),
            None => true,
        }
    }

    fn set_base(&self, base_url: Option<String>, model: Option<String>) {
        let mut g = self.0.lock().unwrap();
        g.base_url = base_url;
        if model.is_some() {
            g.model = model;
        }
    }
    fn set_model(&self, model: Option<String>) {
        self.0.lock().unwrap().model = model;
    }
    fn set_status(&self, ready: bool, phase: MlxPhase, detail: impl Into<String>) {
        let mut g = self.0.lock().unwrap();
        g.ready = ready;
        g.phase = phase;
        g.detail = detail.into();
    }
    fn set_child(&self, child: Child) {
        self.0.lock().unwrap().child = Some(child);
    }
    fn set_adopted(&self, pid: i32) {
        self.0.lock().unwrap().adopted_pid = Some(pid);
    }

    /// Clean shutdown. The child (or adopted pid) is taken out from under the
    /// lock first, so the blocking kill/wait never holds the mutex (status/chat
    /// calls stay responsive during exit). We SIGTERM the whole process group,
    /// give it a short grace window, then SIGKILL the group and reap, so no
    /// GPU/port is leaked even if the leader dies first. An ADOPTED server
    /// has no Child handle (waitpid is impossible for a non-child and
    /// unneeded — launchd reaps it), so its group is killed by pid. The
    /// pidfile is removed so the next launch starts fresh;
    /// a *crashed* prior app leaves its pidfile behind, which the next launch
    /// adopts instead.
    pub fn kill(&self) {
        let (child, adopted_pid, pidfile) = {
            let mut g = self.0.lock().unwrap();
            g.ready = false;
            g.phase = MlxPhase::NotStarted;
            g.detail = "Stopped".into();
            (g.child.take(), g.adopted_pid.take(), g.pidfile.clone())
        };

        if let Some(mut child) = child {
            let pid = child.id() as i32;
            #[cfg(unix)]
            unsafe {
                libc::killpg(pid, libc::SIGTERM);
            }
            // Grace window: reap if it exits on SIGTERM...
            let deadline = Instant::now() + KILL_GRACE;
            let mut reaped = false;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    reaped = true;
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            // ...otherwise SIGKILL the whole group and reap the leader.
            if !reaped {
                #[cfg(unix)]
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
                let _ = child.wait();
            }
        } else if let Some(pid) = adopted_pid {
            // Adopted server: kill its process group (pgid == pid per the
            // spawn contract). Without this leg, quitting an instance that
            // had adopted an orphan leaks the server forever.
            kill_group(pid);
        }

        let _ = fs::remove_file(&pidfile);
    }
}

/// Entry point: called from `.setup()`. Always offloads to a worker thread so
/// app launch is never blocked by sidecar startup / model load.
pub fn start(app: AppHandle) {
    let cfg = runtime_config();
    if let Runtime::External { base_url } = &cfg {
        if let Some(s) = app.try_state::<MlxServer>() {
            s.set_base(Some(base_url.clone()), None);
        }
    }
    let app = app.clone();
    thread::spawn(move || run_managed(app, cfg));
}

fn run_managed(app: AppHandle, cfg: Runtime) {
    let Some(state) = app.try_state::<MlxServer>() else {
        return;
    };
    let pidfile = state.pidfile();

    let Some((base, model)) = prepare(&app, &state, &cfg, &pidfile) else {
        return; // failure already emitted
    };
    state.set_base(Some(base.clone()), model);

    let has_child = state.has_child();
    wait_healthy(&app, &base, has_child);
}

/// Resolve (base_url, model) to use (external / adopt / spawn). Returns
/// `None` if a failure occurred (already emitted to the frontend).
fn prepare(
    app: &AppHandle,
    state: &MlxServer,
    cfg: &Runtime,
    pidfile: &Path,
) -> Option<(String, Option<String>)> {
    match cfg {
        Runtime::External { base_url } => Some((base_url.clone(), None)),
        Runtime::Sidecar { .. } => {
            if let Some((pid, base, model)) = try_adopt(pidfile) {
                // Remember the adopted server's pid: quitting later must kill
                // its process group even though we hold no Child handle.
                state.set_adopted(pid);
                return Some((base, Some(model)));
            }
            let (sidecar, model) = resolve_sidecar(app, cfg)?;
            let port = match free_port() {
                Ok(p) => p,
                Err(e) => {
                    set_phase(app, false, MlxPhase::Failed, format!("No free port: {e}"));
                    return None;
                }
            };
            let base = format!("http://127.0.0.1:{port}");
            state.set_base(Some(base.clone()), Some(model.clone()));
            set_phase(
                app,
                false,
                MlxPhase::Starting,
                format!("Starting SwiftLM ({model})…"),
            );
            match spawn_server(&sidecar, &model, port, pidfile, state) {
                Ok(()) => Some((base, Some(model))),
                Err(e) => {
                    set_phase(
                        app,
                        false,
                        MlxPhase::Failed,
                        format!("Failed to start server: {e}"),
                    );
                    None
                }
            }
        }
    }
}

fn set_phase(app: &AppHandle, ready: bool, phase: MlxPhase, detail: impl Into<String>) {
    if let Some(s) = app.try_state::<MlxServer>() {
        s.set_status(ready, phase, detail);
    }
    emit_now(app);
}

fn emit_now(app: &AppHandle) {
    if let Some(s) = app.try_state::<MlxServer>() {
        let _ = app.emit(STATUS_EVENT, s.snapshot());
    }
}

// ---- Tauri commands ----

#[tauri::command]
pub fn mlx_status(state: tauri::State<'_, MlxServer>) -> MlxStatus {
    state.snapshot()
}

/// Streaming chat: POST /v1/chat/completions with stream=true, forward
/// content deltas over the channel, return the assembled reply.
#[tauri::command]
pub async fn mlx_chat(
    state: tauri::State<'_, MlxServer>,
    prompt: String,
    on_event: tauri::ipc::Channel<ChatEvent>,
) -> Result<String, String> {
    if !state.is_ready() {
        return Err("MLX server is not ready".into());
    }
    let base = state
        .base_url()
        .ok_or_else(|| "MLX server has no base URL".to_string())?;
    let model = state.model().ok_or_else(|| "no model loaded".to_string())?;
    let _user_ask = state.yield_guard();

    let body = serde_json::json!({
        "model": model,
        "messages": [ { "role": "user", "content": prompt } ],
        "max_tokens": 512,
        "stream": true,
    });

    tauri::async_runtime::spawn_blocking(move || {
        let mut sender = |text: &str| {
            let _ = on_event.send(ChatEvent::Delta {
                text: text.to_string(),
            });
        };
        let full = stream_completion(&base, body, &mut sender)?;
        let _ = on_event.send(ChatEvent::Done { text: full.clone() });
        Ok(full)
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}

/// Blocking streaming chat completion shared by the chat command and
/// the ask responder: POSTs stream=true, feeds SSE lines through the
/// parser, and forwards each newly appended slice to `on_delta`.
/// Returns the assembled full text. Callers run it inside
/// spawn_blocking.
pub(crate) fn stream_completion(
    base_url: &str,
    body: serde_json::Value,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    // No overall timeout: it would kill long SSE streams. Connect
    // timeout to fail fast if the server is gone; read timeout as an
    // idle watchdog.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .build();

    let resp = agent
        .post(&format!("{base_url}/v1/chat/completions"))
        .send_json(body)
        .map_err(|e| format!("request failed: {e}"))?;
    let mut reader = BufReader::new(resp.into_reader());
    let mut full = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("stream failed: {e}"))?;
        if n == 0 {
            break; // EOF: server closed the stream
        }
        let before = full.len();
        match feed_sse_line(&line, &mut full) {
            Err(e) => return Err(e),
            Ok(SseStep::Done) => break,
            Ok(SseStep::Continue) => {
                if full.len() > before {
                    on_delta(&full[before..]);
                }
            }
        }
    }
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // SwiftLM wire format: /health reports status "ok" (not
    // "healthy") and the loaded model id.
    pub(super) const TEST_MODEL: &str = "test-model";
    pub(super) const HEALTH_OK_TEST_MODEL: &str = r#"{"status":"ok","model":"test-model"}"#;
    pub(super) const HEALTH_STATUS_HEALTHY: &str = r#"{"status":"healthy","model":"test-model"}"#;

    static PIDFILE_SEQ: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn temp_pidfile() -> PathBuf {
        let n = PIDFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("anymatter-mlx-test-{}-{n}.pid", std::process::id()))
    }

    /// Minimal HTTP/1.1 server on an ephemeral loopback port: answers every
    /// request (any method/path) with 200, `application/json`, and
    /// `health_body`, then closes the connection. Serves up to 16 requests
    /// (more than any single test makes); the detached thread exits once the
    /// cap is hit, and `set_read_timeout` keeps a silent client from hanging it.
    pub(super) fn spawn_fake_server(health_body: &'static str) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake server");
        let port = listener.local_addr().expect("local addr").port();
        thread::spawn(move || {
            for _ in 0..16 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(sock) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(sock);
                // Drain the request line + headers (through the blank line) so
                // closing never RSTs unread request bytes into the client.
                let mut req_line = String::new();
                loop {
                    req_line.clear();
                    match reader.read_line(&mut req_line) {
                        Ok(0) => break,
                        Ok(_) if req_line.trim_end().is_empty() => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{health_body}",
                    health_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    // ---- lifecycle kill paths (fake child processes) ----

    #[test]
    fn yield_flag_counts_overlapping_guards() {
        let server = MlxServer::new(temp_pidfile());
        assert!(!server.extraction_yield());
        let first = server.yield_guard();
        assert!(server.extraction_yield());
        let second = server.yield_guard();
        assert!(server.extraction_yield());
        drop(first);
        assert!(server.extraction_yield(), "one ask is still in flight");
        drop(second);
        assert!(!server.extraction_yield());
    }

    #[test]
    fn yield_flag_released_by_unwinding_drop() {
        let server = MlxServer::new(temp_pidfile());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = server.yield_guard();
            assert!(server.extraction_yield());
            panic!("simulate a failing ask");
        }));
        assert!(!server.extraction_yield());
    }

    #[test]
    fn kill_terminates_spawned_child_group() {
        // Must mirror spawn_server's process_group(0) — without it the
        // child shares OUR process group and killpg(child_pid) never
        // lands.
        use std::os::unix::process::CommandExt;
        let server = MlxServer::new(temp_pidfile());
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let child = cmd.spawn().expect("spawn /bin/sleep");
        let pid = child.id() as i32;
        server.set_child(child);
        server.kill();
        assert!(
            unsafe { libc::killpg(pid, 0) != 0 },
            "process group must be gone after kill"
        );
    }

    #[test]
    fn kill_terminates_adopted_server_group() {
        // Covers the adopted-server kill path: quitting must kill a
        // server we hold no Child handle for.
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let mut child = cmd.spawn().expect("spawn fake adopted server");
        let pid = child.id() as i32;
        let server = MlxServer::new(temp_pidfile());
        server.set_adopted(pid);
        server.kill();
        let status = child.wait().expect("reap after kill");
        assert!(!status.success(), "adopted group must have been signaled");
        assert!(
            unsafe { libc::killpg(pid, 0) != 0 },
            "adopted process group must be gone"
        );
        // The fake is our own child, so it zombifies until the wait above
        // reaps it; a real adopted server is reparented to launchd
        // (its original parent died), which reaps it instantly.
    }
}
