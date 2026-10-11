//! Tauri command surface: a thin bridge over the engine module. The
//! webview owns every JSON contract (additive law mirrored in TS);
//! this side only locates/spawns/stops the engine process.

pub mod engine;
pub mod runcards;
pub mod runner;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use crate::engine::CmdOutcome;
use crate::runner::RunHandle;

/// SIGTERM→SIGKILL grace for engine teardown, on a user stop and in
/// the startup sweep alike.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// How long the exit watcher waits for a mid-start spawn to become
/// stoppable before the app exits anyway.
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(20);

/// The read-only engine subcommands the bridge may run. `run` is
/// deliberately absent: live runs go through run_start so the app
/// owns the process group and the single-run gate.
const READ_ONLY_SUBCOMMANDS: [&str; 5] = ["scenarios", "runs", "report", "trend", "compare"];

pub struct RunnerState {
    active: Mutex<Option<RunHandle>>,
    /// Claimed before the blocking spawn task launches and cleared
    /// when its outcome lands — a close or stop in that window
    /// (which spans a possibly minutes-long cold build) must find
    /// something to act on.
    starting: AtomicBool,
    /// A stop requested while starting applies the moment the handle
    /// exists.
    stop_pending: AtomicBool,
}

impl RunnerState {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            starting: AtomicBool::new(false),
            stop_pending: AtomicBool::new(false),
        }
    }

    fn live_run(&self) -> Option<RunHandle> {
        let mut active = self.active.lock().expect("runner state lock");
        match active.take() {
            Some(handle) if !handle.is_finished() => {
                *active = Some(handle);
                active.clone()
            }
            // A finished handle is indistinguishable from no run.
            _ => None,
        }
    }

    fn has_live_run(&self) -> bool {
        self.starting.load(Ordering::SeqCst) || self.live_run().is_some()
    }
}

impl Default for RunnerState {
    fn default() -> Self {
        Self::new()
    }
}

#[tauri::command]
async fn engine_ensure_built() -> Result<String, String> {
    engine::ensure_engine_built().map(|path| path.display().to_string())
}

#[tauri::command]
async fn engine_cmd(args: Vec<String>) -> Result<CmdOutcome, String> {
    let Some(subcommand) = args.first() else {
        return Err("no engine subcommand given".into());
    };
    if !READ_ONLY_SUBCOMMANDS.contains(&subcommand.as_str()) {
        return Err(format!(
            "'{subcommand}' is not a read-only engine command; live runs go through run_start"
        ));
    }
    let bin = engine::ensure_engine_built()?;
    Ok(engine::run_cmd(&bin, &args))
}

/// The refusal when a live card occupies the shared runs dir, or None
/// when a start may proceed. Read before claiming the starting slot
/// and again right before the spawn: the engine build in between can
/// take minutes, and a run started elsewhere meanwhile must win.
fn card_gate_error(dir: &Path, now_ms: u64) -> Option<String> {
    let cards = runcards::read_cards(dir, now_ms);
    runcards::first_alive(&cards, now_ms).map(runcards::active_run_error)
}

#[tauri::command]
async fn run_start(
    scenario: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, RunnerState>,
) -> Result<(), String> {
    // Check the live run first, then claim the starting slot: an
    // early return after claiming would leak the claim and wedge
    // every later start (and the app's exit path).
    if state.live_run().is_some() {
        return Err("a run is already active".into());
    }
    // A run started outside this app (terminal, agent) writes a live
    // card even though the GUI holds no process handle for it — it
    // blocks a second engine just the same.
    if let Some(error) = card_gate_error(&runcards::runs_dir(), runcards::now_ms()) {
        return Err(error);
    }
    if state
        .starting
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("a run is already active".into());
    }

    // Resolve + spawn off the main thread: a cold engine build takes
    // minutes and must not freeze the window.
    let spawned = tauri::async_runtime::spawn_blocking(move || {
        let bin = engine::ensure_engine_built()?;
        if let Some(error) = card_gate_error(&runcards::runs_dir(), runcards::now_ms()) {
            return Err(error);
        }
        runner::spawn_run(
            &bin,
            &engine::eval_root(),
            // --json-events keeps the engine's card event tail fed;
            // stdout itself is a null sink, the engine tees the lines
            // into the card regardless.
            &["run", &scenario, "--owner", "gui", "--json-events"],
            move |outcome| {
                // The GUI-owned run's end story: exit outcome + stderr
                // tail, straight from the process plumbing.
                let _ = app.emit(runcards::OWNED_ENDED_EVENT, outcome);
            },
        )
        .map_err(|e| format!("failed to spawn the engine: {e}"))
    })
    .await
    .map_err(|e| format!("run start task failed: {e}"));

    let handle = match spawned {
        Ok(Ok(handle)) => handle,
        Ok(Err(e)) | Err(e) => {
            state.starting.store(false, Ordering::SeqCst);
            // A stop registered during the failed start must not leak
            // into the next one.
            state.stop_pending.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };

    // A stop that arrived mid-start applies now.
    if state.stop_pending.swap(false, Ordering::SeqCst) {
        handle.stop(STOP_GRACE);
    }
    *state.active.lock().expect("runner state lock") = Some(handle);
    // Clear the claim only once the handle is stored: no window where
    // neither `starting` nor `active` reports the run.
    state.starting.store(false, Ordering::SeqCst);
    Ok(())
}

