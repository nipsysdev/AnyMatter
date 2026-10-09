//! Lawful append-only world regen: re-run `Expander::run_from_roster`
//! over the current skeleton while INJECTING every fill value the
//! committed world already carries, so the prose layer does not
//! re-roll — a full refill re-resolves personas, typos, and pins
//! together, so a fresh lottery draw would churn the whole corpus.
//! Only slots the committed world has never seen reach the model.
//!
//! Usage (from repo root, with the GLM API key in the environment):
//!
//! ```text
//! cargo run --manifest-path anymatter_eval/Cargo.toml --example refill_world -- \
//!     --scenario scenarios/northlight-machine \
//!     --old-skeleton <last-freeze skeleton yaml>
//! ```
//!
//! `--old-skeleton` is the byte-pinned skeleton fixture of the LAST
//! freeze (the pre-change snapshot, not the current fixture): paired
//! leaf-by-leaf with the committed filled world, it yields each old
//! slot's exact value. The run overwrites `<scenario>/world.yaml`
//! only after the final lint gate passes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::{Expander, Roster};
use anymatter_eval::glm::{GlmClient, GlmError, ZaiClient};

type BoxErr = Box<dyn std::error::Error>;
/// Extracted (slot key → value) plus the leaves whose offered value
/// conflicted with an earlier extraction.
type Extracted = (HashMap<String, String>, Vec<(String, String, String)>);

fn main() -> Result<(), BoxErr> {
    let mut scenario = PathBuf::from("scenarios/northlight-machine");
    let mut old_skeleton = PathBuf::new();
    let mut old_world = None;
    let mut dry_run = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scenario" => scenario = PathBuf::from(args.next().ok_or("--scenario needs a path")?),
            "--old-skeleton" => {
                old_skeleton = PathBuf::from(args.next().ok_or("--old-skeleton needs a path")?)
            }
            "--old-world" => {
                old_world = Some(PathBuf::from(
                    args.next().ok_or("--old-world needs a path")?,
                ))
            }
            "--dry-run" => dry_run = true,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    if old_skeleton.as_os_str().is_empty() {
        return Err("--old-skeleton is required (the last freeze's skeleton fixture)".into());
    }

    let roster: Roster =
        serde_json::from_str(&std::fs::read_to_string(scenario.join("roster.json"))?)
            .map_err(|err| format!("roster parses: {err}"))?;
    let name = scenario
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("scenario dir names the scenario")?
        .to_string();

    let old_skel_text = std::fs::read_to_string(&old_skeleton)
        .map_err(|err| format!("read {}: {err}", old_skeleton.display()))?;
    let filled_source = old_world.unwrap_or_else(|| scenario.join("world.yaml"));
    let old_world_text = std::fs::read_to_string(&filled_source)
        .map_err(|err| format!("read {}: {err}", filled_source.display()))?;
    let (values, conflicts) = extract_values(&old_skel_text, &old_world_text)?;
    for (key, first, later) in &conflicts {
        println!("conflict {key}: kept {first:?}, leaf offered {later:?}");
    }

    let skeleton = synthesize(&roster, &name).map_err(|detail| format!("skeleton: {detail}"))?;
    let known: usize = skeleton
        .slots
        .iter()
        .filter(|(key, _, _)| values.contains_key(key))
        .count();
    let fresh = skeleton.slots.len() - known;
    println!(
        "slots: {} total, {} injected from the committed world, {} to fill",
        skeleton.slots.len(),
        known,
        fresh
    );
    println!("fresh keys:");
    for (key, kind, _) in &skeleton.slots {
        if !values.contains_key(key) {
            println!("  {key} ({kind})");
        }
    }
    if dry_run {
        println!("dry run — world untouched");
        return Ok(());
    }

    let real = ZaiClient::from_env().map_err(|err| format!("GLM client from env: {err}"))?;
    let hybrid = InjectingClient {
        real,
        values,
        api_calls: Mutex::new(0usize),
    };
    let expander = Expander::new(&hybrid, &name, &scenario);
    expander
        .run_from_roster(&roster)
        .map_err(|err| format!("expand: {err}"))?;
    println!("api calls made: {}", hybrid.api_calls.lock().unwrap());
    Ok(())
}

/// Answers fill slots the committed world already carries verbatim;
/// forwards only unseen slots to the real model.
struct InjectingClient {
    real: ZaiClient,
    values: HashMap<String, String>,
    api_calls: Mutex<usize>,
}

impl GlmClient for InjectingClient {
    fn complete_json(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        thinking: bool,
    ) -> Result<String, GlmError> {
        let payload: Vec<(String, String, String)> = match serde_json::from_str(user) {
            Ok(payload) => payload,
            Err(_) => {
                *self.api_calls.lock().unwrap() += 1;
                return self.real.complete_json(system, user, temperature, thinking);
            }
        };
        let (known, fresh): (Vec<_>, Vec<_>) = payload
            .into_iter()
            .partition(|(key, _, _)| self.values.contains_key(key));
        let mut merged: HashMap<String, String> = known
            .iter()
            .map(|(key, _, _)| (key.clone(), self.values[key].clone()))
            .collect();
        if !fresh.is_empty() {
            *self.api_calls.lock().unwrap() += 1;
            let forward = serde_json::to_string(&fresh).unwrap_or_default();
            let raw = self
                .real
                .complete_json(system, &forward, temperature, thinking)?;
            if let Ok(wire) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(map) = wire.get("values").and_then(|v| v.as_object()) {
                    for (key, value) in map {
                        if let Some(text) = value.as_str() {
                            merged.insert(key.clone(), text.to_string());
                        }
                    }
                }
            }
        }
        serde_json::to_string(&serde_json::json!({ "values": merged }))
            .map_err(|err| GlmError::Transport(err.to_string()))
    }
}

