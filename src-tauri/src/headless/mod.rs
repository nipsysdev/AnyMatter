//! The headless facade: the app-maintained, agent-facing surface the
//! anymatter-cli MCP server is a thin shell over. Everything here is
//! synchronous; callers run it inside spawn_blocking. The synthetic
//! eval harness is the first consumer.
//!
//! The additive-only versioning policy applies to all six tool result
//! shapes (ingest report, pipeline started, pipeline status, ask
//! envelope, labels document, health document): `schema_version`
//! bumps only on breaking shape change — new fields keep the version.
//!
//! Library code logs under [anymatter:cli] because the CLI is
//! headless's only consumer today.
//!
//! PRIVACY: errors and logs are fixed codes and counts only — never
//! message-derived text. The labels document is the deliberate
//! exception: it leaves the process only through the tool channel.

pub(crate) mod ask;
pub(crate) mod labels;
pub(crate) mod model;
pub(crate) mod pipeline;
pub(crate) mod seed;
pub(crate) mod store_lock;

pub use crate::import::{import_mbox, MailboxKind};
pub use crate::store::Store;
pub use ask::{ask_envelope, AskEnvelope};
pub use labels::{eval_labels_snapshot, LabelsDoc, Versions};
pub use model::{EndpointSlot, EndpointStatus, ModelEndpoint};
pub use pipeline::{PipelineRunner, PipelineState};
pub use seed::{seed_sender_facts, SeedDoc, SenderClassSeed};
pub use store_lock::{StoreLock, StoreLockError};

use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::mlx::health::probe_healthy;
use crate::store::now_unix_ms;

pub fn open_store(db_path: &Path) -> Result<Store, String> {
    let store = Store::new(db_path.to_path_buf());
    store.ensure_open(now_unix_ms()).map(|_| store)
}

#[derive(Clone, Debug, Serialize)]
pub struct StoreHealth {
    pub active: bool,
    pub messages: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelHealth {
    pub configured: bool,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub healthy: bool,
    /// True while resolution or the spawned sidecar's health wait is
    /// still running.
    pub warming: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct HealthDoc {
    pub schema_version: u32,
    pub store: StoreHealth,
    pub model: ModelHealth,
    pub versions: labels::Versions,
}

pub fn health_snapshot(store: &Store, status: &EndpointStatus, env_configured: bool) -> HealthDoc {
    let store_status = store.status();
    let endpoint = match status {
        EndpointStatus::Ready { endpoint } | EndpointStatus::Confirming { endpoint } => {
            Some(endpoint)
        }
        EndpointStatus::Warming | EndpointStatus::Unavailable(_) => None,
    };
    let base_url = endpoint.and_then(|e| e.base_url());
    let ready = matches!(status, EndpointStatus::Ready { .. });
    // A Ready endpoint answers both health fields from one /health GET
    // — two sequential probes with a 2s timeout each would double the
    // worst-case cost for the eval client's ~100ms polling loop.
    let probed = if ready {
        base_url.and_then(probe_health)
    } else {
        None
    };
    let model = match (status, endpoint) {
        (EndpointStatus::Ready { .. }, Some(endpoint)) => reported_model(endpoint, probed.as_ref()),
        _ => endpoint.and_then(|e| e.model()).map(str::to_string),
    };
    let healthy = if ready {
        probed.map(|(ok, _)| ok).unwrap_or(false)
    } else {
        base_url
            .map(|base| probe_healthy(base, ""))
            .unwrap_or(false)
    };
    HealthDoc {
        schema_version: 1,
        store: StoreHealth {
            active: store_status.active,
            messages: store_status.messages,
        },
        model: ModelHealth {
            configured: env_configured || endpoint.and_then(|e| e.base_url()).is_some(),
            base_url: endpoint.and_then(|e| e.base_url()).map(str::to_string),
            model,
            healthy,
            warming: matches!(
                status,
                EndpointStatus::Warming | EndpointStatus::Confirming { .. }
            ),
        },
        versions: labels::Versions::current(),
    }
}

/// One /health GET answering both health questions at once: the
/// status "ok" flag and the loaded model id (None when the document
/// carries none). None on fetch, HTTP, or parse failure.
fn probe_health(base: &str) -> Option<(bool, Option<String>)> {
    let resp = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(2))
        .call()
        .ok()?;
    if resp.status() != 200 {
        return None;
    }
    let doc: serde_json::Value = resp.into_json().ok()?;
    let ok = doc.get("status").and_then(|s| s.as_str()) == Some("ok");
    let model = doc
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::to_string);
    Some((ok, model))
}

