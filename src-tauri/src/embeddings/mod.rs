//! Semantic message embeddings via multilingual-e5-small, all
//! inference local (ONNX Runtime). The only network the app performs
//! is the explicit first-run model fetch (`fetch`) into the app-data
//! cache — inference itself never touches the network.
//!
//! The e5 task prefixes ("query: "/"passage: ") are applied inside this
//! module — call sites always pass raw text and never prepend anything.

mod chunker;
mod embedder;
mod fastembed_model;
mod fetch;
mod sha256;

pub use chunker::passages_for_email;
pub use embedder::{
    embedder_source, model_resolution, open_embedder, EmbedError, Embedder, EmbedderSource,
    FakeEmbedder, ModelResolution, ENV_MODEL_DIR, MODEL_DIR_NAME,
};
pub use fastembed_model::{FastEmbedEmbedder, E5_DIMS};
pub use fetch::{ensure_model, FetchError, FetchOutcome, PINNED_TOTAL_BYTES};

/// The one model home under an app-data root: every current and
/// future embedder (and the dims-migration story) resolves its cache
/// under this path instead of re-joining "models".
pub fn models_home(app_data: &std::path::Path) -> std::path::PathBuf {
    app_data.join("models")
}

/// The app's model cache under the resolved data dir — the one
/// derivation shared by the ask path and the embedding sweep (both
/// would otherwise re-spell `models_home(&paths::data_dir(..))`).
pub fn app_models_home(app: &tauri::AppHandle) -> std::path::PathBuf {
    models_home(&crate::paths::data_dir(app))
}

/// Env mutation is process-global: tests that touch ENV_MODEL_DIR
/// serialize on this lock so parallel test threads never see each
/// other's values.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
