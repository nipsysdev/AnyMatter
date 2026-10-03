//! Tauri command surface: a thin bridge over the engine module. The
//! webview owns every JSON contract (additive law mirrored in TS);
//! this side only locates/spawns/stops the engine process.

pub mod engine;
pub mod runner;

use std::sync::Mutex;
use std::time::Duration;

use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use crate::engine::CmdOutcome;
use crate::runner::RunHandle;

/// SIGTERM→SIGKILL grace for a user stop.
const STOP_GRACE: Duration = Duration::from_secs(3);

pub struct RunnerState {
    active: Mutex<Option<RunHandle>>,
}

impl RunnerState {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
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
        self.live_run().is_some()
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
    let bin = engine::ensure_engine_built()?;
    Ok(engine::run_cmd(&bin, &args))
}

#[tauri::command]
async fn run_start(
    scenario: String,
    on_event: tauri::ipc::Channel<String>,
    state: tauri::State<'_, RunnerState>,
) -> Result<(), String> {
    if state.has_live_run() {
        return Err("a run is already active".into());
    }
    // Resolve + spawn off the main thread: a cold engine build takes
    // minutes and must not freeze the window.
    let spawned = tauri::async_runtime::spawn_blocking(move || {
        let bin = engine::ensure_engine_built()?;
        runner::spawn_run(
            &bin,
            &engine::eval_root(),
            &["run", &scenario, "--json-events"],
            move |line| {
                // Best effort: a closed webview must not stall the engine.
                let _ = on_event.send(line.to_string());
            },
        )
        .map_err(|e| format!("failed to spawn the engine: {e}"))
    })
    .await
    .map_err(|e| format!("run start task failed: {e}"))??;

    // Two starts can race inside the blocking task; the first live
    // handle wins and the loser is torn down immediately.
    let mut active = state.active.lock().expect("runner state lock");
    match active.as_ref() {
        Some(existing) if !existing.is_finished() => {
            drop(active);
            spawned.stop(STOP_GRACE);
            Err("a run is already active".into())
        }
        _ => {
            *active = Some(spawned);
            Ok(())
        }
    }
}

#[tauri::command]
fn run_stop(state: tauri::State<RunnerState>) -> Result<bool, String> {
    match state.live_run() {
        Some(handle) => {
            handle.stop(STOP_GRACE);
            Ok(true)
        }
        None => Ok(false),
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(RunnerState::new())
        .invoke_handler(tauri::generate_handler![
            engine_ensure_built,
            engine_cmd,
            run_start,
            run_stop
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
            if let RunEvent::ExitRequested { .. } = event {
                let state = app.state::<RunnerState>();
                if let Some(handle) = state.live_run() {
                    handle.kill_now();
                }
            }
        });
}
