//! Phase 5 dry run (story #151 part 1): drive the full corpus
//! pipeline into a throwaway directory WITHOUT touching the committed
//! frozen artifacts and WITHOUT any possibility of API spend.
//!
//! Stages:
//! 1. expand — synthesize the skeleton from the committed roster and
//!    transplant its html_shape mint onto the committed world as typed
//!    mutations (the refill-vs-typed-mutation law: the committed world
//!    is typed-mutation history, not a fill of the current fixture, so
//!    extraction pairing is structurally impossible; the mint's delta
//!    is org-level html_shape fields only — no fill slots).
//! 2. cache probe — replicate the generate runner's cache-reuse rules
//!    offline (vintage, flagged, validate_email) and stop on any miss.
//! 3. generate — the real runner over the copied bodies cache with a
//!    client that errors on any call; the report must show zero
//!    generated, all reused.
//! 4. render — the gated freeze (fairness door + round-trip) at the
//!    committed severity into the work dir.
//! 5. report — shape census, door verdict, byte-identity of the bodies
//!    cache, per-stage wall time.
//!
//! Usage (from repo root):
//!
//! ```text
//! cargo run --manifest-path anymatter_eval/Cargo.toml --example phase5_dryrun -- \
//!     --scenario anymatter_eval/scenarios/northlight-machine \
//!     --work /tmp/anymatter-phase5-dryrun
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::format::is_dsn;
use anymatter_eval::format::selection::resolved_shapes;
use anymatter_eval::generate::runner::{self, CachedBody, RunnerConfig};
use anymatter_eval::generate::{compile, corpus, validate_email, GENERATOR_VINTAGE};
use anymatter_eval::glm::{GlmClient, GlmError};
use anymatter_eval::parse_world;
use anymatter_eval::realify::Severity;
use anymatter_eval::render::{render, RenderError, RenderOptions};
use anymatter_eval::schema::{Email, Organization, World};

type BoxErr = Box<dyn std::error::Error>;

