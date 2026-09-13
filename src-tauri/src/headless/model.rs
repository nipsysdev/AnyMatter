//! Model endpoint provisioning for the headless CLI: resolve the
//! OpenAI-compatible inference endpoint from the same env contract as
//! the app (ANYMATTER_MLX_BASE_URL / ANYMATTER_MLX_SIDECAR /
//! ANYMATTER_MLX_MODEL), spawning or adopting the SwiftLM sidecar when
//! asked to. Resolution runs on a background thread into a shared
//! [`EndpointSlot`] so the MCP session serves immediately; the spawned
//! guard kills the process group on drop AND on explicit shutdown, so
//! no sidecar survives CLI exit — including panic paths and the
//! spawn/health-wait windows.
//!
//! PRIVACY: log lines carry fixed codes only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::mlx::health::{probe_healthy, read_model_id};
use crate::mlx::lifecycle::{spawn_server, try_adopt};
use crate::mlx::runtime::{free_port, runtime_config, Runtime, DEFAULT_MODEL};
use crate::mlx::MlxServer;

/// Kills the sidecar's process group when dropped. `MlxServer::kill`
/// is idempotent, so the explicit shutdown call and the drop (or a
/// panicking unwind) can both fire safely.
pub struct SidecarGuard {
    server: MlxServer,
}

impl Drop for SidecarGuard {
    fn drop(&mut self) {
        self.server.kill();
    }
}

pub enum ModelEndpoint {
    External {
        base_url: String,
        model: String,
    },
    Spawned {
        base_url: String,
        model: String,
        guard: SidecarGuard,
    },
}

impl ModelEndpoint {
    /// The (base_url, model) pair every consumer needs.
    pub fn config(&self) -> (&str, &str) {
        match self {
            Self::External { base_url, model }
            | Self::Spawned {
                base_url, model, ..
            } => (base_url, model),
        }
    }

    pub fn base_url(&self) -> Option<&str> {
        Some(self.config().0)
    }

    pub fn model(&self) -> Option<&str> {
        Some(self.config().1)
    }

    pub fn kind_code(&self) -> &'static str {
        match self {
            Self::External { .. } => "external",
            Self::Spawned { .. } => "spawned",
        }
    }

    pub fn shutdown(&self) {
        if let Self::Spawned { guard, .. } = self {
            guard.server.kill();
        }
    }
}

/// The shared resolution state the tools see. Warming → (Confirming) →
/// Ready/Unavailable is the happy path; shutdown can interrupt any
/// transition, and whatever it displaces is killed. `Confirming` and
/// `Warming` both report the fixed "model warming" error; the endpoint
/// inside `Confirming` is only for health's live probe.
#[derive(Clone)]
pub enum EndpointStatus {
    /// Resolution started; no endpoint exists yet.
    Warming,
    /// A freshly spawned sidecar is registered but its health wait
    /// has not confirmed it.
    Confirming {
        endpoint: Arc<ModelEndpoint>,
    },
    Ready {
        endpoint: Arc<ModelEndpoint>,
    },
    Unavailable(&'static str),
}

impl EndpointStatus {
    /// Ready passes the endpoint; Warming and Confirming report the
    /// fixed "model warming" code, Unavailable its own code.
    pub fn ready(&self) -> Result<&Arc<ModelEndpoint>, &'static str> {
        match self {
            Self::Ready { endpoint } => Ok(endpoint),
            Self::Warming | Self::Confirming { .. } => Err("model warming"),
            Self::Unavailable(code) => Err(code),
        }
    }
}

pub struct EndpointSlot {
    state: Mutex<EndpointStatus>,
    shutting_down: AtomicBool,
    env_configured: AtomicBool,
}

