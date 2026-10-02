//! Runtime resolution for the front door: well-known port, lock names,
//! and the environment-driven door handle.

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
