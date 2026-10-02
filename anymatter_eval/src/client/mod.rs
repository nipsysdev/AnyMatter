//! The eval client for anymatter-cli's MCP surface: one spawned CLI
//! child per repeat, the six-tool flow, and the sync run record.
//! All async lives in this module tree; everything leaving it is
//! plain serde structs and Results.

pub mod docs;
pub mod runner;
pub mod seeds;
pub mod session;

pub use docs::{
    AskEnvelope, HealthDoc, IngestDoc, LabelsDoc, PipelineStatusDoc, SeedDoc, StartedDoc,
};
pub use runner::{run_all_repeats, ProgressOut};
pub use seeds::{seed_payload, sender_class_for, SenderClassSeed};
pub use session::{CliSession, SessionError, SharedTail, StderrTail};

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

/// One ask to run per repeat, in query-id order. Expected answers stay
/// in the manifest reader — the client only carries the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuery {
    pub id: String,
    pub question: String,
}

/// Everything one repeat needs; cloned per repeat so each spawned
/// repeat task owns its copy.
#[derive(Debug, Clone)]
pub struct RepeatSpec {
    pub cli_path: PathBuf,
    pub corpus_path: PathBuf,
    pub queries: Vec<AskQuery>,
    /// Sender-class seeds derived from the manifest, landed via the
    /// CLI's seed_sender_facts tool after the pipeline drain.
    pub seeds: Vec<SenderClassSeed>,
    /// The engine's resolved model endpoint (the door's base URL when
    /// the engine holds the door); None leaves the children on the
    /// inherited env, which is today's external behavior.
    pub model_base_url: Option<String>,
    pub timeouts: Timeouts,
}

/// Model env forwarded to the CLI child, in the CLI's own resolution
/// order (BASE_URL wins, then SIDECAR; MODEL rides along).
pub const MODEL_ENV_KEYS: [&str; 4] = [
    "ANYMATTER_MLX_BASE_URL",
    "ANYMATTER_MLX_SIDECAR",
    "ANYMATTER_MLX_MODEL",
    "ANYMATTER_EMBEDDINGS_MODEL",
];

/// The ask path's deterministic-clock pin (RFC 3339), forwarded when
/// set so corpus runs observe a fixed "now" for every recency window.
pub const FIXED_NOW_ENV: &str = "ANYMATTER_FIXED_NOW";

