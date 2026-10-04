//! MLX server lifecycle + localhost HTTP.
//!
//! The Rust backend owns the SwiftLM endpoint (a native Swift MLX server;
//! acquire on launch, tear down on quit), polls `{base}/health` to know when
//! the model is ready, and proxies chat calls to `/v1/chat/completions`.
//! Routing HTTP through Rust (not the webview) keeps us CORS-immune and
//! prod-safe (no mixed-content risk from the `tauri://` origin). The spawned
//! server is bound to loopback; SwiftLM runs with auth disabled.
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
//!   frontdoor — shared-instance acquisition: claim, adopt-or-spawn, watchdog.
//!   health    — /health probing: one-shot checks + the readiness poll loop.
//!   json      — shared strict→lenient→repair parse ladder for model output.
//!   lifecycle — process-group kill.
//!   runtime   — runtime resolution (external vs sidecar) + resource lookup.
//!   sweep     — startup sweep for orphaned sidecar processes.

pub mod chat;
// One-shot completions: the ask router calls complete_outcome_with_tools
// (function-calling menu); ingest extraction calls complete_with_messages.
pub(crate) mod complete;
pub use anymatter_door::frontdoor;
pub mod health;
pub(crate) mod json;
pub use anymatter_door::lifecycle;
pub(crate) mod priority;
pub mod runtime;
pub mod sweep;

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use self::chat::{feed_sse_line, SseStep};
use self::frontdoor::AcquiredEndpoint;
use self::health::wait_healthy;
use self::lifecycle::kill_group;
use self::runtime::{resolve_sidecar, runtime_config, FrontDoor, Runtime};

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
    /// The front-door endpoint this session holds (adopted or spawned).
    /// `None` in external mode; teardown runs through `kill`.
    endpoint: Option<AcquiredEndpoint>,
    base_url: Option<String>,
    model: Option<String>,
    ready: bool,
    phase: MlxPhase,
    detail: String,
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
    pub fn new() -> Self {
        Self(
            Mutex::new(MlxInner {
                endpoint: None,
                base_url: None,
                model: None,
                ready: false,
                phase: MlxPhase::NotStarted,
                detail: "Initializing".into(),
            }),
            AtomicUsize::new(0),
        )
    }

    pub(crate) fn snapshot(&self) -> MlxStatus {
        let g = self.0.lock().unwrap();
        MlxStatus {
            ready: g.ready,
            base_url: g.base_url.clone(),
            phase: g.phase.clone(),
            detail: g.detail.clone(),
        }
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
    /// True when this session spawned the sidecar itself (a child to
    /// watch during startup); false for external and adopted endpoints.
    fn has_child(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .endpoint
            .as_ref()
            .is_some_and(|e| e.spawned)
    }

    /// True while our spawned child is still running. External and
    /// adopted endpoints report true so readiness is decided purely by
    /// the health probe.
    fn child_alive(&self) -> bool {
        let mut g = self.0.lock().unwrap();
        match g.endpoint.as_mut().and_then(|e| e.child.as_mut()) {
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
    fn set_endpoint(&self, endpoint: AcquiredEndpoint) {
        self.0.lock().unwrap().endpoint = Some(endpoint);
    }

    /// Clean shutdown. The endpoint is taken out from under the lock
    /// first, so the blocking teardown never holds the mutex (status/chat
    /// calls stay responsive during exit). The chain: signal the
    /// watchdog for a graceful quit ('R' + EOF on the lifeline), kill
    /// the spawned child's process group and reap it, then drop the
    /// claim — the shared instance itself is only reaped by the
    /// watchdog once every claim is gone. Idempotent.
    pub fn kill(&self) {
        let mut endpoint = {
            let mut g = self.0.lock().unwrap();
            g.ready = false;
            g.phase = MlxPhase::NotStarted;
            g.detail = "Stopped".into();
            g.endpoint.take()
        };
        if let Some(endpoint) = endpoint.as_mut() {
            teardown_endpoint(endpoint);
        }
        drop(endpoint);
    }
}

/// Front-door teardown chain for a held endpoint: signal the watchdog
/// ('R' + EOF on the lifeline), kill and reap the spawned child's
/// process group, and leave the shell for the claim to drop with it.
/// Every step consumes its operand, so repeated calls are no-ops; the
/// claim itself is released when the caller drops the endpoint.
pub(crate) fn teardown_endpoint(endpoint: &mut AcquiredEndpoint) {
    endpoint.release();
    if let Some(mut child) = endpoint.child.take() {
        kill_group(child.id() as i32);
        let _ = child.wait();
    }
}

impl Default for MlxServer {
    fn default() -> Self {
        Self::new()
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

/// Startup sweep for orphaned sidecar debris: kill ppid-1 processes
/// executing the exact sidecar binary, once, BEFORE the front door may
/// spawn a fresh instance. The sweep's job is old-world and dynamic-port
/// debris only — the crash window between a consumer's death and its
/// watchdog belongs to the watchdog's idle reaper, so a candidate whose
/// argv speaks the front-door port is spared for adoption. Best-effort
/// (result ignored) and skipped entirely in external mode or when no
/// binary resolves.
pub fn startup_sweep(app: &AppHandle) {
    if let Runtime::Sidecar { sidecar, .. } = runtime_config() {
        if let Ok(bin) = runtime::sidecar_path(app, &sidecar) {
            let spare = Some(FrontDoor::from_env().port);
            let _ = sweep::sweep_orphan_sidecars(&bin, spare);
        }
    }
}

fn run_managed(app: AppHandle, cfg: Runtime) {
    let Some(state) = app.try_state::<MlxServer>() else {
        return;
    };

    let Some((base, model)) = prepare(&app, &state, &cfg) else {
        return; // failure already emitted
    };
    state.set_base(Some(base.clone()), model);

    let has_child = state.has_child();
    wait_healthy(&app, &base, has_child);
}

/// Resolve (base_url, model) to use (external / front-door acquire).
/// Returns `None` if a failure occurred (already emitted to the
/// frontend).
fn prepare(app: &AppHandle, state: &MlxServer, cfg: &Runtime) -> Option<(String, Option<String>)> {
    match cfg {
        Runtime::External { base_url } => Some((base_url.clone(), None)),
        Runtime::Sidecar { .. } => {
            let (sidecar, model) = resolve_sidecar(app, cfg)?;
            let door = FrontDoor::from_env();
            state.set_base(Some(door.base_url()), Some(model.clone()));
            set_phase(
                app,
                false,
                MlxPhase::Starting,
                format!("Starting SwiftLM ({model})…"),
            );
            match frontdoor::acquire(&door, &sidecar, &model, None) {
                Ok(endpoint) => {
                    let base = endpoint.base_url.clone();
                    let model_id = endpoint.model_id.clone();
                    state.set_endpoint(endpoint);
                    Some((base, Some(model_id)))
                }
                Err(e) => {
                    set_phase(app, false, MlxPhase::Failed, e.as_str());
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

/// Blocking streaming chat completion shared by the ask responder:
/// POSTs stream=true, feeds SSE lines through the parser, and
/// forwards each newly appended slice to `on_delta`. Returns the
/// assembled full text. Callers run it inside spawn_blocking.
/// `abort` is checked before the request and between lines: when
/// armed, the stream is dropped without reading further and the call
/// reports cancellation — the model work stops with the reading.
pub(crate) fn stream_completion(
    base_url: &str,
    body: serde_json::Value,
    on_delta: &mut dyn FnMut(&str),
    abort: Option<&AtomicBool>,
) -> Result<String, String> {
    let cancelled = || abort.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    if cancelled() {
        return Err(crate::ask::ERR_ASK_CANCELLED.to_string());
    }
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
        if cancelled() {
            return Err(crate::ask::ERR_ASK_CANCELLED.to_string());
        }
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
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // SwiftLM wire format: /health reports status "ok" (not
    // "healthy") and the loaded model id.
    pub(super) const TEST_MODEL: &str = "test-model";
    pub(super) const HEALTH_OK_TEST_MODEL: &str = r#"{"status":"ok","model":"test-model"}"#;

    static DOOR_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// Unique temp state dir for one test's front door (lock files land
    /// inside; parallel tests never share a door).
    pub(super) fn temp_door_dir(tag: &str) -> PathBuf {
        let n = DOOR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "anymatter-mlx-door-{tag}-{}-{n}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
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

    /// True when an exclusive, non-blocking flock on `path` can be
    /// taken — the outside-world view of "is the claims lock free".
    fn claims_free(path: &Path) -> bool {
        use std::os::fd::AsRawFd;
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
        else {
            return false;
        };
        let ok = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if ok {
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
        ok
    }

    /// A real adopted endpoint on a fake healthy door, with a live child
    /// grafted in — the observable stand-in for a spawned endpoint that
    /// only acquire's live path could otherwise produce.
    fn endpoint_with_child(dir: &str) -> (MlxServer, FrontDoor, i32) {
        use std::os::unix::process::CommandExt;
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let dir = temp_door_dir(dir);
        let door = FrontDoor {
            port,
            state_dir: dir,
        };
        let mut endpoint =
            frontdoor::acquire(&door, Path::new("/nonexistent-sidecar"), TEST_MODEL, None)
                .expect("adopt the fake healthy server");
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let child = cmd.spawn().expect("spawn /bin/sleep stand-in child");
        let pid = child.id() as i32;
        endpoint.child = Some(child);
        endpoint.spawned = true;
        let server = MlxServer::new();
        server.set_endpoint(endpoint);
        (server, door, pid)
    }

    // ---- lifecycle kill paths (fake child processes) ----

    #[test]
    fn yield_flag_counts_overlapping_guards() {
        let server = MlxServer::new();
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
        let server = MlxServer::new();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = server.yield_guard();
            assert!(server.extraction_yield());
            panic!("simulate a failing ask");
        }));
        assert!(!server.extraction_yield());
    }

    #[test]
    fn kill_tears_down_a_spawned_endpoint_child_group_and_claim() {
        let (server, door, pid) = endpoint_with_child("kill-spawned");
        server.kill();
        assert!(
            unsafe { libc::killpg(pid, 0) != 0 },
            "process group must be gone after kill"
        );
        assert!(
            claims_free(&door.lock_path(runtime::CLAIMS_LOCK)),
            "kill must release the session claim"
        );
        let snapshot = server.snapshot();
        assert_eq!(snapshot.phase, MlxPhase::NotStarted);
        assert_eq!(snapshot.detail, "Stopped");
        server.kill(); // idempotent: nothing left to tear down
        std::fs::remove_dir_all(&door.state_dir).unwrap();
    }

    #[test]
    fn kill_on_an_adopted_endpoint_releases_the_claim_and_spares_the_server() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let dir = temp_door_dir("kill-adopted");
        let door = FrontDoor {
            port,
            state_dir: dir.clone(),
        };
        let endpoint =
            frontdoor::acquire(&door, Path::new("/nonexistent-sidecar"), TEST_MODEL, None)
                .expect("adopt the fake healthy server");
        let claims = door.lock_path(runtime::CLAIMS_LOCK);
        assert!(
            !claims_free(&claims),
            "the adopted endpoint holds its claim while alive"
        );
        let server = MlxServer::new();
        server.set_endpoint(endpoint);
        server.kill();
        assert!(
            claims_free(&claims),
            "a quitting consumer releases its claim"
        );
        // The shared instance is NOT a consumer's to kill: it must keep
        // answering after any one consumer quits.
        assert!(
            health::probe_healthy(&format!("http://127.0.0.1:{port}"), TEST_MODEL),
            "the shared sidecar must survive a consumer's shutdown"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
    /// An armed abort between stream lines drops the stream and
    /// reports cancellation — the reading stops with the generation.
    #[test]
    fn stream_completion_aborts_between_lines() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::Write;
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
                let _ =
                    stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n");
                let _ = stream.flush();
                thread::sleep(Duration::from_secs(3));
                // The client is long gone; a failed write is the
                // expected outcome of a dropped stream.
                let _ =
                    stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n");
                let _ = stream.flush();
            }
        });
        let abort = AtomicBool::new(false);
        let mut deltas = 0usize;
        let result = stream_completion(
            &format!("http://127.0.0.1:{port}"),
            serde_json::json!({ "model": "test-model" }),
            &mut |_delta| {
                deltas += 1;
                abort.store(true, Ordering::Relaxed);
            },
            Some(&abort),
        );
        assert_eq!(result.unwrap_err(), crate::ask::ERR_ASK_CANCELLED);
        assert_eq!(deltas, 1, "only the pre-abort delta is observed");
    }
}
