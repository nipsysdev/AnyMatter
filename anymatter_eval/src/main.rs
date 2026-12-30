use anymatter_eval::generate::runner::{RunReport, RunnerConfig};
use anymatter_eval::generate::{self, ExemplarPack, PromptInputs};
use anymatter_eval::glm::ZaiClient;
use anymatter_eval::lint::{self, Severity};
use anymatter_eval::schema::World;
use anymatter_eval::{census, expand, parse_world};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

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
        Some("retrieval") => {
            args.remove(0);
            retrieval_command(&args)
        }
        Some("run") => {
            args.remove(0);
            run_command(&args)
        }
        Some("score") => {
            args.remove(0);
            score_command(&args)
        }
        Some("scenarios") => {
            args.remove(0);
            json_scenarios_command(&args)
        }
        Some("runs") => {
            args.remove(0);
            json_runs_command(&args)
        }
        Some("report") => {
            args.remove(0);
            json_report_command(&args)
        }
        Some("trend") => {
            args.remove(0);
            json_trend_command(&args)
        }
        Some("compare") => {
            args.remove(0);
            json_compare_command(&args)
        }
        _ => {
            eprintln!("usage: anymatter_eval lint [--json] <world.yaml>");
            eprintln!("       anymatter_eval census <world.yaml> <plan.tsv>");
            eprintln!(
                "       anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>]"
            );
            eprintln!("       anymatter_eval {GENERATE_USAGE}");
            eprintln!("       anymatter_eval {RENDER_USAGE}");
            eprintln!("       anymatter_eval {RETRIEVAL_USAGE}");
            eprintln!("       anymatter_eval {RUN_USAGE}");
            eprintln!("       anymatter_eval {SCORE_USAGE}");
            eprintln!(
                "       anymatter_eval {}",
                anymatter_eval::jsoncmd::SCENARIOS_USAGE
            );
            eprintln!(
                "       anymatter_eval {}",
                anymatter_eval::jsoncmd::RUNS_USAGE
            );
            eprintln!(
                "       anymatter_eval {}",
                anymatter_eval::jsoncmd::REPORT_USAGE
            );
            eprintln!(
                "       anymatter_eval {}",
                anymatter_eval::jsoncmd::TREND_USAGE
            );
            eprintln!(
                "       anymatter_eval {}",
                anymatter_eval::jsoncmd::COMPARE_USAGE
            );
            ExitCode::from(2)
        }
    }
}

/// Shared shell for the JSON subcommands: parse errors print usage and
/// exit 2; success prints pretty JSON on stdout; failures print the
/// human story on stderr with their own exit code.
fn json_command<Args, Doc>(
    args: &[String],
    usage: &str,
    parse: fn(&[String]) -> Result<Args, String>,
    run: impl Fn(&Args) -> Result<Doc, anymatter_eval::jsoncmd::JsonCmdError>,
) -> ExitCode
where
    Doc: serde::Serialize,
{
    let parsed = match parse(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {usage}");
            return ExitCode::from(2);
        }
    };
    match run(&parsed) {
        Ok(doc) => match serde_json::to_string_pretty(&doc) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: cannot serialize the JSON output: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("{}", err.message);
            ExitCode::from(err.exit)
        }
    }
}

fn json_scenarios_command(args: &[String]) -> ExitCode {
    let root = eval_root();
    json_command(
        args,
        anymatter_eval::jsoncmd::SCENARIOS_USAGE,
        |args| {
            args.is_empty()
                .then_some(())
                .ok_or_else(|| "scenarios takes no arguments".to_string())
        },
        |_| anymatter_eval::jsoncmd::scenarios::scenarios_command(&root),
    )
}

fn json_runs_command(args: &[String]) -> ExitCode {
    let runs_dir = anymatter_eval::record::runs_dir(Some(&repo_root()));
    json_command(
        args,
        anymatter_eval::jsoncmd::RUNS_USAGE,
        |args| {
            args.is_empty()
                .then_some(())
                .ok_or_else(|| "runs takes no arguments".to_string())
        },
        |_| anymatter_eval::jsoncmd::runs::runs_command(&runs_dir),
    )
}

fn json_report_command(args: &[String]) -> ExitCode {
    let runs_dir = anymatter_eval::record::runs_dir(Some(&repo_root()));
    let root = eval_root();
    json_command(
        args,
        anymatter_eval::jsoncmd::REPORT_USAGE,
        anymatter_eval::jsoncmd::report::parse_report_args,
        |parsed| anymatter_eval::jsoncmd::report::report_command(&runs_dir, &root, parsed),
    )
}

fn json_trend_command(args: &[String]) -> ExitCode {
    let runs_dir = anymatter_eval::record::runs_dir(Some(&repo_root()));
    let root = eval_root();
    json_command(
        args,
        anymatter_eval::jsoncmd::TREND_USAGE,
        anymatter_eval::jsoncmd::trend::parse_trend_args,
        |parsed| anymatter_eval::jsoncmd::trend::trend_command(&root, &runs_dir, parsed),
    )
}

fn json_compare_command(args: &[String]) -> ExitCode {
    let runs_dir = anymatter_eval::record::runs_dir(Some(&repo_root()));
    let root = eval_root();
    json_command(
        args,
        anymatter_eval::jsoncmd::COMPARE_USAGE,
        anymatter_eval::jsoncmd::compare::parse_compare_args,
        |parsed| anymatter_eval::jsoncmd::compare::compare_command(&runs_dir, &root, parsed),
    )
}

