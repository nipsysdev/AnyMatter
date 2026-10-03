//! /health probing: the readiness poll loop.

use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::{emit_now, set_phase, MlxPhase, MlxServer};

pub use anymatter_door::health::{probe_healthy, read_model_id};

const SLOW_HINT: Duration = Duration::from_secs(180); // after this, show "still working"
const EXTERNAL_TIMEOUT: Duration = Duration::from_secs(60); // hard ceiling for external mode

/// Poll `{base}/health` until `status == "ok"` (model loaded), then mark
/// ready.
///
/// `has_child` is true when this app spawned the SwiftLM server process
/// itself; false in external mode, where ANYMATTER_MLX_BASE_URL points at a
/// server we did not spawn. With our own process we never false-fail on a
/// slow first run (model download): as long as it is alive we keep waiting
/// and, after a while, surface a "still working" hint. We only fail if the
/// process actually died. In external mode there is no process to watch, so
/// we apply a hard timeout instead.
pub(super) fn wait_healthy(app: &AppHandle, base: &str, has_child: bool) {
    set_phase(app, false, MlxPhase::Starting, "Loading model…");
    let start = Instant::now();
    let mut hinted = false;
    loop {
        if probe_healthy(base, "") {
            // Capture the loaded model id from /health for chat requests.
            if let Some(model) = read_model_id(base) {
                if let Some(s) = app.try_state::<MlxServer>() {
                    s.set_model(Some(model));
                }
            }
            if let Some(s) = app.try_state::<MlxServer>() {
                s.set_status(true, MlxPhase::Ready, "Ready");
            }
            emit_now(app);
            return;
        }

        if has_child && !app_try_child_alive(app) {
            set_phase(
                app,
                false,
                MlxPhase::Failed,
                "Server process exited during startup",
            );
            return;
        }
        if !has_child && start.elapsed() > EXTERNAL_TIMEOUT {
            set_phase(
                app,
                false,
                MlxPhase::Failed,
                "External server did not become healthy",
            );
            return;
        }
        if !hinted && start.elapsed() > SLOW_HINT {
            hinted = true;
            set_phase(
                app,
                false,
                MlxPhase::Starting,
                "Still loading the model (first run may download weights)…",
            );
        }

        thread::sleep(Duration::from_millis(500));
    }
}

/// True while the SwiftLM server process this app spawned is still running
/// (false in external mode, where no such process exists).
fn app_try_child_alive(app: &AppHandle) -> bool {
    app.try_state::<MlxServer>()
        .map(|s| s.child_alive())
        .unwrap_or(false)
}
