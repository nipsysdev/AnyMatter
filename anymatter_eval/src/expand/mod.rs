use crate::glm::{GlmClient, GlmError};
use crate::lint;
use crate::schema::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub mod skeleton;

const FILL_TEMPERATURE: f64 = 0.6;
const MAX_FILL_RETRIES: u32 = 3;
/// One fill response generates roughly 40 tokens/s under load, and the
/// longer the response the more likely z.ai silently drops its tail
/// (measured: 86/90 keys at 3.8k completion tokens, 17/224 at ~9k). Fifty
/// slots per call keeps every response under ~90s and the drop rate near
/// zero; the repair round covers what still slips.
const FILL_CHUNK: usize = 50;

#[derive(Debug, thiserror::Error)]
pub enum ExpandError {
    #[error("model call failed: {0}")]
    Model(#[from] GlmError),
    #[error("stage '{stage}': {detail}")]
    Stage { stage: &'static str, detail: String },
    #[error("write failed: {0}")]
    Write(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------
// Naming-call output: the roster. Naming only — no ids, no counts, no
// dates.

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Roster {
    pub scenario_title: String,
    pub studio_name: String,
    pub inbox_owner: String,
    pub people: Vec<PersonHint>,
    pub organizations: Vec<OrgHint>,
    pub matters: Vec<MatterHint>,
    pub events: Vec<EventHint>,
    /// Closed set: chain, fork, broken, collision, french, ooo, list_post,
    /// dsn, trio, esp_receipt, revive.
    #[serde(default)]
    pub stress: Vec<String>,
    pub target_emails: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PersonHint {
    pub name: String,
    /// studio | client | vendor | oneoff
    pub kind: String,
    /// Organization NAME this person belongs to, if any.
    #[serde(default)]
    pub at_org: Option<String>,
    /// en | fr
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub trap: bool,
    /// Name of the distinct person sharing this display name.
    #[serde(default)]
    pub collision_with: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OrgHint {
    pub name: String,
    pub domain: String,
    /// bank | saas | newsletter | list | school | client | vendor
    pub kind: String,
    #[serde(default = "default_language")]
    pub language: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MatterHint {
    pub name: String,
    /// Client organization NAME.
    pub client: String,
    /// Person NAMES involved from the studio side.
    #[serde(default)]
    pub people: Vec<String>,
    /// Closed set: french, revive, collision.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EventHint {
    pub description: String,
    /// "YYYY-MM"; code assigns the exact day.
    pub month: String,
    /// Value key this event changes, if any (e.g. "deadline").
    #[serde(default)]
    pub changes: Option<String>,
}

fn default_language() -> String {
    "en".to_string()
}

// ---------------------------------------------------------------------------
// Fill-call output: prose strings. Keys are code-minted slot ids;
// values are strings. Nothing else. Requests arrive in bounded chunks.

/// Fill-value limits enforced identically by the repair predicate
/// (deficiency) and the final gate (validate_fill). The skeleton's
/// placeholder padding for samples is deliberately a bit longer
/// (padded_min), so a padded token can never squeak under the bar.
const SAMPLE_MIN_CHARS: usize = 120;
const SUBJECT_MAX_CHARS: usize = 60;

#[derive(Debug, Deserialize, Serialize)]
struct FillWire {
    values: HashMap<String, String>,
}

// ---------------------------------------------------------------------------
// Skeleton synthesis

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

        eprintln!("[2/4] skeleton synthesis (deterministic)");
        let mut skeleton =
            skeleton::synthesize(&roster, &self.name).map_err(|detail| ExpandError::Stage {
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
        eprintln!(
            "[3/4] done in {:.0}s ({filled} strings)",
            started.elapsed().as_secs_f64()
        );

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

    fn stage_roster(&self, outline: &str) -> Result<Roster, ExpandError> {
        let system = r#"You turn a fictional email-universe outline into a NAMING roster. You name entities; you never invent structure. Return JSON only:

{"scenario_title": str, "studio_name": str, "inbox_owner": str (person name), "people": [{"name": str, "kind": "studio"|"client"|"vendor"|"oneoff", "at_org": str|null (organization NAME), "language": "en"|"fr", "trap": bool, "collision_with": str|null (name of the person sharing this exact display name)}], "organizations": [{"name": str, "domain": str (like example.ca), "kind": "bank"|"saas"|"newsletter"|"list"|"school"|"client"|"vendor", "language": "en"|"fr"}], "matters": [{"name": str, "client": str (org name), "people": [studio person names], "tags": subset of ["french","revive","collision"]}], "events": [{"description": str, "month": "YYYY-MM", "changes": str|null (value key like "deadline")}], "stress": subset of ["chain","fork","broken","collision","french","ooo","list_post","dsn","trio","esp_receipt","revive"], "target_emails": int}

Rules: 12-30 people, 5-12 organizations, 3-6 matters, 4-10 events. Every person has a DISTINCT name; every organization gets a DISTINCT domain and a distinct name (the studio and its clients never share a domain). Trap people get trap: true (they appear in others' mail, never as correspondents in matters). A collision pair is two people entries with the same name and mutual collision_with. target_emails: 90-140. Use the outline's stated numbers where given."#;
        let user = format!("Outline:\n{outline}");
        let mut last = String::new();
        for _ in 0..3 {
            let raw = self
                .client
                .complete_json(system, &user, 0.3, false)
                .map_err(ExpandError::Model)?;
            match serde_json::from_str::<Roster>(&raw) {
                Ok(roster) => {
                    let errors = validate_roster(&roster);
                    if errors.is_empty() {
                        return Ok(roster);
                    }
                    last = errors.join("; ");
                    std::fs::write(self.out_dir.join("roster-failed.json"), &raw).ok();
                }
                Err(err) => {
                    last = err.to_string();
                    std::fs::write(self.out_dir.join("roster-failed.json"), &raw).ok();
                }
            }
        }
        Err(ExpandError::Stage {
            stage: "roster",
            detail: format!("never valid after retries: {last}"),
        })
    }

    fn stage_fill(&self, skeleton: &mut Skeleton) -> Result<usize, ExpandError> {
        let slots: Vec<(String, String, String)> = skeleton.slots.clone();
        if slots.is_empty() {
            return Ok(0);
        }
        let system = r#"You fill prose slots for a fictional email universe. You receive a JSON array of {"key", "kind", "context"} slots; return {"values": {key: string}} — every key filled, strings only. Kinds and their contracts:
- person_name / org_name: a natural name (distinct people get distinct names).
- nickname / typo / formal: a name VARIANT of the person named in the context, following the context's derivation rule exactly (never the plain name itself).
- address: an email local part derived from that person's name (lowercase letters, dots and digits only, no spaces, under 32 chars, unique per person).
- title: a short scenario title.
- subject: an email subject line, under 60 chars, no "RE:" prefix.
- fact: one concrete sentence about the person (no trait adjectives).
- sample: 2-3 sentences in the person's voice, at least 120 characters.
- summary: 1-2 sentences describing the matter.
- note: one sentence describing the email's purpose and eval intent.
- question: one question sentence following the pattern the context demands (French when it says so).
Write like a human; French slots get French prose."#;
        let chunk_total = slots.len().div_ceil(FILL_CHUNK);
        let mut values = HashMap::new();
        // Repair rounds carry what went wrong in the slot's context:
        // banned local parts and per-slot deficiencies.
        let mut banned: HashMap<String, String> = HashMap::new();
        let mut deficient: HashMap<String, String> = HashMap::new();
        let payload_of = |remaining: &[(String, String, String)],
                          banned: &HashMap<String, String>,
                          deficient: &HashMap<String, String>| {
            let augmented: Vec<(String, String, String)> = remaining
                .iter()
                .map(|(key, kind, context)| {
                    let notes = [banned.get(key), deficient.get(key)];
                    let suffix: Vec<&str> = notes
                        .iter()
                        .filter_map(|note| note.map(|n| if n.is_empty() { "" } else { n.as_str() }))
                        .filter(|n| !n.is_empty())
                        .collect();
                    if suffix.is_empty() {
                        (key.clone(), kind.clone(), context.clone())
                    } else {
                        (
                            key.clone(),
                            kind.clone(),
                            format!("{context}; {}", suffix.join("; ")),
                        )
                    }
                })
                .collect();
            serde_json::to_string(&augmented).unwrap_or_default()
        };
        let started = Instant::now();
        for (chunk_index, chunk) in slots.chunks(FILL_CHUNK).enumerate() {
            // Each round re-requests only the slots still missing or
            // invalid: long responses drop their trailing keys, and
            // replaying the identical payload fails identically.
            let mut remaining: Vec<(String, String, String)> = chunk.to_vec();
            let mut last = String::new();
            for _ in 0..=MAX_FILL_RETRIES {
                let raw = self
                    .client
                    .complete_json(
                        system,
                        &payload_of(&remaining, &banned, &deficient),
                        FILL_TEMPERATURE,
                        false,
                    )
                    .map_err(ExpandError::Model)?;
                match serde_json::from_str::<FillWire>(&raw) {
                    Ok(wire) => {
                        values.extend(wire.values);
                        enforce_unique_local_parts(&slots, chunk, &mut values, &mut banned);
                        remaining.retain(|(key, _, _)| match values.get(key) {
                            Some(value) if value_valid(key, value) => {
                                deficient.remove(key);
                                false
                            }
                            Some(value) => {
                                deficient.insert(key.clone(), deficiency(key, value));
                                true
                            }
                            None => true,
                        });
                        if remaining.is_empty() {
                            break;
                        }
                        last = format!(
                            "{} slots still missing or invalid, e.g. {}",
                            remaining.len(),
                            remaining[0].0
                        );
                    }
                    Err(err) => last = err.to_string(),
                }
            }
            if !remaining.is_empty() {
                return Err(ExpandError::Stage {
                    stage: "fill",
                    detail: format!(
                        "chunk {}/{} failed after repairs: {last}",
                        chunk_index + 1,
                        chunk_total
                    ),
                });
            }
            eprintln!(
                "[3/4] chunk {}/{} filled ({} slots, {:.0}s elapsed)",
                chunk_index + 1,
                chunk_total,
                chunk.len(),
                started.elapsed().as_secs_f64()
            );
        }
        // Final sweep: a rare live class leaves scattered slots absent
        // after every chunk reported success; a tiny full-set pass
        // recovers them instead of wasting the whole run's spend.
        let mut sweep: Vec<(String, String, String)> = slots
            .iter()
            .filter(|(key, _, _)| !values.get(key).is_some_and(|value| value_valid(key, value)))
            .cloned()
            .collect();
        let mut last = String::new();
        for _ in 0..=MAX_FILL_RETRIES {
            if sweep.is_empty() {
                break;
            }
            let raw = self
                .client
                .complete_json(
                    system,
                    &payload_of(&sweep, &banned, &deficient),
                    FILL_TEMPERATURE,
                    false,
                )
                .map_err(ExpandError::Model)?;
            match serde_json::from_str::<FillWire>(&raw) {
                Ok(wire) => {
                    values.extend(wire.values);
                    enforce_unique_local_parts(&slots, &sweep, &mut values, &mut banned);
                    sweep.retain(|(key, _, _)| {
                        !values.get(key).is_some_and(|value| value_valid(key, value))
                    });
                }
                Err(err) => last = err.to_string(),
            }
        }
        if !sweep.is_empty() {
            return Err(ExpandError::Stage {
                stage: "fill",
                detail: format!(
                    "slots never filled after final sweep ({first}: {last})",
                    first = sweep[0].0
                ),
            });
        }
        let errors = validate_fill(&slots, &values);
        if !errors.is_empty() {
            return Err(ExpandError::Stage {
                stage: "fill",
                detail: format!("fill validation: {}", errors.join("; ")),
            });
        }
        let count = values.len();
        splice(skeleton, &values).map_err(|detail| ExpandError::Stage {
            stage: "splice",
            detail,
        })?;
        Ok(count)
    }
}

/// Roster sanity: the naming call owns uniqueness, so duplicate names
/// fail HERE with a clean retry — anchored fills cannot repair them
/// (the context demands the exact name while the census demands a
/// distinct one). A duplicate name is legal only as a mutual collision
/// pair; everything else (people, org names, domains) must be distinct.
pub fn validate_roster(roster: &Roster) -> Vec<String> {
    let mut errors = Vec::new();
    let mut name_owners: HashMap<&str, Vec<&PersonHint>> = HashMap::new();
    for person in &roster.people {
        name_owners
            .entry(person.name.as_str())
            .or_default()
            .push(person);
    }
    for (name, owners) in &name_owners {
        // The skeleton treats a name as a collision pair when exactly
        // two owners exist and either side declares the twin; only then
        // is the duplicate legal.
        if owners.len() == 2
            && owners
                .iter()
                .any(|owner| owner.collision_with.as_deref() == Some(name))
        {
            continue;
        }
        if owners.len() > 1 {
            errors.push(format!(
                "name {name:?} appears {} times; duplicates are only legal as a collision pair",
                owners.len()
            ));
        }
    }
    let mut org_names: HashSet<&str> = HashSet::new();
    let mut domains: HashSet<&str> = HashSet::new();
    for org in &roster.organizations {
        if !org_names.insert(org.name.as_str()) {
            errors.push(format!("duplicate organization name {:?}", org.name));
        }
        if !domains.insert(org.domain.as_str()) {
            errors.push(format!("duplicate domain {:?}", org.domain));
        }
    }
    if !roster.people.iter().any(|p| p.name == roster.inbox_owner) {
        errors.push(format!(
            "inbox owner {:?} is not among the people",
            roster.inbox_owner
        ));
    }
    if roster.target_emails < 40 || roster.target_emails > 500 {
        errors.push(format!(
            "target_emails {} outside 40-500",
            roster.target_emails
        ));
    }
    for event in &roster.events {
        if !skeleton::event_month_in_window(&event.month) {
            errors.push(format!(
                "event month {:?} outside 2000-01..=2100-12",
                event.month
            ));
        }
    }
    // Stress cases need cast features the skeleton cannot invent: a
    // name-collision pair and a mailing-list org come from the roster
    // or the case silently vanishes.
    if roster.stress.iter().any(|s| s == "collision")
        && !roster.people.iter().any(|p| p.collision_with.is_some())
    {
        errors.push("stress 'collision' needs a collision_with pair in people".to_string());
    }
    if roster.stress.iter().any(|s| s == "list_post")
        && !roster.organizations.iter().any(|o| o.kind == "list")
    {
        errors.push("stress 'list_post' needs a list-kind organization".to_string());
    }
    errors
}

/// A slot value is acceptable only if present and kind-valid; address
/// uniqueness is checked across the merged value set at the end.
fn value_valid(key: &str, value: &str) -> bool {
    deficiency(key, value).is_empty()
}

/// What a repair round tells the model about a rejected value; empty
/// when the value is acceptable.
fn deficiency(key: &str, value: &str) -> String {
    // A value carrying a "{{k:...}}" token would be re-replaced when a
    // later slot splices, so the repair round must rewrite it as plain
    // text before anything reaches splice.
    if value.contains("{{k:") {
        return "previous answer contained a fill token; write plain text without {{k:...}} markers"
            .to_string();
    }
    let kind = key.split('-').next().unwrap_or_default();
    match kind {
        "sample" if value.chars().count() < SAMPLE_MIN_CHARS => {
            format!("previous answer was {}/120 characters, write 2-3 full sentences (at least 120 characters)", value.chars().count())
        }
        "subject" if value.chars().count() > SUBJECT_MAX_CHARS => {
            format!(
                "previous answer was {} characters, keep it under 60",
                value.chars().count()
            )
        }
        "address" if !valid_local_part(value) => {
            format!("previous answer {value:?} was not a valid local part (lowercase letters, dots, digits, under 32 chars, no consecutive dots)")
        }
        _ if value.trim().is_empty() => "previous answer was empty".to_string(),
        _ => String::new(),
    }
}

fn valid_local_part(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 32
        && !value.contains("..")
        && !value.starts_with('.')
        && !value.ends_with('.')
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.')
}

/// Drops later slots whose value duplicates an earlier same-kind slot,
/// recording a banned note so the repair round can avoid it — the model
/// happily reuses local parts and even whole names across entities. The
/// seen-set spans ALL slots (a later chunk can steal an earlier chunk's
/// name), but only current-chunk keys are dropped: past chunks are done
/// and cannot be re-requested.
fn enforce_unique_local_parts(
    all_slots: &[(String, String, String)],
    chunk: &[(String, String, String)],
    values: &mut HashMap<String, String>,
    banned: &mut HashMap<String, String>,
) {
    let unique_kinds = ["address", "person_name", "org_name"];
    let chunk_keys: HashSet<&str> = chunk.iter().map(|(key, _, _)| key.as_str()).collect();
    let mut seen: HashSet<(&str, String)> = HashSet::new();
    for (key, kind, _) in all_slots {
        if !unique_kinds.contains(&kind.as_str()) {
            continue;
        }
        let Some(value) = values.get(key).cloned() else {
            continue;
        };
        if seen.insert((kind.as_str(), value.clone())) {
            continue;
        }
        if !chunk_keys.contains(key.as_str()) {
            continue;
        }
        let note = match kind.as_str() {
            "person_name" => {
                format!("another person is already named {value}; choose a different name")
            }
            "org_name" => {
                format!("another organization is already named {value}; choose a different name")
            }
            _ => format!("must not be {value}"),
        };
        banned.insert(key.clone(), note);
        values.remove(key);
    }
}

pub fn validate_fill(
    slots: &[(String, String, String)],
    values: &HashMap<String, String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let mut seen_addresses: HashMap<&str, &str> = HashMap::new();
    let mut seen_names: HashMap<&str, &str> = HashMap::new();
    for (key, kind, _) in slots {
        let Some(value) = values.get(key) else {
            errors.push(format!("missing value for {key}"));
            continue;
        };
        // Splice is a blind token replacement over the whole document:
        // a value carrying its own "{{k:...}}" token would be clobbered
        // by a later slot's replacement, so it never reaches splice.
        if value.contains("{{k:") {
            errors.push(format!("{key}: value contains a fill token: {value}"));
            continue;
        }
        match kind.as_str() {
            "sample" if value.chars().count() < SAMPLE_MIN_CHARS => {
                errors.push(format!("{key}: sample under 120 chars"))
            }
            "subject" if value.chars().count() > SUBJECT_MAX_CHARS => {
                errors.push(format!("{key}: subject over 60 chars"))
            }
            "address" => {
                if !valid_local_part(value) {
                    errors.push(format!("{key}: invalid local part: {value}"));
                }
                if let Some(first) = seen_addresses.insert(value.as_str(), key) {
                    errors.push(format!("{key}: local part already used by {first}"));
                }
            }
            "person_name" | "org_name" => {
                if let Some(first) = seen_names.insert(value.as_str(), key) {
                    errors.push(format!("{key}: name {value:?} already given to {first}"));
                }
            }
            _ if value.trim().is_empty() => errors.push(format!("{key}: empty")),
            _ => {}
        }
    }
    errors
}

/// Placeholders are unique tokens embedded at synthesis time; filling is
/// token replacement over the rendered YAML, so every field type is
/// handled uniformly and collision partners sharing a token share a value.
/// Apostrophes double (single-quoted YAML scalar escaping) so prose can
/// never break the reparse; a broken reparse fails loudly rather than
/// shipping a tokenized world.
fn splice(skeleton: &mut Skeleton, values: &HashMap<String, String>) -> Result<(), String> {
    let mut yaml = serde_yaml_ng::to_string(&skeleton.world)
        .map_err(|err| format!("skeleton serialize failed: {err}"))?;
    for (key, kind, _) in &skeleton.slots {
        let token = format!("{{{{k:{key}}}}}");
        let value = values
            .get(key)
            .cloned()
            .unwrap_or_default()
            .replace(['\n', '\r'], " ")
            .replace('"', "'")
            .replace('\'', "''");
        // Padded kinds carry skeleton-era dashes past the token; the
        // needle includes them so the padding leaves with the token.
        let min = skeleton::padded_min(kind);
        let needle = if min > 0 {
            format!(
                "{token}{}",
                "-".repeat(min.saturating_sub(token.chars().count()))
            )
        } else {
            token.clone()
        };
        yaml = yaml.replace(&needle, &value);
        if min > 0 {
            yaml = yaml.replace(&token, &value);
        }
    }
    match serde_yaml_ng::from_str::<World>(&yaml) {
        Ok(world) => {
            skeleton.world = world;
            Ok(())
        }
        Err(err) => Err(format!("filled world no longer parses: {err}")),
    }
}