const RUN_USAGE: &str = "run [<inbox>] [--cli <PATH>] [--manifest <PATH>] [--corpus <PATH>] \
                          [--repeats N (default 1)] [--no-score] [--json-events] [--with-drawer] \
                          [--owner <terminal|gui>] \
                          [--timeout-<phase>-secs N] \
                          [--stall-window-secs N (default 900)] \
                          (phases: handshake, readiness, ingest, pipeline, labels, ask, repeat) \
                          (inbox: a scenario id like northlight-machine, or a scenario directory path)";

/// One repeat by default: the pipeline is deterministic (temperature
/// 0, identical seeds), so extra repeats measured nothing while
/// tripling the wall clock. A stability audit is one --repeats 3
/// away, and the default flips back the day sampling turns on.
const DEFAULT_REPEATS: usize = 1;

fn resolve_repeats(parsed: &RunArgs) -> usize {
    parsed.repeats.unwrap_or(DEFAULT_REPEATS).max(1)
}

#[derive(Debug)]
struct RunArgs {
    scenario_dir: Option<String>,
    cli_path: Option<String>,
    manifest_path: Option<String>,
    corpus_path: Option<String>,
    repeats: Option<usize>,
    no_score: bool,
    json_events: bool,
    with_drawer: bool,
    owner: Option<anymatter_eval::run_card::CardOwner>,
    timeout_secs: BTreeMap<String, u64>,
    stall_window_secs: Option<u64>,
}

fn resolve_owner(parsed: &RunArgs) -> anymatter_eval::run_card::CardOwner {
    parsed
        .owner
        .unwrap_or(anymatter_eval::run_card::CardOwner::Terminal)
}

fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let mut parsed = RunArgs {
        scenario_dir: None,
        cli_path: None,
        manifest_path: None,
        corpus_path: None,
        repeats: None,
        no_score: false,
        json_events: false,
        with_drawer: false,
        owner: None,
        timeout_secs: BTreeMap::new(),
        stall_window_secs: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cli" => {
                parsed.cli_path = Some(
                    args.next()
                        .cloned()
                        .ok_or("--cli needs a path to anymatter-cli")?,
                )
            }
            "--manifest" => {
                parsed.manifest_path = Some(
                    args.next()
                        .cloned()
                        .ok_or("--manifest needs a database path")?,
                )
            }
            "--corpus" => {
                parsed.corpus_path =
                    Some(args.next().cloned().ok_or("--corpus needs an mbox path")?)
            }
            "--repeats" => {
                parsed.repeats = Some(
                    args.next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .ok_or("--repeats needs a positive whole number")?,
                )
            }
            "--no-score" => parsed.no_score = true,
            "--json-events" => parsed.json_events = true,
            "--with-drawer" => parsed.with_drawer = true,
            "--owner" => {
                let label = args
                    .next()
                    .cloned()
                    .ok_or("--owner needs terminal or gui")?;
                parsed.owner = Some(
                    anymatter_eval::run_card::CardOwner::from_label(&label)
                        .ok_or_else(|| format!("--owner must be terminal or gui (got {label})"))?,
                );
            }
            "--stall-window-secs" => {
                let value = args
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .ok_or("--stall-window-secs needs a whole number")?;
                if value == 0 {
                    return Err(
                        "--stall-window-secs needs a whole number of at least 1 second".to_string(),
                    );
                }
                parsed.stall_window_secs = Some(value);
            }
            flag if flag.starts_with("--timeout-") && flag.ends_with("-secs") => {
                let phase = &flag["--timeout-".len()..flag.len() - "-secs".len()];
                if !anymatter_eval::client::PHASES.contains(&phase) {
                    return Err(format!(
                        "unknown timeout phase '{phase}' (phases: {})",
                        anymatter_eval::client::PHASES.join(", ")
                    ));
                }
                let secs = args
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .ok_or_else(|| format!("--timeout-{phase}-secs needs a whole number"))?;
                parsed.timeout_secs.insert(phase.to_string(), secs);
            }
            path if !path.starts_with("--") => {
                if parsed.scenario_dir.is_some() {
                    return Err("expected exactly one scenario directory".to_string());
                }
                parsed.scenario_dir = Some(path.to_string());
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(parsed)
}

/// The scenarios/ tree next to the eval crate: discovery's root. The
/// compile-time crate location keeps the lookup independent of the
/// caller's working directory.
fn eval_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    eval_root()
        .parent()
        .expect("the crate directory always has a parent repo")
        .to_path_buf()
}

fn list_inboxes(scenarios: &[anymatter_eval::discovery::ScenarioEntry], root: &Path) {
    if scenarios.is_empty() {
        eprintln!(
            "no inboxes found — looked in {}",
            root.join("scenarios").display()
        );
        return;
    }
    let ids: Vec<&str> = scenarios.iter().map(|s| s.id.as_str()).collect();
    let hint = if ids.len() == 1 {
        format!("`run {}`", ids[0])
    } else {
        "`run <inbox>`".to_string()
    };
    eprintln!("available inboxes: {} — try {hint}", ids.join(", "));
}

