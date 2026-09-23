//! Semantic message embeddings via multilingual-e5-small, all inference
//! local (ONNX Runtime, no network at runtime).
//!
//! The e5 task prefixes ("query: "/"passage: ") are applied inside this
//! module — call sites always pass raw text and never prepend anything.

mod chunker;
mod embedder;
mod fastembed_model;
mod sha256;

pub use chunker::passages_for_email;
pub use embedder::{
    embedder_source, resolve_model_dir, EmbedError, Embedder, EmbedderSource, FakeEmbedder,
    ENV_MODEL_DIR, MODEL_DIR_NAME,
};
pub use fastembed_model::{FastEmbedEmbedder, E5_DIMS};

/// Env mutation is process-global: tests that touch ENV_MODEL_DIR
/// serialize on this lock so parallel test threads never see each
/// other's values.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
