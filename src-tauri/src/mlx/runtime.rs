//! Runtime resolution (env-driven): external base URL vs SwiftLM sidecar spawn.

use std::io;
use std::net::TcpListener;
use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use super::{set_phase, MlxPhase};

pub(crate) const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-4bit";
// Bundled SwiftLM sidecar artifact (staged by scripts/build-swift.sh). The
// `mlx.metallib` ships in the same resource dir and is located by the binary
// via CWD — see `spawn_server`.
const SIDECAR_RESOURCE: &str = "resources/swiftlm";

pub(crate) enum Runtime {
    External {
        base_url: String,
    },
    /// Spawn a SwiftLM sidecar: the bundled binary in prod, or the binary at
    /// `sidecar` when overridden via ANYMATTER_MLX_SIDECAR (dev).
    Sidecar {
        model: String,
        sidecar: Option<PathBuf>,
    },
}

pub(crate) fn runtime_config() -> Runtime {
    if let Ok(base) = std::env::var("ANYMATTER_MLX_BASE_URL") {
        let base = base.trim().trim_end_matches('/').to_string();
        return Runtime::External { base_url: base };
    }
    let model = std::env::var("ANYMATTER_MLX_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string());
    let sidecar = std::env::var("ANYMATTER_MLX_SIDECAR")
        .ok()
        .map(PathBuf::from);
    Runtime::Sidecar { model, sidecar }
}

pub(super) fn resolve_sidecar(app: &AppHandle, cfg: &Runtime) -> Option<(PathBuf, String)> {
    let Runtime::Sidecar { model, sidecar } = cfg else {
        return None;
    };
    let bin = match sidecar.clone() {
        Some(p) => p,
        None => match resource_sidecar(app) {
            Ok(p) => p,
            Err(e) => {
                set_phase(app, false, MlxPhase::Failed, e);
                return None;
            }
        },
    };
    Some((bin, model.clone()))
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

pub(crate) fn free_port() -> io::Result<u16> {
    let l = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}
