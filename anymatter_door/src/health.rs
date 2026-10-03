//! /health probing: one-shot checks.

use std::time::Duration;

/// One-shot health check used by `try_adopt` to validate a pidfile claim before
/// trusting it (defends against recycled PIDs / a stranger process on the port).
pub fn probe_healthy(base: &str, expected_model: &str) -> bool {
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

pub fn read_model_id(base: &str) -> Option<String> {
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
    use crate::tests::{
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
        // Only status "ok" counts as healthy; any other status string
        // (e.g. "healthy") must not pass.
        let port = spawn_fake_server(HEALTH_STATUS_HEALTHY);
        let base = format!("http://127.0.0.1:{port}");
        assert!(!probe_healthy(&base, TEST_MODEL));
        assert!(!probe_healthy(&base, ""));
    }
}
