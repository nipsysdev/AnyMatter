//! Runtime resolution for the front door: well-known port, lock names,
//! the environment-driven door handle, and the shared external-vs-sidecar
//! model config every consumer (app, headless CLI, eval engine) resolves
//! the same way.

use std::path::PathBuf;

// Shared-instance front door: every consumer of a spawned sidecar converges on
// one fixed loopback port. Lock files live in a per-user state dir:
// - claims: shared flock held by each attached consumer for its session; the
//   kernel releases it on ANY consumer death (crash/SIGKILL included) — that
//   kernel guarantee is what the idle reaper trusts.
// - spawn: exclusive flock around probe→spawn→health-confirm so concurrent
//   cold starts produce exactly one instance.
// - ask priority: exclusive flock while any ask's model calls are in flight;
//   extraction loops poll it and pause their ticks.
// - model busy: exclusive flock while a background loop's model call
//   (extraction or filing) is in flight; asks wait it out before their
//   first model call instead of racing the server's single slot.
pub const WELL_KNOWN_PORT: u16 = 47610;
pub const CLAIMS_LOCK: &str = "sidecar-claims.lock";
pub const SPAWN_LOCK: &str = "sidecar-spawn.lock";
pub const ASK_LOCK: &str = "sidecar-ask.lock";
pub const BUSY_LOCK: &str = "sidecar-busy.lock";

#[derive(Clone)]
pub struct FrontDoor {
    pub port: u16,
    pub state_dir: PathBuf,
}

impl FrontDoor {
    /// Entry points build the config from the environment; tests construct it
    /// directly so parallel test processes never share real locks.
    pub fn from_env() -> FrontDoor {
        let port = std::env::var("ANYMATTER_MLX_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(WELL_KNOWN_PORT);
        let state_dir = std::env::var("ANYMATTER_MLX_STATE_DIR")
            .ok()
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".anymatter"));
        FrontDoor { port, state_dir }
    }

    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.state_dir.join(name)
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// The default model id the sidecar loads when the env names none.
pub const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-4bit";

/// Env-driven model runtime resolution, shared by every consumer:
///   ANYMATTER_MLX_BASE_URL -> reuse an already-running server (no spawn).   [dev]
///   ANYMATTER_MLX_SIDECAR -> spawn this SwiftLM binary instead of the bundle. [dev]
///   ANYMATTER_MLX_MODEL   -> override the model id.                        [both]
///   (none set)            -> spawn the bundled SwiftLM sidecar.            [prod]
pub enum Runtime {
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

pub fn runtime_config() -> Runtime {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Mutex;

    /// Env mutation is process-global: the resolution tests serialize on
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
    fn base_url_wins_over_sidecar_and_trims_trailing_slashes() {
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", Some("http://127.0.0.1:9/")),
                ("ANYMATTER_MLX_SIDECAR", Some("/nonexistent/swiftlm")),
                ("ANYMATTER_MLX_MODEL", Some("env-model")),
            ],
            || {
                let Runtime::External { base_url } = runtime_config() else {
                    panic!("BASE_URL must win over the sidecar vars");
                };
                assert_eq!(base_url, "http://127.0.0.1:9");
            },
        );
    }

    #[test]
    fn sidecar_env_overrides_and_model_defaults() {
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", Some("/custom/swiftlm")),
                ("ANYMATTER_MLX_MODEL", None),
            ],
            || {
                let Runtime::Sidecar { model, sidecar } = runtime_config() else {
                    panic!("no BASE_URL means the sidecar route");
                };
                assert_eq!(sidecar.as_deref(), Some(Path::new("/custom/swiftlm")));
                assert_eq!(model, DEFAULT_MODEL);
            },
        );
    }

    #[test]
    fn bare_env_yields_the_default_sidecar_route() {
        with_env(
            &[
                ("ANYMATTER_MLX_BASE_URL", None),
                ("ANYMATTER_MLX_SIDECAR", None),
                ("ANYMATTER_MLX_MODEL", Some("override-model")),
            ],
            || {
                let Runtime::Sidecar { model, sidecar } = runtime_config() else {
                    panic!("no BASE_URL means the sidecar route");
                };
                assert!(
                    sidecar.is_none(),
                    "no env override: the bundle resolves later"
                );
                assert_eq!(model, "override-model");
            },
        );
    }
}
