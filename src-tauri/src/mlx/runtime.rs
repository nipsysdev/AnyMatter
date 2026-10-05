//! Runtime resolution (env-driven): external base URL vs SwiftLM sidecar spawn.

use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use super::{set_phase, MlxPhase};

// Re-exported at the historical module path for existing importers; the
// names without in-crate users are kept for path stability.
#[allow(unused_imports)]
pub use anymatter_door::runtime::{
    runtime_config, FrontDoor, Runtime, ASK_LOCK, BUSY_LOCK, CLAIMS_LOCK, DEFAULT_MODEL,
    SPAWN_LOCK, WELL_KNOWN_PORT,
};

// Bundled SwiftLM sidecar artifact (staged by scripts/build-swift.sh). The
// `mlx.metallib` ships in the same resource dir and is located by the binary
// via CWD — see `frontdoor`.
const SIDECAR_RESOURCE: &str = "resources/swiftlm";

pub(super) fn resolve_sidecar(app: &AppHandle, cfg: &Runtime) -> Option<(PathBuf, String)> {
    let Runtime::Sidecar { model, sidecar } = cfg else {
        return None;
    };
    match sidecar_path(app, sidecar) {
        Ok(bin) => Some((bin, model.clone())),
        Err(e) => {
            set_phase(app, false, MlxPhase::Failed, e);
            None
        }
    }
}

/// The sidecar binary to run: the env override when set, otherwise the
/// bundled resource. Pure resolution — no phase emission — so the
/// startup sweep can share it.
pub(super) fn sidecar_path(app: &AppHandle, sidecar: &Option<PathBuf>) -> Result<PathBuf, String> {
    match sidecar.clone() {
        Some(p) => Ok(p),
        None => resource_sidecar(app),
    }
}

fn resource_sidecar(app: &AppHandle) -> Result<PathBuf, String> {
    let path = app
        .path()
        .resolve(SIDECAR_RESOURCE, tauri::path::BaseDirectory::Resource)
        .map_err(|e| format!("bundled SwiftLM sidecar not found: {e}"))?;
    // Log the resolved path + existence so prod resource-resolution issues are
    // diagnosable from the terminal / log.
    let exists = path.exists();
    eprintln!(
        "[anymatter] swiftlm sidecar -> {} (exists={exists})",
        path.display()
    );
    Ok(path)
}