impl Default for EndpointSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointSlot {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EndpointStatus::Warming),
            shutting_down: AtomicBool::new(false),
            env_configured: AtomicBool::new(false),
        }
    }

    /// Whether env config for a model endpoint exists — set once,
    /// synchronously, when resolution starts, so health can report
    /// `configured: true` during the warming window instead of
    /// masquerading as model-less.
    pub fn env_configured(&self) -> bool {
        self.env_configured.load(Ordering::Acquire)
    }

    pub fn status(&self) -> EndpointStatus {
        self.state.lock().unwrap().clone()
    }

    /// Swap `next` in unless shutdown already claimed the slot. Ok
    /// returns the displaced status — the caller owns it, and DROPPING
    /// a displaced Ready/Confirming is what kills its sidecar. Err
    /// returns `next` itself: shutdown owns the slot, and the caller
    /// discharges its kill obligation the same way, by dropping it.
    fn install_if_live(&self, next: EndpointStatus) -> Result<EndpointStatus, EndpointStatus> {
        let mut state = self.state.lock().unwrap();
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(next);
        }
        Ok(std::mem::replace(&mut *state, next))
    }

    /// Stop resolution and kill any registered sidecar. Idempotent;
    /// also ends a running health wait (the resolver observes the flag
    /// between probes).
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let previous = {
            let mut state = self.state.lock().unwrap();
            std::mem::replace(&mut *state, EndpointStatus::Unavailable("model shutdown"))
        };
        if let EndpointStatus::Ready { endpoint } | EndpointStatus::Confirming { endpoint } =
            previous
        {
            endpoint.shutdown();
        }
    }

    /// Run `resolve` on a background thread so the MCP session serves
    /// immediately.
    pub fn spawn_resolver(self: &Arc<Self>, pidfile: PathBuf, spawn_wait: Duration) {
        self.env_configured.store(
            matches!(
                runtime_config(),
                Runtime::External { .. }
                    | Runtime::Sidecar {
                        sidecar: Some(_),
                        ..
                    }
            ),
            Ordering::Release,
        );
        let slot = Arc::clone(self);
        thread::spawn(move || slot.resolve(&pidfile, spawn_wait));
    }

    /// Resolve the endpoint per the env contract, into this slot.
    /// BASE_URL wins (no spawn); otherwise SIDECAR spawns (adopt-first
    /// on a healthy pidfile); with neither, the CLI runs model-less.
    /// `spawn_wait` bounds the healthy-wait after a fresh spawn — on
    /// timeout the child is killed and the slot goes Unavailable.
    pub fn resolve(&self, pidfile: &Path, spawn_wait: Duration) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        match runtime_config() {
            Runtime::External { base_url } => {
                let model = read_model_id(&base_url)
                    .or_else(|| std::env::var("ANYMATTER_MLX_MODEL").ok())
                    .unwrap_or_else(|| DEFAULT_MODEL.to_string());
                self.store_ready(ModelEndpoint::External { base_url, model });
            }
            Runtime::Sidecar { model, sidecar } => match sidecar {
                Some(sidecar) => self.resolve_sidecar(pidfile, &model, &sidecar, spawn_wait),
                None => {
                    eprintln!("[anymatter:cli] model endpoint none (code=no-sidecar)");
                    let _ =
                        self.install_if_live(EndpointStatus::Unavailable("model not configured"));
                }
            },
        }
    }

    fn resolve_sidecar(&self, pidfile: &Path, model: &str, sidecar: &Path, spawn_wait: Duration) {
        let server = MlxServer::new(pidfile.to_path_buf());
        if let Some((pid, base, adopted_model)) = try_adopt(pidfile) {
            server.set_adopted(pid);
            self.store_ready(ModelEndpoint::Spawned {
                base_url: base,
                model: adopted_model,
                guard: SidecarGuard { server },
            });
            return;
        }
        let Ok(port) = free_port() else {
            eprintln!("[anymatter:cli] model spawn failed (code=port)");
            let _ = self.install_if_live(EndpointStatus::Unavailable("model spawn failed"));
            return;
        };
        let base = format!("http://127.0.0.1:{port}");
        if spawn_server(sidecar, model, port, pidfile, &server).is_err() {
            eprintln!("[anymatter:cli] model spawn failed (code=spawn)");
            let _ = self.install_if_live(EndpointStatus::Unavailable("model spawn failed"));
            return;
        }
        // SAFETY: the kill guard is registered in the slot
        // BEFORE the health wait so shutdown can take-and-kill
        // the sidecar even mid-wait. The check-flag → spawn →
        // register window a hard exit can still orphan is
        // closed at next launch by pidfile adoption.
        let endpoint = Arc::new(ModelEndpoint::Spawned {
            base_url: base.clone(),
            model: model.to_string(),
            guard: SidecarGuard { server },
        });
        if let Err(next) = self.install_if_live(EndpointStatus::Confirming {
            endpoint: endpoint.clone(),
        }) {
            drop(next);
            return;
        }
        self.await_healthy(&endpoint, &base, spawn_wait);
    }

    /// Poll the spawned sidecar until healthy, then promote the slot
    /// to Ready; on timeout unregister and kill it. The displaced
    /// Confirming holds this same endpoint, so a successful install
    /// kills nothing.
    fn await_healthy(&self, endpoint: &Arc<ModelEndpoint>, base: &str, spawn_wait: Duration) {
        let deadline = Instant::now() + spawn_wait;
        loop {
            if self.shutting_down.load(Ordering::Acquire) {
                return;
            }
            if probe_healthy(base, "") {
                match self.install_if_live(EndpointStatus::Ready {
                    endpoint: endpoint.clone(),
                }) {
                    Ok(_displaced) => eprintln!(
                        "[anymatter:cli] model endpoint kind={}",
                        endpoint.kind_code()
                    ),
                    Err(next) => drop(next),
                }
                return;
            }
            if Instant::now() > deadline {
                eprintln!("[anymatter:cli] model spawn failed (code=unhealthy)");
                let _ = self.install_if_live(EndpointStatus::Unavailable("model unhealthy"));
                endpoint.shutdown();
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Store a fully resolved endpoint (external and adopt paths have
    /// no health wait to honor); kills it instead if shutdown already
    /// claimed the slot.
    fn store_ready(&self, endpoint: ModelEndpoint) {
        let endpoint = Arc::new(endpoint);
        match self.install_if_live(EndpointStatus::Ready {
            endpoint: endpoint.clone(),
        }) {
            Ok(_displaced) => eprintln!(
                "[anymatter:cli] model endpoint kind={}",
                endpoint.kind_code()
            ),
            Err(next) => drop(next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::scratch;
    use std::sync::Mutex;

    /// Env mutation is process-global: the resolver tests serialize on
    /// one lock so parallel test threads never see each other's vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn with_env(vars: &[(&str, Option<&str>)], f: impl FnOnce()) {
        let _guard = ENV_LOCK.lock().unwrap();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        f();
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn fresh_slot_is_warming() {
        let slot = EndpointSlot::new();
        assert!(matches!(slot.status(), EndpointStatus::Warming));
    }

    #[test]
    fn base_url_wins_and_needs_no_sidecar() {
        let dir = scratch("anymatter-headless-model-external");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", Some("http://127.0.0.1:9")),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
                ("ANYMATTER_MLX_MODEL", Some("env-model")),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve(&pidfile, Duration::from_millis(50));
                let EndpointStatus::Ready { endpoint } = slot.status() else {
                    panic!("external base URL must resolve to Ready");
                };
                assert_eq!(endpoint.kind_code(), "external");
                assert_eq!(endpoint.config().0, "http://127.0.0.1:9");
                assert_eq!(
                    endpoint.config().1,
                    "env-model",
                    "health probe failed (dead port) so the env model is the fallback"
                );
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_env_resolves_to_unavailable() {
        let dir = scratch("anymatter-headless-model-none");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", None),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve(&pidfile, Duration::from_millis(50));
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model not configured")
                ));
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_sidecar_binary_is_a_fixed_unavailable() {
        let dir = scratch("anymatter-headless-model-spawn-fail");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve(&pidfile, Duration::from_millis(50));
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model spawn failed")
                ));
            },
        );
        assert!(!pidfile.exists(), "failed spawn leaves no pidfile");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A spawned sidecar that never turns healthy is registered as
    /// Confirming, then unregistered and reported Unavailable at the
    /// wait deadline.
    #[test]
    fn spawned_but_never_healthy_times_out() {
        let dir = scratch("anymatter-headless-model-unhealthy");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/bin/sleep")),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve(&pidfile, Duration::from_millis(100));
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model unhealthy")
                ));
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// While the health wait runs the slot is Confirming (tools fail
    /// "model warming"); shutdown interrupts the wait, reports the
    /// shutdown code, and no resolution result lands after it.
    #[test]
    fn shutdown_interrupts_the_health_wait() {
        let dir = scratch("anymatter-headless-model-confirming");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/bin/sleep")),
            ],
            || {
                let slot = Arc::new(EndpointSlot::new());
                slot.spawn_resolver(pidfile, Duration::from_secs(30));
                let deadline = Instant::now() + Duration::from_secs(5);
                let confirming = loop {
                    match slot.status() {
                        EndpointStatus::Confirming { .. } => break true,
                        EndpointStatus::Warming if Instant::now() < deadline => {}
                        _ => break false,
                    }
                    thread::sleep(Duration::from_millis(5));
                };
                assert!(
                    confirming,
                    "spawned sidecar registers before its health wait"
                );
                slot.shutdown();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model shutdown")
                ));
                thread::sleep(Duration::from_millis(700));
                assert!(
                    matches!(slot.status(), EndpointStatus::Unavailable("model shutdown")),
                    "resolver stores nothing after shutdown"
                );
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Shutdown before any resolution starts: the resolver must not
    /// spawn at all (a spawn would leave a pidfile behind).
    #[test]
    fn shutdown_before_resolve_never_spawns() {
        let dir = scratch("anymatter-headless-model-shutdown-first");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/bin/sleep")),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.shutdown();
                slot.resolve(&pidfile, Duration::from_millis(50));
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model shutdown")
                ));
            },
        );
        assert!(!pidfile.exists(), "no sidecar may spawn after shutdown");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
