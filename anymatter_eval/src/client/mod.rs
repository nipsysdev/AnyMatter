//! The eval client for anymatter-cli's MCP surface: one spawned CLI
//! child per repeat, the six-tool flow, and the sync run record.
//! All async lives in this module tree; everything leaving it is
//! plain serde structs and Results.

pub mod docs;
pub mod runner;
pub mod seeds;
pub mod session;
mod stall;

pub use docs::{
    AskEnvelope, HealthDoc, IngestDoc, LabelsDoc, PipelineStatusDoc, SeedDoc, StartedDoc,
};
pub use runner::{run_all_repeats, ProgressOut};
pub use seeds::{seed_payload, sender_class_for, SenderClassSeed};
pub use session::{CliSession, SessionError, SharedTail, StderrTail};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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
    /// The deterministic-clock pin (RFC 3339) resolved once at run
    /// startup ([`resolve_fixed_now`]) and forwarded verbatim to
    /// every child; None leaves the child on its own wall clock.
    pub fixed_now: Option<String>,
    /// The run card's live view; None when the runs dir was unusable
    /// and the card was downgraded to a warning.
    pub card: Option<crate::run_card::RunCardHandle>,
    pub timeouts: Timeouts,
    /// The pipeline stall window ([`DEFAULT_STALL_WINDOW`], overridden
    /// by `--stall-window-secs`): how long the drain's (phase, done)
    /// pair may stay frozen before the repeat fails.
    pub stall_window: Duration,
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
/// resolved so corpus runs observe a fixed "now" for every recency
/// window. Resolution order ([`resolve_fixed_now`]): this env var
/// when set (the manual override), else the scenario manifest's
/// `observed_as_of` meta row.
pub const FIXED_NOW_ENV: &str = "ANYMATTER_FIXED_NOW";

/// The manifest meta key carrying the scenario's observation date
/// (rendered as the day after the newest email, at UTC midnight).
pub const OBSERVED_AS_OF_KEY: &str = "observed_as_of";

/// The run's deterministic-clock pin: the operator's
/// `ANYMATTER_FIXED_NOW` when set (the manual override), else the
/// manifest's `observed_as_of` row. Every manifest the renderer
/// writes carries the row, so a missing row or an unreadable
/// manifest is an error — silently pinning nothing would date every
/// recency window from the wall clock. The override is
/// parse-validated the same way: a garbage pin forwarded verbatim
/// would send every child to its warn-and-fall-back wall clock, so
/// the run refuses up front instead. Resolved once at run startup,
/// beside the manifest's other validation.
pub fn resolve_fixed_now(manifest: &Path) -> Result<Option<String>, String> {
    if let Some(value) = std::env::var_os(FIXED_NOW_ENV) {
        return validate_fixed_now(&value.to_string_lossy()).map(Some);
    }
    manifest_observed_as_of(manifest).map(Some)
}

/// RFC 3339 or nothing: the trimmed pin when parseable, the error
/// naming the env var and the raw text otherwise.
fn validate_fixed_now(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .map(|_| trimmed.to_owned())
        .map_err(|_| format!("{FIXED_NOW_ENV} is not an RFC 3339 timestamp (\"{raw}\")"))
}

/// The scenario's observation date from the manifest database. Every
/// manifest the renderer writes carries the row; a missing row or an
/// unreadable database is an error.
pub fn manifest_observed_as_of(manifest: &Path) -> Result<String, String> {
    let conn =
        rusqlite::Connection::open_with_flags(manifest, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|err| format!("open {}: {err}", manifest.display()))?;
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        rusqlite::params![OBSERVED_AS_OF_KEY],
        |row| row.get(0),
    )
    .map_err(|err| {
        format!(
            "read {OBSERVED_AS_OF_KEY} from {}: {err}",
            manifest.display()
        )
    })
}

pub const PHASES: [&str; 7] = [
    "handshake",
    "readiness",
    "ingest",
    "pipeline",
    "labels",
    "ask",
    "repeat",
];

