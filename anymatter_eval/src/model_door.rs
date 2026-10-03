//! Model endpoint resolution for the eval engine: with
//! ANYMATTER_MLX_BASE_URL set the run points at that external endpoint
//! (today's behavior); with none, the engine acquires the shared
//! SwiftLM sidecar through the front door — adopting the healthy
//! instance on the door port or spawning it under the watchdog — and
//! holds one endpoint for the whole run, handing the resolved base URL
//! to every spawned CLI child so the children run external-mode and
//! take no locks. All resolution is pure over injectable inputs; only
//! the thin `from_env`/`resolve` wrappers read the process env.

use std::path::{Path, PathBuf};

use anymatter_door::frontdoor::{self, AcquiredEndpoint, FrontDoorError};
use anymatter_door::lifecycle::kill_group;
use anymatter_door::runtime::{FrontDoor, DEFAULT_MODEL};

/// How the engine obtained the model endpoint for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquisition {
    /// ANYMATTER_MLX_BASE_URL pointed at an endpoint nobody here owns.
    External,
    /// The door was free: this run spawned the sidecar under the watchdog.
    DoorSpawned,
    /// A healthy sidecar was already answering on the door port.
    DoorAdopted,
}

impl Acquisition {
    pub fn as_str(self) -> &'static str {
        match self {
            Acquisition::External => "external",
            Acquisition::DoorSpawned => "door-spawned",
            Acquisition::DoorAdopted => "door-adopted",
        }
    }

    /// The opening-line wording after a successful acquisition.
    pub fn describe(self) -> &'static str {
        match self {
            Acquisition::External => "external endpoint",
            Acquisition::DoorSpawned => "started fresh",
            Acquisition::DoorAdopted => "borrowed (already running)",
        }
    }
}

/// Everything plan resolution needs; `from_env` fills it from the
/// process env plus the repo layout, tests construct it directly.
pub struct PlanInputs {
    pub base_url_env: Option<String>,
    pub model_env: Option<String>,
    pub sidecar_env: Option<PathBuf>,
    /// The repo-resource fallback for the sidecar binary
    /// (`<repo>/src-tauri/resources/swiftlm`).
    pub repo_sidecar: PathBuf,
    /// Watchdog candidates in preference order (debug before release).
    pub watchdog_candidates: Vec<PathBuf>,
}

impl PlanInputs {
    pub fn from_env(repo_root: &Path) -> Self {
        Self {
            base_url_env: std::env::var("ANYMATTER_MLX_BASE_URL").ok(),
            model_env: std::env::var("ANYMATTER_MLX_MODEL").ok(),
            sidecar_env: std::env::var("ANYMATTER_MLX_SIDECAR")
                .ok()
                .map(PathBuf::from),
            repo_sidecar: repo_sidecar(repo_root),
            watchdog_candidates: watchdog_candidates(repo_root),
        }
    }
}

pub fn repo_sidecar(repo_root: &Path) -> PathBuf {
    repo_root.join("src-tauri/resources/swiftlm")
}

pub fn watchdog_candidates(repo_root: &Path) -> Vec<PathBuf> {
    vec![
        repo_root.join("src-tauri/target/debug/sidecar-watchdog"),
        repo_root.join("src-tauri/target/release/sidecar-watchdog"),
    ]
}

pub enum ModelPlan {
    External {
        base_url: String,
    },
    Door {
        sidecar: PathBuf,
        /// Whether `sidecar` came from the env override (the user's
        /// explicit choice — its failure surfaces inside acquire) or
        /// from the repo-resource fallback (whose absence is a
        /// pre-acquire dead end).
        sidecar_is_env: bool,
        watchdog: Option<PathBuf>,
        model: String,
    },
}

impl ModelPlan {
    pub fn resolve(repo_root: &Path) -> Self {
        Self::from_inputs(PlanInputs::from_env(repo_root))
    }

