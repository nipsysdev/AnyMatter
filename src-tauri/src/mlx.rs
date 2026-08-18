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

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const DEFAULT_MODEL: &str = "mlx-community/gemma-4-E4B-it-qat-4bit";
// Bundled SwiftLM sidecar artifact (staged by scripts/build-swift.sh). The
// `mlx.metallib` ships in the same resource dir and is located by the binary
// via CWD — see `spawn_server`.
const SIDECAR_RESOURCE: &str = "resources/swiftlm";
const STATUS_EVENT: &str = "mlx://status";
const SLOW_HINT: Duration = Duration::from_secs(180); // after this, show "still working"
const EXTERNAL_TIMEOUT: Duration = Duration::from_secs(60); // hard ceiling for external mode
const KILL_GRACE: Duration = Duration::from_secs(2);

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

pub struct MlxServer(Mutex<MlxInner>);

impl MlxServer {
    pub fn new(pidfile: PathBuf) -> Self {
        Self(Mutex::new(MlxInner {
            child: None,
            adopted_pid: None,
            base_url: None,
            model: None,
            ready: false,
            phase: MlxPhase::NotStarted,
            detail: "Initializing".into(),
            pidfile,
        }))
    }

    pub fn snapshot(&self) -> MlxStatus {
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
    fn base_url(&self) -> Option<String> {
        self.0.lock().unwrap().base_url.clone()
    }
    fn model(&self) -> Option<String> {
        self.0.lock().unwrap().model.clone()
    }
    fn is_ready(&self) -> bool {
        self.0.lock().unwrap().ready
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
    /// give it a short grace window, then SIGKILL the group and reap — so no
    /// GPU/port is leaked if the leader exits before its (nonexistent here)
    /// children. An ADOPTED server has no Child handle (waitpid is impossible
    /// for a non-child and unneeded — launchd reaps it), so its group is
    /// killed by pid. The pidfile is removed so the next launch starts fresh;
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

enum Runtime {
    External {
        base_url: String,
    },
    /// Spawn a SwiftLM sidecar: the bundled binary in prod, or the binary at
    /// `sidecar` when overridden via ANYMATTER_MLX_SIDECAR (dev).
    Sidecar {
        model: String,
        sidecar: Option<PathBuf>,
    },
}

fn runtime_config() -> Runtime {
    if let Ok(base) = std::env::var("ANYMATTER_MLX_BASE_URL") {
        let base = base.trim().trim_end_matches('/').to_string();
        return Runtime::External { base_url: base };
    }
    let model = std::env::var("ANYMATTER_MLX_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string());
    let sidecar = std::env::var("ANYMATTER_MLX_SIDECAR")
        .ok()
        .map(PathBuf::from);
    Runtime::Sidecar { model, sidecar }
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
                    set_phase(app, false, MlxPhase::Failed, format!("Failed to start server: {e}"));
                    None
                }
            }
        }
    }
}

fn resolve_sidecar(app: &AppHandle, cfg: &Runtime) -> Option<(PathBuf, String)> {
    let Runtime::Sidecar { model, sidecar } = cfg else {
        return None;
    };
    let bin = match sidecar.clone() {
        Some(p) => p,
        None => match resource_sidecar(app) {
            Ok(p) => p,
            Err(e) => {
                set_phase(app, false, MlxPhase::Failed, e);
                return None;
            }
        },
    };
    Some((bin, model.clone()))
}

fn spawn_server(
    sidecar: &Path,
    model: &str,
    port: u16,
    pidfile: &Path,
    state: &MlxServer,
) -> io::Result<()> {
    let log_path = pidfile.with_file_name("mlx-server.log");
    let (out, err) = match File::create(&log_path) {
        Ok(f) => {
            let e = f
                .try_clone()
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null());
            (Stdio::from(f), e)
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    };

    let mut cmd = Command::new(sidecar);
    cmd.arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("--model")
        .arg(model)
        .stdout(out)
        .stderr(err);
    // SwiftLM requires `mlx.metallib` next to the binary (same dir); MLX aborts
    // at first model load if it can't find it. The metallib is bundled in the
    // same resource dir as the sidecar, so run with CWD set there.
    if let Some(dir) = sidecar.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let child = cmd.spawn()?;
    let pid = child.id();
    if let Ok(mut f) = File::create(pidfile) {
        // Pidfile format: exactly 3 lines — pid, port, model.
        let _ = writeln!(f, "{pid}\n{port}\n{model}");
    }
    state.set_child(child);
    Ok(())
}

