use anymatter_eval::generate::{self, ExemplarPack, PromptInputs};
use anymatter_eval::glm::ZaiClient;
use anymatter_eval::lint::{self, Severity};
use anymatter_eval::schema::World;
use anymatter_eval::{census, expand, parse_world};
use std::collections::BTreeMap;
use std::process::ExitCode;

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
        _ => {
            eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
            eprintln!("       anymatter_eval census <world.yaml> <plan.tsv>");
            eprintln!(
                "       anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>]"
            );
            eprintln!("       anymatter_eval generate <world.yaml> [--dry-run] [--out <dir>]");
            ExitCode::from(2)
        }
    }
}

fn generate_command(args: &[String]) -> ExitCode {
    let mut dry_run = false;
    let mut out_dir: Option<String> = None;
    let mut world_path: Option<String> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--out" => out_dir = args.next().cloned(),
            path if !path.starts_with("--") => world_path = Some(path.to_string()),
            _ => {}
        }
    }
    let Some(world_path) = world_path else {
        eprintln!("usage: anymatter_eval generate <world.yaml> [--dry-run] [--out <dir>]");
        return ExitCode::from(2);
    };
    if !dry_run {
        println!("generation runner not wired yet (dry-run only)");
        return ExitCode::from(2);
    }
    let Some(world) = load_world(&world_path) else {
        return ExitCode::from(2);
    };
    generate_dry_run(&world, &world_path, out_dir.as_deref())
}

fn generate_dry_run(world: &World, world_path: &str, out_dir: Option<&str>) -> ExitCode {
    let jobs = generate::compile(world);
    let pack = match ExemplarPack::load() {
        Ok(pack) => pack,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let default_base = std::path::Path::new(world_path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let prompts_dir = std::path::Path::new(out_dir.unwrap_or(&default_base)).join("prompts");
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
    let yaml = std::fs::read_to_string(path).unwrap_or_else(|err| {
        eprintln!("error: cannot read {path}: {err}");
        String::new()
    });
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
