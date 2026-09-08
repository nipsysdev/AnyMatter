use anymatter_eval::lint::{self, Severity};
use anymatter_eval::{census, parse_world};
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
        _ => {
            eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
            eprintln!("       anymatter_eval census <world.yaml> <plan.tsv>");
            ExitCode::from(2)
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
