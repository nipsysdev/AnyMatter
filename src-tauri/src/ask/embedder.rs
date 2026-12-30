use crate::ask::router::{Action, RouterDecision};
use crate::embeddings::{embedder_source, Embedder, EmbedderSource};
use std::path::{Path, PathBuf};

/// Ask-stage query embedder: a separate instance from the backfill thread's (nothing
/// model-shaped crosses a thread boundary), resolved lazily and held for the ask's lifetime.
/// Every failure answers None and the search runs keyword-only — hybrid search never fails the
/// ask. PII law: only fixed codes reach logs.
pub(crate) struct AskEmbedder {
    resource_root: Option<PathBuf>,
    cache_root: Option<PathBuf>,
    embedder: Option<Box<dyn Embedder>>,
    resolved: bool,
}

impl AskEmbedder {
    pub(crate) fn new(resource_root: Option<&Path>, cache_root: Option<&Path>) -> Self {
        Self {
            resource_root: resource_root.map(Path::to_path_buf),
            cache_root: cache_root.map(Path::to_path_buf),
            embedder: None,
            resolved: false,
        }
    }

    /// The query vector for a term search, or None: the topic is the router's terms joined by spaces — the same
    /// words the keyword arm searches, minus the FTS quoting (quote syntax would pollute the embedding input);
    /// scope-only decisions stay keyword-shaped. Resolution is read-only: an incomplete model cache degrades to
    /// keyword-only — the download belongs to the backfill thread alone.
    pub(crate) fn query_vector(&mut self, decision: &RouterDecision) -> Option<Vec<f32>> {
        if decision.action != Action::Search || decision.terms.is_empty() {
            return None;
        }
        if !self.resolved {
            self.resolved = true;
            if let EmbedderSource::Available(embedder) =
                embedder_source(self.resource_root.as_deref(), self.cache_root.as_deref())
            {
                self.embedder = Some(embedder);
            }
        }
        let query = decision.terms.join(" ");
        match self.embedder.as_mut()?.embed_query(&query) {
            Ok(vector) => Some(vector),
            Err(_) => {
                eprintln!("[anymatter:ask] query embed failed (code=ask-embed); keyword-only");
                None
            }
        }
    }
}
