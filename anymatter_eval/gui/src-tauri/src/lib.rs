//! Tauri command surface: a thin bridge over the engine module. The
//! webview owns every JSON contract (additive law mirrored in TS);
//! this side only locates/spawns/stops the engine process.

pub mod engine;
pub mod runcards;
pub mod runner;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use crate::engine::CmdOutcome;
use crate::runner::RunHandle;

/// SIGTERM→SIGKILL grace for a user stop.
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
    let now = runcards::now_ms();
    let cards = runcards::read_cards(&runcards::runs_dir(), now);
    if let Some(card) = runcards::first_alive(&cards, now) {
        return Err(runcards::active_run_error(card));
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
        runner::spawn_run(
            &bin,
            &engine::eval_root(),
            &["run", &scenario, "--owner", "gui"],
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
