//! Model endpoint provisioning for the headless CLI: resolve the
//! OpenAI-compatible inference endpoint from the same env contract as
//! the app (ANYMATTER_MLX_BASE_URL / ANYMATTER_MLX_SIDECAR /
//! ANYMATTER_MLX_MODEL / ANYMATTER_MLX_PORT /
//! ANYMATTER_MLX_STATE_DIR), acquiring the shared SwiftLM sidecar
//! through the front door (adopt the healthy instance on the
//! well-known port, or spawn it under the watchdog). Resolution runs
//! on a background thread into a shared [`EndpointSlot`] so the MCP
//! session serves immediately; the endpoint guard releases the
//! lifeline, kills the spawned process group, and drops the claim on
//! drop AND on explicit shutdown, so no sidecar outlives the CLI
//! session — including panic paths and the acquire window.
//!
//! PRIVACY: log lines carry fixed codes only.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::mlx::frontdoor::{self, AcquiredEndpoint, FrontDoorError};
use crate::mlx::health::read_model_id;
use crate::mlx::runtime::{runtime_config, FrontDoor, Runtime, DEFAULT_MODEL};
use crate::mlx::teardown_endpoint;

/// Owns the session's front-door endpoint. `kill` is idempotent, so
/// the explicit shutdown call and the drop (or a panicking unwind) can
/// both fire safely.
pub struct SidecarGuard(Mutex<Option<AcquiredEndpoint>>);

impl SidecarGuard {
    fn new(endpoint: AcquiredEndpoint) -> Self {
        Self(Mutex::new(Some(endpoint)))
    }

    /// Test-only guard holding no endpoint: kill and drop are no-ops.
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self(Mutex::new(None))
    }

    /// Release the lifeline ('R' + EOF — the watchdog's graceful
    /// quit), kill and reap the spawned child's process group, then
    /// drop the endpoint with its claim. Every step consumes its
    /// operand, so repeated calls are no-ops.
    fn kill(&self) {
        let mut guard = self.0.lock().unwrap();
        if let Some(endpoint) = guard.as_mut() {
            teardown_endpoint(endpoint);
        }
        *guard = None;
    }
}

impl Drop for SidecarGuard {
    fn drop(&mut self) {
        self.kill();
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
            guard.kill();
        }
    }
}

