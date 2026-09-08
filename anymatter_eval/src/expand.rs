use crate::census::{self, Census, PlanLine};
use crate::glm::{GlmClient, GlmError};
use crate::lint;
use crate::schema::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

const EXPANSION_TEMPERATURE: f64 = 0.4;
/// Expansion runs thinking-off; the schema + census + lint gates carry
/// the quality burden, and thinking was measured at 4-5x wall-clock cost
/// on the z.ai coding endpoint (2026-09-08), scaling into minutes per
/// call across a ~13-call expansion.
///
/// Flip locally for voice-heavy stages if personas read flat.
const EXPANSION_THINKING: bool = false;
const MAX_PARSE_RETRIES: u32 = 2;
const MAX_BATCH_REPAIRS: u32 = 2;
const EMAILS_PER_BATCH: usize = 12;
const TOTAL_STAGES: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum ExpandError {
    #[error("model call failed: {0}")]
    Model(#[from] GlmError),
    #[error("stage '{stage}': model output failed to parse after retries ({detail}); raw output in {dump}")]
    Parse {
        stage: &'static str,
        detail: String,
        dump: PathBuf,
    },
    #[error("stage '{stage}': {detail}")]
    Stage { stage: &'static str, detail: String },
    #[error("checkpoint {path} is corrupt: {detail}")]
    CorruptCheckpoint { path: PathBuf, detail: String },
    #[error("write failed: {0}")]
    Write(#[from] std::io::Error),
}

#[derive(Debug, Deserialize, Serialize)]
struct MetaStyle {
    meta: Meta,
    style: Style,
}

#[derive(Debug, Deserialize, Serialize)]
struct CastPersonas {
    cast: Cast,
    personas: Vec<Persona>,
}

#[derive(Debug, Deserialize, Serialize)]
struct TimelineMatters {
    timeline: Timeline,
    matters: Vec<Matter>,
}

/// A planning artifact for one structured thread — small enough that the
/// spec call and each generation call stay focused.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct ThreadSpec {
    purpose: String,
    kind: String,
    participants: Vec<String>,
    matter: String,
    email_count: usize,
    value_changes: usize,
    language: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct ThreadSpecs {
    specs: Vec<ThreadSpec>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ThreadBatch {
    threads: Vec<Thread>,
    emails: Vec<Email>,
    #[serde(default)]
    value_tables: Vec<ValueTable>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlanBatch {
    threads: Vec<Thread>,
    emails: Vec<Email>,
    #[serde(default)]
    people: Vec<PlanPersonWire>,
    #[serde(default)]
    organizations: Vec<PlanOrgWire>,
}

/// Lenient cast-addition shapes: ids are assigned by code, never the
/// model; the name falls back to an alias form or the canonical block.
#[derive(Debug, Deserialize, Serialize)]
struct PlanPersonWire {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    addresses: Vec<String>,
    #[serde(default)]
    aliases: Vec<Alias>,
    #[serde(default)]
    canonical: Option<Canonical>,
}

impl PlanPersonWire {
    fn display_name(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.canonical.as_ref().map(|c| c.name.clone()))
            .or_else(|| {
                self.aliases
                    .iter()
                    .find(|a| a.kind == AliasKind::DisplayName)
                    .map(|a| a.form.clone())
            })
            .unwrap_or_else(|| "Unnamed Contact".to_string())
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct PlanOrgWire {
    name: String,
    #[serde(default)]
    addresses: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct QueriesAndCoverage {
    queries: Vec<Query>,
    coverage: Coverage,
}

pub struct Expander<'a> {
    client: &'a dyn GlmClient,
    name: String,
    out_dir: PathBuf,
    debug_dir: PathBuf,
}

impl<'a> Expander<'a> {
    pub fn new(client: &'a dyn GlmClient, name: &str, out_dir: &Path) -> Self {
        Expander {
            client,
            name: name.to_string(),
            out_dir: out_dir.to_path_buf(),
            debug_dir: out_dir.join("debug"),
        }
    }

    /// outline → reviewed world file, through census + lint gates.
    /// Every stage checkpoints world.yaml; a resumed run reloads it and
    /// skips stages whose output is already present.
    pub fn run(&self, outline: &str, resume: bool) -> Result<World, ExpandError> {
        std::fs::create_dir_all(&self.debug_dir)?;
        let mut world = if resume {
            self.load_checkpoint()?
                .unwrap_or_else(|| self.empty_world())
        } else {
            self.empty_world()
        };
        normalize_cast(&mut world);
        repair_world(&mut world);

        let mut stage_index = 0;
        let needs_core = world.cast.people.is_empty() || world.threads.is_empty();
        if needs_core {
            if world.cast.people.is_empty() {
                stage_index += 1;
                let started = Instant::now();
                eprintln!("[{stage_index}/{TOTAL_STAGES}] meta + style");
                self.stage_meta_style(outline, &mut world)?;
                self.progress(stage_index, &started);

                stage_index += 1;
                let started = Instant::now();
                eprintln!("[{stage_index}/{TOTAL_STAGES}] cast + personas");
                self.stage_cast(outline, &mut world)?;
                self.progress(stage_index, &started);

                stage_index += 1;
                let started = Instant::now();
                eprintln!("[{stage_index}/{TOTAL_STAGES}] timeline + matters");
                self.stage_timeline_matters(outline, &mut world)?;
                self.progress(stage_index, &started);
            } else {
                stage_index = 3;
                eprintln!("[1..3/{TOTAL_STAGES}] skipped (cast present — resume)");
            }

            stage_index += 1;
            let started = Instant::now();
            eprintln!("[{stage_index}/{TOTAL_STAGES}] structured threads (one call each)");
            self.stage_structured_threads(outline, &mut world)?;
            self.progress(stage_index, &started);
        } else {
            stage_index = 4;
            eprintln!("[1..4/{TOTAL_STAGES}] skipped (cast + threads present — resume)");
        }

        stage_index += 1;
        let started = Instant::now();
        eprintln!("[{stage_index}/{TOTAL_STAGES}] census plan");
        if self.plan_checkpoint_exists() {
            eprintln!("  plan.tsv checkpoint present — skipping");
        } else {
            self.stage_plan(&mut world)?;
        }
        self.progress(stage_index, &started);

        stage_index += 1;
        let started = Instant::now();
        eprintln!("[{stage_index}/{TOTAL_STAGES}] singleton email batches");
        self.stage_email_batches(&mut world)?;
        self.progress(stage_index, &started);

        stage_index += 1;
        let started = Instant::now();
        eprintln!("[{stage_index}/{TOTAL_STAGES}] queries + coverage");
        self.stage_queries_coverage(outline, &mut world)?;
        self.progress(stage_index, &started);

        stage_index += 1;
        let started = Instant::now();
        eprintln!("[{stage_index}/{TOTAL_STAGES}] final lint gate");
        repair_world(&mut world);
        for _ in 0..3 {
            if self.final_gate(&world).is_ok() {
                break;
            }
            self.final_gaps_batch(&mut world)?;
            repair_world(&mut world);
        }
        self.final_gate(&world)?;
        self.checkpoint(&world)?;
        self.progress(stage_index, &started);
        Ok(world)
    }

    fn progress(&self, index: usize, started: &Instant) {
        eprintln!(
            "[{index}/{TOTAL_STAGES}] done in {:.0}s",
            started.elapsed().as_secs_f64()
        );
    }

    fn plan_checkpoint_exists(&self) -> bool {
        self.out_dir.join("plan.tsv").exists()
    }

    fn empty_world(&self) -> World {
        World {
            meta: placeholder_meta(&self.name),
            cast: Cast {
                people: Vec::new(),
                organizations: Vec::new(),
            },
            personas: Vec::new(),
            timeline: Timeline { events: Vec::new() },
            matters: Vec::new(),
            threads: Vec::new(),
            emails: Vec::new(),
            value_tables: Vec::new(),
            style: placeholder_style(),
            queries: Vec::new(),
            coverage: Coverage {
                stress_cases: Vec::new(),
            },
        }
    }

    /// Absent world.yaml means a fresh run; a present-but-unparseable one
    /// is an error — silently restarting from an empty world would
    /// overwrite every checkpoint so far.
    fn load_checkpoint(&self) -> Result<Option<World>, ExpandError> {
        let path = self.out_dir.join("world.yaml");
        let yaml = match std::fs::read_to_string(&path) {
            Ok(yaml) => yaml,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(ExpandError::CorruptCheckpoint {
                    path,
                    detail: e.to_string(),
                })
            }
        };
        serde_yaml_ng::from_str(&yaml).map_err(|e| ExpandError::CorruptCheckpoint {
            path,
            detail: e.to_string(),
        })
    }

    fn checkpoint(&self, world: &World) -> Result<(), ExpandError> {
        let yaml = serde_yaml_ng::to_string(world).map_err(|e| ExpandError::Stage {
            stage: "serialize",
            detail: e.to_string(),
        })?;
        std::fs::write(self.out_dir.join("world.yaml"), yaml)?;
        Ok(())
    }

    fn stage_meta_style(&self, outline: &str, world: &mut World) -> Result<(), ExpandError> {
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"meta\": {...}, \"style\": {...}} only. Derive calibration ranges from the outline's stated targets; taxonomy and flags are fixed lists. Style targets describe HUMAN mail (personal class); automated mail ignores them.";
        let user = format!("Scenario id: {}\n\nOutline:\n{outline}", self.name);
        let wire: MetaStyle = self.complete_and_parse("meta-style", &system, &user)?;
        world.meta = wire.meta;
        world.style = wire.style;
        self.checkpoint(world)
    }

    fn stage_cast(&self, outline: &str, world: &mut World) -> Result<(), ExpandError> {
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"cast\": {...}, \"personas\": [...]} only. Every writer of personal mail gets a persona (2-3 writing samples >= 20 chars, concrete facts, NO trait adjectives). Include the collision pair, trap people (with appears_in left EMPTY for now — designated emails come later; the lint gate at the end will demand filling them), and alias taxonomy coverage (nickname, initials, display variant, typo).";
        let user = format!(
            "Outline:\n{outline}\n\nCast span: {span_start} to {span_end}.",
            span_start = world.meta.span.start,
            span_end = world.meta.span.end
        );
        let wire: CastPersonas = self.complete_and_parse("cast", &system, &user)?;
        world.cast = wire.cast;
        world.personas = wire.personas;
        normalize_cast(world);
        self.checkpoint(world)
    }

    fn stage_timeline_matters(&self, outline: &str, world: &mut World) -> Result<(), ExpandError> {
        let cast_directory = self.cast_directory(world);
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"timeline\": {...}, \"matters\": [...]} only. Matters list emails as EMPTY arrays for now (threads/emails ids come in later stages); threads likewise empty. Events cover the mutable facts the outline names (deadline changes, price changes, scope changes) with stable keys.";
        let user = format!("Outline:\n{outline}\n\nCast directory:\n{cast_directory}");
        let wire: TimelineMatters = self.complete_and_parse("timeline", &system, &user)?;
        world.timeline = wire.timeline;
        // Keep matters as shells; email links arrive with their threads.
        world.matters = wire
            .matters
            .into_iter()
            .map(|mut m| {
                m.emails.clear();
                m.threads.clear();
                m
            })
            .collect();
        self.checkpoint(world)
    }

    fn stage_structured_threads(
        &self,
        outline: &str,
        world: &mut World,
    ) -> Result<(), ExpandError> {
        let cast_directory = self.cast_directory(world);
        let specs_system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"specs\": [{\"purpose\", \"kind\": chain|fork|broken|subject_collision, \"participants\": [cast ids], \"matter\": matter id, \"email_count\": 3-5, \"value_changes\": 0-2, \"language\": en|fr}, ...]} only — a PLANNING list of the structured conversations the outline demands (deep chain with value changes, fork, broken thread(s), subject-collision pair(s), French thread(s)). Singleton emails are NOT specs; they come from a later plan. subject_collision specs produce a PAIR of SINGLETON threads (one email each) with the identical pinned subject and mutual collides_with; a multi-email conversation never has kind subject_collision.";
        let specs_user = format!(
            "Outline:\n{outline}\n\nCast directory:\n{cast_directory}\n\nMatters: {}",
            self.matter_directory(world)
        );
        let wire: ThreadSpecs =
            self.complete_and_parse("thread-specs", &specs_system, &specs_user)?;
        let specs = coalesce_collision_specs(wire.specs);
        let specs = specs.as_slice();
        // Stage every thread's output, then lint once: collision pairs and
        // chains reference each other, so per-thread gating would fail the
        // first half of every pair.
        let mut staged_threads: Vec<Thread> = Vec::new();
        let mut staged_emails: Vec<Email> = Vec::new();
        let mut staged_tables: Vec<ValueTable> = Vec::new();
        let mut matter_links: Vec<(String, Vec<String>)> = Vec::new();
        for (i, spec) in specs.iter().enumerate() {
            eprintln!(
                "  thread {} of {}: {} ({})",
                i + 1,
                specs.len(),
                spec.purpose,
                spec.kind
            );
            let mut repair_notes = String::new();
            let batch = loop {
                let (mut system, mut user) =
                    self.thread_prompt(world, spec, staged_emails.len(), staged_threads.len());
                if !repair_notes.is_empty() {
                    system.push_str(
                        "\nA previous attempt failed validation. Fix ONLY the listed findings.",
                    );
                    user.push_str(&repair_notes);
                }
                let mut batch: ThreadBatch = self.complete_and_parse("thread", &system, &user)?;
                rewrite_batch_ids(
                    world,
                    staged_threads.len(),
                    staged_emails.len(),
                    &mut batch.threads,
                    &mut batch.emails,
                    &mut batch.value_tables,
                );
                ensure_cast_owners(world, &batch.emails);
                self.fix_participant_cardinality(world, &mut batch.emails);
                let mut candidate = clone_world(world);
                candidate.threads.extend(staged_threads.iter().cloned());
                candidate.emails.extend(staged_emails.iter().cloned());
                candidate.value_tables.extend(staged_tables.iter().cloned());
                candidate.threads.extend(batch.threads.iter().cloned());
                candidate.emails.extend(batch.emails.iter().cloned());
                candidate
                    .value_tables
                    .extend(batch.value_tables.iter().cloned());
                let errors = self.structural_errors(&candidate);
                if errors.is_empty() {
                    break batch;
                }
                if !repair_notes.is_empty() {
                    return Err(ExpandError::Stage {
                        stage: "thread",
                        detail: format!(
                            "thread '{}' first attempt: {} | after repair: {}",
                            spec.purpose,
                            repair_notes.trim(),
                            errors.join(" | ")
                        ),
                    });
                }
                repair_notes = format!("\n\nValidation findings to fix:\n{}", errors.join("\n"));
            };
            matter_links.push((
                spec.matter.clone(),
                batch.emails.iter().map(|e| e.id.clone()).collect(),
            ));
            staged_threads.extend(batch.threads);
            staged_emails.extend(batch.emails);
            staged_tables.extend(batch.value_tables);
        }
        let mut candidate = clone_world(world);
        candidate.threads.extend(staged_threads.iter().cloned());
        candidate.emails.extend(staged_emails.iter().cloned());
        candidate.value_tables.extend(staged_tables.iter().cloned());
        let structural = self.structural_errors(&candidate);
        if !structural.is_empty() {
            return Err(ExpandError::Stage {
                stage: "thread",
                detail: structural.join(" | "),
            });
        }
        let staged_emails_clone: Vec<Email> = staged_emails.clone();
        world.threads.extend(staged_threads);
        world.emails.extend(staged_emails);
        world.value_tables.extend(staged_tables);
        self.register_used_forms(world, &staged_emails_clone);
        for (matter_id, email_ids) in matter_links {
            for email_id in email_ids {
                if let Some(matter) = world.matters.iter_mut().find(|m| m.id == matter_id) {
                    if matter.emails.iter().all(|link| link.email != email_id) {
                        let primary = matter.emails.is_empty();
                        matter.emails.push(MatterEmail {
                            email: email_id,
                            primary,
                        });
                    }
                }
            }
        }
        // Matter shells with no emails after all threads landed are mistakes
        // in the spec->matter mapping; drop them loudly instead of failing
        // the later matter-empty lint.
        let before = world.matters.len();
        world.matters.retain(|m| !m.emails.is_empty());
        if world.matters.len() != before {
            eprintln!(
                "  dropped {} empty matter shell(s)",
                before - world.matters.len()
            );
        }
        self.checkpoint(world)
    }

    fn thread_prompt(
        &self,
        world: &World,
        spec: &ThreadSpec,
        staged_emails: usize,
        staged_threads: usize,
    ) -> (String, String) {
        let next_email = world.emails.len() + staged_emails + 1;
        let next_thread = world.threads.len() + staged_threads + 1;
        let next_thread1 = next_thread + 1;
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"threads\": [...], \"emails\": [...], \"value_tables\": [...]} for ONE conversation exactly as specified. Participant alias is a plain string; structure lists only non-root emails with non-null earlier parents; subject_pinned and collides_with are strings or null (never booleans). Emails ordered by date, unique absolute UTC instants inside the span, knowledge horizon respected (an email references only events at or before its date). A value change at thread position p is announced by that position's email via value_refs.";
        let collision_note = if spec.kind == "subject_collision" {
            format!(
                "\nThis spec is a SUBJECT-COLLISION PAIR: return BOTH singleton threads in this one response — T{next_thread:03} and T{next_thread1:03}, one email each, identical subject_pinned strings, mutual collides_with (each names the other). No other ids."
            )
        } else {
            String::new()
        };
        let user = format!(
            "Thread spec: {spec:?}\nNext ids: E{next_email:03}, T{next_thread:03}.{collision_note}\n\nCast directory:\n{}\nMatters: {}\nTimeline events: {}\n\nExisting emails (dates taken — yours must differ): {}",
            self.cast_directory(world),
            self.matter_directory(world),
            world.timeline.events.iter().map(|e| format!("{} {} {}", e.id, e.date, e.description)).collect::<Vec<_>>().join("; "),
            world.emails.iter().map(|e| format!("{} {}", e.id, e.date)).collect::<Vec<_>>().join(", "),
        );
        (system, user)
    }

    fn stage_plan(&self, world: &mut World) -> Result<(), ExpandError> {
        let mut repair_notes = String::new();
        for _ in 0..3 {
            let verdicts = census::verdicts(world, &Census::of(world, &[]));
            let gaps: Vec<String> = verdicts
                .iter()
                .filter(|v| !v.pass)
                .map(|v| format!("{}: {}", v.name, v.detail))
                .collect();
            let system = SCHEMA_SPEC.to_string()
                + "\nReturn a JSON object: {\"plan\": [{\"address\": str, \"class\": str, \"count\": int}], \"organizations\": [orgs hosting new addresses], \"people\": [people hosting new addresses]} — the SINGLETON batch. One-off humans, recurring automated senders, traps' host emails (fill each trap person's appears_in by ALSO including, per trap, a \"trap_hosts\": [{\"person\": id, \"emails\": [new email ids]}] array), spam. Close the calibration gaps. Class is one of the six taxonomy classes — spam is a FLAG, not a class; spam senders carry class notification or newsletter.";
            let existing_addresses: Vec<String> = world
                .cast
                .people
                .iter()
                .flat_map(|p| p.addresses.clone())
                .chain(
                    world
                        .cast
                        .organizations
                        .iter()
                        .flat_map(|o| o.addresses.clone()),
                )
                .collect();
            let target_total: usize = 40;
            let remaining = target_total.saturating_sub(world.emails.len());
            let user = format!(
                "Current corpus: {} emails, {} threads. Target total ~{target_total} — the plan should add ~{remaining} emails.\nGaps:\n{}\n\nEXISTING cast addresses (reuse these; do NOT recreate their owners):\n{}\n\nNew people/organizations ONLY for genuinely new sender addresses; do not assign ids — give each a name and addresses only.{}",
                world.emails.len(),
                world.threads.len(),
                if gaps.is_empty() { "- none".to_string() } else { gaps.join("\n") },
                existing_addresses.join("\n"),
                repair_notes
            );
            #[derive(Deserialize)]
            struct PlanWire {
                plan: Vec<PlanEntry>,
                #[serde(default)]
                organizations: Vec<PlanOrgWire>,
                #[serde(default)]
                people: Vec<PlanPersonWire>,
                #[serde(default)]
                trap_hosts: Vec<TrapHost>,
            }
            #[derive(Deserialize, Serialize)]
            struct PlanEntry {
                address: String,
                class: String,
                count: u64,
            }
            #[derive(Deserialize, Serialize)]
            struct TrapHost {
                person: String,
                emails: Vec<String>,
            }
            let wire: PlanWire = self.complete_and_parse("plan", &system, &user)?;
            let mut projected = clone_world(world);
            for (next_person, person) in ((projected.cast.people.len() + 1)..).zip(&wire.people) {
                let id = format!("P{next_person:02}");
                let name = person.display_name();
                let addresses: Vec<String> =
                    person.addresses.iter().map(|a| a.to_lowercase()).collect();
                projected.cast.people.push(Person {
                    id,
                    canonical: Canonical {
                        name,
                        organization: None,
                        role: None,
                    },
                    addresses,
                    aliases: vec![Alias {
                        form: person.display_name(),
                        kind: AliasKind::DisplayName,
                        emails: Vec::new(),
                    }],
                    persona: None,
                    collision_group: None,
                    trap: false,
                    appears_in: Vec::new(),
                });
            }
            for (next_org, org) in
                ((projected.cast.organizations.len() + 1)..).zip(&wire.organizations)
            {
                let id = format!("O{next_org:02}");
                let addresses: Vec<String> =
                    org.addresses.iter().map(|a| a.to_lowercase()).collect();
                let domain = org
                    .addresses
                    .first()
                    .and_then(|a| a.split('@').nth(1))
                    .unwrap_or("example")
                    .to_string();
                projected.cast.organizations.push(Organization {
                    id,
                    name: org.name.clone(),
                    domain,
                    addresses,
                    aliases: Vec::new(),
                });
            }
            let lines: Vec<PlanLine> = wire
                .plan
                .into_iter()
                .map(|entry| PlanLine {
                    address: entry.address,
                    class: entry.class,
                    count: entry.count,
                })
                .collect();
            let lines = balance_plan(&projected, lines);
            let census = Census::of(&projected, &lines);
            let verdicts = census::verdicts(&projected, &census);
            if verdicts.iter().all(|v| v.pass) {
                *world = projected;
                for host in &wire.trap_hosts {
                    if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == host.person)
                    {
                        for email_id in &host.emails {
                            if !person.appears_in.contains(email_id) {
                                person.appears_in.push(email_id.clone());
                            }
                        }
                    }
                }
                let plan_path = self.out_dir.join("plan.tsv");
                std::fs::write(
                    plan_path,
                    lines
                        .iter()
                        .map(|l| format!("{}\t{}\t{}", l.address, l.class, l.count))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )?;
                // Persist trap host designations for the batch stage.
                std::fs::write(
                    self.out_dir.join("trap-hosts.json"),
                    serde_json::to_string(&wire.trap_hosts).unwrap_or_default(),
                )?;
                return self.checkpoint(world);
            }
            let failures: Vec<String> = verdicts
                .iter()
                .filter(|v| !v.pass)
                .map(|v| format!("{}: {}", v.name, v.detail))
                .collect();
            eprintln!("  census rejected plan: {}", failures.join("; "));
            repair_notes = format!(
                "\nPrevious plan rejected. Failures: {}. Different plan, please.",
                failures.join("; ")
            );
        }
        Err(ExpandError::Stage {
            stage: "plan",
            detail: "census never went green after 3 attempts".to_string(),
        })
    }

    fn stage_email_batches(&self, world: &mut World) -> Result<(), ExpandError> {
        let plan_text = std::fs::read_to_string(self.out_dir.join("plan.tsv")).map_err(|e| {
            ExpandError::Stage {
                stage: "emails",
                detail: format!("no plan.tsv checkpoint: {e}"),
            }
        })?;
        let plan = census::parse_plan(&plan_text);
        let done_marker = self.out_dir.join("batches-done");
        let batches_done: usize = std::fs::read_to_string(&done_marker)
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        let target_total =
            world.emails.len() + plan.iter().map(|l| l.count as usize).sum::<usize>();

        let mut batches: Vec<Vec<PlanLine>> = Vec::new();
        let mut current: Vec<PlanLine> = Vec::new();
        let mut current_size = 0;
        for line in &plan {
            if current_size + line.count as usize > EMAILS_PER_BATCH && !current.is_empty() {
                batches.push(std::mem::take(&mut current));
                current_size = 0;
            }
            current.push(PlanLine {
                address: line.address.clone(),
                class: line.class.clone(),
                count: line.count,
            });
            current_size += line.count as usize;
        }
        if !current.is_empty() {
            batches.push(current);
        }

        for (index, batch) in batches.iter().enumerate().skip(batches_done) {
            eprintln!(
                "  batch {} of {} ({} emails; corpus {}/{})",
                index + 1,
                batches.len(),
                batch.iter().map(|l| l.count).sum::<u64>(),
                world.emails.len(),
                target_total
            );
            let mut repair_notes = String::new();
            let mut repairs_left = MAX_BATCH_REPAIRS;
            let (threads, emails, cast_people, cast_orgs) = loop {
                let (mut system, mut user) = self.email_batch_prompt(world, batch, index);
                if !repair_notes.is_empty() {
                    system.push_str(
                        "\nA previous attempt failed validation. Fix ONLY the listed findings.",
                    );
                    user.push_str(&repair_notes);
                }
                let mut wire: PlanBatch = self.complete_and_parse("emails", &system, &user)?;
                rewrite_batch_ids(
                    world,
                    0,
                    0,
                    &mut wire.threads,
                    &mut wire.emails,
                    &mut Vec::new(),
                );
                ensure_cast_owners(world, &wire.emails);
                self.fix_participant_cardinality(world, &mut wire.emails);
                self.strip_horizon_violations(world, &mut wire.emails);
                let mut candidate = clone_world(world);
                merge_cast_additions(&mut candidate, &wire.people, &wire.organizations);
                candidate.threads.extend(wire.threads.iter().cloned());
                candidate.emails.extend(wire.emails.iter().cloned());
                let new_count = wire.emails.len();
                self.resolve_unknown_ids(&mut candidate, new_count);
                let mut new_emails = candidate
                    .emails
                    .split_off(candidate.emails.len() - new_count);
                self.fix_participant_cardinality(&candidate, &mut new_emails);
                self.strip_horizon_violations(&candidate, &mut new_emails);
                candidate.emails.extend(new_emails);
                self.register_used_forms(&mut candidate, &wire.emails);
                // Structural findings only: coverage fills in a later stage
                // and calibration accumulates across batches (the census
                // already guaranteed the end state).
                let errors = self.structural_errors(&candidate);
                if errors.is_empty() {
                    break (wire.threads, wire.emails, wire.people, wire.organizations);
                }
                if repairs_left == 0 {
                    return Err(ExpandError::Stage {
                        stage: "emails",
                        detail: format!(
                            "batch {} still failing after repairs: {}",
                            index + 1,
                            errors.join(" | ")
                        ),
                    });
                }
                repairs_left -= 1;
                repair_notes = format!("\n\nValidation findings to fix:\n{}", errors.join("\n"));
            };
            let email_refs = emails.clone();
            merge_cast_additions(world, &cast_people, &cast_orgs);
            world.threads.extend(threads);
            world.emails.extend(emails);
            self.register_used_forms(world, &email_refs);
            self.checkpoint(world)?;
            std::fs::write(&done_marker, format!("{}", index + 1))?;
        }
        // Batches under-deliver against the plan; top up until the corpus
        // reaches the census-approved total.
        let mut delivered_by_address: HashMap<String, u64> = HashMap::new();
        for email in &world.emails {
            *delivered_by_address
                .entry(email.sender.address.clone())
                .or_default() += 1;
        }
        let mut topup_rounds = 0;
        loop {
            let deficit: Vec<PlanLine> = plan
                .iter()
                .map(|line| {
                    let delivered = delivered_by_address
                        .get(&line.address)
                        .copied()
                        .unwrap_or(0);
                    PlanLine {
                        address: line.address.clone(),
                        class: line.class.clone(),
                        count: line.count.saturating_sub(delivered),
                    }
                })
                .filter(|line| line.count > 0)
                .collect();
            let deficit_total: u64 = deficit.iter().map(|l| l.count).sum();
            if deficit_total == 0 || topup_rounds >= 3 {
                break;
            }
            topup_rounds += 1;
            eprintln!(
                "  top-up round {topup_rounds}: {deficit_total} emails short of the census total"
            );
            let mut remaining_deficit = deficit_total;
            for batch in deficit.chunks(4) {
                if remaining_deficit == 0 {
                    break;
                }
                let (system, user) = self.email_batch_prompt(world, batch, 99);
                let system = system
                    + "\nDELIVER EXACTLY the listed counts — one email per count unit, no more, no fewer.";
                let Ok(mut wire) = self.complete_and_parse::<PlanBatch>("emails", &system, &user)
                else {
                    continue;
                };
                self.fix_participant_cardinality(world, &mut wire.emails);
                self.strip_horizon_violations(world, &mut wire.emails);
                let wire_emails = wire.emails.clone();
                merge_cast_additions(world, &wire.people, &wire.organizations);
                let new_threads = wire.threads;
                world.threads.extend(new_threads);
                world.emails.extend(wire.emails);
                self.register_used_forms(world, &wire_emails);
                for email in &wire_emails {
                    *delivered_by_address
                        .entry(email.sender.address.clone())
                        .or_default() += 1;
                    remaining_deficit = remaining_deficit.saturating_sub(1);
                }
                self.checkpoint(world)?;
            }
        }
        self.resample_style_slots(world);
        self.checkpoint(world)
    }

    fn email_batch_prompt(
        &self,
        world: &World,
        batch: &[PlanLine],
        index: usize,
    ) -> (String, String) {
        let next_email = world.emails.len() + 1;
        let next_thread = world.threads.len() + 1;
        let trap_designations =
            std::fs::read_to_string(self.out_dir.join("trap-hosts.json")).unwrap_or_default();
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"threads\": [...], \"emails\": [...], \"people\": [...], \"organizations\": [...]} — one singleton thread per email (kind: singleton, structure: null). Plan addresses with NO cast owner get one: invent the person/organization (name + addresses only, NO ids — code assigns ids) in the people/organizations arrays. If a trap designation exists for a listed email id, that email's mentions include the trap person. Style slots for personal mail spread across the declared families and lengths; automated mail is formal/none/none. Dates: unique absolute UTC instants inside the span, each sender's rhythm respected.";
        let user = format!(
            "Batch {} of the singleton plan. Next ids: E{next_email:03}, T{next_thread:03}.\n\nCast directory:\n{}\nMatters: {}\nEvents: {}\n\nPlan lines:\n{}\n\nTrap designations (email id -> trap person to mention): {trap_designations}\n\nTaken dates (do not reuse): {}",
            index + 1,
            self.cast_directory(world),
            self.matter_directory(world),
            world.timeline.events.iter().map(|e| format!("{} {} ({})", e.id, e.date, e.key.as_deref().unwrap_or("-"))).collect::<Vec<_>>().join("; "),
            batch.iter().map(|l| format!("{} {} {}", l.address, l.class, l.count)).collect::<Vec<_>>().join("\n"),
            world.emails.iter().map(|e| e.date.to_rfc3339()).collect::<Vec<_>>().join(", "),
        );
        (system, user)
    }

    /// Style slots are assigned by deterministic code, not model output:
    /// lengths and formality come from exact allocation against the
    /// corpus targets; greeting and signoff families rotate through the
    /// declared lists.
    fn resample_style_slots(&self, world: &mut World) {
        let buckets: Vec<(u32, u32, f64)> = world
            .style
            .length_histogram
            .iter()
            .filter_map(|(key, share)| {
                let (lo, hi) = key.split_once('-')?;
                Some((lo.parse().ok()?, hi.parse().ok()?, *share))
            })
            .collect();
        let formalities: Vec<(String, f64)> = world
            .style
            .formality
            .iter()
            .map(|(name, share)| (name.clone(), *share))
            .collect();
        let greetings = world.style.greeting_families.clone();
        let signoffs = world.style.signoff_families.clone();
        if buckets.is_empty()
            || formalities.is_empty()
            || greetings.is_empty()
            || signoffs.is_empty()
        {
            return;
        }
        let personal_count = world
            .emails
            .iter()
            .filter(|e| e.class == EmailClass::Personal)
            .count();
        let bucket_items: Vec<((u32, u32), f64)> = buckets
            .iter()
            .map(|(lo, hi, share)| ((*lo, *hi), *share))
            .collect();
        let lengths = exact_allocation(&bucket_items, personal_count);
        let formality_draws = exact_allocation(&formalities, personal_count);
        let mut slot_index = 0;
        let mut greeting_index = 0;
        let mut signoff_index = 0;
        for email in &mut world.emails {
            if email.class != EmailClass::Personal {
                continue;
            }
            let (lo, hi) = lengths[slot_index];
            let midpoint = lo + (hi - lo) / 2;
            email.style_slot.length_words = (midpoint.saturating_sub(5), midpoint + 5);
            email.style_slot.formality = formality_draws[slot_index].clone();
            email.style_slot.greeting_family = greetings[greeting_index % greetings.len()].clone();
            email.style_slot.signoff_family = signoffs[signoff_index % signoffs.len()].clone();
            slot_index += 1;
            greeting_index += 1;
            signoff_index += 1;
        }
    }

    /// Final calibration + stress-case completion: one targeted batch for
    /// the arithmetic gap (automated emails from fresh non-top-10
    /// addresses fix both shares) and any missing coverage cases.
    fn final_gaps_batch(&self, world: &mut World) -> Result<(), ExpandError> {
        let gaps: Vec<String> = lint::run(world)
            .into_iter()
            .filter(|f| f.severity == lint::Severity::Error)
            .map(|f| format!("{}: {}", f.check, f.message))
            .collect();
        if gaps.is_empty() {
            return Ok(());
        }
        eprintln!("  final gaps batch: {}", gaps.join(" | "));
        // Compute deficits in code and go through the standard batch
        // pipeline: per-line classes are followed reliably there, unlike
        // freeform gap prose.
        let census = Census::of(world, &[]);
        let cal = &world.meta.calibration;
        let mut lines: Vec<PlanLine> = Vec::new();
        let mut fresh: usize = world.cast.people.len() + world.cast.organizations.len() + 100;
        let mut next_fresh = || {
            fresh += 1;
            format!("extra-{fresh}@northlight.example")
        };
        if census.automated_share() > cal.automated_share.max {
            let k = ((census.automated_share() * census.total as f64
                - cal.automated_share.max * census.total as f64)
                / cal.automated_share.max)
                .ceil() as usize;
            for _ in 0..k {
                lines.push(PlanLine {
                    address: next_fresh(),
                    class: "personal".to_string(),
                    count: 1,
                });
            }
        } else if census.automated_share() < cal.automated_share.min {
            let k = ((cal.automated_share.min * census.total as f64
                - census.automated_share() * census.total as f64)
                / (1.0 - cal.automated_share.min))
                .ceil() as usize;
            for _ in 0..k {
                lines.push(PlanLine {
                    address: next_fresh(),
                    class: "notification".to_string(),
                    count: 1,
                });
            }
        }
        let once_share = census.once_share();
        if once_share > cal.senders_appearing_once.max {
            // Promote nothing by generation: convert is not possible here;
            // ask for two-email senders among any generated lines.
            for line in lines.iter_mut() {
                line.count = 2;
            }
        } else if once_share < cal.senders_appearing_once.min {
            let j = ((cal.senders_appearing_once.min * census.distinct_senders as f64
                - census.once_senders as f64)
                / (1.0 - cal.senders_appearing_once.min))
                .ceil() as usize;
            let personal_lines = lines.iter().filter(|l| l.class == "personal").count();
            for _ in personal_lines..j.max(personal_lines) {
                lines.push(PlanLine {
                    address: next_fresh(),
                    class: "personal".to_string(),
                    count: 1,
                });
            }
        }
        let mut stress_requests: Vec<&str> = Vec::new();
        for gap in &gaps {
            if gap.starts_with("coverage-case") {
                if gap.contains("same_sender_divergent_verbs") {
                    stress_requests.push(
                        "one trio: three emails from ONE new notifications@ address with classes transactional, notification, newsletter",
                    );
                }
                if gap.contains("human_ooo_autoreply") {
                    stress_requests.push(
                        "one OOO autoreply: class automated, sender is a PERSON from the cast",
                    );
                }
                if gap.contains("human_mailing_list_post") {
                    stress_requests.push(
                        "one list post: personal class, is_mailing_list true, person sender, to a list address of an organization",
                    );
                }
            }
        }
        if lines.is_empty() && stress_requests.is_empty() {
            return Ok(());
        }
        eprintln!(
            "  final gaps batch: {} deficit lines, {} stress requests",
            lines.iter().map(|l| l.count).sum::<u64>(),
            stress_requests.len()
        );
        let (mut system, mut user) = self.email_batch_prompt(world, &lines, 99);
        system.push_str(
            "\nDELIVER EXACTLY the listed counts and classes. Also deliver these stress-case emails if listed:",
        );
        for request in &stress_requests {
            user.push_str(&format!("\n- {request}"));
        }
        let Ok(mut wire) = self.complete_and_parse::<PlanBatch>("emails", &system, &user) else {
            return Ok(());
        };
        self.fix_participant_cardinality(world, &mut wire.emails);
        self.strip_horizon_violations(world, &mut wire.emails);
        let wire_emails = wire.emails.clone();
        merge_cast_additions(world, &wire.people, &wire.organizations);
        world.threads.extend(wire.threads);
        world.emails.extend(wire.emails);
        self.register_used_forms(world, &wire_emails);
        self.checkpoint(world)
    }

    fn stage_queries_coverage(&self, outline: &str, world: &mut World) -> Result<(), ExpandError> {
        let system = SCHEMA_SPEC.to_string()
            + "\nReturn {\"queries\": [...], \"coverage\": {...}}. Queries: 6-12 lookup pipelines; ambiguous aliases need tie_break; include alias lookups, a collision disambiguation, matter counts, value_at reads, sender_of, first_by_date, and — if a trap exists — one query resolving to the trap (correct pipeline behaviour is to NOT extract it). Coverage: all 7 stress cases exactly once, referencing existing ids.";
        let user = format!(
            "World: {} people, {} orgs, {} matters, {} emails, {} threads.\nAliases: {}\nMatters: {}\nValue tables: {}\n\nOutline:\n{outline}",
            world.cast.people.len(),
            world.cast.organizations.len(),
            world.matters.len(),
            world.emails.len(),
            world.threads.len(),
            world.cast.people.iter().flat_map(|p| p.aliases.iter().map(move |a| a.form.clone())).collect::<Vec<_>>().join(", "),
            self.matter_directory(world),
            world.value_tables.iter().map(|t| format!("{}/{}", t.thread, t.key)).collect::<Vec<_>>().join("; "),
        );
        let wire: QueriesAndCoverage = self.complete_and_parse("queries", &system, &user)?;
        world.queries = wire.queries;
        world.coverage = wire.coverage;
        self.checkpoint(world)
    }

    fn final_gate(&self, world: &World) -> Result<(), ExpandError> {
        let findings = lint::run(world);
        let errors: Vec<String> = findings
            .iter()
            .filter(|f| f.severity == lint::Severity::Error)
            .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ExpandError::Stage {
                stage: "final-gate",
                detail: format!("lint errors remain: {}", errors.join(" | ")),
            })
        }
    }

    /// Structural findings only — the ones a single batch or thread can be
    /// held responsible for. Coverage fills in a later stage; calibration
    /// and style distributions are end-state concerns (the style slots are
    /// deterministically resampled after the last batch); trap designations
    /// land with the plan; matter shells are linked or dropped at stage
    /// boundaries.
    fn structural_errors(&self, world: &World) -> Vec<String> {
        lint::run(world)
            .into_iter()
            .filter(|f| {
                f.severity == lint::Severity::Error
                    && !f.check.starts_with("coverage-")
                    && !f.check.starts_with("calibration-")
                    && !f.check.starts_with("style-")
                    && !f.check.starts_with("trap-")
                    && f.check != "matter-empty"
            })
            .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
            .collect()
    }

    /// The world owns the alias list: when generated content uses a surface
    /// form the cast never declared, register it as a display_variant so
    /// the manifest stays consistent with the emails that were written.
    fn register_used_forms(&self, world: &mut World, emails: &[Email]) {
        for email in emails {
            let participants = std::iter::once(&email.sender).chain(email.to.iter());
            for participant in participants {
                let form = participant.alias.clone();
                let address = participant.address.clone();
                let (id, is_person) = match (&participant.person, &participant.organization) {
                    (Some(id), None) => (id.clone(), true),
                    (None, Some(id)) => (id.clone(), false),
                    _ => continue,
                };
                let (form_known, address_known) = if is_person {
                    world
                        .cast
                        .people
                        .iter()
                        .find(|p| p.id == id)
                        .map(|p| {
                            (
                                p.aliases.iter().any(|a| a.form == form)
                                    || p.canonical.name == form,
                                p.addresses.contains(&address),
                            )
                        })
                        .unwrap_or((true, true))
                } else {
                    world
                        .cast
                        .organizations
                        .iter()
                        .find(|o| o.id == id)
                        .map(|o| {
                            (
                                o.aliases.iter().any(|a| a.form == form) || o.name == form,
                                o.addresses.contains(&address),
                            )
                        })
                        .unwrap_or((true, true))
                };
                if is_person {
                    if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == id) {
                        if !form_known {
                            person.aliases.push(Alias {
                                form,
                                kind: AliasKind::DisplayVariant,
                                emails: Vec::new(),
                            });
                        }
                        if !address_known && !person.addresses.contains(&address) {
                            person.addresses.push(address.clone());
                        }
                    }
                } else if let Some(org) = world.cast.organizations.iter_mut().find(|o| o.id == id) {
                    if !form_known {
                        org.aliases.push(Alias {
                            form,
                            kind: AliasKind::DisplayVariant,
                            emails: Vec::new(),
                        });
                    }
                    if !address_known && !org.addresses.contains(&address) {
                        org.addresses.push(address.clone());
                    }
                }
            }
        }
    }

    /// The models occasionally set both or neither of person/organization
    /// on a participant; resolve by address ownership in the cast.
    /// Resolve placeholder participant ids ("NEW-P01" style) against the
    /// merged cast by address ownership; runs after cast additions land.
    fn resolve_unknown_ids(&self, world: &mut World, new_email_count: usize) {
        let start = world.emails.len().saturating_sub(new_email_count);
        let cast_people = world.cast.people.clone();
        let cast_orgs = world.cast.organizations.clone();
        for email in world.emails[start..].iter_mut() {
            let participants: Vec<&mut Participant> = std::iter::once(&mut email.sender)
                .chain(email.to.iter_mut())
                .collect();
            for participant in participants {
                let unknown_person = participant
                    .person
                    .as_ref()
                    .is_some_and(|id| !cast_people.iter().any(|p| &p.id == id));
                let unknown_org = participant
                    .organization
                    .as_ref()
                    .is_some_and(|id| !cast_orgs.iter().any(|o| &o.id == id));
                if unknown_person || unknown_org {
                    participant.person = None;
                    participant.organization = None;
                    if let Some(owner) = cast_people
                        .iter()
                        .find(|p| p.addresses.contains(&participant.address))
                    {
                        participant.person = Some(owner.id.clone());
                    } else if let Some(owner) = cast_orgs
                        .iter()
                        .find(|o| o.addresses.contains(&participant.address))
                    {
                        participant.organization = Some(owner.id.clone());
                    }
                }
            }
        }
    }

    /// Drop event references that violate the knowledge horizon: a ref
    /// to a later-dated event is wrong ground truth — worse than none.
    fn strip_horizon_violations(&self, world: &World, emails: &mut [Email]) {
        for email in emails.iter_mut() {
            email.event_refs.retain(|event_id| {
                world
                    .timeline
                    .events
                    .iter()
                    .find(|event| &event.id == event_id)
                    .map(|event| event.date <= email.date.date_naive())
                    .unwrap_or(false)
            });
        }
    }

    fn fix_participant_cardinality(&self, world: &World, emails: &mut [Email]) {
        for email in emails.iter_mut() {
            let participants: Vec<&mut Participant> = std::iter::once(&mut email.sender)
                .chain(email.to.iter_mut())
                .collect();
            for participant in participants {
                let both = participant.person.is_some() && participant.organization.is_some();
                let neither = participant.person.is_none() && participant.organization.is_none();
                if both {
                    participant.person = None;
                } else if neither {
                    let owner_person = world
                        .cast
                        .people
                        .iter()
                        .find(|p| p.addresses.contains(&participant.address))
                        .map(|p| p.id.clone());
                    match owner_person {
                        Some(id) => participant.person = Some(id),
                        None => {
                            if let Some(org) = world
                                .cast
                                .organizations
                                .iter()
                                .find(|o| o.addresses.contains(&participant.address))
                            {
                                participant.organization = Some(org.id.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    fn cast_directory(&self, world: &World) -> String {
        world
            .cast
            .people
            .iter()
            .map(|p| {
                format!(
                    "{} {} <{}>",
                    p.id,
                    p.canonical.name,
                    p.addresses.first().cloned().unwrap_or_default()
                )
            })
            .chain(world.cast.organizations.iter().map(|o| {
                format!(
                    "{} {} <{}>",
                    o.id,
                    o.name,
                    o.addresses.first().cloned().unwrap_or_default()
                )
            }))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn matter_directory(&self, world: &World) -> String {
        world
            .matters
            .iter()
            .map(|m| format!("{} {}", m.id, m.name))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Models occasionally emit booleans or numbers for optional-string
    /// fields; coerce those to null before parsing. Semantic fallout (a
    /// required pinned subject that became null) is caught by the lint.
    pub fn sanitize(raw: &str) -> String {
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return raw.to_string();
        };
        for email in value
            .get_mut("emails")
            .and_then(|emails| emails.as_array_mut())
            .into_iter()
            .flatten()
        {
            if email.get("language").is_none() {
                if let Some(map) = email.as_object_mut() {
                    for lang in ["en", "fr"] {
                        if map.remove(lang).is_some() {
                            map.insert(
                                "language".to_string(),
                                serde_json::Value::String(lang.to_string()),
                            );
                        }
                    }
                }
            }
        }
        for email in value
            .get_mut("emails")
            .and_then(|emails| emails.as_array_mut())
            .into_iter()
            .flatten()
        {
            for participant_key in ["sender", "to"] {
                if let Some(participant) = email.get_mut(participant_key) {
                    let both = participant.get("person").is_some_and(|v| !v.is_null())
                        && participant
                            .get("organization")
                            .is_some_and(|v| !v.is_null());
                    if both {
                        if let Some(map) = participant.as_object_mut() {
                            map.remove("person");
                        }
                    }
                }
            }
        }
        // Value-table values are strings; models send numbers.
        for table in value
            .get_mut("value_tables")
            .and_then(|tables| tables.as_array_mut())
            .into_iter()
            .flatten()
        {
            if let Some(positions) = table.get_mut("positions").and_then(|p| p.as_array_mut()) {
                for point in positions {
                    let text = point.get("value").and_then(|v| match v {
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        serde_json::Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    });
                    if let Some(text) = text {
                        if let Some(map) = point.as_object_mut() {
                            map.insert("value".to_string(), serde_json::Value::String(text));
                        }
                    }
                }
            }
        }
        // Stress-case names get close-but-wrong spellings; fuzzy-match to
        // the canonical list.
        const CASES: [&str; 7] = [
            "esp_receipt_marketing_footer",
            "same_sender_divergent_verbs",
            "human_ooo_autoreply",
            "human_mailing_list_post",
            "dsn_bounce_wrapper",
            "same_name_collision",
            "french_thread",
        ];
        for case in value
            .get_mut("coverage")
            .and_then(|c| c.get_mut("stress_cases"))
            .and_then(|cases| cases.as_array_mut())
            .into_iter()
            .flatten()
        {
            if let Some(map) = case.as_object_mut() {
                if let Some(name) = map.get("case").and_then(|c| c.as_str()) {
                    let canonical = CASES
                        .iter()
                        .find(|&known| levenshtein(name, known) <= 2)
                        .copied();
                    if let Some(fixed) = canonical {
                        map.insert(
                            "case".to_string(),
                            serde_json::Value::String(fixed.to_string()),
                        );
                    }
                }
            }
        }
        // Emails missing a thread reference get the first thread in the
        // same reply (or a placeholder thread) — rewrite renumbers.
        let first_thread = value
            .get("threads")
            .and_then(|t| t.as_array())
            .and_then(|t| t.first())
            .and_then(|t| t.get("id"))
            .and_then(|id| id.as_str())
            .map(|id| id.to_string());
        if let Some(emails) = value.get_mut("emails").and_then(|c| c.as_array_mut()) {
            for email in emails.iter_mut() {
                if let Some(map) = email.as_object_mut() {
                    if !map.get("thread").is_some_and(|t| t.is_string()) {
                        let thread = first_thread.clone().unwrap_or_else(|| "TMP-T0".to_string());
                        map.insert("thread".to_string(), serde_json::Value::String(thread));
                    }
                }
            }
        }
        // Placeholder ids for id-less emails/threads; rewrite_batch_ids
        // renumbers them deterministically.
        // Queries sometimes carry commentary fields the strict shape
        // rejects; keep only the known keys.
        for query in value
            .get_mut("queries")
            .and_then(|queries| queries.as_array_mut())
            .into_iter()
            .flatten()
        {
            if let Some(map) = query.as_object_mut() {
                map.retain(|key, _| {
                    ["id", "question", "lookup", "tie_break", "answer_shape"]
                        .contains(&key.as_str())
                });
            }
        }
        for (collection, prefix) in [("emails", "TMP-E"), ("threads", "TMP-T")] {
            if let Some(items) = value.get_mut(collection).and_then(|c| c.as_array_mut()) {
                for (index, item) in items.iter_mut().enumerate() {
                    if let Some(map) = item.as_object_mut() {
                        if !map.get("id").is_some_and(|id| id.is_string()) {
                            map.insert(
                                "id".to_string(),
                                serde_json::Value::String(format!("{prefix}{index}")),
                            );
                        }
                    }
                }
            }
        }
        for query in value
            .get_mut("queries")
            .and_then(|queries| queries.as_array_mut())
            .into_iter()
            .flatten()
        {
            if let Some(map) = query.as_object_mut() {
                if map.get("tie_break").is_some_and(|t| !t.is_object()) {
                    map.insert(
                        "tie_break".to_string(),
                        serde_json::json!({"rule": "none", "entity": null}),
                    );
                }
                if map
                    .get("answer_shape")
                    .is_some_and(|shape| !shape.is_object())
                {
                    map.remove("answer_shape");
                }
            }
        }
        for key in ["subject_pinned", "collides_with", "notes", "persona"] {
            for thread in value
                .get_mut("threads")
                .and_then(|threads| threads.as_array_mut())
                .into_iter()
                .flatten()
            {
                let bad = thread
                    .get(key)
                    .is_some_and(|field| !field.is_string() && !field.is_null());
                if bad {
                    thread[key] = serde_json::Value::Null;
                }
            }
        }
        value.to_string()
    }

    fn complete_and_parse<T: DeserializeOwned>(
        &self,
        stage: &'static str,
        system: &str,
        user: &str,
    ) -> Result<T, ExpandError> {
        let mut system = system.to_string();
        let mut user = user.to_string();
        let mut last_detail = String::new();
        for _ in 0..=MAX_PARSE_RETRIES {
            let call_started = Instant::now();
            let raw = self.client.complete_json(
                &system,
                &user,
                EXPANSION_TEMPERATURE,
                EXPANSION_THINKING,
            )?;
            eprintln!(
                "  call '{stage}' returned {} bytes in {:.0}s",
                raw.len(),
                call_started.elapsed().as_secs_f64()
            );
            let raw = Self::sanitize(&raw);
            match serde_json::from_str::<T>(&raw) {
                Ok(parsed) => return Ok(parsed),
                Err(err) => {
                    last_detail = err.to_string();
                    let dump = self.debug_dir.join(format!("{stage}-failed.json"));
                    std::fs::write(&dump, &raw).ok();
                    system.push_str("\nYour previous reply was not valid JSON for the schema. Reply again, valid JSON only, no markdown fences.");
                    user = format!("{user}\n\nPrevious reply failed with: {err}");
                }
            }
        }
        Err(ExpandError::Parse {
            stage,
            detail: last_detail,
            dump: self.debug_dir.join(format!("{stage}-failed.json")),
        })
    }
}

/// Model-era cleanup applied to every cast, fresh or resumed: alias pins
/// may only reference emails that exist, and persona relationships may
/// only reference people (the models occasionally relate personas to
/// organizations).
/// Whole-world repair pass run at resume and before the final gate:
/// placeholder ids resolved by address, cardinality fixed, horizon
/// violations stripped, unused traps demoted, broken queries pruned.
fn repair_world(world: &mut World) {
    let cast_people = world.cast.people.clone();
    let cast_orgs = world.cast.organizations.clone();
    let events = world.timeline.events.clone();
    let mut emails = std::mem::take(&mut world.emails);
    for email in emails.iter_mut() {
        email.event_refs.retain(|event_id| {
            events
                .iter()
                .find(|event| &event.id == event_id)
                .map(|event| event.date <= email.date.date_naive())
                .unwrap_or(false)
        });
        let participants: Vec<&mut Participant> = std::iter::once(&mut email.sender)
            .chain(email.to.iter_mut())
            .collect();
        for participant in participants {
            let unknown_person = participant
                .person
                .as_ref()
                .is_some_and(|id| !cast_people.iter().any(|p| &p.id == id));
            let unknown_org = participant
                .organization
                .as_ref()
                .is_some_and(|id| !cast_orgs.iter().any(|o| &o.id == id));
            if unknown_person || unknown_org {
                participant.person = None;
                participant.organization = None;
                if let Some(owner) = cast_people
                    .iter()
                    .find(|p| p.addresses.contains(&participant.address))
                {
                    participant.person = Some(owner.id.clone());
                } else if let Some(owner) = cast_orgs
                    .iter()
                    .find(|o| o.addresses.contains(&participant.address))
                {
                    participant.organization = Some(owner.id.clone());
                }
            }
            if participant.person.is_some() && participant.organization.is_some() {
                participant.person = None;
            } else if participant.person.is_none() && participant.organization.is_none() {
                if let Some(owner) = cast_people
                    .iter()
                    .find(|p| p.addresses.contains(&participant.address))
                {
                    participant.person = Some(owner.id.clone());
                } else if let Some(owner) = cast_orgs
                    .iter()
                    .find(|o| o.addresses.contains(&participant.address))
                {
                    participant.organization = Some(owner.id.clone());
                }
            }
        }
    }
    world.emails = emails;
    // Same-name people are the collision design; if the model forgot the
    // group, assign it — the shared display form is their canonical name.
    let mut name_groups: HashMap<String, Vec<String>> = HashMap::new();
    for person in &world.cast.people {
        name_groups
            .entry(person.canonical.name.to_lowercase())
            .or_default()
            .push(person.id.clone());
    }
    for (name, ids) in name_groups {
        if ids.len() > 1 {
            let group = format!("auto-{}", name.replace(' ', "-"));
            for person in world.cast.people.iter_mut() {
                if ids.contains(&person.id) {
                    person.collision_group = Some(group.clone());
                }
            }
        }
    }
    // Coverage is ground truth about the corpus: derive it from the
    // world rather than trusting the model's description of it.
    world.coverage = derive_coverage(world);
    // Unused traps demote to ordinary cast members: a trap with no
    // designated emails is dead weight the lint rightly rejects.
    let email_ids: Vec<String> = world.emails.iter().map(|e| e.id.clone()).collect();
    for person in world.cast.people.iter_mut() {
        if person.trap {
            person.appears_in.retain(|id| email_ids.contains(id));
            if person.appears_in.is_empty() {
                person.trap = false;
            }
        }
    }
    // Prune queries whose lookups cannot resolve; a dropped query beats a
    // broken one, and the scorer only executes what exists.
    let max_positions: HashMap<(String, String), usize> = world
        .value_tables
        .iter()
        .map(|t| {
            (
                (t.thread.clone(), t.key.clone()),
                t.positions.last().map(|p| p.position).unwrap_or(0),
            )
        })
        .collect();
    let known_forms: Vec<String> = world
        .cast
        .people
        .iter()
        .flat_map(|p| {
            let mut forms: Vec<String> = p.aliases.iter().map(|a| a.form.clone()).collect();
            forms.push(p.canonical.name.clone());
            forms.extend(p.addresses.clone());
            forms
        })
        .chain(world.cast.organizations.iter().flat_map(|o| {
            let mut forms: Vec<String> = o.aliases.iter().map(|a| a.form.clone()).collect();
            forms.push(o.name.clone());
            forms.extend(o.addresses.clone());
            forms
        }))
        .map(|f| f.to_lowercase())
        .collect();
    for query in world.queries.iter_mut() {
        if let Some(shape) = &mut query.answer_shape {
            let projected: Vec<String> = query
                .lookup
                .steps
                .iter()
                .rev()
                .find_map(|step| match step {
                    LookupStep::Project { fields } => Some(
                        fields
                            .iter()
                            .map(|f| match f {
                                ProjectField::Name => "name".to_string(),
                                ProjectField::Organization => "organization".to_string(),
                                ProjectField::Role => "role".to_string(),
                            })
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                })
                .unwrap_or_default();
            shape.retain(|key, _| projected.contains(key));
            if shape.is_empty() {
                query.answer_shape = None;
            }
        }
    }
    world.queries.retain(|query| {
        query.lookup.steps.iter().all(|step| match step {
            LookupStep::ResolveAlias { form } => known_forms.contains(&form.to_lowercase()),
            LookupStep::ValueAt {
                thread,
                key,
                position,
            } => max_positions
                .get(&(thread.clone(), key.clone()))
                .is_some_and(|max| position <= max),
            LookupStep::SenderOf { email } => world.emails.iter().any(|e| e.id == *email),
            LookupStep::EmailsOfMatter { matter } | LookupStep::ThreadsOfMatter { matter } => {
                world.matters.iter().any(|m| m.id == *matter)
            }
            _ => true,
        })
    });
}

/// Derive the coverage grid from the world itself: each stress case
/// resolves to the emails that actually carry it, or is omitted (the
/// coverage-case lint then names the honest gap).
fn derive_coverage(world: &World) -> Coverage {
    let mut cases = Vec::new();
    if let Some(esp) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Transactional)
    {
        cases.push(StressCase::EspReceiptMarketingFooter {
            email: esp.id.clone(),
        });
    }
    let mut by_address: HashMap<&str, Vec<&Email>> = HashMap::new();
    for email in &world.emails {
        by_address
            .entry(email.sender.address.as_str())
            .or_default()
            .push(email);
    }
    for emails in by_address.values() {
        let has = |class: EmailClass| emails.iter().any(|e| e.class == class);
        if has(EmailClass::Transactional)
            && has(EmailClass::Notification)
            && has(EmailClass::Newsletter)
        {
            let pick = |class: EmailClass| {
                emails
                    .iter()
                    .find(|e| e.class == class)
                    .map(|e| e.id.clone())
                    .unwrap_or_default()
            };
            cases.push(StressCase::SameSenderDivergentVerbs {
                emails: vec![
                    pick(EmailClass::Transactional),
                    pick(EmailClass::Notification),
                    pick(EmailClass::Newsletter),
                ],
            });
            break;
        }
    }
    if let Some(ooo) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanOooAutoreply {
            email: ooo.id.clone(),
        });
    }
    if let Some(post) = world
        .emails
        .iter()
        .find(|e| e.flags.is_mailing_list && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanMailingListPost {
            email: post.id.clone(),
        });
    }
    if let Some(dsn) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.organization.is_some())
    {
        cases.push(StressCase::DsnBounceWrapper {
            email: dsn.id.clone(),
        });
    }
    let mut collision: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for person in &world.cast.people {
        if let Some(group) = &person.collision_group {
            groups
                .entry(group.clone())
                .or_default()
                .push(person.id.clone());
        }
    }
    for ids in groups.values() {
        if ids.len() >= 2 {
            collision = vec![ids[0].clone(), ids[1].clone()];
            break;
        }
    }
    if !collision.is_empty() {
        cases.push(StressCase::SameNameCollision { people: collision });
    }
    if let Some(thread) = world.threads.iter().find(|t| {
        !t.emails.is_empty()
            && t.emails.iter().all(|id| {
                world
                    .emails
                    .iter()
                    .any(|e| &e.id == id && e.language == Language::Fr)
            })
    }) {
        cases.push(StressCase::FrenchThread {
            thread: thread.id.clone(),
        });
    }
    Coverage {
        stress_cases: cases,
    }
}

/// Ids are code's job, never the model's: rewrite a batch's email and
/// thread ids deterministically and remap every internal reference
/// (thread membership, structure edges, collisions, value tables/refs).
fn rewrite_batch_ids(
    world: &World,
    staged_threads: usize,
    staged_emails: usize,
    threads: &mut [Thread],
    emails: &mut [Email],
    value_tables: &mut [ValueTable],
) {
    let mut next_email = world.emails.len() + staged_emails + 1;
    let email_map: HashMap<String, String> = emails
        .iter()
        .map(|email| {
            let old = email.id.clone();
            let new = format!("E{next_email:03}");
            next_email += 1;
            (old, new)
        })
        .collect();
    let mut next_thread = world.threads.len() + staged_threads + 1;
    let thread_map: HashMap<String, String> = threads
        .iter()
        .map(|thread| {
            let old = thread.id.clone();
            let new = format!("T{next_thread:03}");
            next_thread += 1;
            (old, new)
        })
        .collect();
    let remap_email = |id: &str| email_map.get(id).cloned().unwrap_or_else(|| id.to_string());
    let remap_thread = |id: &str| {
        thread_map
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    };
    for email in emails.iter_mut() {
        email.id = remap_email(&email.id);
        email.thread = remap_thread(&email.thread);
        for value_ref in &mut email.value_refs {
            value_ref.thread = remap_thread(&value_ref.thread);
        }
    }
    for thread in threads.iter_mut() {
        thread.id = remap_thread(&thread.id);
        for member in &mut thread.emails {
            *member = remap_email(member);
        }
        if let Some(structure) = &mut thread.structure {
            for edge in structure.iter_mut() {
                edge.email = remap_email(&edge.email);
                edge.parent = remap_email(&edge.parent);
            }
        }
        if let Some(other) = &mut thread.collides_with {
            *other = remap_thread(other);
        }
    }
    for table in value_tables.iter_mut() {
        table.thread = remap_thread(&table.thread);
    }
}

/// A participant address with no cast owner gets a person created for it:
/// the address is the identity; the local part seeds the name.
fn ensure_cast_owners(world: &mut World, emails: &[Email]) {
    let mut additions: Vec<PlanPersonWire> = Vec::new();
    for email in emails {
        for participant in std::iter::once(&email.sender).chain(email.to.iter()) {
            let owned = world
                .cast
                .people
                .iter()
                .any(|p| p.addresses.contains(&participant.address))
                || world
                    .cast
                    .organizations
                    .iter()
                    .any(|o| o.addresses.contains(&participant.address));
            if !owned {
                let name = participant
                    .address
                    .split('@')
                    .next()
                    .unwrap_or("contact")
                    .split(['.', '-', '_'])
                    .map(capitalize)
                    .collect::<Vec<_>>()
                    .join(" ");
                additions.push(PlanPersonWire {
                    name: Some(name),
                    addresses: vec![participant.address.clone()],
                    aliases: Vec::new(),
                    canonical: None,
                });
            }
        }
    }
    merge_cast_additions(world, &additions, &[]);
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Tiny edit distance for fuzzy case-name repair.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prior: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            current[j + 1] = (prior[j + 1] + 1)
                .min(current[j] + 1)
                .min(prior[j] + usize::from(ca != cb));
        }
        std::mem::swap(&mut prior, &mut current);
    }
    prior[b.len()]
}

fn normalize_cast(world: &mut World) {
    let email_ids: Vec<String> = world.emails.iter().map(|e| e.id.clone()).collect();
    let people_ids: Vec<String> = world.cast.people.iter().map(|p| p.id.clone()).collect();
    for person in &mut world.cast.people {
        for alias in &mut person.aliases {
            alias.emails.retain(|id| email_ids.contains(id));
        }
    }
    for org in &mut world.cast.organizations {
        for alias in &mut org.aliases {
            alias.emails.retain(|id| email_ids.contains(id));
        }
    }
    for persona in &mut world.personas {
        persona
            .relationships
            .retain(|r| people_ids.contains(&r.with));
    }
}

fn merge_cast_additions(world: &mut World, people: &[PlanPersonWire], orgs: &[PlanOrgWire]) {
    let taken: Vec<String> = world
        .cast
        .people
        .iter()
        .flat_map(|p| p.addresses.clone())
        .chain(
            world
                .cast
                .organizations
                .iter()
                .flat_map(|o| o.addresses.clone()),
        )
        .collect();
    let mut seen_names: Vec<String> = Vec::new();
    let people: Vec<&PlanPersonWire> = people
        .iter()
        .filter(|p| {
            let dup_address = p
                .addresses
                .iter()
                .any(|a| taken.contains(&a.to_lowercase()));
            let name = p.display_name().to_lowercase();
            let dup_name = seen_names.contains(&name);
            seen_names.push(name);
            !dup_address && !dup_name
        })
        .collect();
    let orgs: Vec<&PlanOrgWire> = orgs
        .iter()
        .filter(|o| {
            !o.addresses
                .iter()
                .any(|a| taken.contains(&a.to_lowercase()))
        })
        .collect();
    for (next_person, person) in ((world.cast.people.len() + 1)..).zip(&people) {
        let name = person.display_name();
        let mut aliases = vec![Alias {
            form: name.clone(),
            kind: AliasKind::DisplayName,
            emails: Vec::new(),
        }];
        for alias in &person.aliases {
            if alias.form != name {
                aliases.push(Alias {
                    form: alias.form.clone(),
                    kind: alias.kind,
                    emails: Vec::new(),
                });
            }
        }
        world.cast.people.push(Person {
            id: format!("P{next_person:02}"),
            canonical: Canonical {
                name,
                organization: None,
                role: None,
            },
            addresses: person.addresses.iter().map(|a| a.to_lowercase()).collect(),
            aliases,
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
        });
    }
    for (next_org, org) in ((world.cast.organizations.len() + 1)..).zip(&orgs) {
        let domain = org
            .addresses
            .first()
            .and_then(|a| a.split('@').nth(1))
            .unwrap_or("example")
            .to_string();
        world.cast.organizations.push(Organization {
            id: format!("O{next_org:02}"),
            name: org.name.clone(),
            domain,
            addresses: org.addresses.iter().map(|a| a.to_lowercase()).collect(),
            aliases: Vec::new(),
        });
    }
}

/// Deterministic plan balancer: the model proposes the qualitative plan
/// (which senders recur, who is a one-off, where the traps live); closing
/// the census gaps is arithmetic, so code nudges counts and reuses cast
/// addresses until every verdict passes.
pub fn balance_plan(world: &World, mut lines: Vec<PlanLine>) -> Vec<PlanLine> {
    let cal = &world.meta.calibration;
    let mut synthetic = 0usize;
    let domain = world
        .cast
        .organizations
        .first()
        .map(|o| o.domain.clone())
        .unwrap_or_else(|| "example".to_string());
    let mut next_address = move || {
        synthetic += 1;
        format!("extra-{synthetic}@{domain}")
    };
    let mut add_line = |lines: &mut Vec<PlanLine>, class: &str, count: u64| {
        lines.push(PlanLine {
            address: next_address(),
            class: class.to_string(),
            count,
        });
    };

    for _ in 0..400 {
        let census = Census::of(world, &lines);
        let verdicts = census::verdicts(world, &census);
        if verdicts.iter().all(|v| v.pass) {
            return lines;
        }
        let failing: Vec<String> = verdicts
            .iter()
            .filter(|v| !v.pass)
            .map(|v| v.name.clone())
            .collect();
        let before = lines.clone();

        // Constraint-ordered strategy; additions always land on NEW
        // senders so volume spreads instead of concentrating the top 10.
        if failing.iter().any(|name| name.starts_with("floor_")) {
            let class = failing
                .iter()
                .find_map(|name| name.strip_prefix("floor_"))
                .unwrap_or("personal");
            add_line(&mut lines, class, 2);
        } else if failing.contains(&"automated_share".to_string()) {
            if census.automated_share() < cal.automated_share.min {
                add_line(&mut lines, "notification", 2);
            } else {
                add_line(&mut lines, "personal", 2);
            }
        } else if failing.contains(&"senders_appearing_once".to_string())
            && census.once_share() > cal.senders_appearing_once.max
        {
            // Batch-convert one-offs into two-email senders: lowers the
            // once share, grows the corpus, never raises the top-10 sum.
            let d = census.distinct_senders;
            let o = census.once_senders;
            let needed = ((o as f64) - cal.senders_appearing_once.max * (d as f64))
                .ceil()
                .max(1.0) as usize;
            let mut converted = 0;
            for line in lines.iter_mut() {
                if converted >= needed {
                    break;
                }
                if line.count == 1 {
                    line.count = 2;
                    converted += 1;
                }
            }
            if converted == 0 {
                add_line(&mut lines, "personal", 2);
            }
        } else if failing.contains(&"top10_sender_share".to_string())
            && census.top10_share() > cal.top10_sender_share.max
        {
            // Dilute: two new mid-volume senders grow the denominator and
            // the singleton count without touching the top-10 sum.
            add_line(&mut lines, "personal", 2);
            add_line(&mut lines, "personal", 2);
        } else if failing.contains(&"singleton_thread_share".to_string()) {
            if census.singleton_share() < cal.singleton_thread_share.min {
                add_line(&mut lines, "personal", 2);
            }
        } else if failing.contains(&"senders_appearing_once".to_string()) {
            // once share too low: fresh one-off sender.
            add_line(&mut lines, "personal", 1);
        } else if failing.contains(&"top10_sender_share".to_string()) {
            // too low: concentrate.
            if let Some(index) = lines
                .iter()
                .enumerate()
                .max_by_key(|(_, l)| l.count)
                .map(|(i, _)| i)
            {
                lines[index].count += 1;
            }
        }

        if lines == before {
            return lines;
        }
    }
    lines
}

/// Models list the two sides of a subject-collision pair as separate
/// specs; each pair is one generation call returning both threads, so
/// coalesce consecutive collision specs before staging.
fn coalesce_collision_specs(specs: Vec<ThreadSpec>) -> Vec<ThreadSpec> {
    let mut merged: Vec<ThreadSpec> = Vec::new();
    let mut i = 0;
    while i < specs.len() {
        if specs[i].kind == "subject_collision" {
            let mut spec = specs[i].clone();
            if i + 1 < specs.len() && specs[i + 1].kind == "subject_collision" {
                spec.email_count += specs[i + 1].email_count;
                spec.purpose = format!("{} + {}", spec.purpose, specs[i + 1].purpose);
                i += 1;
            }
            merged.push(spec);
        } else {
            merged.push(specs[i].clone());
        }
        i += 1;
    }
    merged
}

/// Clone via serialize round-trip: the schema types are the wire types and
/// YAML round-trips them losslessly.
fn clone_world(world: &World) -> World {
    let yaml = serde_yaml_ng::to_string(world).expect("world serializes");
    serde_yaml_ng::from_str(&yaml).expect("world deserializes")
}

fn placeholder_meta(name: &str) -> Meta {
    Meta {
        scenario_id: name.to_string(),
        title: String::new(),
        seed: 20260908,
        span: Span {
            start: chrono::NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            end: chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
        },
        calibration: Calibration {
            automated_share: crate::schema::Range { min: 0.0, max: 1.0 },
            top10_sender_share: crate::schema::Range { min: 0.0, max: 1.0 },
            senders_appearing_once: crate::schema::Range { min: 0.0, max: 1.0 },
            singleton_thread_share: crate::schema::Range { min: 0.0, max: 1.0 },
            min_span_months: 0,
            french_thread_min: 0,
            per_class_floor: PerClassFloor {
                personal: 0,
                newsletter: 0,
                transactional: 0,
                notification: 0,
                calendar: 0,
                automated: 0,
            },
        },
        taxonomy: [
            "personal",
            "newsletter",
            "transactional",
            "notification",
            "calendar",
            "automated",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        flags: ["is_mailing_list", "is_otp", "spam"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    }
}

fn placeholder_style() -> Style {
    Style {
        length_histogram: [
            ("20-40".to_string(), 0.25),
            ("40-80".to_string(), 0.45),
            ("80-150".to_string(), 0.20),
            ("150-300".to_string(), 0.10),
        ]
        .into_iter()
        .collect(),
        formality: [
            ("casual".to_string(), 0.40),
            ("neutral".to_string(), 0.37),
            ("formal".to_string(), 0.23),
        ]
        .into_iter()
        .collect(),
        greeting_families: ["hi_first", "hey", "dear_full", "none", "bonjour"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        signoff_families: [
            "thanks",
            "best",
            "cheers",
            "regards",
            "none",
            "merci",
            "bien_a_vous",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        typo_rate: 0.05,
    }
}

const SCHEMA_SPEC: &str = r#"You expand a fictional email-universe outline into a strict world-file schema. All output is a single JSON object matching the requested shape — no markdown, no commentary.

Schema (snake_case keys, exactly these):
meta: {scenario_id (^[a-z0-9-]+$), title, seed (int), span: {start, end (YYYY-MM-DD)}, calibration: {automated_share/top10_sender_share/senders_appearing_once/singleton_thread_share: {min,max}, min_span_months, french_thread_min, per_class_floor: {personal,newsletter,transactional,notification,calendar,automated}}, taxonomy: [personal,newsletter,transactional,notification,calendar,automated], flags: [is_mailing_list,is_otp,spam]}
cast.people: [{id P01.., canonical: {name, organization?, role?}, addresses [lowercase, globally unique], aliases: [{form, kind: display_name|nickname|formal|initials|display_variant|shared_surname|typo, emails: []}], persona?, collision_group?, trap?, appears_in?}]
cast.organizations: [{id O01.., name, domain, addresses, aliases (same shape)}]
personas: [{id PER01.., facts [>=1 concrete fact], relationships: [{with, label}], writing_samples [2-3, each >=20 chars]}]
timeline.events: [{id EV01.., date, description, key?}]
matters: [{id M01.., name, summary, emails: [{email, primary}], threads: []}]
threads: [{id T001.., kind: singleton|chain|fork|broken|subject_collision, subject_pinned?, collides_with?, emails [ids date-ascending], structure: [{email, parent, omit_references}] present iff kind != singleton/subject_collision}] — structure holds ONLY non-root emails (the first email in emails has NO structure entry) and every parent is a non-null id of an EARLIER email in the SAME thread.
emails: [{id E001.., thread, date (unique RFC3339 UTC), class, flags: {is_mailing_list,is_otp,spam}, sender: PARTICIPANT, to: [PARTICIPANT, ...], language: en|fr, style_slot: {length_words: [lo,hi], formality: casual|neutral|formal, greeting_family, signoff_family, typo_budget, phone_sent}, event_refs [only events dated <= email date], value_refs [{thread,key,position}], mentions [existing entity ids; traps only in their designated emails], notes (eval intent for this email)}]
PARTICIPANT = {"person": "P01" or null, "organization": "O03" or null, "alias": "Exact Surface Form", "address": "who@where.example"} — alias is a PLAIN STRING, never an object; exactly one of person/organization is non-null.
value_tables: [{thread, key, positions: [{position (0-based, first=0, increasing), value}]}]
style: {length_histogram {"lo-hi": share summing 1.0}, formality {casual,neutral,formal summing 1.0}, greeting_families [hi_first,hey,dear_full,none,bonjour], signoff_families [thanks,best,cheers,regards,none,merci,bien_a_vous], typo_rate}
queries: [{id Q01.., question, lookup: {steps: [{op: resolve_alias, form} | {op: project, fields: [name|organization|role]} | {op: sender_of, email} | {op: emails_of_matter, matter} | {op: threads_of_matter, matter} | {op: value_at, thread, key, position} | {op: count} | {op: first_by_date}]}, tie_break: {rule: none|earliest_email|by_volume|explicit, entity?}, answer_shape?}]
coverage: {stress_cases: [{case: esp_receipt_marketing_footer, email} | {case: same_sender_divergent_verbs, emails: [3 same-address emails, classes transactional+notification+newsletter]} | {case: human_ooo_autoreply, email} | {case: human_mailing_list_post, email} | {case: dsn_bounce_wrapper, email} | {case: same_name_collision, people: [two sharing collision_group]} | {case: french_thread, thread}]}

Hard rules: ids unique with entity prefixes; two distinct people may share an alias form ONLY via the same collision_group; emails may reference only timeline events at or before their date; a value change at thread position p must be announced by the email at that position via value_refs; traps appear only in their designated emails and inform no matter; the inbox owner receives nearly everything."#;

/// Distributes `count` draws across items to match the target shares
/// exactly (within rounding) — largest-remainder allocation, immune to
/// RNG skew. A share sum of zero or less (e.g. an all-zero histogram
/// from the model) would turn shares into NaN; allocation then falls
/// back to equal shares so it never panics.
fn exact_allocation<T: Clone>(items: &[(T, f64)], count: usize) -> Vec<T> {
    let total: f64 = items.iter().map(|(_, share)| share).sum();
    let shares: Vec<f64> = if total > 0.0 {
        items
            .iter()
            .map(|(_, share)| (share / total).clamp(0.0, 1.0))
            .collect()
    } else {
        vec![1.0 / items.len().max(1) as f64; items.len()]
    };
    let exact: Vec<f64> = shares.iter().map(|share| share * count as f64).collect();
    let mut counts: Vec<usize> = exact.iter().map(|v| v.floor() as usize).collect();
    let mut remainder: Vec<usize> = (0..items.len()).collect();
    remainder.sort_by(|&a, &b| exact[b].fract().partial_cmp(&exact[a].fract()).unwrap());
    let mut assigned: usize = counts.iter().sum();
    let mut index = 0;
    while assigned < count && !remainder.is_empty() {
        counts[remainder[index % remainder.len()]] += 1;
        assigned += 1;
        index += 1;
    }
    let mut out = Vec::with_capacity(count);
    for ((item, _), n) in items.iter().zip(counts) {
        for _ in 0..n {
            out.push(item.clone());
        }
    }
    out.truncate(count);
    out
}

/// Public shim for the v2 skeleton synthesizer.
pub fn derive_coverage_pub(world: &World) -> Coverage {
    derive_coverage(world)
}

/// Public shim for the v2 style allocator.
pub fn exact_allocation_pub<T: Clone>(items: &[(T, f64)], count: usize) -> Vec<T> {
    exact_allocation(items, count)
}
