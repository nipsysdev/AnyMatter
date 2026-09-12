//! The headless facade: the app-maintained, agent-facing surface the
//! anymatter-cli MCP server is a thin shell over. Everything here is
//! synchronous; callers run it inside spawn_blocking. The synthetic
//! eval harness is the first consumer.
//!
//! PRIVACY: errors and logs are fixed codes and counts only — never
//! message-derived text. The labels document is the deliberate
//! exception: it leaves the process only through the tool channel.

pub mod ask;
pub mod labels;
pub mod model;
pub mod pipeline;

pub use crate::import::import_mbox;
pub use ask::ask_envelope;
pub use labels::eval_labels_snapshot;
pub use model::ModelEndpoint;
pub use pipeline::PipelineRunner;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::mlx::health::probe_healthy;
use crate::store::Store;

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
}

#[derive(Clone, Debug, Serialize)]
pub struct HealthDoc {
    pub schema_version: u32,
    pub store: StoreHealth,
    pub model: ModelHealth,
    pub versions: labels::Versions,
}

pub fn health_snapshot(store: &Store, endpoint: &ModelEndpoint) -> HealthDoc {
    let status = store.status();
    HealthDoc {
        schema_version: 1,
        store: StoreHealth {
            active: status.active,
            messages: status.messages,
        },
        model: ModelHealth {
            configured: endpoint.base_url().is_some(),
            base_url: endpoint.base_url().map(str::to_string),
            model: endpoint.model().map(str::to_string),
            healthy: endpoint
                .base_url()
                .map(|base| probe_healthy(base, ""))
                .unwrap_or(false),
        },
        versions: labels::Versions::current(),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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
        let doc = health_snapshot(&store, &ModelEndpoint::None);
        assert_eq!(doc.schema_version, 1);
        assert!(doc.store.active);
        assert_eq!(doc.store.messages, 0);
        assert!(!doc.model.configured);
        assert_eq!(doc.model.base_url, None);
        assert!(!doc.model.healthy);
        assert_eq!(doc.versions, labels::Versions::current());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