/// Poll `{base}/health` until `status == "ok"` (model loaded), then mark
/// ready. For a spawned child we never false-fail on a slow first run (model
/// download): as long as the child is alive we keep waiting and, after a while,
/// surface a "still working" hint. We only fail if the child actually died. For
/// external mode (no child to watch) we apply a hard timeout.
fn wait_healthy(app: &AppHandle, base: &str, has_child: bool) {
    set_phase(app, false, MlxPhase::Starting, "Loading model…");
    let start = Instant::now();
    let mut hinted = false;
    loop {
        if probe_healthy(base, "") {
            // Capture the loaded model id from /health for chat requests.
            if let Some(model) = read_model_id(base) {
                if let Some(s) = app.try_state::<MlxServer>() {
                    s.set_model(Some(model));
                }
            }
            if let Some(s) = app.try_state::<MlxServer>() {
                s.set_status(true, MlxPhase::Ready, "Ready");
            }
            emit_now(app);
            return;
        }

        if has_child && !app_try_child_alive(app) {
            set_phase(app, false, MlxPhase::Failed, "Server process exited during startup");
            return;
        }
        if !has_child && start.elapsed() > EXTERNAL_TIMEOUT {
            set_phase(
                app,
                false,
                MlxPhase::Failed,
                "External server did not become healthy",
            );
            return;
        }
        if !hinted && start.elapsed() > SLOW_HINT {
            hinted = true;
            set_phase(
                app,
                false,
                MlxPhase::Starting,
                "Still loading the model (first run may download weights)…",
            );
        }

        thread::sleep(Duration::from_millis(500));
    }
}

fn app_try_child_alive(app: &AppHandle) -> bool {
    app.try_state::<MlxServer>()
        .map(|s| s.child_alive())
        .unwrap_or(false)
}

/// One-shot health check used by `try_adopt` to validate a pidfile claim before
/// trusting it (defends against recycled PIDs / a stranger process on the port).
fn probe_healthy(base: &str, expected_model: &str) -> bool {
    read_health(base)
        .map(|v| {
            // SwiftLM reports status "ok" once the model is loaded.
            let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
            if status != "ok" {
                return false;
            }
            if !expected_model.is_empty()
                && v.get("model").and_then(|m| m.as_str()).unwrap_or("") != expected_model
            {
                return false;
            }
            true
        })
        .unwrap_or(false)
}

fn read_model_id(base: &str) -> Option<String> {
    let v = read_health(base)?;
    v.get("model").and_then(|m| m.as_str()).map(String::from)
}

fn read_health(base: &str) -> Option<serde_json::Value> {
    let resp = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(2))
        .call()
        .ok()?;
    if resp.status() != 200 {
        return None;
    }
    resp.into_json::<serde_json::Value>().ok()
}

// ---- helpers ----

fn try_adopt(pidfile: &Path) -> Option<(i32, String, String)> {
    let text = fs::read_to_string(pidfile).ok()?;
    let mut lines = text.lines();
    let pid: i32 = lines.next()?.trim().parse().ok()?;
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let model = lines.next()?.trim().to_string();
    // A legacy 4-line pidfile (pre-SwiftLM format) is invalid: remove it and
    // spawn fresh rather than adopting it.
    if lines.next().is_some() {
        let _ = fs::remove_file(pidfile);
        return None;
    }

    // Reject sentinels (0 / -1) which make kill(2) lie, and dead PIDs.
    if pid <= 0 || !pid_alive(pid) {
        let _ = fs::remove_file(pidfile);
        return None;
    }
    // Confirm the port is genuinely our SwiftLM sidecar before trusting.
    let base = format!("http://127.0.0.1:{port}");
    if !probe_healthy(&base, &model) {
        // Alive but not our healthy server: a hung/stale orphan still holding
        // its GPU memory and port. Kill its group so the fresh spawn we are
        // about to do doesn't leak it forever. (Residual pid-reuse risk on a
        // stale pidfile is accepted for the spike: same user, same machine.)
        kill_group(pid);
        let _ = fs::remove_file(pidfile);
        return None;
    }
    Some((pid, base, model))
}