pub const PHASES: [&str; 7] = [
    "handshake",
    "readiness",
    "ingest",
    "pipeline",
    "labels",
    "ask",
    "repeat",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelMode {
    BaseUrl,
    Sidecar,
    None,
}

impl ModelMode {
    /// Mirrors the CLI's env priority for the run record.
    pub fn from_parent_env() -> Self {
        if env_set(MODEL_ENV_KEYS[0]) {
            ModelMode::BaseUrl
        } else if env_set(MODEL_ENV_KEYS[1]) {
            ModelMode::Sidecar
        } else {
            ModelMode::None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ModelMode::BaseUrl => "base-url",
            ModelMode::Sidecar => "sidecar",
            ModelMode::None => "none",
        }
    }
}

fn env_set(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

/// Deterministic child env: PATH + HOME + the model vars + the clock
/// pin only, so a repeat never depends on ambient environment. A
/// resolved endpoint (`Some`) replaces the model-var forwarding: the
/// child gets exactly that base URL (plus the model-id hints) and no
/// sidecar var, so a child of a door-holding engine runs external-mode
/// and takes no locks — the door contract.
pub fn apply_child_env(cmd: &mut tokio::process::Command, resolved_base_url: Option<&str>) {
    cmd.env_clear();
    for key in ["PATH", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    match resolved_base_url {
        Some(base_url) => {
            cmd.env(MODEL_ENV_KEYS[0], base_url);
            for key in [MODEL_ENV_KEYS[2], MODEL_ENV_KEYS[3]] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        None => {
            for key in MODEL_ENV_KEYS {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
    }
    if let Some(value) = std::env::var_os(FIXED_NOW_ENV) {
        cmd.env(FIXED_NOW_ENV, value);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub handshake: Duration,
    pub readiness: Duration,
    pub ingest: Duration,
    pub pipeline: Duration,
    pub labels: Duration,
    pub ask: Duration,
    pub repeat: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(30),
            readiness: Duration::from_secs(60),
            ingest: Duration::from_secs(300),
            pipeline: Duration::from_secs(30 * 60),
            labels: Duration::from_secs(120),
            ask: Duration::from_secs(150),
            repeat: Duration::from_secs(45 * 60),
        }
    }
}

impl Timeouts {
    /// Override one phase budget; `None` when the phase name is not in
    /// [`PHASES`].
    pub fn with_secs(mut self, phase: &str, secs: u64) -> Option<Self> {
        match phase {
            "handshake" => self.handshake = Duration::from_secs(secs),
            "readiness" => self.readiness = Duration::from_secs(secs),
            "ingest" => self.ingest = Duration::from_secs(secs),
            "pipeline" => self.pipeline = Duration::from_secs(secs),
            "labels" => self.labels = Duration::from_secs(secs),
            "ask" => self.ask = Duration::from_secs(secs),
            "repeat" => self.repeat = Duration::from_secs(secs),
            _ => return None,
        }
        Some(self)
    }

    pub fn secs_map(&self) -> BTreeMap<String, u64> {
        let mut map = BTreeMap::new();
        for phase in PHASES {
            let secs = match phase {
                "handshake" => self.handshake,
                "readiness" => self.readiness,
                "ingest" => self.ingest,
                "pipeline" => self.pipeline,
                "labels" => self.labels,
                "ask" => self.ask,
                "repeat" => self.repeat,
                _ => unreachable!("PHASES and the match stay in lockstep"),
            };
            map.insert(phase.to_string(), secs.as_secs());
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_env_carries_only_path_home_model_vars_and_the_clock_pin() {
        let mut cmd = tokio::process::Command::new("unused");
        apply_child_env(&mut cmd, None);
        let keys: Vec<&str> = cmd
            .as_std()
            .get_envs()
            .map(|(key, _)| key.to_str().unwrap())
            .collect();
        for key in ["PATH", "HOME"] {
            assert!(
                std::env::var_os(key).is_some_and(|v| !v.is_empty()),
                "{key} assumed present in the test env"
            );
            assert!(keys.contains(&key), "forwarded {key}");
        }
        assert!(
            keys.len() <= 2 + MODEL_ENV_KEYS.len() + 1,
            "no ambient env leaks: {keys:?}"
        );
    }

    /// The resolved endpoint wins over every ambient model var: the
    /// child gets exactly that base URL and never a sidecar binary,
    /// whatever the parent process carries.
    #[test]
    fn resolved_endpoint_replaces_model_vars_and_never_forwards_a_sidecar() {
        let mut cmd = tokio::process::Command::new("unused");
        apply_child_env(&mut cmd, Some("http://127.0.0.1:47611"));
        let std_cmd = cmd.as_std();
        let value_of = |needle: &str| {
            std_cmd.get_envs().find_map(|(key, value)| {
                (key == std::ffi::OsStr::new(needle)).then(|| value.map(|v| v.to_str().unwrap()))
            })
        };
        assert_eq!(
            value_of("ANYMATTER_MLX_BASE_URL"),
            Some(Some("http://127.0.0.1:47611")),
            "the resolved endpoint is the child's base URL"
        );
        assert_eq!(
            value_of("ANYMATTER_MLX_SIDECAR"),
            None,
            "no sidecar forward: children of a door holder take no locks"
        );
    }

    #[test]
    fn timeout_overrides_apply_and_unknown_phases_reject() {
        let timeouts = Timeouts::default().with_secs("pipeline", 60).unwrap();
        let timeouts = timeouts.with_secs("ask", 7).unwrap();
        assert_eq!(timeouts.pipeline, Duration::from_secs(60));
        assert_eq!(timeouts.ask, Duration::from_secs(7));
        assert_eq!(timeouts.readiness, Duration::from_secs(60), "default kept");
        assert!(timeouts.with_secs("nonsense", 1).is_none());
        let map = timeouts.secs_map();
        assert_eq!(map.len(), PHASES.len());
        assert_eq!(map["pipeline"], 60);
        assert_eq!(map["repeat"], 2700);
    }

    #[test]
    fn default_budgets_match_the_run_contract() {
        let timeouts = Timeouts::default();
        assert_eq!(timeouts.readiness, Duration::from_secs(60));
        assert_eq!(timeouts.pipeline, Duration::from_secs(30 * 60));
        assert_eq!(timeouts.ask, Duration::from_secs(150));
        assert_eq!(timeouts.repeat, Duration::from_secs(45 * 60));
    }
}
