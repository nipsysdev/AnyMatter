use anymatter_eval::generate::runner::{RunReport, RunnerConfig};
use anymatter_eval::generate::{self, ExemplarPack, PromptInputs};
use anymatter_eval::glm::ZaiClient;
use anymatter_eval::lint::{self, Severity};
use anymatter_eval::schema::World;
use anymatter_eval::{census, expand, parse_world};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

const GENERATE_USAGE: &str =
    "anymatter_eval generate <world.yaml> [--dry-run] [--out <dir>] [--concurrency N] [--max-attempts K] [--temperature T]";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("lint") => {
            args.remove(0);
            lint_command(&args)
        }
        Some("census") => {
            args.remove(0);
            census_command(&args)
        }
        Some("expand") => {
            args.remove(0);
            expand_command(&args)
        }
        Some("generate") => {
            args.remove(0);
            generate_command(&args)
        }
        Some("render") => {
            args.remove(0);
            render_command(&args)
        }
        _ => {
            eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
            eprintln!("       anymatter_eval census <world.yaml> <plan.tsv>");
            eprintln!(
                "       anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>]"
            );
            eprintln!("       anymatter_eval {GENERATE_USAGE}");
            eprintln!("       anymatter_eval {RENDER_USAGE}");
            ExitCode::from(2)
        }
    }
}

const RENDER_USAGE: &str =
    "render <world.yaml> [--bodies <dir>] [--out <dir>] [--severity <none|light|moderate|heavy>]";

struct RenderArgs {
    world_path: Option<String>,
    bodies_dir: Option<String>,
    out_dir: Option<String>,
    severity: Option<String>,
}

