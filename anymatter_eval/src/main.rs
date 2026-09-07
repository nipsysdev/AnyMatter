use anymatter_eval::lint::{self, Severity};
use anymatter_eval::parse_world;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "lint") {
        args.remove(0);
    }
    let json = args.first().is_some_and(|a| a == "--json");
    if json {
        args.remove(0);
    }
    let Some(path) = args.first() else {
        eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
        return ExitCode::from(2);
    };
    let yaml = match std::fs::read_to_string(path) {
        Ok(yaml) => yaml,
        Err(err) => {
            eprintln!("error: cannot read {path}: {err}");
            return ExitCode::from(2);
        }
    };
    let world = match parse_world(&yaml) {
        Ok(world) => world,
        Err(err) => {
            eprintln!("error: parse failure in {path}: {err}");
            return ExitCode::FAILURE;
        }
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
