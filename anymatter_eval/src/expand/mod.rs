use crate::glm::{GlmClient, GlmError};
use crate::lint;
use crate::schema::World;
use std::path::{Path, PathBuf};
use std::time::Instant;

mod fill;
mod roster;
pub mod skeleton;

pub use fill::*;
pub use roster::*;

#[derive(Debug, thiserror::Error)]
pub enum ExpandError {
    #[error("model call failed: {0}")]
    Model(#[from] GlmError),
    #[error("stage '{stage}': {detail}")]
    Stage { stage: &'static str, detail: String },
    #[error("write failed: {0}")]
    Write(#[from] std::io::Error),
}

pub struct Skeleton {
    pub world: World,
    /// Slot (key, kind, context) for the fill call.
    pub slots: Vec<(String, String, String)>,
}

/// Code builds the entire world skeleton (ids, counts, classes, dates,
/// thread topology, traps, value positions — everything structural);
/// the model only names entities and fills prose strings. The model
/// physically cannot drift the structure because it never touches it.
/// Supersedes a retired staged-batch flow (post-mortem in docs/research/).
pub struct Expander<'a> {
    client: &'a dyn GlmClient,
    name: String,
    out_dir: PathBuf,
}

impl<'a> Expander<'a> {
    pub fn new(client: &'a dyn GlmClient, name: &str, out_dir: &Path) -> Self {
        Expander {
            client,
            name: name.to_string(),
            out_dir: out_dir.to_path_buf(),
        }
    }

    pub fn run(&self, outline: &str) -> Result<World, ExpandError> {
        std::fs::create_dir_all(&self.out_dir)?;
        let started = Instant::now();
        eprintln!("[1/4] roster (naming call)");
        let roster = self.stage_roster(outline)?;
        // Saved immediately: a gate failure downstream must still leave
        // the exact roster on disk to become a regression fixture.
        std::fs::write(
            self.out_dir.join("roster.json"),
            serde_json::to_string_pretty(&roster).unwrap_or_default(),
        )?;
        eprintln!("[1/4] done in {:.0}s", started.elapsed().as_secs_f64());
        self.run_from_roster(&roster)
    }

    /// Rebuild the world from an already-authored roster: same stages
    /// as `run` minus the naming call. A corpus revision keeps the
    /// committed roster as its source of truth and regenerates the
    /// prose layer (fill) toward the current generator targets.
    pub fn run_from_roster(&self, roster: &Roster) -> Result<World, ExpandError> {
        std::fs::create_dir_all(&self.out_dir)?;
        eprintln!("[2/4] skeleton synthesis (deterministic)");
        let mut skeleton =
            skeleton::synthesize(roster, &self.name).map_err(|detail| ExpandError::Stage {
                stage: "skeleton",
                detail,
            })?;
        eprintln!(
            "[2/4] done: {} emails, {} threads, {} slots to fill",
            skeleton.world.emails.len(),
            skeleton.world.threads.len(),
            skeleton.slots.len()
        );

        eprintln!("[3/4] prose fill (strings-only call)");
        let filled = self.stage_fill(&mut skeleton)?;
        eprintln!("[3/4] done ({filled} strings)");

        eprintln!("[4/4] assemble + lint");
        let world = skeleton.world;
        let findings = lint::run(&world);
        let errors: Vec<String> = findings
            .iter()
            .filter(|f| f.severity == lint::Severity::Error)
            .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
            .collect();
        if !errors.is_empty() {
            if let Ok(yaml) = serde_yaml_ng::to_string(&world) {
                std::fs::write(self.out_dir.join("world-failed.yaml"), yaml)?;
            }
            return Err(ExpandError::Stage {
                stage: "final-gate",
                detail: format!(
                    "skeleton must be lint-clean by construction (world-failed.yaml + roster.json saved for a fixture): {}",
                    errors.join(" | ")
                ),
            });
        }
        let yaml = serde_yaml_ng::to_string(&world).map_err(|e| ExpandError::Stage {
            stage: "serialize",
            detail: e.to_string(),
        })?;
        std::fs::write(self.out_dir.join("world.yaml"), yaml)?;
        eprintln!(
            "[4/4] done: {} emails, {} threads, lint-clean",
            world.emails.len(),
            world.threads.len()
        );
        Ok(world)
    }
}
