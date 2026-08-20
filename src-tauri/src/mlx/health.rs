//! /health probing: one-shot checks and the readiness poll loop.

use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::{emit_now, set_phase, MlxPhase, MlxServer};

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

/// One-shot health check used by `try_adopt` to validate a pidfile claim before
/// trusting it (defends against recycled PIDs / a stranger process on the port).
pub(super) fn probe_healthy(base: &str, expected_model: &str) -> bool {
    read_health(base)
        .map(|v| {
            // SwiftLM reports status "ok" once the model is loaded.
            let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
            if status != "ok" {
                return false;
            }
            if !expected_model.is_empty()
                && v.get("model").and_then(|m| m.as_str()).unwrap_or("") != expected_model
            {
                return false;
            }
            true
        })
        .unwrap_or(false)
}

fn read_model_id(base: &str) -> Option<String> {
    let v = read_health(base)?;
    v.get("model").and_then(|m| m.as_str()).map(String::from)
}

fn read_health(base: &str) -> Option<serde_json::Value> {
    let resp = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(2))
        .call()
        .ok()?;
    if resp.status() != 200 {
        return None;
    }
    resp.into_json::<serde_json::Value>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mlx::tests::{
        spawn_fake_server, HEALTH_OK_TEST_MODEL, HEALTH_STATUS_HEALTHY, TEST_MODEL,
    };

    // ---- health probes ----

    #[test]
    fn read_health_and_probe_healthy_ok_with_matching_model() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let base = format!("http://127.0.0.1:{port}");
        let v = read_health(&base).expect("/health is readable JSON");
        assert_eq!(v["status"], "ok");
        assert_eq!(v["model"], TEST_MODEL);
        assert!(probe_healthy(&base, TEST_MODEL));
        // Empty expected model = status-only check (the wait_healthy path).
        assert!(probe_healthy(&base, ""));
    }

    #[test]
    fn probe_healthy_false_on_model_mismatch() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let base = format!("http://127.0.0.1:{port}");
        assert!(!probe_healthy(&base, "other-model"));
    }

    #[test]
    fn probe_healthy_rejects_status_healthy() {
        // Post-cleanup SwiftLM contract: only "ok" counts; "healthy" was the
        // old mlx_vlm status and must no longer pass.
        let port = spawn_fake_server(HEALTH_STATUS_HEALTHY);
        let base = format!("http://127.0.0.1:{port}");
        assert!(!probe_healthy(&base, TEST_MODEL));
        assert!(!probe_healthy(&base, ""));
    }
}
