//! The embedder seam: one trait, a deterministic fake, and model-dir
//! resolution (env override → bundled resource → app-data cache)
//! shared by the GUI backfill, the ask path, and the headless CLI
//! (env override only — headless has no app dirs and never fetches).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::fastembed_model::FastEmbedEmbedder;

/// e5 requires task prefixes on every input; they are applied ONLY here so
/// no call site can forget them (a missing prefix silently degrades
/// retrieval instead of erroring).
pub const PASSAGE_PREFIX: &str = "passage: ";
pub const QUERY_PREFIX: &str = "query: ";

pub(crate) fn build_passage_text(passage: &str) -> String {
    format!("{PASSAGE_PREFIX}{passage}")
}

pub(crate) fn build_query_text(query: &str) -> String {
    format!("{QUERY_PREFIX}{query}")
}

/// Context strings only — passage/query text must never reach errors or
/// logs (PII law).
#[derive(Debug)]
pub struct EmbedError(String);

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EmbedError {}

impl EmbedError {
    pub(crate) fn new(context: impl Into<String>) -> Self {
        Self(context.into())
    }
}

/// One L2-normalized vector per input, produced by one embedding model.
/// Implementations apply the e5 prefixes themselves; callers pass raw text.
pub trait Embedder {
    fn dims(&self) -> usize;
    fn model_hash(&self) -> &str;
    fn embed_passages(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError>;
    fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, EmbedError>;
}

pub const ENV_MODEL_DIR: &str = "ANYMATTER_EMBEDDINGS_MODEL";
pub const MODEL_DIR_NAME: &str = "e5-small";

/// Where model resolution landed.
#[derive(Debug, PartialEq, Eq)]
pub enum ModelResolution {
    /// A dir to open now: the env override (trusted as-is, opened and
    /// verified downstream) or a staged dir whose files verify against
    /// the pins.
    Ready(PathBuf),
    /// No complete model anywhere, and `dir` is the app-data cache home
    /// where a first-run fetch should land.
    FetchableCache(PathBuf),
    /// Nothing to open or fetch.
    Unavailable,
}

/// Env override (absolute dir) first, then the resource-root subdir
/// when it verifies complete, then the app-data cache. A
/// present-but-broken resource dir falls through to the cache.
pub fn model_resolution(
    resource_root: Option<&Path>,
    cache_root: Option<&Path>,
) -> ModelResolution {
    resolve_model_with(resource_root, cache_root, super::fetch::model_complete)
}

fn resolve_model_with(
    resource_root: Option<&Path>,
    cache_root: Option<&Path>,
    complete: impl Fn(&Path) -> bool,
) -> ModelResolution {
    if let Ok(dir) = std::env::var(ENV_MODEL_DIR) {
        let dir = PathBuf::from(dir.trim());
        if dir.is_absolute() && dir.is_dir() {
            return ModelResolution::Ready(dir);
        }
        eprintln!(
            "[anymatter:embeddings] {ENV_MODEL_DIR} is not an existing absolute dir; ignoring"
        );
    }
    if let Some(root) = resource_root {
        let dir = root.join(MODEL_DIR_NAME);
        if complete(&dir) {
            return ModelResolution::Ready(dir);
        }
    }
    match cache_root {
        Some(root) => {
            let dir = root.join(MODEL_DIR_NAME);
            if complete(&dir) {
                ModelResolution::Ready(dir)
            } else {
                ModelResolution::FetchableCache(dir)
            }
        }
        None => ModelResolution::Unavailable,
    }
}

/// Resolution outcome for sweep startup: a ready embedder, or a graceful
/// "nothing to do" when no model is staged or it fails to open.
pub enum EmbedderSource {
    Available(Box<dyn Embedder>),
    Unavailable,
}

/// Opens and verifies a resolved dir; the error text can carry the
/// model path, so production logs keep the fixed code only (the MLX
/// convention). This path never fetches — incomplete cache dirs open
/// as Unavailable.
pub fn open_embedder(dir: &Path) -> EmbedderSource {
    match FastEmbedEmbedder::open(dir) {
        Ok(embedder) => EmbedderSource::Available(Box::new(embedder)),
        Err(_) => {
            eprintln!("[anymatter:embeddings] model open failed (code=embed-open)");
            EmbedderSource::Unavailable
        }
    }
}

pub fn embedder_source(resource_root: Option<&Path>, cache_root: Option<&Path>) -> EmbedderSource {
    // Presence-only resolution: open() applies the single hash check, so
    // ask-time construction pays the model sha once, not twice.
    match resolve_model_with(resource_root, cache_root, super::fetch::files_present) {
        ModelResolution::Ready(dir) => open_embedder(&dir),
        ModelResolution::FetchableCache(_) => {
            eprintln!(
                "[anymatter:embeddings] model cache incomplete; embeddings unavailable until the first-run fetch lands"
            );
            EmbedderSource::Unavailable
        }
        ModelResolution::Unavailable => {
            eprintln!("[anymatter:embeddings] no model dir resolved; embeddings unavailable");
            EmbedderSource::Unavailable
        }
    }
}

/// No-model embedder for tests: deterministic 384-d unit vectors derived
/// from a hash of the prefixed text (same text in, same vector out).
pub struct FakeEmbedder {
    /// Prefixed text -> seed of another prefixed text, for tests that need
    /// specific pairs to land near each other.
    aliases: HashMap<String, u64>,
}

pub const FAKE_DIMS: usize = 384;
const FAKE_MODEL_HASH: &str = "fake-384";

impl FakeEmbedder {
    pub fn new() -> Self {
        Self {
            aliases: HashMap::new(),
        }
    }