/// The startup sweep's kill targets: live gui-owned cards that carry
/// the engine's pid. Terminal-owned cards are never targets — the GUI
/// does not own that process — and a stale card is a dead run.
fn orphan_kill_targets(cards: &[runcards::RunCard], now_ms: u64) -> Vec<(String, i32)> {
    cards
        .iter()
        .filter(|card| card.owner == "gui" && card.pid.is_some() && card.is_alive(now_ms))
        .map(|card| (card.run_id.clone(), card.pid.unwrap_or_default() as i32))
        .collect()
}

/// Startup sweep: an owned card with a fresh heartbeat names an engine
/// this process never spawned — the orphan of a prior app instance (a
/// rebuild kills the app, the engine's own process group survives). A
/// GUI-spawned engine leads its own process group, so only a pid that
/// is its own group's leader is killed: a pid sharing a terminal's
/// group is never signalled, and its card falls to the staleness
/// rules. A dead pid skips the kill outright — its card is a
/// staleness-rule matter too.
pub fn sweep_orphaned_gui_runs(dir: &Path, now_ms: u64) {
    for (run_id, pid) in orphan_kill_targets(&runcards::read_cards(dir, now_ms), now_ms) {
        // getpgid fails on a dead pid and differs on a group member,
        // so this one check is both the liveness probe and the
        // leader gate.
        if unsafe { libc::getpgid(pid) } != pid {
            continue;
        }
        let dir = dir.to_path_buf();
        runner::stop_group(pid, STOP_GRACE, move || {
            let _ = std::fs::remove_file(runcards::card_path(&dir, &run_id));
        });
    }
}