/// Kill an entire process group (pgid == pid, the spawn contract): SIGTERM,
/// grace window, then SIGKILL. `killpg(pid, 0)` is the existence probe
/// (signal 0 = no delivery) — ESRCH means every member is gone. Reaping is
/// the caller's concern: a spawned child goes through `Child::wait`; an
/// adopted pid is not our child (its original parent died — it was reparented
/// to launchd, which reaps it).
#[cfg(unix)]
fn kill_group(pid: i32) {
    let gone = || unsafe { libc::killpg(pid, 0) != 0 };
    unsafe {
        libc::killpg(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline && !gone() {
        thread::sleep(Duration::from_millis(50));
    }
    if !gone() {
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline && !gone() {
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: i32) {}

fn pid_alive(pid: i32) -> bool {
    // signal 0 = existence check, no delivery.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn free_port() -> io::Result<u16> {
    let l = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}

fn resource_sidecar(app: &AppHandle) -> Result<PathBuf, String> {
    let path = app
        .path()
        .resolve(SIDECAR_RESOURCE, tauri::path::BaseDirectory::Resource)
        .map_err(|e| format!("bundled SwiftLM sidecar not found: {e}"))?;
    // Log the resolved path + existence so prod resource-resolution issues are
    // diagnosable from the terminal / log.
    let exists = path.exists();
    eprintln!(
        "[anymatter] swiftlm sidecar -> {} (exists={exists})",
        path.display()
    );
    Ok(path)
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

#[derive(Clone, serde::Serialize)]
// rename_all lowercases the TAG VALUES ("delta"/"done") — without it the
// frontend's `event === "delta"` never matches (serde emits "Delta"/"Done").
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChatEvent {
    Delta { text: String },
    Done { text: String },
}

/// Outcome of feeding one SSE line into the accumulator.
#[derive(Debug, PartialEq)]
enum SseStep {
    Continue,
    Done,
}

/// Pure SSE line-parsing step extracted from `mlx_chat`'s read loop: feed one
/// raw line (newline included, exactly as `read_line` yields it) and the
/// assembled reply; appends any `choices[0].delta.content` text to `full`.
/// Callers detect appended text by comparing `full`'s length across the call.
fn feed_sse_line(line: &str, full: &mut String) -> Result<SseStep, String> {
    let l = line.trim_end();
    if l.is_empty() || l.starts_with(':') {
        return Ok(SseStep::Continue);
    }
    let Some(data) = l.strip_prefix("data: ") else {
        return Ok(SseStep::Continue);
    };
    if data.trim() == "[DONE]" {
        return Ok(SseStep::Done);
    }
    let v: serde_json::Value =
        serde_json::from_str(data).map_err(|e| format!("invalid SSE data ({e}): {data}"))?;
    if let Some(piece) = v["choices"][0]["delta"]["content"].as_str() {
        if !piece.is_empty() {
            full.push_str(piece);
        }
    }
    Ok(SseStep::Continue)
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

    let body = serde_json::json!({
        "model": model,
        "messages": [ { "role": "user", "content": prompt } ],
        "max_tokens": 512,
        "stream": true,
    });

    // No overall timeout: it would kill long SSE streams. connect timeout to
    // fail fast if the server is gone; read timeout as an idle watchdog.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .build();

    tauri::async_runtime::spawn_blocking(move || {
        let resp = agent
            .post(&format!("{base}/v1/chat/completions"))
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
                        let _ = on_event.send(ChatEvent::Delta {
                            text: full[before..].to_string(),
                        });
                    }
                }
            }
        }
        let _ = on_event.send(ChatEvent::Done { text: full.clone() });
        Ok(full)
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Verified SwiftLM wire format (probed live 2026-08-17): /health reports
    // status "ok" (not "healthy") and the loaded model id.
    const TEST_MODEL: &str = "test-model";
    const HEALTH_OK_TEST_MODEL: &str = r#"{"status":"ok","model":"test-model"}"#;
    const HEALTH_STATUS_HEALTHY: &str = r#"{"status":"healthy","model":"test-model"}"#;

    static PIDFILE_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_pidfile() -> PathBuf {
        let n = PIDFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("anymatter-mlx-test-{}-{n}.pid", std::process::id()))
    }

    /// Minimal HTTP/1.1 server on an ephemeral loopback port: answers every
    /// request (any method/path) with 200, `application/json`, and
    /// `health_body`, then closes the connection. Serves up to 16 requests
    /// (more than any single test makes); the detached thread exits once the
    /// cap is hit, and `set_read_timeout` keeps a silent client from hanging it.
    fn spawn_fake_server(health_body: &'static str) -> u16 {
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

    // ---- feed_sse_line ----

    #[test]
    fn sse_first_chunk_with_role_appends_content() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"1\"}}]}\n",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert_eq!(full, "1");
    }

    #[test]
    fn sse_mid_stream_chunk_with_content_and_role_appends() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\",\",\"role\":\"assistant\"}}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert_eq!(full, ",");
    }

    #[test]
    fn sse_terminal_chunk_with_finish_reason_appends_nothing() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }

    #[test]
    fn sse_done_marker_stops_stream() {
        let mut full = String::new();
        assert_eq!(
            feed_sse_line("data: [DONE]\n", &mut full),
            Ok(SseStep::Done)
        );
        assert!(full.is_empty());
    }

    #[test]
    fn sse_empty_and_comment_lines_are_skipped() {
        let mut full = String::new();
        for l in ["", "\n", "\r\n", "   \n", ": keep-alive comment\n"] {
            assert_eq!(
                feed_sse_line(l, &mut full),
                Ok(SseStep::Continue),
                "line {l:?}"
            );
        }
        assert!(full.is_empty());
    }

    #[test]
    fn sse_data_without_space_is_skipped() {
        // Strict "data: " prefix (single space): "data:{...}" without the space
        // is skipped. WHATWG SSE also allows the no-space form; tolerance is
        // deferred, this pins the current behavior.
        let mut full = String::new();
        let step = feed_sse_line("data:{\"no-space-prefix\":true}", &mut full);
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }

    #[test]
    fn sse_invalid_json_is_error_with_raw_data() {
        let mut full = String::new();
        let err = feed_sse_line("data: {not json", &mut full).unwrap_err();
        assert!(
            err.contains("{not json"),
            "error should include raw data: {err}"
        );
        assert!(full.is_empty());
    }

    #[test]
    fn sse_multi_token_accumulation() {
        let mut full = String::new();
        let lines = [
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"1\"}}]}\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\",\",\"role\":\"assistant\"}}]}\r\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" 2\"}}]}\n",
            "data: [DONE]\n",
        ];
        assert_eq!(feed_sse_line(lines[0], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[1], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[2], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[3], &mut full), Ok(SseStep::Done));
        assert_eq!(full, "1, 2");
    }

    #[test]
    fn sse_empty_content_delta_is_skipped() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }

    // ---- pidfile adoption ----

    #[test]
    fn try_adopt_valid_pidfile_adopts_fake_server() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!("{}\n{port}\n{TEST_MODEL}\n", std::process::id()),
        )
        .unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile); // success path keeps the file
        let (pid, base, model) = adopted.expect("live pid + healthy matching server adopts");
        assert_eq!(pid as u32, std::process::id());
        assert_eq!(base, format!("http://127.0.0.1:{port}"));
        assert_eq!(model, TEST_MODEL);
    }

    #[test]
    fn try_adopt_legacy_four_line_pidfile_is_rejected_and_deleted() {
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!(
                "{}\n1\n{TEST_MODEL}\nlegacy-extra-line\n",
                std::process::id()
            ),
        )
        .unwrap();
        assert!(
            try_adopt(&pidfile).is_none(),
            "legacy 4-line pidfile must not adopt"
        );
        assert!(!pidfile.exists(), "legacy pidfile must be deleted");
    }

    #[test]
    fn try_adopt_garbage_pidfile_returns_none() {
        let pidfile = temp_pidfile();
        fs::write(&pidfile, "not-a-pid\n9999\nsome-model\n").unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile); // parse failure keeps the file
        assert!(adopted.is_none());

        let pidfile = temp_pidfile();
        fs::write(&pidfile, "42\nnot-a-port\nsome-model\n").unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile);
        assert!(adopted.is_none());
    }

    #[test]
    fn try_adopt_dead_pid_returns_none() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let mut child = Command::new("/bin/sleep")
            .arg("0.01")
            .spawn()
            .expect("spawn /bin/sleep");
        let dead_pid = child.id();
        let _ = child.wait(); // reap so the pid is genuinely gone
        let pidfile = temp_pidfile();
        fs::write(&pidfile, format!("{dead_pid}\n{port}\n{TEST_MODEL}\n")).unwrap();
        // None even though a perfectly healthy server answers on the port:
        // the dead-pid check rejects before the probe.
        assert!(try_adopt(&pidfile).is_none(), "dead pid must not adopt");
        assert!(!pidfile.exists(), "dead-pid pidfile must be deleted");
    }

    #[test]
    fn try_adopt_kills_alive_but_unhealthy_orphan() {
        // A live process on the pidfile pid but nothing healthy on the port:
        // the stale orphan must be killed, not leaked alongside a fresh spawn.
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let mut child = cmd.spawn().expect("spawn orphan /bin/sleep");
        // A port with nothing listening: bind :0, note the port, close it.
        let closed_port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            p
        };
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!("{}\n{closed_port}\n{TEST_MODEL}\n", child.id()),
        )
        .unwrap();
        assert!(try_adopt(&pidfile).is_none(), "unhealthy orphan must not adopt");
        assert!(!pidfile.exists(), "orphan pidfile must be deleted");
        let status = child.wait().expect("reap orphan in test (launchd's role)");
        assert!(
            !status.success(),
            "orphan must have been signaled by try_adopt"
        );
    }

    // ---- lifecycle kill paths (fake child processes) ----

    #[test]
    fn kill_terminates_spawned_child_group() {
        // Must mirror spawn_server's process_group(0) — without it the child
        // shares OUR group and killpg(child_pid) is a no-op (the group-kill
        // would never land; the first version of this test passed only
        // because the sleep exited naturally after 30s).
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
        // Regression: quitting an instance that ADOPTED its server used to
        // leak the process — kill() only handled a spawned Child.
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let mut child = cmd.spawn().expect("spawn fake adopted server");
        let pid = child.id() as i32;
        let server = MlxServer::new(temp_pidfile());
        server.set_adopted(pid);
        server.kill();
        // The test process plays launchd's role: reap the non-child... it IS
        // our child here, so reap it, then the group must be empty.
        let status = child.wait().expect("reap after kill");
        assert!(!status.success(), "adopted group must have been signaled");
        assert!(
            unsafe { libc::killpg(pid, 0) != 0 },
            "adopted process group must be gone after kill"
        );
        // NOTE: the fake is OUR child, so it zombifies on SIGTERM until we
        // reap above — real adopted servers were reparented to launchd
        // (original parent died), which reaps instantly.
    }

    // ---- health probes ----

    #[test]
    fn read_health_and_probe_healthy_ok_with_matching_model() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let base = format!("http://127.0.0.1:{port}");
        let v = read_health(&base).expect("/health is readable JSON");
        assert_eq!(v["status"], "ok");
        assert_eq!(v["model"], TEST_MODEL);
        assert!(probe_healthy(&base, TEST_MODEL));
        // Empty expected model = status-only check (the wait_healthy path).
        assert!(probe_healthy(&base, ""));
    }

    #[test]
    fn probe_healthy_false_on_model_mismatch() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let base = format!("http://127.0.0.1:{port}");
        assert!(!probe_healthy(&base, "other-model"));
    }

    #[test]
    fn probe_healthy_rejects_status_healthy() {
        // Post-cleanup SwiftLM contract: only "ok" counts; "healthy" was the
        // old mlx_vlm status and must no longer pass.
        let port = spawn_fake_server(HEALTH_STATUS_HEALTHY);
        let base = format!("http://127.0.0.1:{port}");
        assert!(!probe_healthy(&base, TEST_MODEL));
        assert!(!probe_healthy(&base, ""));
    }
}