/// The pipeline stall window: how long the drain's (phase, done)
/// pair may stay frozen before the run fails on the stall. Only
/// phases that report the pair are judged; the CLI's silent passes
/// (layer-0, the typed sweep) emit no pair and are guarded by their
/// own per-call read timeouts and streak limit, with the pipeline
/// budget behind everything as the total cap.
pub const DEFAULT_STALL_WINDOW: Duration = Duration::from_secs(15 * 60);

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
/// and takes no locks — the door contract. `fixed_now` is already
/// resolved (see [`resolve_fixed_now`]) and is forwarded verbatim
/// when present.
pub fn apply_child_env(
    cmd: &mut tokio::process::Command,
    resolved_base_url: Option<&str>,
    fixed_now: Option<&str>,
) {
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
    if let Some(pin) = fixed_now {
        cmd.env(FIXED_NOW_ENV, pin);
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
            pipeline: Duration::from_secs(120 * 60),
            labels: Duration::from_secs(120),
            ask: Duration::from_secs(150),
            repeat: Duration::from_secs(180 * 60),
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
        apply_child_env(&mut cmd, None, None);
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
        apply_child_env(&mut cmd, Some("http://127.0.0.1:47611"), None);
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

    /// A fixture scenario dir: `manifest_eval.db` carrying the
    /// `observed_as_of` meta row every rendered manifest has. Removed
    /// on drop so parallel tests never share it.
    struct FixtureDir(PathBuf);

    impl FixtureDir {
        fn create(tag: &str, observed_as_of: &str) -> Self {
            let dir = Self::fresh_dir(tag);
            let conn = rusqlite::Connection::open(dir.join("manifest_eval.db")).unwrap();
            conn.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
                .unwrap();
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                rusqlite::params![OBSERVED_AS_OF_KEY, observed_as_of],
            )
            .unwrap();
            Self(dir)
        }

        /// The error-path shape: a manifest whose meta table lacks the
        /// `observed_as_of` row entirely.
        fn create_rowless(tag: &str) -> Self {
            let dir = Self::fresh_dir(tag);
            let conn = rusqlite::Connection::open(dir.join("manifest_eval.db")).unwrap();
            conn.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
                .unwrap();
            Self(dir)
        }

        fn fresh_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "anymatter-eval-client-fixednow-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn manifest_path(&self) -> PathBuf {
            self.0.join("manifest_eval.db")
        }
    }

    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn child_fixed_now(cmd: &tokio::process::Command) -> Option<std::ffi::OsString> {
        cmd.as_std().get_envs().find_map(|(key, value)| {
            (key == std::ffi::OsStr::new(FIXED_NOW_ENV))
                .then(|| value.map(|v| v.to_os_string()))
                .flatten()
        })
    }

    /// The forwarding is verbatim: a resolved pin lands on the child,
    /// a None leaves it on wall clock.
    #[test]
    fn fixed_now_is_forwarded_verbatim_or_not_at_all() {
        let mut cmd = tokio::process::Command::new("unused");
        apply_child_env(&mut cmd, None, Some("2030-05-06T00:00:00Z"));
        assert_eq!(
            child_fixed_now(&cmd).as_deref(),
            Some(std::ffi::OsStr::new("2030-05-06T00:00:00Z")),
            "the resolved pin reaches the child"
        );

        let mut cmd = tokio::process::Command::new("unused");
        apply_child_env(&mut cmd, None, None);
        assert_eq!(
            child_fixed_now(&cmd),
            None,
            "no resolved pin: the child stays on wall clock"
        );
    }

    /// The resolution precedence. The env-var arm branches on the
    /// ambient process env so the test stays deterministic whether or
    /// not the operator exported a pin.
    #[test]
    fn fixed_now_resolves_env_override_then_manifest() {
        let fixture = FixtureDir::create("prec", "2030-05-06T00:00:00Z");
        match std::env::var_os(FIXED_NOW_ENV) {
            Some(ambient) => assert_eq!(
                resolve_fixed_now(&fixture.manifest_path())
                    .unwrap()
                    .as_deref(),
                Some(ambient.to_str().unwrap()),
                "a set env var is the manual override, manifest loses"
            ),
            None => assert_eq!(
                resolve_fixed_now(&fixture.manifest_path())
                    .unwrap()
                    .as_deref(),
                Some("2030-05-06T00:00:00Z"),
                "no env var: the manifest's observed_as_of pins the run"
            ),
        }
    }

    /// The env override is parse-validated like the manifest row: a
    /// well-formed pin comes back trimmed, garbage is a hard error
    /// naming the env var.
    #[test]
    fn the_fixed_now_env_override_rejects_garbage() {
        assert_eq!(
            validate_fixed_now("2030-05-06T00:00:00Z").unwrap(),
            "2030-05-06T00:00:00Z"
        );
        assert_eq!(
            validate_fixed_now("  2030-05-06T00:00:00Z  ").unwrap(),
            "2030-05-06T00:00:00Z",
            "surrounding whitespace is trimmed before forwarding"
        );
        let err = validate_fixed_now("next tuesday").unwrap_err();
        assert!(
            err.contains(FIXED_NOW_ENV) && err.contains("next tuesday"),
            "{err}"
        );
        assert!(validate_fixed_now("").is_err());
    }

    /// A manifest without the `observed_as_of` row is a hard error:
    /// pinning nothing would silently date every recency window from
    /// the wall clock. (With an ambient pin set, the env override wins
    /// before the manifest is ever consulted.)
    #[test]
    fn a_manifest_without_the_observed_as_of_row_is_a_hard_error() {
        let no_row = FixtureDir::create_rowless("rowless-error");
        let err = manifest_observed_as_of(&no_row.manifest_path()).unwrap_err();
        assert!(err.contains(OBSERVED_AS_OF_KEY), "{err}");
        if std::env::var_os(FIXED_NOW_ENV).is_none() {
            let err = resolve_fixed_now(&no_row.manifest_path()).unwrap_err();
            assert!(err.contains(OBSERVED_AS_OF_KEY), "{err}");
        }
    }

    #[test]
    fn manifest_reader_errors_on_a_missing_database() {
        let nowhere = PathBuf::from("/nonexistent/anymatter-eval/manifest_eval.db");
        let err = manifest_observed_as_of(&nowhere).unwrap_err();
        assert!(err.contains("manifest_eval.db"), "{err}");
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
        assert_eq!(map["repeat"], 10800);
    }

    #[test]
    fn default_budgets_match_the_run_contract() {
        let timeouts = Timeouts::default();
        assert_eq!(timeouts.readiness, Duration::from_secs(60));
        assert_eq!(timeouts.pipeline, Duration::from_secs(120 * 60));
        assert_eq!(timeouts.ask, Duration::from_secs(150));
        assert_eq!(timeouts.repeat, Duration::from_secs(180 * 60));
        assert_eq!(
            DEFAULT_STALL_WINDOW,
            Duration::from_secs(15 * 60),
            "the stall window pins the run contract"
        );
    }
}