#[tauri::command]
fn run_stop(state: tauri::State<RunnerState>) -> Result<bool, String> {
    // Stop kills the engine process group. When the model sidecar was
    // adopted from the shared front door (another app owns it), the
    // group kill cannot reach it — it idles out via the door's reap
    // window instead. Door-spawned sidecars die with the engine.
    if let Some(handle) = state.live_run() {
        handle.stop(STOP_GRACE);
        return Ok(true);
    }
    // Nothing stoppable yet, but a spawn is in flight — register the
    // intent so the handle is stopped the instant it exists.
    if state.starting.load(Ordering::SeqCst) {
        state.stop_pending.store(true, Ordering::SeqCst);
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
fn run_status(state: tauri::State<RunnerState>) -> Result<bool, String> {
    Ok(state.has_live_run())
}

/// The current card list, called by the webview on mount/reload —
/// the poller only pushes changes to whoever is listening now.
#[tauri::command]
fn live_run_cards() -> Vec<runcards::RunCard> {
    let now = runcards::now_ms();
    runcards::read_cards(&runcards::runs_dir(), now)
}

pub fn run() {
    tauri::Builder::default()
        .manage(RunnerState::new())
        .setup(|app| {
            // An orphan of a prior app instance still runs with a
            // fresh card on the whiteboard; stop it before anything
            // reads the dir as truth.
            sweep_orphaned_gui_runs(&runcards::runs_dir(), runcards::now_ms());
            // Leftovers of runs that died more than a day ago never
            // come back; sweep them before anything reads the dir.
            runcards::sweep_stale_cards(&runcards::runs_dir(), runcards::now_ms());
            runcards::start_poller(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            engine_ensure_built,
            engine_cmd,
            run_start,
            run_stop,
            run_status,
            live_run_cards
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.app_handle().state::<RunnerState>();
                if state.has_live_run() {
                    api.prevent_close();
                    let _ = window.emit("close-requested-while-running", ());
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("tauri app builds")
        .run(|app, event| {
            if let RunEvent::ExitRequested { code, api, .. } = event {
                let state = app.state::<RunnerState>();
                if !state.has_live_run() {
                    return;
                }
                // A spawn may still be mid-build with nothing to kill
                // yet; hold the exit open until it becomes stoppable
                // (bounded), so no engine outlives the app.
                api.prevent_exit();
                state.stop_pending.store(true, Ordering::SeqCst);
                if let Some(handle) = state.live_run() {
                    handle.kill_now();
                }
                // Note: when a door-adopted sidecar inherits the
                // engine's stderr, the drain-bound terminal line can
                // lag; the bounded watcher exits anyway and the app's
                // own death closes what pipes remain.
                let app_handle = app.clone();
                std::thread::spawn(move || {
                    let deadline = std::time::Instant::now() + EXIT_DRAIN_TIMEOUT;
                    while app_handle.state::<RunnerState>().has_live_run()
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    std::process::exit(code.unwrap_or(0));
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempRunsDir(PathBuf);

    impl TempRunsDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "anymatter-eval-gui-gate-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("temp runs dir created");
            TempRunsDir(path)
        }
    }

    impl Drop for TempRunsDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_card(dir: &Path, run_id: &str, alive_at_unix_ms: u64) {
        write_card_as(dir, run_id, "terminal", alive_at_unix_ms, None);
    }

    fn write_card_as(
        dir: &Path,
        run_id: &str,
        owner: &str,
        alive_at_unix_ms: u64,
        pid: Option<u32>,
    ) {
        let mut card = serde_json::json!({
            "schema": runcards::CARD_SCHEMA,
            "v": runcards::CARD_VERSION,
            "run_id": run_id,
            "scenario": "northlight-machine",
            "owner": owner,
            "started_at_unix_ms": alive_at_unix_ms - 60_000,
            "alive_at_unix_ms": alive_at_unix_ms,
            "repeats": 1,
            "repeat": 1,
            "phase": "extracting",
            "done": 0,
            "total": 149,
            "rate_per_sec": 0.0,
            "eta_ms": null,
            "elapsed_ms": 0,
            "events": [],
        });
        if let Some(pid) = pid {
            card["pid"] = serde_json::json!(pid);
        }
        std::fs::write(dir.join(format!("{run_id}.json")), card.to_string()).expect("card written");
    }

    #[test]
    fn the_card_gate_opens_on_an_empty_dir_and_closes_on_a_live_card() {
        let dir = TempRunsDir::new("gate");
        let now = runcards::now_ms();
        assert!(
            card_gate_error(&dir.0, now).is_none(),
            "no cards, a start may proceed"
        );

        write_card(&dir.0, "terminal-run", now - 5_000);
        let error = card_gate_error(&dir.0, now).expect("a live card blocks the start");
        assert!(error.contains("already active"));
        assert!(error.contains("terminal"));
    }

    #[test]
    fn the_card_gate_recheck_ignores_cards_that_died_during_the_build() {
        let dir = TempRunsDir::new("gate-recheck");
        let now = runcards::now_ms();
        write_card(&dir.0, "died-while-building", now - 40_000);
        assert!(
            card_gate_error(&dir.0, now).is_none(),
            "a card gone stale mid-build must not block the spawn"
        );
    }

    #[test]
    fn the_sweep_targets_only_live_gui_cards_that_carry_a_pid() {
        let dir = TempRunsDir::new("sweep-targets");
        let now = runcards::now_ms();

        let targets = || orphan_kill_targets(&runcards::read_cards(&dir.0, now), now);
        assert!(targets().is_empty(), "empty dir");

        write_card_as(&dir.0, "foreign", "terminal", now - 1_000, Some(4242));
        assert!(
            targets().is_empty(),
            "a terminal-owned run is never the GUI's to kill"
        );

        write_card_as(&dir.0, "pidless-own", "gui", now - 1_000, None);
        assert!(
            targets().is_empty(),
            "a card without a pid names no process to kill"
        );

        write_card_as(&dir.0, "dead-own", "gui", now - 40_000, Some(4242));
        assert!(
            targets().is_empty(),
            "a stale card is a dead run, not a kill target"
        );

        write_card_as(&dir.0, "live-own", "gui", now - 1_000, Some(4242));
        assert_eq!(targets(), vec![("live-own".into(), 4242)]);
    }
}