fn parse_render_args(args: &[String]) -> Result<RenderArgs, String> {
    let mut parsed = RenderArgs {
        world_path: None,
        bodies_dir: None,
        out_dir: None,
        severity: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bodies" => {
                parsed.bodies_dir = Some(
                    args.next()
                        .cloned()
                        .ok_or("--bodies needs a directory path")?,
                )
            }
            "--out" => {
                parsed.out_dir = Some(args.next().cloned().ok_or("--out needs a directory path")?)
            }
            "--severity" => {
                let value = args
                    .next()
                    .cloned()
                    .ok_or("--severity needs none, light, moderate, or heavy")?;
                parsed.severity = Some(value);
            }
            path if !path.starts_with("--") => parsed.world_path = Some(path.to_string()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(parsed)
}

fn render_command(args: &[String]) -> ExitCode {
    let parsed = match parse_render_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {RENDER_USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(world_path) = parsed.world_path else {
        eprintln!("usage: anymatter_eval {RENDER_USAGE}");
        return ExitCode::from(2);
    };
    let severity_label = parsed.severity.as_deref().unwrap_or("moderate");
    let Some(severity) = anymatter_eval::render::severity_from_label(severity_label) else {
        eprintln!("error: --severity must be none, light, moderate, or heavy");
        return ExitCode::from(2);
    };
    let Some(world) = load_world(&world_path) else {
        return ExitCode::from(2);
    };
    let world_dir = Path::new(&world_path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let out_dir = parsed.out_dir.unwrap_or_else(|| world_dir.clone());
    let bodies_dir = parsed
        .bodies_dir
        .unwrap_or_else(|| format!("{world_dir}/bodies"));
    let options = anymatter_eval::render::RenderOptions { severity };
    println!(
        "rendering {} emails ({severity_label}) -> {out_dir}/corpus.mbox + manifest_eval.db",
        world.emails.len()
    );
    match anymatter_eval::render::render(
        &world,
        Path::new(&bodies_dir),
        Path::new(&out_dir),
        &options,
    ) {
        Ok(report) => {
            println!(
                "rendered {} emails; {} queries answered; round-trip validated",
                report.email_count, report.query_count
            );
            println!("mbox: {}", report.mbox_path.display());
            println!("manifest: {}", report.manifest_path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

struct GenerateArgs {
    dry_run: bool,
    out_dir: Option<String>,
    world_path: Option<String>,
    concurrency: Option<usize>,
    max_attempts: Option<usize>,
    temperature: Option<f64>,
}

fn parse_generate_args(args: &[String]) -> Result<GenerateArgs, String> {
    let mut parsed = GenerateArgs {
        dry_run: false,
        out_dir: None,
        world_path: None,
        concurrency: None,
        max_attempts: None,
        temperature: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => parsed.dry_run = true,
            "--out" => {
                parsed.out_dir = Some(args.next().cloned().ok_or("--out needs a directory path")?)
            }
            "--concurrency" => {
                parsed.concurrency = Some(
                    args.next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .ok_or("--concurrency needs a positive whole number")?,
                )
            }
            "--max-attempts" => {
                parsed.max_attempts = Some(
                    args.next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .ok_or("--max-attempts needs a positive whole number")?,
                )
            }
            "--temperature" => {
                let value = args
                    .next()
                    .and_then(|value| value.parse::<f64>().ok())
                    .ok_or("--temperature needs a number between 0.0 and 2.0")?;
                if !value.is_finite() || !(0.0..=2.0).contains(&value) {
                    return Err("--temperature needs a number between 0.0 and 2.0".to_string());
                }
                parsed.temperature = Some(value);
            }
            path if !path.starts_with("--") => parsed.world_path = Some(path.to_string()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(parsed)
}

fn generate_command(args: &[String]) -> ExitCode {
    let parsed = match parse_generate_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: {GENERATE_USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(world_path) = parsed.world_path else {
        eprintln!("usage: {GENERATE_USAGE}");
        return ExitCode::from(2);
    };
    let Some(world) = load_world(&world_path) else {
        return ExitCode::from(2);
    };
    let default_base = Path::new(&world_path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let out_dir = parsed
        .out_dir
        .as_deref()
        .unwrap_or(&default_base)
        .to_string();
    if parsed.dry_run {
        return generate_dry_run(&world, out_dir);
    }
    let client = match ZaiClient::from_env() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let defaults = RunnerConfig::default();
    let config = RunnerConfig {
        concurrency: parsed.concurrency.unwrap_or(defaults.concurrency).max(1),
        max_attempts: parsed.max_attempts.unwrap_or(defaults.max_attempts).max(1),
        temperature: parsed.temperature.unwrap_or(defaults.temperature),
        thinking: false,
    };
    println!(
        "generating {} emails -> {}/bodies (concurrency {}, max attempts {}, temperature {})",
        world.emails.len(),
        out_dir,
        config.concurrency,
        config.max_attempts,
        config.temperature
    );
    let report = match generate::runner::run(&world, Path::new(&out_dir), Arc::new(client), &config)
    {
        Ok(report) => report,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    print_generate_summary(&report);
    if !write_generate_index(&world, Path::new(&out_dir), &report) {
        return ExitCode::from(2);
    }
    if report.ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_generate_summary(report: &RunReport) {
    println!(
        "generated {}, reused {}, flagged {}",
        report.generated,
        report.reused,
        report.flagged.len()
    );
    let attempts = report
        .attempts_histogram
        .iter()
        .map(|(attempts, count)| format!("{attempts}x{count}"))
        .collect::<Vec<_>>()
        .join(", ");
    println!("attempts: {attempts}");
    for (email_id, causes) in &report.flagged_findings {
        println!("flagged {email_id}:");
        for cause in causes {
            println!("  {cause}");
        }
    }
    let warned: Vec<&str> = report
        .per_email
        .iter()
        .filter(|(_, summary)| summary.warns > 0)
        .map(|(email_id, _)| email_id.as_str())
        .collect();
    if !warned.is_empty() {
        println!(
            "{} emails carry warnings: {}",
            warned.len(),
            warned.join(", ")
        );
    }
    println!(
        "diversity repair round: {}",
        if report.diversity_round {
            "ran"
        } else {
            "skipped (no failing corpus verdict)"
        }
    );
    println!("corpus:");
    for verdict in &report.corpus.verdicts {
        println!(
            "{} {:18} {}",
            if verdict.pass { "PASS" } else { "FAIL" },
            verdict.name,
            verdict.detail
        );
    }
    for line in &report.corpus.trap_leaks {
        println!("FAIL trap-integrity   {line}");
    }
    for line in &report.corpus.persona_bleeds {
        println!("FAIL persona-bleed    {line}");
    }
    for line in &report.corpus.gate_lines {
        println!("FAIL answer-key-gate  {line}");
    }
    println!("elapsed {:.1}s", report.elapsed.as_secs_f64());
}

fn write_generate_index(world: &World, out_dir: &Path, report: &RunReport) -> bool {
    let index = serde_json::json!({
        "scenario_id": world.meta.scenario_id,
        "email_count": report.per_email.len(),
        "model": ZaiClient::MODEL,
        "per_email": report.per_email,
        "corpus": report.corpus,
    });
    let path = out_dir.join("bodies/index.json");
    let json = match serde_json::to_string_pretty(&index) {
        Ok(json) => json,
        Err(err) => {
            eprintln!("error: cannot serialize {}: {err}", path.display());
            return false;
        }
    };
    let temp = path.with_file_name(format!("index.json.tmp-{}", std::process::id()));
    if let Err(err) = std::fs::write(&temp, &json).and_then(|()| std::fs::rename(&temp, &path)) {
        eprintln!("error: cannot write {}: {err}", path.display());
        return false;
    }
    println!("index: {}", path.display());
    true
}

fn generate_dry_run(world: &World, out_dir: String) -> ExitCode {
    let jobs = generate::compile(world);
    let pack = match ExemplarPack::load() {
        Ok(pack) => pack,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let prompts_dir = Path::new(&out_dir).join("prompts");
    if let Err(err) = std::fs::create_dir_all(&prompts_dir) {
        eprintln!("error: cannot create {}: {err}", prompts_dir.display());
        return ExitCode::from(2);
    }
    let mut sizes: Vec<usize> = Vec::new();
    let mut class_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut dir_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for job in &jobs {
        let inputs = PromptInputs {
            job,
            sender_dossier: generate::dossier_for(world, job),
            exemplar: pack.pick(generate::dir_for(job), &job.spec.email_id),
            previous_email: None,
        };
        let rendered = generate::render(&inputs);
        if sizes.is_empty() {
            write_prompt(&prompts_dir.join("_system.md"), &rendered.system);
        }
        write_prompt(
            &prompts_dir.join(format!("{}.md", job.spec.email_id)),
            &rendered.user,
        );
        sizes.push(rendered.user.len());
        *class_counts
            .entry(format!("{:?}", job.email.class).to_lowercase())
            .or_default() += 1;
        *dir_counts.entry(generate::dir_for(job)).or_default() += 1;
    }
    if sizes.is_empty() {
        println!("dry-run: 0 jobs, prompts under {}", prompts_dir.display());
        return ExitCode::SUCCESS;
    }
    sizes.sort_unstable();
    let median = sizes[sizes.len() / 2];
    println!(
        "dry-run: {} jobs, prompts under {}",
        jobs.len(),
        prompts_dir.display()
    );
    println!(
        "classes: {}",
        render_counts(
            class_counts
                .iter()
                .map(|(key, count)| (key.as_str(), *count))
        )
    );
    println!(
        "user-prompt chars: min {} median {} max {}",
        sizes[0],
        median,
        sizes[sizes.len() - 1]
    );
    println!(
        "exemplar dirs: {}",
        render_counts(dir_counts.iter().map(|(key, count)| (*key, *count)))
    );
    ExitCode::SUCCESS
}

fn render_counts<'a>(counts: impl IntoIterator<Item = (&'a str, usize)>) -> String {
    counts
        .into_iter()
        .map(|(key, count)| format!("{key} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_prompt(path: &std::path::Path, text: &str) {
    if let Err(err) = std::fs::write(path, text) {
        eprintln!("error: cannot write {}: {err}", path.display());
        std::process::exit(2);
    }
}

fn expand_command(args: &[String]) -> ExitCode {
    let mut name: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut outline_path: Option<String> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => name = args.next().cloned(),
            "--out" => out_dir = args.next().cloned(),
            path if !path.starts_with("--") => outline_path = Some(path.to_string()),
            _ => {}
        }
    }
    let (Some(outline_path), Some(name)) = (outline_path, name) else {
        eprintln!("usage: anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>]");
        return ExitCode::from(2);
    };
    let outline = match std::fs::read_to_string(&outline_path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: cannot read {outline_path}: {err}");
            return ExitCode::from(2);
        }
    };
    let out_dir = out_dir.unwrap_or_else(|| format!("scenarios/{name}"));
    let client = match ZaiClient::from_env() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    println!("expanding {outline_path} -> {out_dir}/world.yaml");
    match expand::Expander::new(&client, &name, std::path::Path::new(&out_dir)).run(&outline) {
        Ok(world) => {
            println!(
                "world complete: {} emails, {} threads, lint-clean",
                world.emails.len(),
                world.threads.len()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn load_world(path: &str) -> Option<anymatter_eval::schema::World> {
    let yaml = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: cannot read {path}: {err}");
            return None;
        }
    };
    match parse_world(&yaml) {
        Ok(world) => Some(world),
        Err(err) => {
            eprintln!("error: parse failure in {path}: {err}");
            None
        }
    }
}

fn census_command(args: &[String]) -> ExitCode {
    let [world_path, plan_path] = args else {
        eprintln!("usage: anymatter_eval census <world.yaml> <plan.tsv>");
        return ExitCode::from(2);
    };
    let Some(world) = load_world(world_path) else {
        return ExitCode::from(2);
    };
    let plan_text = match std::fs::read_to_string(plan_path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: cannot read {plan_path}: {err}");
            return ExitCode::from(2);
        }
    };
    let plan = census::parse_plan(&plan_text);
    let projected = census::Census::of(&world, &plan);
    println!(
        "projected corpus: {} emails, {} threads",
        projected.total, projected.total_threads
    );
    println!();
    let verdicts = census::verdicts(&world, &projected);
    for verdict in &verdicts {
        println!(
            "{} {:24} {}",
            if verdict.pass { "PASS" } else { "FAIL" },
            verdict.name,
            verdict.detail
        );
    }
    println!();
    println!("top senders:");
    for (address, volume) in projected.sender_volumes.iter().take(15) {
        println!("  {volume:3}  {address}");
    }
    if verdicts.iter().all(|v| v.pass) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn lint_command(args: &[String]) -> ExitCode {
    let mut args = args.to_vec();
    let json = args.first().is_some_and(|a| a == "--json");
    if json {
        args.remove(0);
    }
    let Some(path) = args.first() else {
        eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
        return ExitCode::from(2);
    };
    let Some(world) = load_world(path) else {
        return ExitCode::FAILURE;
    };
    let findings = lint::run(&world);
    if json {
        println!("{}", serde_json::to_string(&findings).unwrap_or_default());
    } else {
        for finding in &findings {
            println!(
                "{} {} {}: {}",
                finding.severity.as_str(),
                finding.check,
                finding.target,
                finding.message
            );
        }
        let errors = findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .count();
        println!("{errors} errors, {} warnings", findings.len() - errors);
    }
    if lint::has_errors(&findings) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
