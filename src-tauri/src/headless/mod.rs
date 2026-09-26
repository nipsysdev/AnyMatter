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

pub use crate::import::{import_mbox, MailboxKind};
pub use crate::store::Store;
pub use ask::{ask_envelope, AskEnvelope};
pub use labels::{eval_labels_snapshot, LabelsDoc, Versions};
pub use model::{EndpointSlot, EndpointStatus, ModelEndpoint};
pub use pipeline::{PipelineRunner, PipelineState};
pub use seed::{seed_sender_facts, SeedDoc, SenderClassSeed};

use std::path::Path;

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
    HealthDoc {
        schema_version: 1,
        store: StoreHealth {
            active: store_status.active,
            messages: store_status.messages,
        },
        model: ModelHealth {
            configured: env_configured || endpoint.and_then(|e| e.base_url()).is_some(),
            base_url: endpoint.and_then(|e| e.base_url()).map(str::to_string),
            model: endpoint.and_then(|e| e.model()).map(str::to_string),
            healthy: endpoint
                .and_then(|e| e.base_url())
                .map(|base| probe_healthy(base, ""))
                .unwrap_or(false),
            warming: matches!(
                status,
                EndpointStatus::Warming | EndpointStatus::Confirming { .. }
            ),
        },
        versions: labels::Versions::current(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