    /// Make `text` and `like` embed to the same vector on either surface
    /// (passage and query), so a query for one retrieves the other.
    pub fn make_similar(&mut self, text: &str, like: &str) {
        let canonical = fnv1a_64(build_passage_text(like).as_bytes());
        for key in [
            build_passage_text(text),
            build_query_text(text),
            build_passage_text(like),
            build_query_text(like),
        ] {
            self.aliases.insert(key, canonical);
        }
    }

    fn embed_one(&self, text: &str, prefix: &str) -> Vec<f32> {
        let prefixed = format!("{prefix}{text}");
        let seed = self
            .aliases
            .get(&prefixed)
            .copied()
            .unwrap_or_else(|| fnv1a_64(prefixed.as_bytes()));
        unit_vector(seed, FAKE_DIMS)
    }
}

impl Default for FakeEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl Embedder for FakeEmbedder {
    fn dims(&self) -> usize {
        FAKE_DIMS
    }

    fn model_hash(&self) -> &str {
        FAKE_MODEL_HASH
    }

    fn embed_passages(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(passages
            .iter()
            .map(|p| self.embed_one(p, PASSAGE_PREFIX))
            .collect())
    }

    fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(self.embed_one(query, QUERY_PREFIX))
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// SplitMix64 stream seeded per text, uniform in [-0.5, 0.5), L2-normalized.
fn unit_vector(seed: u64, dims: usize) -> Vec<f32> {
    let mut state = seed;
    let mut raw = Vec::with_capacity(dims);
    for _ in 0..dims {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^= z >> 31;
        raw.push((z >> 11) as f64 / (1u64 << 53) as f64 - 0.5);
    }
    let norm: f64 = raw.iter().map(|x| x * x).sum::<f64>().sqrt();
    raw.into_iter().map(|x| (x / norm) as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn prefixes_are_applied_to_both_surfaces() {
        assert_eq!(build_passage_text("hello"), "passage: hello");
        assert_eq!(build_query_text("hello"), "query: hello");
    }

    #[test]
    fn fake_applies_prefixes_not_its_callers() {
        // The fake derives its vector from the prefixed text, so equal raw
        // text on the two surfaces must produce DIFFERENT vectors — proving
        // the prefix reaches the vector derivation.
        let mut fake = FakeEmbedder::new();
        let passage = fake.embed_passages(&["hello"]).unwrap().remove(0);
        let query = fake.embed_query("hello").unwrap();
        assert_ne!(passage, query);

        // And the derivation is exactly the prefixed text's hash.
        let expected = unit_vector(fnv1a_64(b"query: hello"), FAKE_DIMS);
        assert_eq!(query, expected);
    }

    #[test]
    fn fake_is_deterministic_for_identical_text() {
        let mut fake = FakeEmbedder::new();
        let a = fake.embed_passages(&["same", "other"]).unwrap();
        let b = fake.embed_passages(&["same", "other"]).unwrap();
        assert_eq!(a, b);
        assert_ne!(a[0], a[1]);
    }

    #[test]
    fn fake_vectors_are_unit_length_and_near_orthogonal() {
        let mut fake = FakeEmbedder::new();
        let a = fake.embed_passages(&["transfer sent"]).unwrap().remove(0);
        let b = fake.embed_query("dentist appointment").unwrap();
        assert_eq!(a.len(), FAKE_DIMS);
        let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "norm was {norm}");
        assert!(cosine(&a, &b) < 0.25, "cosine was {}", cosine(&a, &b));
    }

    #[test]
    fn fake_make_similar_lands_pairs_together() {
        let mut fake = FakeEmbedder::new();
        fake.make_similar("Money received from Wise", "Wise receiving money");
        let passage = fake
            .embed_passages(&["Money received from Wise"])
            .unwrap()
            .remove(0);
        let query = fake.embed_query("Wise receiving money").unwrap();
        let other = fake.embed_query("newsletter issue 42").unwrap();
        assert!(cosine(&query, &passage) > 0.999);
        assert!(cosine(&query, &other) < 0.25);
    }

    #[test]
    fn fake_model_hash_and_dims_are_stable() {
        let fake = FakeEmbedder::new();
        assert_eq!(fake.dims(), 384);
        assert_eq!(fake.model_hash(), "fake-384");
    }

    #[test]
    fn resolution_prefers_env_then_resource_then_cache() {
        // Only this test, the ignored live test, and the headless
        // no-model drain test touch this env var; the shared lock
        // serializes them so they cannot race.
        let _guard = crate::embeddings::ENV_LOCK.lock().unwrap();
        let scratch =
            std::env::temp_dir().join(format!("anymatter-embed-resolve-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        // The verifier is injected so the ordering logic is testable
        // without staging a real 448MB model.
        let is_complete = |dir: &Path| dir.join("complete.marker").exists();

        // Relative env values are ignored outright.
        std::env::set_var(ENV_MODEL_DIR, "relative/dir");
        assert!(matches!(
            resolve_model_with(None, None, is_complete),
            ModelResolution::Unavailable
        ));

        // An env dir wins over complete resource and cache roots, and
        // needs no completeness of its own.
        std::env::set_var(ENV_MODEL_DIR, &scratch);
        let staged_resource = scratch.join("resource");
        let staged_cache = scratch.join("cache");
        for root in [&staged_resource, &staged_cache] {
            let dir = root.join(MODEL_DIR_NAME);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("complete.marker"), b"").unwrap();
        }
        assert_eq!(
            resolve_model_with(Some(&staged_resource), Some(&staged_cache), is_complete),
            ModelResolution::Ready(scratch.clone())
        );
        std::env::remove_var(ENV_MODEL_DIR);

        // A complete resource root beats the cache.
        assert_eq!(
            resolve_model_with(Some(&staged_resource), Some(&staged_cache), is_complete),
            ModelResolution::Ready(staged_resource.join(MODEL_DIR_NAME))
        );

        // A present-but-incomplete resource dir falls through to the
        // cache; an incomplete cache stays fetchable.
        std::fs::remove_file(staged_resource.join(MODEL_DIR_NAME).join("complete.marker")).unwrap();
        assert_eq!(
            resolve_model_with(Some(&staged_resource), Some(&staged_cache), is_complete),
            ModelResolution::Ready(staged_cache.join(MODEL_DIR_NAME))
        );
        std::fs::remove_file(staged_cache.join(MODEL_DIR_NAME).join("complete.marker")).unwrap();
        assert_eq!(
            resolve_model_with(Some(&staged_resource), Some(&staged_cache), is_complete),
            ModelResolution::FetchableCache(staged_cache.join(MODEL_DIR_NAME))
        );

        // No cache root (headless) can never resolve past the env.
        assert!(matches!(
            resolve_model_with(Some(&staged_resource), None, is_complete),
            ModelResolution::Unavailable
        ));
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// Pins the ingest-resolution wiring against the REAL pins: all
    /// five files staged as junk match no sha, so the dir stays
    /// FetchableCache and re-fetches. A swap to the presence-only
    /// check would resolve this Ready and error forever instead.
    #[test]
    fn junk_staged_cache_dir_resolves_fetchable_not_ready() {
        let _guard = crate::embeddings::ENV_LOCK.lock().unwrap();
        std::env::remove_var(ENV_MODEL_DIR);
        let scratch =
            std::env::temp_dir().join(format!("anymatter-embed-junk-{}", std::process::id()));
        let dir = scratch.join(MODEL_DIR_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        for file in super::super::fetch::MODEL_FILES {
            std::fs::write(dir.join(file.name), b"junk bytes that match no pin").unwrap();
        }
        assert_eq!(
            model_resolution(None, Some(&scratch)),
            ModelResolution::FetchableCache(dir.clone())
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