    pub fn from_inputs(inputs: PlanInputs) -> Self {
        if let Some(base) = inputs.base_url_env {
            let base = base.trim().trim_end_matches('/').to_string();
            return ModelPlan::External { base_url: base };
        }
        let model = inputs
            .model_env
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let (sidecar, sidecar_is_env) = match inputs.sidecar_env {
            Some(path) => (path, true),
            None => (inputs.repo_sidecar, false),
        };
        let watchdog = inputs
            .watchdog_candidates
            .into_iter()
            .find(|path| path.is_file());
        ModelPlan::Door {
            sidecar,
            sidecar_is_env,
            watchdog,
            model,
        }
    }

    /// True when the run acquires through the front door (and so wants
    /// the watchdog binary built alongside the CLI).
    pub fn is_door(&self) -> bool {
        matches!(self, ModelPlan::Door { .. })
    }

    /// The pre-acquire dead end: the repo-resource fallback resolved to
    /// nothing on disk and no env override names a binary.
    pub fn missing_repo_sidecar(&self) -> Option<&Path> {
        match self {
            ModelPlan::Door {
                sidecar,
                sidecar_is_env: false,
                ..
            } if !sidecar.is_file() => Some(sidecar),
            _ => None,
        }
    }
}

/// The failure line for a sidecar binary the repo layout never provided.
pub fn missing_sidecar_error(path: &Path) -> String {
    format!(
        "swiftlm not found at {} — set ANYMATTER_MLX_SIDECAR to the swiftlm binary",
        path.display()
    )
}

/// Map a front-door failure onto a one-line, fix-pointing message.
fn door_failure_message(error: FrontDoorError) -> String {
    let hint = match error {
        FrontDoorError::PortOccupied | FrontDoorError::ModelMismatchInUse => {
            " — another server holds the front-door port; set ANYMATTER_MLX_BASE_URL to use it directly, or stop it"
        }
        FrontDoorError::SpawnFailed => " — check ANYMATTER_MLX_SIDECAR points at the swiftlm binary",
        FrontDoorError::Unhealthy => {
            " — the sidecar started but never became healthy; see sidecar.log in the state dir"
        }
    };
    format!("{}{hint}", error.as_str())
}

/// The run's hold on a model endpoint. External sessions own nothing;
/// door sessions wrap the acquired endpoint and release it
/// (lifeline signal, spawned group kill, claim drop) on `release` and
/// again on drop, so no sidecar outlives the run — success, failure,
/// and panic paths alike.
pub struct ModelSession {
    base_url: String,
    acquisition: Acquisition,
    endpoint: Option<AcquiredEndpoint>,
}

impl ModelSession {
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn acquisition(&self) -> Acquisition {
        self.acquisition
    }

    pub fn describe(&self) -> &'static str {
        self.acquisition.describe()
    }

    /// The base URL to hand spawned CLI children explicitly: the door
    /// endpoint when the engine holds the door (children then run
    /// external-mode and take no locks), None on the external route
    /// where the inherited env already carries ANYMATTER_MLX_BASE_URL.
    pub fn child_base_url(&self) -> Option<String> {
        match self.acquisition {
            Acquisition::External => None,
            _ => Some(self.base_url.clone()),
        }
    }

    /// Deliberate hand-off: signal the watchdog ('R' + EOF), kill and
    /// reap the spawned child's group, and leave the endpoint for the
    /// claim to drop with it. Consuming every step makes repeated
    /// calls no-ops.
    pub fn release(&mut self) {
        if let Some(mut endpoint) = self.endpoint.take() {
            endpoint.release();
            if let Some(mut child) = endpoint.child.take() {
                kill_group(child.id() as i32);
                let _ = child.wait();
            }
        }
    }
}

impl Drop for ModelSession {
    fn drop(&mut self) {
        self.release();
    }
}