/// Pair the last-freeze skeleton (tokens) with the committed filled
/// world leaf-by-leaf and record each token's exact value: affixes
/// around the token (an address domain, sample padding) are stripped
/// from the filled leaf only when they still sit at its edges, which
/// is precisely how splice left them.
fn extract_values(skeleton_yaml: &str, filled_yaml: &str) -> Result<Extracted, BoxErr> {
    let skeleton: serde_yaml_ng::Value = serde_yaml_ng::from_str(skeleton_yaml)?;
    let filled: serde_yaml_ng::Value = serde_yaml_ng::from_str(filled_yaml)?;
    let mut values = HashMap::new();
    let mut conflicts = Vec::new();
    walk(&skeleton, &filled, &mut values, &mut conflicts)?;
    Ok((values, conflicts))
}

fn walk(
    skeleton: &serde_yaml_ng::Value,
    filled: &serde_yaml_ng::Value,
    values: &mut HashMap<String, String>,
    conflicts: &mut Vec<(String, String, String)>,
) -> Result<(), BoxErr> {
    use serde_yaml_ng::Value;
    match (skeleton, filled) {
        (Value::Mapping(a), Value::Mapping(b)) => {
            if a.len() != b.len() {
                return Err(format!("mapping drift: {} vs {}", a.len(), b.len()).into());
            }
            for (key, skel_leaf) in a {
                let filled_leaf = b
                    .get(key)
                    .ok_or_else(|| format!("key {key:?} missing in filled world"))?;
                walk(skel_leaf, filled_leaf, values, conflicts)?;
            }
        }
        (Value::Sequence(a), Value::Sequence(b)) => {
            if a.len() != b.len() {
                return Err(format!("sequence drift: {} vs {}", a.len(), b.len()).into());
            }
            for (skel_leaf, filled_leaf) in a.iter().zip(b) {
                walk(skel_leaf, filled_leaf, values, conflicts)?;
            }
        }
        (Value::String(skel_leaf), Value::String(filled_leaf)) => {
            if !skel_leaf.contains("{{k:") {
                if skel_leaf != filled_leaf {
                    // Structural drift (dates, zones, style slots) —
                    // the new skeleton owns these fields; only slot
                    // values come from the filled world.
                    return Ok(());
                }
                return Ok(());
            }
            // One leaf may interleave several tokens with literal
            // text (a query names a person AND an org). The literal
            // segments between tokens locate each value inside the
            // filled leaf, left to right.
            let tokens: Vec<(usize, usize)> = skel_leaf
                .match_indices("{{k:")
                .map(|(start, _)| {
                    let end = skel_leaf[start..]
                        .find("}}")
                        .map(|offset| start + offset + 2)
                        .expect("token closes");
                    (start, end)
                })
                .collect();
            let mut cursor = 0usize;
            let leading = &skel_leaf[..tokens[0].0];
            if !leading.is_empty() {
                if !filled_leaf.starts_with(leading) {
                    return Err(format!(
                        "filled leaf {filled_leaf:?} lost the leading literal {leading:?} of {skel_leaf:?}"
                    )
                    .into());
                }
                cursor = leading.len();
            }
            for (index, (start, end)) in tokens.iter().enumerate() {
                let literal_until_next =
                    &skel_leaf[*end..tokens.get(index + 1).map_or(skel_leaf.len(), |next| next.0)];
                let value_end = if literal_until_next.is_empty()
                    || literal_until_next.chars().all(|c| c == '-')
                {
                    // Sample padding rides WITH the token through
                    // splice, so nothing of it survives in the filled
                    // leaf — the value runs to the leaf's end.
                    filled_leaf.len()
                } else {
                    filled_leaf[cursor..]
                        .find(literal_until_next)
                        .map(|offset| cursor + offset)
                        .ok_or_else(|| {
                            format!(
                                "filled leaf {filled_leaf:?} lost the literal {literal_until_next:?} of {skel_leaf:?}"
                            )
                        })?
                };
                let value = &filled_leaf[cursor..value_end];
                if value.is_empty() {
                    return Err(format!(
                        "token at {start} extracted an empty value from {skel_leaf:?}"
                    )
                    .into());
                }
                let key = skel_leaf[*start..*end]
                    .trim_start_matches("{{k:")
                    .trim_end_matches("}}")
                    .to_string();
                match values.get(&key) {
                    Some(existing) if existing != value => {
                        conflicts.push((key, existing.to_string(), value.to_string()));
                    }
                    Some(_) => {}
                    None => {
                        values.insert(key, value.to_string());
                    }
                }
                cursor = value_end + literal_until_next.len();
            }
        }
        (a, b) => {
            if a != b {
                // Structural scalars (style bounds, counts) — the new
                // skeleton owns them.
            }
        }
    }
    Ok(())
}
