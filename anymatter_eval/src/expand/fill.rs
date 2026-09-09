use super::skeleton;
use super::{ExpandError, Expander, Skeleton};
use crate::schema::World;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const FILL_TEMPERATURE: f64 = 0.6;
const MAX_FILL_RETRIES: u32 = 3;
/// One fill response generates roughly 40 tokens/s under load, and the
/// longer the response the more likely z.ai silently drops its tail
/// (measured: 86/90 keys at 3.8k completion tokens, 17/224 at ~9k). Fifty
/// slots per call keeps every response under ~90s and the drop rate near
/// zero; the repair round covers what still slips.
const FILL_CHUNK: usize = 50;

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

impl<'a> Expander<'a> {
    pub(super) fn stage_fill(&self, skeleton: &mut Skeleton) -> Result<usize, ExpandError> {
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

/// A slot value is acceptable only if present and kind-valid; address
/// uniqueness is checked across the merged value set at the end.
fn value_valid(key: &str, value: &str) -> bool {
    deficiency(key, value).is_empty()
}

/// The single kind-matching predicate behind both the repair round and
/// the final gate, so the two can never drift on what a bad value is.
/// Defect order is observable: a token beats everything (it must be
/// rewritten before splice could clobber it), kind-specific bars come
/// next, emptiness last.
enum FillDefect {
    Token,
    SampleShort(usize),
    SubjectLong(usize),
    BadLocalPart,
    Empty,
}

fn value_defect(kind: &str, value: &str) -> Option<FillDefect> {
    if value.contains("{{k:") {
        return Some(FillDefect::Token);
    }
    let chars = value.chars().count();
    match kind {
        "sample" if chars < SAMPLE_MIN_CHARS => Some(FillDefect::SampleShort(chars)),
        "subject" if chars > SUBJECT_MAX_CHARS => Some(FillDefect::SubjectLong(chars)),
        "address" if !valid_local_part(value) => Some(FillDefect::BadLocalPart),
        _ if value.trim().is_empty() => Some(FillDefect::Empty),
        _ => None,
    }
}

/// What a repair round tells the model about a rejected value; empty
/// when the value is acceptable.
fn deficiency(key: &str, value: &str) -> String {
    let kind = key.split('-').next().unwrap_or_default();
    match value_defect(kind, value) {
        Some(FillDefect::Token) => {
            "previous answer contained a fill token; write plain text without {{k:...}} markers"
                .to_string()
        }
        Some(FillDefect::SampleShort(chars)) => format!(
            "previous answer was {chars}/120 characters, write 2-3 full sentences (at least 120 characters)"
        ),
        Some(FillDefect::SubjectLong(chars)) => {
            format!("previous answer was {chars} characters, keep it under 60")
        }
        Some(FillDefect::BadLocalPart) => format!(
            "previous answer {value:?} was not a valid local part (lowercase letters, dots, digits, under 32 chars, no consecutive dots)"
        ),
        Some(FillDefect::Empty) => "previous answer was empty".to_string(),
        None => String::new(),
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
        // Per-value gate messages mirror the same predicate the repair
        // round used; a token-bearing value skips the set-level checks
        // below because it never reaches splice.
        match value_defect(kind, value) {
            Some(FillDefect::Token) => {
                errors.push(format!("{key}: value contains a fill token: {value}"));
                continue;
            }
            Some(FillDefect::SampleShort(_)) => {
                errors.push(format!("{key}: sample under 120 chars"))
            }
            Some(FillDefect::SubjectLong(_)) => {
                errors.push(format!("{key}: subject over 60 chars"))
            }
            Some(FillDefect::BadLocalPart) => {
                errors.push(format!("{key}: invalid local part: {value}"))
            }
            Some(FillDefect::Empty) => errors.push(format!("{key}: empty")),
            None => {}
        }
        match kind.as_str() {
            "address" => {
                if let Some(first) = seen_addresses.insert(value.as_str(), key) {
                    errors.push(format!("{key}: local part already used by {first}"));
                }
            }
            "person_name" | "org_name" => {
                if let Some(first) = seen_names.insert(value.as_str(), key) {
                    errors.push(format!("{key}: name {value:?} already given to {first}"));
                }
            }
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