/// The model id health reports, taken from the same probe result the
/// health flag uses. A Ready spawned sidecar's model can be stale —
/// when the resolve-time model-id read failed, the endpoint carried
/// the env config string as a fallback — so the probe's model wins
/// when it carries one, and the config value stands when the probe
/// failed or carried none. External endpoints probed at resolve
/// time; warming states keep their config-derived value.
fn reported_model(
    endpoint: &ModelEndpoint,
    probed: Option<&(bool, Option<String>)>,
) -> Option<String> {
    let served = probed.and_then(|(_, model)| model.as_deref());
    match endpoint {
        ModelEndpoint::Spawned { .. } => served
            .map(str::to_string)
            .or_else(|| endpoint.model().map(str::to_string)),
        _ => endpoint.model().map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::model::SidecarGuard;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn open_store_creates_and_opens_the_database() {
        let dir = crate::store::testutil::scratch("headless-open");
        let db = dir.join("anymatter.db");
        let store = open_store(&db).unwrap();
        assert!(store.with_conn(|_| 1).is_some());
        assert!(db.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_store_failure_is_a_fixed_error() {
        let dir = crate::store::testutil::scratch("headless-open-fail");
        let err = open_store(&dir.join("missing-dir").join("anymatter.db"));
        assert!(err.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_reports_unconfigured_model_and_versions() {
        let dir = crate::store::testutil::scratch("headless-health");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let doc = health_snapshot(
            &store,
            &EndpointStatus::Unavailable("model not configured"),
            false,
        );
        assert_eq!(doc.schema_version, 1);
        assert!(doc.store.active);
        assert_eq!(doc.store.messages, 0);
        assert!(!doc.model.configured);
        assert_eq!(doc.model.base_url, None);
        assert!(!doc.model.healthy);
        assert!(!doc.model.warming);
        assert_eq!(doc.versions, labels::Versions::current());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_reports_configured_while_warming() {
        let dir = crate::store::testutil::scratch("headless-health-warming");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let doc = health_snapshot(&store, &EndpointStatus::Warming, true);
        assert!(
            doc.model.configured,
            "env config exists during the warming window"
        );
        assert!(!doc.model.healthy);
        assert!(doc.model.warming);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_reports_warming_without_env_as_unconfigured() {
        let dir = crate::store::testutil::scratch("headless-health-warming-bare");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let doc = health_snapshot(&store, &EndpointStatus::Warming, false);
        assert!(!doc.model.configured);
        assert!(doc.model.warming);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_reports_configured_but_warming_during_health_wait() {
        let dir = crate::store::testutil::scratch("headless-health-confirming");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let status = EndpointStatus::Confirming {
            endpoint: std::sync::Arc::new(ModelEndpoint::External {
                base_url: "http://127.0.0.1:9".to_string(),
                model: "m".to_string(),
            }),
        };
        let doc = health_snapshot(&store, &status, true);
        assert!(doc.model.configured);
        assert_eq!(doc.model.base_url.as_deref(), Some("http://127.0.0.1:9"));
        assert!(!doc.model.healthy, "dead port probes unhealthy");
        assert!(doc.model.warming);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const RESOLVE_FALLBACK_MODEL: &str = "resolve-time-fallback";
    const SERVED_MODEL: &str = "actually-loaded-model";

    /// A spawned endpoint pointing at `base_url`, reporting the stale
    /// resolve-time fallback model; the detached guard holds no
    /// sidecar, so kill and drop are no-ops.
    fn spawned_status(base_url: String, confirming: bool) -> EndpointStatus {
        let endpoint = std::sync::Arc::new(ModelEndpoint::Spawned {
            base_url,
            model: RESOLVE_FALLBACK_MODEL.to_string(),
            guard: SidecarGuard::detached(),
        });
        if confirming {
            EndpointStatus::Confirming { endpoint }
        } else {
            EndpointStatus::Ready { endpoint }
        }
    }

    /// Minimal /health stand-in on an ephemeral port answering every
    /// request with a healthy document carrying `SERVED_MODEL` — a
    /// model id different from the endpoints' fallback value, so the
    /// assertions can tell probe value and fallback value apart.
    fn fake_spawned_health_server() -> u16 {
        let body = format!(r#"{{"status":"ok","model":"{SERVED_MODEL}"}}"#);
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake spawned health");
        let port = listener.local_addr().expect("local addr").port();
        thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(sock) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(sock);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if line.trim_end().is_empty() => break,
                        Ok(_) => {}
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    #[test]
    fn reported_model_prefers_probe_result_and_falls_back() {
        let spawned = ModelEndpoint::Spawned {
            base_url: "http://127.0.0.1:9".to_string(),
            model: RESOLVE_FALLBACK_MODEL.to_string(),
            guard: SidecarGuard::detached(),
        };
        let served = Some((true, Some(SERVED_MODEL.to_string())));
        assert_eq!(
            reported_model(&spawned, served.as_ref()),
            Some(SERVED_MODEL.to_string()),
            "a successful probe wins over the stale fallback"
        );
        assert_eq!(
            reported_model(&spawned, None),
            Some(RESOLVE_FALLBACK_MODEL.to_string()),
            "a failed probe keeps the config-derived value"
        );
        let served_without_model = Some((true, None));
        assert_eq!(
            reported_model(&spawned, served_without_model.as_ref()),
            Some(RESOLVE_FALLBACK_MODEL.to_string()),
            "a probe without a model id keeps the config-derived value"
        );
        let external = ModelEndpoint::External {
            base_url: "http://127.0.0.1:9".to_string(),
            model: RESOLVE_FALLBACK_MODEL.to_string(),
        };
        assert_eq!(
            reported_model(&external, served.as_ref()),
            Some(RESOLVE_FALLBACK_MODEL.to_string()),
            "external endpoints probed at resolve time and never re-probe"
        );
    }

    #[test]
    fn health_reports_spawned_probe_model_over_resolve_fallback() {
        let dir = crate::store::testutil::scratch("headless-health-probe");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let port = fake_spawned_health_server();
        let status = spawned_status(format!("http://127.0.0.1:{port}"), false);
        let doc = health_snapshot(&store, &status, true);
        assert_eq!(doc.model.model.as_deref(), Some(SERVED_MODEL));
        assert!(doc.model.healthy);
        assert!(!doc.model.warming);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_keeps_spawned_config_model_when_the_probe_fails() {
        let dir = crate::store::testutil::scratch("headless-health-probe-dead");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let status = spawned_status("http://127.0.0.1:9".to_string(), false);
        let doc = health_snapshot(&store, &status, true);
        assert_eq!(doc.model.model.as_deref(), Some(RESOLVE_FALLBACK_MODEL));
        assert!(!doc.model.healthy, "dead port probes unhealthy");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn health_keeps_config_model_while_confirming() {
        let dir = crate::store::testutil::scratch("headless-health-confirming-spawned");
        let store = open_store(&dir.join("anymatter.db")).unwrap();
        let port = fake_spawned_health_server();
        let status = spawned_status(format!("http://127.0.0.1:{port}"), true);
        let doc = health_snapshot(&store, &status, true);
        assert_eq!(
            doc.model.model.as_deref(),
            Some(RESOLVE_FALLBACK_MODEL),
            "the health wait has not confirmed the endpoint, so no re-probe"
        );
        assert!(doc.model.warming);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
