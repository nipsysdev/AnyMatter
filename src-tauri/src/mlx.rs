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

/// Flat, frontend-friendly snapshot of the server state.
#[derive(Clone, Serialize)]
pub struct MlxStateSnapshot {
    pub ready: bool,
    pub base_url: Option<String>,
    pub phase: String, // not_started | starting | ready | failed
    pub detail: String,
}

struct MlxInner {
    child: Option<Child>,
    base_url: Option<String>,
    model: Option<String>,
    ready: bool,
    phase: String,
    detail: String,
    pidfile: PathBuf,
}

pub struct MlxServer(Mutex<MlxInner>);

impl MlxServer {
    pub fn new(pidfile: PathBuf) -> Self {
        Self(Mutex::new(MlxInner {
            child: None,
            base_url: None,
            model: None,
            ready: false,
            phase: "not_started".into(),
            detail: "Initializing".into(),
            pidfile,
        }))
    }

    pub fn snapshot(&self) -> MlxStateSnapshot {
        let g = self.0.lock().unwrap();
        MlxStateSnapshot {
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
    fn set_status(&self, ready: bool, phase: &str, detail: impl Into<String>) {
        let mut g = self.0.lock().unwrap();
        g.ready = ready;
        g.phase = phase.into();
        g.detail = detail.into();
    }
    fn set_child(&self, child: Child) {
        self.0.lock().unwrap().child = Some(child);
    }

    /// Clean shutdown. The child is taken out from under the lock first, so the
    /// blocking kill/wait never holds the mutex (status/chat calls stay
    /// responsive during exit). We SIGTERM the whole process group, give it a
    /// short grace window, then SIGKILL the group and reap — so no GPU/port is
    /// leaked if the leader exits before its (nonexistent here) children. The
    /// pidfile is removed so the next launch starts fresh; a *crashed* prior app
    /// leaves its pidfile behind, which the next launch adopts instead.
    pub fn kill(&self) {
        let (child, pidfile) = {
            let mut g = self.0.lock().unwrap();
            g.ready = false;
            g.phase = "not_started".into();
            g.detail = "Stopped".into();
            (g.child.take(), g.pidfile.clone())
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
    External { base_url: String },
    /// Spawn a SwiftLM sidecar: the bundled binary in prod, or the binary at
    /// `sidecar` when overridden via ANYMATTER_MLX_SIDECAR (dev).
    Sidecar { model: String, sidecar: Option<PathBuf> },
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
    let Some(state) = app.try_state::<MlxServer>() else { return };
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
            if let Some((base, model)) = try_adopt(pidfile) {
                return Some((base, Some(model)));
            }
            let (sidecar, model) = resolve_sidecar(app, cfg)?;
            let port = match free_port() {
                Ok(p) => p,
                Err(e) => {
                    set_phase(app, false, "failed", format!("No free port: {e}"));
                    return None;
                }
            };
            let base = format!("http://127.0.0.1:{port}");
            state.set_base(Some(base.clone()), Some(model.clone()));
            set_phase(
                app,
                false,
                "starting",
                format!("Starting SwiftLM ({model})…"),
            );
            match spawn_server(&sidecar, &model, port, pidfile, state) {
                Ok(()) => Some((base, Some(model))),
                Err(e) => {
                    set_phase(app, false, "failed", format!("Failed to start server: {e}"));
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
                set_phase(app, false, "failed", e);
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
            let e = f.try_clone().map(Stdio::from).unwrap_or_else(|_| Stdio::null());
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
    set_phase(app, false, "starting", "Loading model…");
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
                s.set_status(true, "ready", "Ready");
            }
            emit_now(app);
            return;
        }

        if has_child && !app_try_child_alive(app) {
            set_phase(app, false, "failed", "Server process exited during startup");
            return;
        }
        if !has_child && start.elapsed() > EXTERNAL_TIMEOUT {
            set_phase(app, false, "failed", "External server did not become healthy");
            return;
        }
        if !hinted && start.elapsed() > SLOW_HINT {
            hinted = true;
            set_phase(
                app,
                false,
                "starting",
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

fn try_adopt(pidfile: &Path) -> Option<(String, String)> {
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
        let _ = fs::remove_file(pidfile);
        return None;
    }
    Some((base, model))
}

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

fn set_phase(app: &AppHandle, ready: bool, phase: &str, detail: impl Into<String>) {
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
pub fn mlx_status(state: tauri::State<'_, MlxServer>) -> MlxStateSnapshot {
    state.snapshot()
}

#[derive(Clone, serde::Serialize)]
// rename_all lowercases the TAG VALUES ("delta"/"done") — without it the
// frontend's `event === "delta"` never matches (serde emits "Delta"/"Done").
#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ChatEvent {
    Delta { text: String },
    Done { text: String },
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
            let l = line.trim_end();
            if l.is_empty() || l.starts_with(':') {
                continue;
            }
            let Some(data) = l.strip_prefix("data: ") else {
                continue;
            };
            if data.trim() == "[DONE]" {
                break;
            }
            let v: serde_json::Value = serde_json::from_str(data)
                .map_err(|e| format!("invalid SSE data ({e}): {data}"))?;
            if let Some(piece) = v["choices"][0]["delta"]["content"].as_str() {
                if !piece.is_empty() {
                    full.push_str(piece);
                    let _ = on_event.send(ChatEvent::Delta { text: piece.to_string() });
                }
            }
        }
        let _ = on_event.send(ChatEvent::Done { text: full.clone() });
        Ok(full)
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}