/// Acquire the run's model endpoint per the plan. External never
/// touches the door; Door goes through the front door (adopt-first on
/// the door port) and can block through the cold-boot health wait.
pub fn acquire(plan: ModelPlan) -> Result<ModelSession, String> {
    match plan {
        ModelPlan::External { base_url } => Ok(ModelSession {
            base_url,
            acquisition: Acquisition::External,
            endpoint: None,
        }),
        ModelPlan::Door {
            sidecar,
            watchdog,
            model,
            ..
        } => {
            let door = FrontDoor::from_env();
            match frontdoor::acquire(&door, &sidecar, &model, watchdog.as_deref()) {
                Ok(endpoint) => {
                    let acquisition = if endpoint.spawned {
                        Acquisition::DoorSpawned
                    } else {
                        Acquisition::DoorAdopted
                    };
                    Ok(ModelSession {
                        base_url: endpoint.base_url.clone(),
                        acquisition,
                        endpoint: Some(endpoint),
                    })
                }
                Err(error) => Err(door_failure_message(error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> PlanInputs {
        PlanInputs {
            base_url_env: None,
            model_env: None,
            sidecar_env: None,
            repo_sidecar: PathBuf::from("/repo/src-tauri/resources/swiftlm"),
            watchdog_candidates: vec![
                PathBuf::from("/repo/src-tauri/target/debug/sidecar-watchdog"),
                PathBuf::from("/repo/src-tauri/target/release/sidecar-watchdog"),
            ],
        }
    }

    #[test]
    fn base_url_env_wins_and_is_trimmed() {
        let plan = ModelPlan::from_inputs(PlanInputs {
            base_url_env: Some("  http://127.0.0.1:9/ ".to_string()),
            sidecar_env: Some(PathBuf::from("/env/swiftlm")),
            model_env: Some("env-model".to_string()),
            ..inputs()
        });
        let ModelPlan::External { base_url } = plan else {
            panic!("BASE_URL must win over the sidecar vars");
        };
        assert_eq!(base_url, "http://127.0.0.1:9");
    }

    #[test]
    fn sidecar_env_overrides_the_repo_resource() {
        let plan = ModelPlan::from_inputs(PlanInputs {
            sidecar_env: Some(PathBuf::from("/env/swiftlm")),
            ..inputs()
        });
        let ModelPlan::Door {
            ref sidecar,
            sidecar_is_env,
            ..
        } = plan
        else {
            panic!("no BASE_URL means the door route");
        };
        assert_eq!(*sidecar, PathBuf::from("/env/swiftlm"));
        assert!(sidecar_is_env);
        assert!(
            plan.missing_repo_sidecar().is_none(),
            "an env override is never the repo-fallback dead end"
        );
    }

    #[test]
    fn model_env_overrides_the_default_otherwise() {
        let plan = ModelPlan::from_inputs(PlanInputs {
            model_env: Some("env-model".to_string()),
            ..inputs()
        });
        let ModelPlan::Door { model, .. } = plan else {
            panic!("no BASE_URL means the door route");
        };
        assert_eq!(model, "env-model");

        let plan = ModelPlan::from_inputs(inputs());
        let ModelPlan::Door { model, .. } = plan else {
            panic!("no BASE_URL means the door route");
        };
        assert_eq!(model, DEFAULT_MODEL);
    }

    #[test]
    fn repo_resource_is_the_sidecar_fallback() {
        let plan = ModelPlan::from_inputs(inputs());
        let ModelPlan::Door {
            ref sidecar,
            sidecar_is_env,
            ..
        } = plan
        else {
            panic!("no BASE_URL means the door route");
        };
        assert_eq!(*sidecar, PathBuf::from("/repo/src-tauri/resources/swiftlm"));
        assert!(!sidecar_is_env);
    }

    /// Watchdog candidates resolve to the first one on disk; with none
    /// present the plan carries None (acquire falls back to the
    /// sibling/PATH lookup).
    #[test]
    fn watchdog_picks_the_first_existing_candidate() {
        let dir = std::env::temp_dir().join(format!("anymatter-eval-door-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let release = dir.join("release-watchdog");
        std::fs::write(&release, b"bin").unwrap();

        let with_release = PlanInputs {
            watchdog_candidates: vec![dir.join("debug-watchdog"), release.clone()],
            ..inputs()
        };
        let ModelPlan::Door { watchdog, .. } = ModelPlan::from_inputs(with_release) else {
            panic!("door route");
        };
        assert_eq!(watchdog, Some(release));

        let debug = dir.join("debug-watchdog");
        std::fs::write(&debug, b"bin").unwrap();
        let with_both = PlanInputs {
            watchdog_candidates: vec![debug.clone(), dir.join("release-watchdog")],
            ..inputs()
        };
        let ModelPlan::Door { watchdog, .. } = ModelPlan::from_inputs(with_both) else {
            panic!("door route");
        };
        assert_eq!(watchdog, Some(debug), "debug wins over release");

        std::fs::remove_file(dir.join("debug-watchdog")).unwrap();
        std::fs::remove_file(dir.join("release-watchdog")).unwrap();
        let with_none = PlanInputs {
            watchdog_candidates: vec![dir.join("debug-watchdog"), dir.join("release-watchdog")],
            ..inputs()
        };
        let ModelPlan::Door { watchdog, .. } = ModelPlan::from_inputs(with_none) else {
            panic!("door route");
        };
        assert_eq!(watchdog, None, "no candidate on disk resolves to None");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_repo_sidecar_reports_the_path_and_the_fix() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-door-missing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let absent = dir.join("swiftlm");
        let plan = ModelPlan::from_inputs(PlanInputs {
            repo_sidecar: absent.clone(),
            ..inputs()
        });
        assert_eq!(plan.missing_repo_sidecar(), Some(absent.as_path()));
        let message = missing_sidecar_error(plan.missing_repo_sidecar().unwrap());
        assert!(
            message.contains("swiftlm not found at"),
            "names the problem: {message}"
        );
        assert!(
            message.contains(&absent.display().to_string()),
            "names the path: {message}"
        );
        assert!(
            message.contains("set ANYMATTER_MLX_SIDECAR"),
            "names the fix: {message}"
        );

        let external = ModelPlan::from_inputs(PlanInputs {
            base_url_env: Some("http://127.0.0.1:9".to_string()),
            repo_sidecar: absent.clone(),
            ..inputs()
        });
        assert!(
            external.missing_repo_sidecar().is_none(),
            "the external route never needs the sidecar binary"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn acquisition_strings_and_descriptions() {
        assert_eq!(Acquisition::External.as_str(), "external");
        assert_eq!(Acquisition::DoorSpawned.as_str(), "door-spawned");
        assert_eq!(Acquisition::DoorAdopted.as_str(), "door-adopted");
        assert_eq!(Acquisition::External.describe(), "external endpoint");
        assert_eq!(Acquisition::DoorSpawned.describe(), "started fresh");
        assert_eq!(
            Acquisition::DoorAdopted.describe(),
            "borrowed (already running)"
        );
    }

    /// The external route acquires without any door involvement — no
    /// env read, no lock, no spawn.
    #[test]
    fn external_acquisition_never_touches_the_door() {
        let mut session = acquire(ModelPlan::External {
            base_url: "http://127.0.0.1:9".to_string(),
        })
        .expect("the external route cannot fail");
        assert_eq!(session.base_url(), "http://127.0.0.1:9");
        assert_eq!(session.acquisition(), Acquisition::External);
        assert_eq!(session.describe(), "external endpoint");
        assert_eq!(
            session.child_base_url(),
            None,
            "external children inherit the env base URL as today"
        );
        session.release();
    }

    #[test]
    fn door_failures_map_to_plain_one_liners_with_fix_hints() {
        let message = door_failure_message(FrontDoorError::PortOccupied);
        assert!(message.contains("front-door port is occupied"));
        assert!(message.contains("ANYMATTER_MLX_BASE_URL"), "{message}");
        let message = door_failure_message(FrontDoorError::ModelMismatchInUse);
        assert!(message.contains("different model"));
        assert!(message.contains("ANYMATTER_MLX_BASE_URL"), "{message}");
        let message = door_failure_message(FrontDoorError::SpawnFailed);
        assert!(message.contains("ANYMATTER_MLX_SIDECAR"), "{message}");
        let message = door_failure_message(FrontDoorError::Unhealthy);
        assert!(message.contains("never became healthy"), "{message}");
    }
}
