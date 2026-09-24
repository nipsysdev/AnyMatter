//! Runtime resolution (env-driven): external base URL vs SwiftLM sidecar spawn.

use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use super::{set_phase, MlxPhase};

pub(crate) const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-4bit";
// Bundled SwiftLM sidecar artifact (staged by scripts/build-swift.sh). The
// `mlx.metallib` ships in the same resource dir and is located by the binary
// via CWD — see `frontdoor`.
const SIDECAR_RESOURCE: &str = "resources/swiftlm";

// Shared-instance front door: every consumer of a spawned sidecar converges on
// one fixed loopback port. Lock files live in a per-user state dir:
// - claims: shared flock held by each attached consumer for its session; the
//   kernel releases it on ANY consumer death (crash/SIGKILL included) — that
//   kernel guarantee is what the idle reaper trusts.
// - spawn: exclusive flock around probe→spawn→health-confirm so concurrent
//   cold starts produce exactly one instance.
// - ask priority: exclusive flock while any ask's model calls are in flight;
//   extraction loops poll it and pause their ticks.
pub const WELL_KNOWN_PORT: u16 = 47610;
pub const CLAIMS_LOCK: &str = "sidecar-claims.lock";
pub const SPAWN_LOCK: &str = "sidecar-spawn.lock";
pub const ASK_LOCK: &str = "sidecar-ask.lock";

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

pub(crate) enum Runtime {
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

pub(crate) fn runtime_config() -> Runtime {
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

pub(super) fn resolve_sidecar(app: &AppHandle, cfg: &Runtime) -> Option<(PathBuf, String)> {
    let Runtime::Sidecar { model, sidecar } = cfg else {
        return None;
    };
    match sidecar_path(app, sidecar) {
        Ok(bin) => Some((bin, model.clone())),
        Err(e) => {
            set_phase(app, false, MlxPhase::Failed, e);
            None
        }
    }
}

/// The sidecar binary to run: the env override when set, otherwise the
/// bundled resource. Pure resolution — no phase emission — so the
/// startup sweep can share it.
pub(super) fn sidecar_path(app: &AppHandle, sidecar: &Option<PathBuf>) -> Result<PathBuf, String> {
    match sidecar.clone() {
        Some(p) => Ok(p),
        None => resource_sidecar(app),
    }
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