/// Pick the scenario directory from the positional argument. None
/// means the reason was already printed and the command must stop
/// with exit code 2 before running anything.
fn resolve_scenario_arg(
    parsed: &RunArgs,
    scenarios: &[anymatter_eval::discovery::ScenarioEntry],
    root: &Path,
) -> Option<(PathBuf, String)> {
    let Some(arg) = parsed.scenario_dir.as_deref() else {
        list_inboxes(scenarios, root);
        return None;
    };
    match anymatter_eval::discovery::resolve_selection(arg, scenarios) {
        anymatter_eval::discovery::Selection::ExactDir(dir) => {
            let id = dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| arg.to_string());
            Some((dir, id))
        }
        anymatter_eval::discovery::Selection::Matched(entry) => Some((entry.dir, entry.id)),
        anymatter_eval::discovery::Selection::NoMatches => {
            eprintln!("error: no inbox matches '{arg}'");
            list_inboxes(scenarios, root);
            None
        }
        anymatter_eval::discovery::Selection::Ambiguous(matches) => {
            let ids: Vec<&str> = matches.iter().map(|entry| entry.id.as_str()).collect();
            eprintln!("error: '{arg}' matches several inboxes: {}", ids.join(", "));
            eprintln!(
                "use the exact name from: {} — try `run <inbox>`",
                ids.join(", ")
            );
            None
        }
    }
}

/// Resolve the app binary: an explicit --cli wins, then the standard
/// target candidates, then a one-time automatic build. On the door
/// route the watchdog binary is checked alongside: when it is missing
/// the same build runs (both binaries come from one manifest). None
/// means the failure (and the fix) was already printed and the command
/// must stop with exit code 1.
fn resolve_cli_arg(
    parsed: &RunArgs,
    plan: &anymatter_eval::model_door::ModelPlan,
) -> Option<(PathBuf, &'static str)> {
    let repo = repo_root();
    let candidates = anymatter_eval::setup_cli::candidate_binaries(&repo);
    let resolution = anymatter_eval::setup_cli::resolve_cli_binary(
        parsed.cli_path.as_deref().map(Path::new),
        &candidates,
    );
    let watchdog_missing = plan.is_door()
        && !anymatter_eval::setup_cli::watchdog_binaries(&repo)
            .iter()
            .any(|path| path.is_file());
    match resolution {
        anymatter_eval::setup_cli::CliResolution::Explicit(path) => {
            if watchdog_missing && !build_app_binaries(&repo) {
                return None;
            }
            Some((path, "custom"))
        }
        anymatter_eval::setup_cli::CliResolution::Candidate(path) => {
            if watchdog_missing && !build_app_binaries(&repo) {
                return None;
            }
            // A watchdog-triggered build refreshed the debug binary;
            // scoring the stale candidate (the only-release case)
            // would pin fresh numbers to old code.
            let (path, label) = if watchdog_missing {
                (anymatter_eval::setup_cli::debug_binary(&repo), "debug")
            } else {
                let label = anymatter_eval::setup_cli::channel_label(&path);
                (path, label)
            };
            Some((path, label))
        }
        anymatter_eval::setup_cli::CliResolution::None => {
            if !build_app_binaries(&repo) {
                return None;
            }
            Some((anymatter_eval::setup_cli::debug_binary(&repo), "debug"))
        }
    }
}

/// Print the preamble and build both app binaries; false means the
/// failure (and the fix) was already printed.
fn build_app_binaries(repo: &Path) -> bool {
    eprintln!("{}", anymatter_eval::setup_cli::BUILD_PREAMBLE);
    match anymatter_eval::setup_cli::build_cli_binary(repo) {
        Ok(_) => true,
        Err(anymatter_eval::setup_cli::BuildError::CargoNotFound) => {
            eprintln!(
                "error: cargo was not found — install Rust via rustup (https://rustup.rs) so anymatter-cli can be built"
            );
            eprintln!("or build anymatter-cli manually and pass --cli <path>");
            false
        }
        Err(anymatter_eval::setup_cli::BuildError::Failed(detail)) => {
            eprintln!("error: {detail}");
            eprintln!("or build anymatter-cli manually and pass --cli <path>");
            false
        }
    }
}

