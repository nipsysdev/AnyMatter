//! Model endpoint provisioning for the headless CLI: resolve the
//! OpenAI-compatible inference endpoint from the same env contract as
//! the app (ANYMATTER_MLX_BASE_URL / ANYMATTER_MLX_SIDECAR /
//! ANYMATTER_MLX_MODEL), spawning or adopting the SwiftLM sidecar when
//! asked to. The spawned guard kills the process group on drop AND on
//! explicit shutdown, so no sidecar survives CLI exit — including
//! panic paths.
//!
//! PRIVACY: log lines carry fixed codes only.

use std::path::Path;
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
    None,
}

impl ModelEndpoint {
    pub fn base_url(&self) -> Option<&str> {
        match self {
            Self::External { base_url, .. } | Self::Spawned { base_url, .. } => Some(base_url),
            Self::None => None,
        }
    }

    pub fn model(&self) -> Option<&str> {
        match self {
            Self::External { model, .. } | Self::Spawned { model, .. } => Some(model),
            Self::None => None,
        }
    }

    pub fn kind_code(&self) -> &'static str {
        match self {
            Self::External { .. } => "external",
            Self::Spawned { .. } => "spawned",
            Self::None => "none",
        }
    }

    pub fn shutdown(&self) {
        if let Self::Spawned { guard, .. } = self {
            guard.server.kill();
        }
    }
}

/// Resolve the endpoint per the env contract. BASE_URL wins (no
/// spawn); otherwise SIDECAR spawns (adopt-if-healthy pidfile first);
/// with neither, the CLI has no bundled-resource resolution and runs
/// model-less. `spawn_wait` bounds the healthy-wait after a fresh
/// spawn — on timeout the child is killed and None is returned.
pub fn resolve_endpoint(pidfile: &Path, spawn_wait: Duration) -> ModelEndpoint {
    match runtime_config() {
        Runtime::External { base_url } => {
            let model = read_model_id(&base_url)
                .or_else(|| std::env::var("ANYMATTER_MLX_MODEL").ok())
                .unwrap_or_else(|| DEFAULT_MODEL.to_string());
            ModelEndpoint::External { base_url, model }
        }
        Runtime::Sidecar { model, sidecar } => {
            let Some(sidecar) = sidecar else {
                eprintln!("[anymatter:cli] model endpoint none (code=no-sidecar)");
                return ModelEndpoint::None;
            };
            let server = MlxServer::new(pidfile.to_path_buf());
            if let Some((pid, base, adopted_model)) = try_adopt(pidfile) {
                server.set_adopted(pid);
                return ModelEndpoint::Spawned {
                    base_url: base,
                    model: adopted_model,
                    guard: SidecarGuard { server },
                };
            }
            let Ok(port) = free_port() else {
                eprintln!("[anymatter:cli] model spawn failed (code=port)");
                return ModelEndpoint::None;
            };
            let base = format!("http://127.0.0.1:{port}");
            if spawn_server(&sidecar, &model, port, pidfile, &server).is_err() {
                eprintln!("[anymatter:cli] model spawn failed (code=spawn)");
                return ModelEndpoint::None;
            }
            let deadline = Instant::now() + spawn_wait;
            loop {
                if probe_healthy(&base, "") {
                    return ModelEndpoint::Spawned {
                        base_url: base,
                        model,
                        guard: SidecarGuard { server },
                    };
                }
                if Instant::now() > deadline {
                    server.kill();
                    eprintln!("[anymatter:cli] model spawn failed (code=unhealthy)");
                    return ModelEndpoint::None;
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-headless-model-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn base_url_wins_and_needs_no_sidecar() {
        let dir = scratch("external");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", Some("http://127.0.0.1:9")),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
                ("ANYMATTER_MLX_MODEL", Some("env-model")),
            ],
            || {
                let endpoint = resolve_endpoint(&pidfile, Duration::from_millis(50));
                assert_eq!(endpoint.kind_code(), "external");
                assert_eq!(endpoint.base_url(), Some("http://127.0.0.1:9"));
                assert_eq!(
                    endpoint.model(),
                    Some("env-model"),
                    "health probe failed (dead port) so the env model is the fallback"
                );
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_env_resolves_to_none() {
        let dir = scratch("none");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", None),
            ],
            || {
                let endpoint = resolve_endpoint(&pidfile, Duration::from_millis(50));
                assert!(matches!(endpoint, ModelEndpoint::None));
                assert_eq!(endpoint.base_url(), None);
                assert_eq!(endpoint.model(), None);
                assert_eq!(endpoint.kind_code(), "none");
            },
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_sidecar_binary_falls_back_to_none() {
        let dir = scratch("spawn-fail");
        let pidfile = dir.join("mlx.pid");
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
            ],
            || {
                let endpoint = resolve_endpoint(&pidfile, Duration::from_millis(50));
                assert!(matches!(endpoint, ModelEndpoint::None));
            },
        );
        assert!(!pidfile.exists(), "failed spawn leaves no pidfile");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