/// The shared resolution state the tools see. Warming →
/// Ready/Unavailable is the happy path (the health confirm happens
/// inside the front door's acquire, so the slot sits in `Warming`
/// while a cold spawn warms); `Confirming` remains part of the
/// contract for mid-wait registrations. Shutdown can interrupt any
/// transition, and whatever it displaces is killed.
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
    /// also ends a running acquire (the resolver observes the flag
    /// before installing its result and drops the endpoint instead).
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
    pub fn spawn_resolver(self: &Arc<Self>) {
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
        thread::spawn(move || slot.resolve());
    }

    /// Resolve the endpoint per the env contract, into this slot.
    /// BASE_URL wins (no spawn); otherwise SIDECAR acquires through
    /// the front door (adopt-first on the well-known port); with
    /// neither, the CLI runs model-less.
    pub fn resolve(&self) {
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
                Some(sidecar) => self.resolve_sidecar(&model, &sidecar),
                None => {
                    eprintln!("[anymatter:cli] model endpoint none (code=no-sidecar)");
                    let _ =
                        self.install_if_live(EndpointStatus::Unavailable("model not configured"));
                }
            },
        }
    }

    /// Acquire the shared sidecar through the front door. acquire
    /// blocks through the health confirm (up to its own timeout), so
    /// the slot reports "model warming" for the whole window; on
    /// success the endpoint — claim, lifeline, and child included —
    /// rides inside the returned guard, whose drop chains teardown.
    fn resolve_sidecar(&self, model: &str, sidecar: &Path) {
        let door = FrontDoor::from_env();
        match frontdoor::acquire(&door, sidecar, model, None) {
            Ok(endpoint) => {
                self.store_ready(ModelEndpoint::Spawned {
                    base_url: endpoint.base_url.clone(),
                    model: endpoint.model_id.clone(),
                    guard: SidecarGuard::new(endpoint),
                });
            }
            Err(e) => {
                let code = match e {
                    FrontDoorError::PortOccupied | FrontDoorError::SpawnFailed => {
                        "model spawn failed"
                    }
                    FrontDoorError::Unhealthy => "model unhealthy",
                    FrontDoorError::ModelMismatchInUse => "a different model is in use",
                };
                eprintln!("[anymatter:cli] model resolve failed (code={})", e.as_str());
                let _ = self.install_if_live(EndpointStatus::Unavailable(code));
            }
        }
    }

    /// Store a fully resolved endpoint (external and adopt paths have
    /// no separate health wait to honor); kills it instead if shutdown
    /// already claimed the slot.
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
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    /// Env mutation is process-global: the resolver tests serialize on
    /// one lock so parallel test threads never see each other's vars
    /// (the door's port and state dir included).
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

    const FAKE_MODEL: &str = "fake-door-model";
    const FAKE_HEALTH: &str = r#"{"status":"ok","model":"fake-door-model"}"#;

    /// Minimal /health stand-in on an ephemeral port: answers every
    /// request with 200 + `FAKE_HEALTH`, up to 16 requests.
    fn fake_health_server() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake health server");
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
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FAKE_HEALTH}",
                    FAKE_HEALTH.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    /// An ephemeral port with nothing listening: bind :0 and close.
    fn unused_port() -> u16 {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    }

    /// A unique temp state dir for the door's lock files.
    fn temp_state_dir(tag: &str) -> std::path::PathBuf {
        let dir = scratch(tag);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Hermetic door for one resolution: a port nobody shares, a state
    /// dir only this test touches, no external base URL, and the given
    /// model (None clears the override).
    fn with_door(tag: &str, port: u16, model: Option<&str>, f: impl FnOnce()) {
        let dir = temp_state_dir(tag);
        let port_s = port.to_string();
        let dir_s = dir.display().to_string();
        let vars = vec![
            ("ANYMATTER_MLX_BASE_URL", None),
            ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
            ("ANYMATTER_MLX_MODEL", model),
            ("ANYMATTER_MLX_PORT", Some(port_s.as_str())),
            ("ANYMATTER_MLX_STATE_DIR", Some(dir_s.as_str())),
        ];
        with_env(&vars, f);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_slot_is_warming() {
        let slot = EndpointSlot::new();
        assert!(matches!(slot.status(), EndpointStatus::Warming));
    }

    #[test]
    fn base_url_wins_and_needs_no_sidecar() {
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", Some("http://127.0.0.1:9")),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
                ("ANYMATTER_MLX_MODEL", Some("env-model")),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve();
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
    }

    #[test]
    fn no_env_resolves_to_unavailable() {
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", None),
            ],
            || {
                let slot = EndpointSlot::new();
                slot.resolve();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model not configured")
                ));
            },
        );
    }

    #[test]
    fn missing_sidecar_binary_is_a_fixed_unavailable() {
        with_door(
            "anymatter-headless-door-spawn-fail",
            unused_port(),
            None,
            || {
                let slot = EndpointSlot::new();
                slot.resolve();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model spawn failed")
                ));
            },
        );
    }

    /// /bin/sleep rejects the sidecar's flag arguments and exits at
    /// once, so a real acquire wraps and spawns it, then reports the
    /// child-death failure — hermetically, in well under a second.
    #[test]
    fn dying_sidecar_spawn_reports_model_spawn_failed() {
        let dir = temp_state_dir("anymatter-headless-door-sleep");
        let port_s = unused_port().to_string();
        let dir_s = dir.display().to_string();
        let vars = vec![
            ("ANYMATTER_MLX_BASE_URL", None),
            ("ANYMATTER_MLX_SIDECAR", Some("/bin/sleep")),
            ("ANYMATTER_MLX_MODEL", None),
            ("ANYMATTER_MLX_PORT", Some(port_s.as_str())),
            ("ANYMATTER_MLX_STATE_DIR", Some(dir_s.as_str())),
        ];
        with_env(&vars, || {
            let slot = EndpointSlot::new();
            slot.resolve();
            assert!(matches!(
                slot.status(),
                EndpointStatus::Unavailable("model spawn failed")
            ));
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A healthy door serving the requested model is adopted: Ready
    /// with no spawn (the sidecar path need not even exist).
    #[test]
    fn healthy_door_is_adopted_into_ready() {
        let port = fake_health_server();
        with_door(
            "anymatter-headless-door-adopt",
            port,
            Some(FAKE_MODEL),
            || {
                let slot = EndpointSlot::new();
                slot.resolve();
                let EndpointStatus::Ready { endpoint } = slot.status() else {
                    panic!("a healthy door must resolve to Ready");
                };
                assert_eq!(endpoint.kind_code(), "spawned");
                assert_eq!(endpoint.config().0, format!("http://127.0.0.1:{port}"));
                assert_eq!(endpoint.config().1, FAKE_MODEL);
            },
        );
    }

    #[test]
    fn mismatched_model_on_the_door_is_a_fixed_unavailable() {
        with_door(
            "anymatter-headless-door-mismatch",
            fake_health_server(),
            Some("some-other-model"),
            || {
                let slot = EndpointSlot::new();
                slot.resolve();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("a different model is in use")
                ));
            },
        );
    }

    /// Shutdown before any resolution starts: the resolver must not
    /// acquire at all.
    #[test]
    fn shutdown_before_resolve_reports_model_shutdown() {
        with_door(
            "anymatter-headless-door-shutdown-first",
            unused_port(),
            None,
            || {
                let slot = EndpointSlot::new();
                slot.shutdown();
                slot.resolve();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model shutdown")
                ));
            },
        );
    }

    /// A resolution result that lands after shutdown owns the slot is
    /// discarded — the endpoint it carries is dropped, which is its
    /// teardown.
    #[test]
    fn resolution_result_after_shutdown_is_discarded() {
        let slot = EndpointSlot::new();
        slot.shutdown();
        slot.store_ready(ModelEndpoint::External {
            base_url: "http://127.0.0.1:9".to_string(),
            model: "m".to_string(),
        });
        assert!(matches!(
            slot.status(),
            EndpointStatus::Unavailable("model shutdown")
        ));
    }

    /// The background resolver adopts a healthy door and lands Ready;
    /// a later shutdown unregisters and kills it idempotently.
    #[test]
    fn spawn_resolver_adopts_then_shutdown_is_idempotent() {
        let port = fake_health_server();
        with_door(
            "anymatter-headless-door-resolver",
            port,
            Some(FAKE_MODEL),
            || {
                let slot = Arc::new(EndpointSlot::new());
                slot.spawn_resolver();
                let deadline = Instant::now() + Duration::from_secs(5);
                let ready = loop {
                    match slot.status() {
                        EndpointStatus::Ready { .. } => break true,
                        EndpointStatus::Warming if Instant::now() < deadline => {}
                        _ => break false,
                    }
                    thread::sleep(Duration::from_millis(5));
                };
                assert!(ready, "the resolver must land the adopted endpoint");
                slot.shutdown();
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model shutdown")
                ));
                slot.shutdown(); // idempotent
                assert!(matches!(
                    slot.status(),
                    EndpointStatus::Unavailable("model shutdown")
                ));
            },
        );
    }
}