#[tokio::main]
async fn run_command(args: &[String]) -> ExitCode {
    let run_started = std::time::Instant::now();
    let parsed = match parse_run_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {RUN_USAGE}");
            return ExitCode::from(2);
        }
    };
    let root = eval_root();
    let scenarios = anymatter_eval::discovery::discover_scenarios(&root);
    let Some((scenario, inbox_id)) = resolve_scenario_arg(&parsed, &scenarios, &root) else {
        return ExitCode::from(2);
    };
    let plan = anymatter_eval::model_door::ModelPlan::resolve(&repo_root());
    let manifest_path = parsed
        .manifest_path
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| scenario.join("manifest_eval.db"));
    let corpus_path = parsed
        .corpus_path
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| scenario.join("corpus.mbox"));
    // Cheap fail-fast checks before any expensive work: a typo'd
    // --manifest or a missing repo sidecar must not pay for an
    // automatic app-binary build first.
    for (label, path) in [("manifest", &manifest_path), ("corpus", &corpus_path)] {
        if !path.is_file() {
            eprintln!("error: {label} path is not a file: {}", path.display());
            return ExitCode::FAILURE;
        }
    }
    if let Some(path) = plan.missing_repo_sidecar() {
        eprintln!(
            "error: {}",
            anymatter_eval::model_door::missing_sidecar_error(path)
        );
        return ExitCode::from(1);
    }
    let Some((cli_path, cli_channel)) = resolve_cli_arg(&parsed, &plan) else {
        return ExitCode::from(1);
    };
    if !cli_path.is_file() {
        eprintln!("error: --cli path is not a file: {}", cli_path.display());
        return ExitCode::FAILURE;
    }
    let expected = match anymatter_eval::expected::read(&manifest_path) {
        Ok(expected) => expected,
        Err(err) => {
            eprintln!(
                "error: cannot read manifest {}: {err}",
                manifest_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let fixed_now = match anymatter_eval::client::resolve_fixed_now(&manifest_path) {
        Ok(fixed_now) => fixed_now,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let corpus_abs = match std::fs::canonicalize(&corpus_path) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("error: cannot resolve {}: {err}", corpus_path.display());
            return ExitCode::FAILURE;
        }
    };
    let cli_abs = match std::fs::canonicalize(&cli_path) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("error: cannot resolve {}: {err}", cli_path.display());
            return ExitCode::FAILURE;
        }
    };
    // The recorded mode reflects the resolved reality, not the parent
    // env: a door-acquired run served by the sidecar must not record
    // "none" while a live endpoint answered every ask.
    let mode = if plan.is_door() {
        anymatter_eval::client::ModelMode::Sidecar
    } else {
        anymatter_eval::client::ModelMode::from_parent_env()
    };
    let cli_built = anymatter_eval::setup_cli::built_label(&cli_abs);
    eprintln!("inbox: {inbox_id} · app binary: {cli_channel}, built {cli_built}");
    let git = anymatter_eval::record::GitInfo::discover(None);
    let runs_dir = anymatter_eval::record::runs_dir(git.repo_root.as_deref());
    // The record path is minted at run start so the run card's run_id
    // (its file stem) is known from the first heartbeat; the record
    // itself is written to this exact path at the end. Minting sits
    // before model acquisition so a terminal run cold-building the
    // model is already visible to the GUI's second-start gate.
    let record_path = match anymatter_eval::record::mint_record_path(
        &runs_dir,
        &expected.scenario_id,
        &anymatter_eval::record::utc_stamp(chrono::Utc::now()),
        &git.short_hash,
        git.dirty,
    ) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };
    let run_id = record_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| record_path.to_string_lossy().into_owned());
    let mut timeouts = anymatter_eval::client::Timeouts::default();
    for (phase, secs) in &parsed.timeout_secs {
        timeouts = timeouts
            .with_secs(phase, *secs)
            .expect("phase names validated at parse time");
    }
    let stall_window = parsed.stall_window_secs.map_or(
        anymatter_eval::client::DEFAULT_STALL_WINDOW,
        Duration::from_secs,
    );
    let repeats = resolve_repeats(&parsed);
    // The run card: sweep leftovers of dead runs, then publish ours
    // so a GUI can watch the run live. Best-effort — a card failure
    // downgrades to a warning, never a failed run.
    let card_runs_dir =
        anymatter_eval::run_card::runs_dir(&anymatter_eval::run_card::resolve_state_dir());
    let mut card = match anymatter_eval::run_card::RunCard::start(
        &card_runs_dir,
        &run_id,
        &expected.scenario_id,
        resolve_owner(&parsed),
        repeats,
    ) {
        Ok(card) => Some(card),
        Err(err) => {
            eprintln!("warning: run card disabled: {err}");
            None
        }
    };
    let card_handle = card.as_ref().map(|card| card.handle());
    // From the card's existence on, every early exit below must
    // finish the card exactly once.
    let mut model_session = if plan.is_door() {
        eprintln!("model: starting (a cold first boot can take a few minutes)…");
        match anymatter_eval::model_door::acquire(plan) {
            Ok(session) => {
                eprintln!("model: {}", session.describe());
                session
            }
            Err(message) => {
                if let Some(card) = card.take() {
                    card.finish();
                }
                eprintln!("error: {message}");
                return ExitCode::from(1);
            }
        }
    } else {
        eprintln!("model: external endpoint");
        anymatter_eval::model_door::acquire(plan)
            .expect("the external route makes no door calls and cannot fail")
    };
    // Under --json-events stdout belongs to the event stream: every
    // human line (progress, audit, card) moves to stderr and prints
    // plain — no in-place rewrites in a captured pipe.
    let event_log = if parsed.json_events {
        match &card_handle {
            Some(handle) => anymatter_eval::run_events::RunEventLog::with_sink(Box::new(
                anymatter_eval::run_card::EventLineTee::new(std::io::stdout(), handle.clone()),
            )),
            None => anymatter_eval::run_events::RunEventLog::stdout(),
        }
    } else {
        anymatter_eval::run_events::RunEventLog::disabled()
    };
    let out: anymatter_eval::client::ProgressOut<Box<dyn std::io::Write + Send>> =
        if parsed.json_events {
            anymatter_eval::client::ProgressOut::new(
                Box::new(std::io::stderr()) as Box<dyn std::io::Write + Send>,
                false,
            )
            .with_events(event_log.clone())
        } else {
            let stdout = std::io::stdout();
            let interactive = stdout.is_terminal();
            anymatter_eval::client::ProgressOut::new(
                Box::new(stdout) as Box<dyn std::io::Write + Send>,
                interactive,
            )
        };
    out.emit(anymatter_eval::run_events::RunEvent::RunStart {
        schema_version: anymatter_eval::run_events::RUN_EVENT_SCHEMA_VERSION,
        scenario: inbox_id.clone(),
        repeats,
        cli_path: cli_abs.to_string_lossy().into_owned(),
        cli_channel: cli_channel.to_string(),
        cli_built: cli_built.clone(),
        model_mode: mode.as_str().to_string(),
        model_acquisition: model_session.acquisition().as_str().to_string(),
        manifest_path: manifest_path.display().to_string(),
        world_hash: expected.world_hash.clone(),
        manifest_sha256: expected.manifest_sha256.clone(),
    });
    let seeds = match anymatter_eval::client::seed_payload(&expected.scenario_id, &expected.emails)
    {
        Ok(seeds) => seeds,
        Err(err) => {
            if let Some(card) = card.take() {
                card.finish();
            }
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };
    // The locked drawer rides only in checkpoint mode: default runs
    // ask the core set alone, so drawer questions stay never-debugged
    // between checkpoints.
    let queries: Vec<_> = expected
        .queries
        .iter()
        .filter(|query| parsed.with_drawer || !query.drawer)
        .cloned()
        .collect();
    let spec = anymatter_eval::client::RepeatSpec {
        cli_path: cli_abs.clone(),
        corpus_path: corpus_abs,
        queries: queries
            .iter()
            .map(|query| anymatter_eval::client::AskQuery {
                id: query.id.clone(),
                question: query.question.clone(),
            })
            .collect(),
        seeds,
        model_base_url: model_session.child_base_url(),
        fixed_now,
        card: card_handle,
        timeouts,
        stall_window,
    };
    out.line(&format!(
        "eval run: scenario {} ({} queries, {} sender-class seeds), {} repeats, model mode {}, cli {}",
        expected.scenario_id,
        spec.queries.len(),
        spec.seeds.len(),
        repeats,
        mode.as_str(),
        cli_abs.display()
    ));
    let repeat_records = anymatter_eval::client::run_all_repeats(&spec, repeats, out.clone()).await;
    let record = anymatter_eval::record::RunRecord {
        schema_version: anymatter_eval::record::RUN_RECORD_SCHEMA_VERSION,
        scenario_id: expected.scenario_id.clone(),
        world_hash: expected.world_hash.clone(),
        manifest_sha256: expected.manifest_sha256.clone(),
        corpus_vintage: expected.bodies_vintage,
        created_utc: chrono::Utc::now().to_rfc3339(),
        duration_ms: Some(run_started.elapsed().as_millis() as u64),
        config: anymatter_eval::record::RunConfigRecord {
            cli_path: cli_path.to_string_lossy().into_owned(),
            cli_absolute_path: cli_abs.to_string_lossy().into_owned(),
            repeats,
            model_mode: mode.as_str().to_string(),
            model_acquisition: model_session.acquisition().as_str().to_string(),
            timeout_secs: timeouts.secs_map(),
            stall_window_secs: stall_window.as_secs(),
            git_short_hash: git.short_hash,
            dirty: git.dirty,
        },
        repeats: repeat_records,
    };
    // ExitCode cannot be read back once built, so the numeric value
    // rides alongside for the run_end event.
    let mut exit: u8 = 0;
    let mut written_path = None;
    match anymatter_eval::record::write_record_at(&record_path, &record) {
        Ok(()) => {
            out.line(&format!("run record: {}", record_path.display()));
            written_path = Some(record_path.clone());
        }
        Err(err) => {
            eprintln!("error: {err}");
            exit = 1;
        }
    }
    if !record.any_repeat_ok() {
        exit = 1;
    }
    model_session.release();
    let mut score_outcome = "off";
    let mut report_path = None;
    if !parsed.no_score {
        if let Some(record_path) = written_path.as_deref() {
            let (path, outcome) =
                score_completed_run(record_path, &manifest_path, parsed.json_events);
            report_path = path;
            score_outcome = outcome;
        }
    }
    if let Some(card) = card.take() {
        card.finish();
    }
    out.emit(anymatter_eval::run_events::RunEvent::RunEnd {
        schema_version: anymatter_eval::run_events::RUN_EVENT_SCHEMA_VERSION,
        record_path: written_path.as_ref().map(|path| path.display().to_string()),
        report_path: report_path.as_ref().map(|path| path.display().to_string()),
        score: score_outcome.to_string(),
        exit,
    });
    ExitCode::from(exit)
}