fn main() -> Result<(), BoxErr> {
    let mut scenario = PathBuf::from("anymatter_eval/scenarios/northlight-machine");
    let mut work = PathBuf::from("/tmp/anymatter-phase5-dryrun");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scenario" => scenario = PathBuf::from(args.next().ok_or("--scenario needs a path")?),
            "--work" => work = PathBuf::from(args.next().ok_or("--work needs a path")?),
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    if work.exists() {
        return Err(format!(
            "work dir {} already exists; remove it first",
            work.display()
        )
        .into());
    }

    let name = scenario
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("scenario dir names the scenario")?
        .to_string();
    let committed_world_path = scenario.join("world.yaml");
    let committed_world_text = std::fs::read_to_string(&committed_world_path)?;
    let committed_bodies_dir = scenario.join("bodies");
    let roster: Roster =
        serde_json::from_str(&std::fs::read_to_string(scenario.join("roster.json"))?)?;

    let t_total = Instant::now();

    // ---- stage 1: expand as skeleton mint + typed html_shape transplant ----
    let t = Instant::now();
    let skeleton = synthesize(&roster, &name)?;
    let skeleton_shapes: BTreeMap<&str, _> = skeleton
        .world
        .cast
        .organizations
        .iter()
        .map(|org| (org.id.as_str(), org.html_shape))
        .collect();
    let mut world = parse_world(&committed_world_text)?;
    let mut transplanted = 0usize;
    for org in &mut world.cast.organizations {
        match skeleton_shapes.get(org.id.as_str()) {
            Some(shape) => {
                org.html_shape = *shape;
                if shape.is_some() {
                    transplanted += 1;
                }
            }
            None => {
                return Err(format!(
                    "STOP: org {} exists in the committed world but not in the skeleton mint",
                    org.id
                )
                .into());
            }
        }
    }
    println!(
        "[expand] skeleton minted; html_shape transplanted onto {transplanted} orgs (no fill slots involved)"
    );
    let scenario_dir = work.join("scenario");
    let bodies_dir = scenario_dir.join("bodies");
    copy_dir(&committed_bodies_dir, &bodies_dir)?;
    let expand_secs = t.elapsed().as_secs_f64();

    // The world delta must be exactly the html_shape org fields.
    verify_world_delta(&committed_world_text, &world)?;

    // ---- stage 2: offline cache probe (with committed-world counterfactual) ----
    let t = Instant::now();
    let jobs = compile(&world);
    let (envelopes, misses) = cache_probe(&jobs, &bodies_dir);
    let committed_world = parse_world(&committed_world_text)?;
    let (_, committed_misses) = cache_probe(&compile(&committed_world), &bodies_dir);
    let probe_secs = t.elapsed().as_secs_f64();
    println!(
        "[cache-probe] {} jobs, {} reusable from cache, {} misses (committed-world counterfactual: {} misses)",
        jobs.len(),
        envelopes.len(),
        misses.len(),
        committed_misses.len()
    );
    for miss in &misses {
        println!("  miss: {miss}");
    }
    let inherited: Vec<&String> = misses
        .iter()
        .filter(|miss| committed_misses.contains(miss))
        .collect();
    let introduced: Vec<&String> = misses
        .iter()
        .filter(|miss| !committed_misses.contains(miss))
        .collect();
    if !inherited.is_empty() {
        println!(
            "  inherited (committed world misses identically): {}",
            inherited
                .iter()
                .map(|miss| miss.split(':').next().unwrap_or("?"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !introduced.is_empty() {
        println!(
            "  INTRODUCED by the html_shape transplant: {}",
            introduced
                .iter()
                .map(|miss| miss.split(':').next().unwrap_or("?"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !misses.is_empty() {
        return Err("STOP: cache misses would trigger model calls".into());
    }

    // The diversity repair round re-rolls bodies through the model on
    // any failed repairable verdict — prove it cannot fire.
    let report_probe = corpus::check(&world, &jobs, &envelopes);
    for verdict in &report_probe.verdicts {
        if !verdict.pass {
            return Err(format!(
                "STOP: corpus verdict {} would fire the repair round: {}",
                verdict.name, verdict.detail
            )
            .into());
        }
    }
    if !report_probe.trap_leaks.is_empty() || !report_probe.persona_bleeds.is_empty() {
        return Err("STOP: trap leaks or persona bleeds in the cached corpus".into());
    }
    println!("[cache-probe] corpus verdicts all pass; repair round cannot fire");

    // ---- stage 3: generate (the real runner; the model is a hard stop) ----
    let t = Instant::now();
    let config = RunnerConfig::default();
    let run_report = runner::run(&world, &scenario_dir, Arc::new(NoModel), &config)?;
    let generate_secs = t.elapsed().as_secs_f64();
    println!(
        "[generate] generated {} reused {} flagged {} diversity_round {}",
        run_report.generated,
        run_report.reused,
        run_report.flagged.len(),
        run_report.diversity_round
    );
    if run_report.generated != 0 {
        return Err("STOP: the runner generated bodies; the dry run forbids model calls".into());
    }
    if run_report.reused != jobs.len() {
        return Err(format!(
            "STOP: reused {} of {} jobs; the cache invariant broke",
            run_report.reused,
            jobs.len()
        )
        .into());
    }

    // ---- stage 4: render (the gated freeze) ----
    let t = Instant::now();
    let render_out = work.join("rendered");
    let render_result = render(
        &world,
        &bodies_dir,
        &render_out,
        &RenderOptions {
            severity: Severity::Moderate,
        },
    );
    let render_secs = t.elapsed().as_secs_f64();
    let mut door_detail = String::new();
    match render_result {
        Ok(report) => {
            println!(
                "[render] {} emails, {} queries; door passed; artifacts in {}",
                report.email_count,
                report.query_count,
                report
                    .mbox_path
                    .parent()
                    .unwrap_or(Path::new("."))
                    .display()
            );
        }
        Err(RenderError::Door(detail)) => {
            println!("[render] BLOCKED by the fairness door:");
            println!("{detail}");
            door_detail = detail;
        }
        Err(err) => return Err(format!("render failed: {err}").into()),
    }

    // ---- stage 5: report ----
    print_census(&world)?;
    if door_detail.is_empty() {
        println!("[door] PASS — no fact lost in any html-only mail");
    } else {
        let resolved = resolved_shapes(&world);
        for line in door_detail.lines() {
            let email_id = line.split(':').next().unwrap_or("?").trim();
            let family = resolved
                .get(email_id)
                .map(|shape| format!("{:?}", shape.family).to_lowercase())
                .unwrap_or_else(|| "unknown".to_string());
            println!("  buried by template family {family}: {line}");
        }
    }
    let identity = body_identity(&committed_bodies_dir, &bodies_dir)?;
    println!(
        "[identity] {}/{} body files byte-identical to the committed cache{}",
        identity.identical,
        identity.total,
        if identity.identical == identity.total {
            format!("; vintage {GENERATOR_VINTAGE} unchanged")
        } else {
            format!("; DIFFERING: {}", identity.differing.join(", "))
        }
    );
    println!(
        "[timing] expand {:.1}s, cache-probe {:.1}s, generate {:.1}s, render {:.1}s, total {:.1}s",
        expand_secs,
        probe_secs,
        generate_secs,
        render_secs,
        t_total.elapsed().as_secs_f64()
    );
    Ok(())
}

/// The generate stage's model boundary: any call is a dry-run abort.
struct NoModel;

impl GlmClient for NoModel {
    fn complete_json(
        &self,
        _system: &str,
        _user: &str,
        _temperature: f64,
        _thinking: bool,
    ) -> Result<String, GlmError> {
        Err(GlmError::Transport(
            "dry run STOP: a model call was attempted".into(),
        ))
    }
}

/// The dry-run world must differ from the committed world by exactly
/// the html_shape fields: strip them and compare the two worlds as
/// parsed structs (JSON-value equality — byte comparison would flag
/// schema-evolution serialization drift, not a real delta).
fn verify_world_delta(committed_text: &str, world: &World) -> Result<(), BoxErr> {
    let committed_world = parse_world(committed_text)?;
    let mut stripped = world.clone();
    for org in &mut stripped.cast.organizations {
        org.html_shape = None;
    }
    let dry_value = serde_json::to_value(&stripped)?;
    let committed_value = serde_json::to_value(&committed_world)?;
    if dry_value != committed_value {
        let mut first = None;
        diff_path(&dry_value, &committed_value, String::new(), &mut first);
        return Err(format!(
            "STOP: world delta exceeds html_shape — first differing path: {}",
            first.unwrap_or_else(|| "<root>".to_string())
        )
        .into());
    }
    let configured: Vec<&Organization> = world
        .cast
        .organizations
        .iter()
        .filter(|org| org.html_shape.is_some())
        .collect();
    println!(
        "[expand] world delta is exactly html_shape on {} orgs: {}",
        configured.len(),
        configured
            .iter()
            .map(|org| org.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// First path where two JSON values diverge (objects compared by key,
/// arrays by index).
fn diff_path(a: &serde_json::Value, b: &serde_json::Value, path: String, out: &mut Option<String>) {
    if out.is_some() || a == b {
        return;
    }
    match (a, b) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (key, av) in a {
                let sub = format!("{path}.{key}");
                match b.get(key) {
                    Some(bv) => diff_path(av, bv, sub, out),
                    None if out.is_none() => *out = Some(format!("{sub} (only in dry world)")),
                    None => {}
                }
                if out.is_some() {
                    return;
                }
            }
            for key in b.keys() {
                if !a.contains_key(key) && out.is_none() {
                    *out = Some(format!("{path}.{key} (only in committed world)"));
                    return;
                }
            }
        }
        (serde_json::Value::Array(a), serde_json::Value::Array(b)) => {
            for (idx, (av, bv)) in a.iter().zip(b).enumerate() {
                diff_path(av, bv, format!("{path}[{idx}]"), out);
                if out.is_some() {
                    return;
                }
            }
            if a.len() != b.len() && out.is_none() {
                *out = Some(format!("{path} (len {} vs {})", a.len(), b.len()));
            }
        }
        _ if out.is_none() => *out = Some(path),
        _ => {}
    }
}

/// Per-mail shape census over the dry-run world: id, sender/org,
/// class, family, mode, charset — plus the aggregate view.
fn print_census(world: &World) -> Result<(), BoxErr> {
    let resolved = resolved_shapes(world);
    let mut by_family_mode: BTreeMap<String, usize> = BTreeMap::new();
    let mut plain_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut dressed_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut charsets: BTreeMap<String, usize> = BTreeMap::new();
    let mut notable = Vec::new();
    for email in &world.emails {
        let class = format!("{:?}", email.class);
        match resolved.get(&email.id) {
            Some(shape) => {
                let mode = match shape.mode {
                    anymatter_eval::schema::HtmlMode::Alternative => "alternative",
                    anymatter_eval::schema::HtmlMode::Only => "html-only",
                };
                *by_family_mode
                    .entry(format!("{:?}/{mode}", shape.family))
                    .or_default() += 1;
                *dressed_by_class.entry(class.clone()).or_default() += 1;
                let charset = match shape.charset {
                    anymatter_eval::schema::HtmlShapeCharset::Utf8 => "utf-8",
                    anymatter_eval::schema::HtmlShapeCharset::Windows1252 => "windows-1252",
                };
                *charsets.entry(charset.to_string()).or_default() += 1;
                notable.push(format!(
                    "{}  {:<24} class {:<13} {}/{}/{}",
                    email.id,
                    sender_label(email),
                    class,
                    format!("{:?}", shape.family).to_lowercase(),
                    mode,
                    charset
                ));
            }
            None => {
                let plain = if is_dsn(email) { "plain(dsn)" } else { "plain" };
                *plain_by_class.entry(class.clone()).or_default() += 1;
                notable.push(format!(
                    "{}  {:<24} class {:<13} {}",
                    email.id,
                    sender_label(email),
                    class,
                    plain
                ));
            }
        }
    }
    println!("--- shape census: {} emails ---", world.emails.len());
    let mut total_dressed = 0;
    for (key, count) in &by_family_mode {
        println!("  {key:<28} {count}");
        total_dressed += count;
    }
    let plain_label = "plain".to_string();
    println!("  {plain_label:<28} {}", world.emails.len() - total_dressed);
    println!("  charsets: {:?}", charsets);
    println!("  plain by class: {:?}", plain_by_class);
    println!("  dressed by class: {:?}", dressed_by_class);
    println!("--- notable per-mail lines ---");
    for line in notable {
        println!("  {line}");
    }
    Ok(())
}

fn sender_label(email: &Email) -> String {
    let org = email.sender.organization.as_deref().unwrap_or("-");
    format!("{} ({})", email.sender.address, org)
}

/// The generate runner's cache-reuse rules (load_cached), offline:
/// vintage match, not flagged, and no ERROR-severity finding — warns
/// do not invalidate an entry, they ride along reported.
fn cache_probe(
    jobs: &[anymatter_eval::generate::spec::EmailJob],
    bodies_dir: &Path,
) -> (
    BTreeMap<String, anymatter_eval::generate::spec::BodyEnvelope>,
    Vec<String>,
) {
    use anymatter_eval::generate::spec::Severity;
    let mut envelopes = BTreeMap::new();
    let mut misses = Vec::new();
    for job in jobs {
        let id = &job.spec.email_id;
        let path = bodies_dir.join(format!("{id}.json"));
        let Ok(raw) = std::fs::read_to_string(&path) else {
            misses.push(format!("{id}: no cache entry"));
            continue;
        };
        let Ok(cached) = serde_json::from_str::<CachedBody>(&raw) else {
            misses.push(format!("{id}: cache entry does not parse"));
            continue;
        };
        if cached.vintage != GENERATOR_VINTAGE {
            misses.push(format!(
                "{id}: vintage {} != {GENERATOR_VINTAGE}",
                cached.vintage
            ));
            continue;
        }
        if cached.flagged {
            misses.push(format!("{id}: flagged"));
            continue;
        }
        let findings = validate_email(job, &cached.envelope);
        let errors: Vec<_> = findings
            .iter()
            .filter(|finding| finding.severity == Severity::Error)
            .collect();
        if errors.is_empty() {
            envelopes.insert(id.clone(), cached.envelope);
            let warns: Vec<_> = findings
                .iter()
                .filter(|finding| finding.severity == Severity::Warn)
                .collect();
            if !warns.is_empty() {
                let causes = warns
                    .iter()
                    .map(|finding| finding.check)
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("  warn-only (reusable): {id}: {causes}");
            }
        } else {
            let causes = errors
                .iter()
                .map(|finding| format!("{}: {}", finding.check, finding.message))
                .collect::<Vec<_>>()
                .join(" | ");
            misses.push(format!(
                "{id}: envelope fails current validation [{causes}]"
            ));
        }
    }
    (envelopes, misses)
}

struct Identity {
    total: usize,
    identical: usize,
    differing: Vec<String>,
}

fn body_identity(committed: &Path, dry: &Path) -> Result<Identity, BoxErr> {
    let mut committed_files: Vec<String> = std::fs::read_dir(committed)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    committed_files.sort();
    let mut identical = 0;
    let mut differing = Vec::new();
    for name in &committed_files {
        let a = std::fs::read(committed.join(name))?;
        let b = std::fs::read(dry.join(name))
            .map_err(|err| format!("dry-run cache lost {name}: {err}"))?;
        if a == b {
            identical += 1;
        } else {
            differing.push(name.clone());
        }
    }
    Ok(Identity {
        total: committed_files.len(),
        identical,
        differing,
    })
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), BoxErr> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}