/// Score a just-written run record in-process — the same entry the
/// standalone `score` command drives — so a completed run ends with
/// the card and `.report.txt` beside the record. Scoring can never
/// fail the run: the record on disk is already complete, so a failure
/// downgrades to a warning naming the retry command. Under
/// --json-events the card prints to stderr, keeping stdout
/// JSON-lines-only. Returns the report path (when one was written)
/// and the outcome word for the run_end event.
fn score_completed_run(
    record_path: &Path,
    manifest_path: &Path,
    card_to_stderr: bool,
) -> (Option<PathBuf>, &'static str) {
    let options = anymatter_eval::score::run::ScoreOptions {
        draws: DEFAULT_DRAWS,
        compare: None,
        out_path: None,
    };
    match anymatter_eval::score::run::score_run(record_path, manifest_path, &options) {
        Ok(outcome) => {
            if card_to_stderr {
                eprintln!("{}", outcome.report);
                eprintln!("report: {}", outcome.report_path.display());
            } else {
                println!("{}", outcome.report);
                println!("report: {}", outcome.report_path.display());
            }
            if !outcome.oracle_pass {
                eprintln!("warning: oracle self-test FAILED — the scorer itself is broken");
            }
            // A failed oracle self-test invalidates the card: the
            // event consumer must not treat this score as sound.
            let outcome_word = if outcome.oracle_pass { "ok" } else { "failed" };
            (Some(outcome.report_path), outcome_word)
        }
        Err(anymatter_eval::score::run::ScoreError::NoScoreableRepeats) => {
            eprintln!("score: skipped — no scoreable repeats in this run");
            (None, "skipped")
        }
        Err(err) => {
            eprintln!("warning: scoring after the run failed: {err}");
            eprintln!(
                "the run record is complete at {} — retry with \
                 `anymatter_eval score {} --manifest {}`",
                record_path.display(),
                record_path.display(),
                manifest_path.display()
            );
            (None, "failed")
        }
    }
}

const SCORE_USAGE: &str = "score <run-record.json> --manifest <PATH> \
                            [--compare <run-record.json>] [--draws N (default 1000)] [--out <PATH>]";

/// Paired re-draw count for version comparisons; fixed so the same pair of
/// run records always produces the same report.
const DEFAULT_DRAWS: usize = 1000;

#[derive(Debug)]
struct ScoreArgs {
    run_path: Option<String>,
    manifest_path: Option<String>,
    compare_path: Option<String>,
    draws: Option<usize>,
    out_path: Option<String>,
}

fn parse_score_args(args: &[String]) -> Result<ScoreArgs, String> {
    let mut parsed = ScoreArgs {
        run_path: None,
        manifest_path: None,
        compare_path: None,
        draws: None,
        out_path: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--manifest" => {
                parsed.manifest_path = Some(
                    args.next()
                        .cloned()
                        .ok_or("--manifest needs a database path")?,
                )
            }
            "--compare" => {
                parsed.compare_path = Some(
                    args.next()
                        .cloned()
                        .ok_or("--compare needs a run-record path")?,
                )
            }
            "--draws" => {
                parsed.draws = Some(
                    args.next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .ok_or("--draws needs a positive whole number")?,
                )
            }
            "--out" => parsed.out_path = Some(args.next().cloned().ok_or("--out needs a path")?),
            path if !path.starts_with("--") => {
                if parsed.run_path.is_some() {
                    return Err("expected exactly one run-record path".to_string());
                }
                parsed.run_path = Some(path.to_string());
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(parsed)
}

fn score_command(args: &[String]) -> ExitCode {
    let parsed = match parse_score_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {SCORE_USAGE}");
            return ExitCode::from(2);
        }
    };
    let (Some(run_path), Some(manifest_path)) = (&parsed.run_path, &parsed.manifest_path) else {
        eprintln!("usage: anymatter_eval {SCORE_USAGE}");
        return ExitCode::from(2);
    };
    let compare = match parsed.compare_path.as_ref().map(|path| {
        anymatter_eval::score::predicted::load_run(Path::new(path))
            .map_err(|err| format!("cannot read compare run {path}: {err}"))
    }) {
        Some(Ok(record)) => Some(record),
        Some(Err(err)) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {SCORE_USAGE}");
            return ExitCode::from(2);
        }
        None => None,
    };
    let options = anymatter_eval::score::run::ScoreOptions {
        draws: parsed.draws.unwrap_or(DEFAULT_DRAWS).max(1),
        compare,
        out_path: parsed.out_path.clone().map(PathBuf::from),
    };
    match anymatter_eval::score::run::score_run(
        Path::new(run_path),
        Path::new(manifest_path),
        &options,
    ) {
        Ok(outcome) => {
            println!("{}", outcome.report);
            println!("report: {}", outcome.report_path.display());
            if outcome.oracle_pass {
                ExitCode::SUCCESS
            } else {
                eprintln!("error: oracle self-test FAILED — the scorer itself is broken");
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}

const RENDER_USAGE: &str =
    "render <world.yaml> [--bodies <dir>] [--out <dir>] [--severity <none|light|moderate|heavy>]";

const RETRIEVAL_USAGE: &str = "retrieval <scenario-dir> [--cli <PATH>]";

fn parse_retrieval_args(args: &[String]) -> Result<(Option<String>, Option<String>), String> {
    let mut scenario_dir: Option<String> = None;
    let mut cli_path: Option<String> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cli" => {
                cli_path = Some(
                    args.next()
                        .cloned()
                        .ok_or("--cli needs a path to anymatter-cli")?,
                )
            }
            path if !path.starts_with("--") => {
                if scenario_dir.is_some() {
                    return Err("expected exactly one scenario directory".to_string());
                }
                scenario_dir = Some(path.to_string());
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok((scenario_dir, cli_path))
}

#[tokio::main]
async fn retrieval_command(args: &[String]) -> ExitCode {
    let (scenario_dir, cli_path) = match parse_retrieval_args(args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("usage: anymatter_eval {RETRIEVAL_USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(scenario_dir) = scenario_dir else {
        eprintln!("usage: anymatter_eval {RETRIEVAL_USAGE}");
        return ExitCode::from(2);
    };
    let cli = match cli_path.map(PathBuf::from) {
        Some(path) => path,
        None => anymatter_eval::setup_cli::debug_binary(&repo_root()),
    };
    if !cli.is_file() {
        eprintln!(
            "error: anymatter-cli is not built: {} — build it first (cd src-tauri && cargo build -p anymatter-cli) or pass --cli <path>",
            cli.display()
        );
        return ExitCode::FAILURE;
    }
    match anymatter_eval::retrieval::run_lane(Path::new(&scenario_dir), &cli).await {
        Ok((summary, record_path)) => {
            anymatter_eval::retrieval::print_summary(&summary);
            println!("run record: {}", record_path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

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
        "rendering {} emails ({severity_label}) -> {out_dir}/corpus.mbox + sent.mbox + manifest_eval.db",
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
            println!("sent mbox: {}", report.sent_mbox_path.display());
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
    let mut roster_path: Option<String> = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => name = args.next().cloned(),
            "--out" => out_dir = args.next().cloned(),
            "--roster" => roster_path = args.next().cloned(),
            path if !path.starts_with("--") => outline_path = Some(path.to_string()),
            _ => {}
        }
    }
    let Some(name) = name else {
        eprintln!("usage: anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>] | expand --roster <roster.json> --name <scenario-id> [--out <dir>]");
        return ExitCode::from(2);
    };
    let out_dir = out_dir.unwrap_or_else(|| format!("scenarios/{name}"));
    let client = match ZaiClient::from_env() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let expander = expand::Expander::new(&client, &name, std::path::Path::new(&out_dir));
    let result = match roster_path {
        Some(path) => {
            let raw = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("error: cannot read {path}: {err}");
                    return ExitCode::from(2);
                }
            };
            let roster = match serde_json::from_str::<expand::Roster>(&raw) {
                Ok(roster) => roster,
                Err(err) => {
                    eprintln!("error: cannot parse roster {path}: {err}");
                    return ExitCode::from(2);
                }
            };
            eprintln!("rebuilding {path} -> {out_dir}/world.yaml");
            expander.run_from_roster(&roster)
        }
        None => {
            let Some(outline_path) = outline_path else {
                eprintln!("usage: anymatter_eval expand <outline.md> --name <scenario-id> [--out <dir>] | expand --roster <roster.json> --name <scenario-id> [--out <dir>]");
                return ExitCode::from(2);
            };
            let outline = match std::fs::read_to_string(&outline_path) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("error: cannot read {outline_path}: {err}");
                    return ExitCode::from(2);
                }
            };
            println!("expanding {outline_path} -> {out_dir}/world.yaml");
            expander.run(&outline)
        }
    };
    match result {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn arg_vec(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn run_args_default_to_scenario_siblings() {
        let parsed = parse_run_args(&arg_vec(&[
            "scenarios/northlight-machine",
            "--cli",
            "/bin/cli",
        ]))
        .unwrap();
        assert_eq!(
            parsed.scenario_dir.as_deref(),
            Some("scenarios/northlight-machine")
        );
        assert_eq!(parsed.cli_path.as_deref(), Some("/bin/cli"));
        assert_eq!(parsed.manifest_path, None);
        assert_eq!(parsed.corpus_path, None);
        assert_eq!(parsed.repeats, None);
        assert!(parsed.timeout_secs.is_empty());
    }

    #[test]
    fn run_args_cli_flag_optional_but_needs_value() {
        let parsed = parse_run_args(&arg_vec(&["scenarios/northlight-machine"])).unwrap();
        assert!(parsed.cli_path.is_none());
        let err = parse_run_args(&arg_vec(&["--cli"])).unwrap_err();
        assert!(err.contains("--cli needs"));
    }

    #[test]
    fn run_args_accept_overrides_and_timeouts() {
        let parsed = parse_run_args(&arg_vec(&[
            "dir",
            "--cli",
            "/bin/cli",
            "--manifest",
            "/m.db",
            "--corpus",
            "/c.mbox",
            "--repeats",
            "3",
            "--timeout-pipeline-secs",
            "600",
            "--timeout-ask-secs",
            "99",
        ]))
        .unwrap();
        assert_eq!(parsed.manifest_path.as_deref(), Some("/m.db"));
        assert_eq!(parsed.corpus_path.as_deref(), Some("/c.mbox"));
        assert_eq!(parsed.repeats, Some(3));
        assert_eq!(
            parsed.timeout_secs,
            BTreeMap::from([("ask".to_string(), 99), ("pipeline".to_string(), 600)])
        );
    }

    #[test]
    fn run_args_parse_the_stall_window() {
        let parsed = parse_run_args(&arg_vec(&["dir", "--stall-window-secs", "5"])).unwrap();
        assert_eq!(parsed.stall_window_secs, Some(5));
        let err = parse_run_args(&arg_vec(&["dir", "--stall-window-secs"])).unwrap_err();
        assert!(err.contains("--stall-window-secs needs"), "{err}");
        let err = parse_run_args(&arg_vec(&["dir", "--stall-window-secs", "soon"])).unwrap_err();
        assert!(err.contains("--stall-window-secs needs"), "{err}");
        let err = parse_run_args(&arg_vec(&["dir", "--stall-window-secs", "0"])).unwrap_err();
        assert!(
            err.contains("--stall-window-secs needs a whole number of at least 1 second"),
            "{err}"
        );
    }

    #[test]
    fn run_repeats_default_to_one() {
        let parsed = parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli"])).unwrap();
        assert_eq!(
            parsed.repeats, None,
            "the flag stays optional at parse time"
        );
        assert_eq!(
            resolve_repeats(&parsed),
            1,
            "deterministic pipeline defaults to one repeat"
        );
        let zero =
            parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--repeats", "0"])).unwrap();
        assert_eq!(resolve_repeats(&zero), 1, "zero clamps to one repeat");
        let five =
            parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--repeats", "5"])).unwrap();
        assert_eq!(resolve_repeats(&five), 5);
    }

    #[test]
    fn run_args_parse_the_no_score_opt_out() {
        let parsed = parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--no-score"])).unwrap();
        assert!(parsed.no_score, "--no-score opts out of the score card");
        let parsed = parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli"])).unwrap();
        assert!(!parsed.no_score, "scoring is on by default");
    }

    #[test]
    fn run_args_parse_the_json_events_opt_in() {
        let parsed =
            parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--json-events"])).unwrap();
        assert!(
            parsed.json_events,
            "--json-events opts into the event stream"
        );
        let parsed = parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli"])).unwrap();
        assert!(!parsed.json_events, "the event stream stays off by default");
    }

    #[test]
    fn run_args_parse_the_owner_flag_with_terminal_default() {
        let parsed = parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli"])).unwrap();
        assert_eq!(
            resolve_owner(&parsed),
            anymatter_eval::run_card::CardOwner::Terminal,
            "runs started by hand are terminal runs"
        );
        let parsed =
            parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--owner", "gui"])).unwrap();
        assert_eq!(
            resolve_owner(&parsed),
            anymatter_eval::run_card::CardOwner::Gui
        );
        let err = parse_run_args(&arg_vec(&["dir", "--owner", "bot"])).unwrap_err();
        assert!(err.contains("--owner must be terminal or gui"), "{err}");
        let err = parse_run_args(&arg_vec(&["dir", "--owner"])).unwrap_err();
        assert!(err.contains("--owner needs"), "{err}");
    }

    #[test]
    fn run_usage_advertises_the_no_score_flag() {
        assert!(RUN_USAGE.contains("--no-score"));
        assert!(RUN_USAGE.contains("--json-events"));
        assert!(RUN_USAGE.contains("--with-drawer"));
        assert!(RUN_USAGE.contains("--owner"));
    }

    #[test]
    fn run_args_drawer_is_opt_in() {
        let parsed = parse_run_args(&arg_vec(&["north"])).unwrap();
        assert!(!parsed.with_drawer, "default runs leave the drawer locked");
        let parsed = parse_run_args(&arg_vec(&["north", "--with-drawer"])).unwrap();
        assert!(parsed.with_drawer, "--with-drawer opens the drawer");
    }

    #[test]
    fn score_args_require_run_and_manifest() {
        let parsed = parse_score_args(&arg_vec(&["runs/a.json"])).unwrap();
        assert!(parsed.manifest_path.is_none());
        let err = parse_score_args(&arg_vec(&["--manifest"])).unwrap_err();
        assert!(err.contains("--manifest needs"));
        let err = parse_score_args(&arg_vec(&[
            "runs/a.json",
            "runs/b.json",
            "--manifest",
            "m.db",
        ]))
        .unwrap_err();
        assert!(err.contains("exactly one run-record path"));
    }

    #[test]
    fn score_args_accept_all_flags() {
        let parsed = parse_score_args(&arg_vec(&[
            "runs/a.json",
            "--manifest",
            "scenarios/x/manifest_eval.db",
            "--compare",
            "runs/b.json",
            "--draws",
            "500",
            "--out",
            "reports/card.txt",
        ]))
        .unwrap();
        assert_eq!(parsed.run_path.as_deref(), Some("runs/a.json"));
        assert_eq!(
            parsed.manifest_path.as_deref(),
            Some("scenarios/x/manifest_eval.db")
        );
        assert_eq!(parsed.compare_path.as_deref(), Some("runs/b.json"));
        assert_eq!(parsed.draws, Some(500));
        assert_eq!(parsed.out_path.as_deref(), Some("reports/card.txt"));
        assert_eq!(
            parse_score_args(&arg_vec(&["r.json", "--manifest", "m.db"]))
                .unwrap()
                .draws,
            None,
            "unspecified draws fall back to the fixed default at command time"
        );
    }

    #[test]
    fn run_args_reject_unknown_phase_flag_and_value() {
        let err = parse_run_args(&arg_vec(&[
            "dir",
            "--cli",
            "/bin/cli",
            "--timeout-nonsense-secs",
            "5",
        ]))
        .unwrap_err();
        assert!(err.contains("unknown timeout phase 'nonsense'"));
        let err = parse_run_args(&arg_vec(&[
            "dir",
            "--cli",
            "/bin/cli",
            "--timeout-ask-secs",
        ]))
        .unwrap_err();
        assert!(err.contains("--timeout-ask-secs needs"));
        let err =
            parse_run_args(&arg_vec(&["dir", "--cli", "/bin/cli", "--wat", "x"])).unwrap_err();
        assert!(err.contains("unknown flag --wat"));
        let err = parse_run_args(&arg_vec(&["dir", "dir2", "--cli", "/bin/cli"])).unwrap_err();
        assert!(err.contains("exactly one scenario directory"));
    }
}
