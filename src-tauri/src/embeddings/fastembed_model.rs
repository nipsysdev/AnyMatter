//! The real embedder: multilingual-e5-small through fastembed (ONNX Runtime),
//! loaded from staged local files — no network at runtime.

use std::io::Read;
use std::path::{Path, PathBuf};

use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};

use super::embedder::{build_passage_text, build_query_text, EmbedError, Embedder};
use super::sha256::Sha256;

/// multilingual-e5-small output width.
pub const E5_DIMS: usize = 384;
const MAX_LENGTH: usize = 512;
const EMBED_BATCH: usize = 32;
const MODEL_FILE: &str = "model.onnx";
const TOKENIZER_FILES: [&str; 4] = [
    "tokenizer.json",
    "tokenizer_config.json",
    "special_tokens_map.json",
    "config.json",
];

pub struct FastEmbedEmbedder {
    model_dir: PathBuf,
    model_hash: String,
    model: Option<TextEmbedding>,
}

impl FastEmbedEmbedder {
    /// Verifies the staged files and fingerprints the model; the ONNX
    /// session itself loads lazily on the first embed call.
    pub fn open(model_dir: &Path) -> Result<Self, EmbedError> {
        for name in TOKENIZER_FILES.iter().chain(std::iter::once(&MODEL_FILE)) {
            let path = model_dir.join(name);
            if !path.is_file() {
                return Err(EmbedError::new(format!(
                    "missing model file: {}",
                    path.display()
                )));
            }
        }
        let model_hash = hash_model_file(&model_dir.join(MODEL_FILE))?;
        Ok(Self {
            model_dir: model_dir.to_path_buf(),
            model_hash,
            model: None,
        })
    }

    fn ensure_model(&mut self) -> Result<(), EmbedError> {
        if self.model.is_none() {
            self.model = Some(load_model(&self.model_dir)?);
        }
        Ok(())
    }
}

fn load_model(dir: &Path) -> Result<TextEmbedding, EmbedError> {
    let read = |name: &str| {
        std::fs::read(dir.join(name))
            .map_err(|e| EmbedError::new(format!("reading model file {name}: {e}")))
    };
    let model = UserDefinedEmbeddingModel::new(
        read(MODEL_FILE)?,
        TokenizerFiles {
            tokenizer_file: read("tokenizer.json")?,
            tokenizer_config_file: read("tokenizer_config.json")?,
            special_tokens_map_file: read("special_tokens_map.json")?,
            config_file: read("config.json")?,
        },
    )
    .with_pooling(Pooling::Mean);
    let options = InitOptionsUserDefined::new().with_max_length(MAX_LENGTH);
    TextEmbedding::try_new_from_user_defined(model, options)
        .map_err(|e| EmbedError::new(format!("loading e5-small session: {e}")))
}

/// sha256 over the model bytes folded with the vector width, so swapping the
/// model or changing dims invalidates every stored vector.
fn hash_model_file(path: &Path) -> Result<String, EmbedError> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| EmbedError::new(format!("opening {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| EmbedError::new(format!("hashing {}: {e}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    hasher.update(&(E5_DIMS as u64).to_le_bytes());
    Ok(hasher.hex())
}

fn check_dims(vectors: Vec<Vec<f32>>) -> Result<Vec<Vec<f32>>, EmbedError> {
    if vectors.iter().any(|v| v.len() != E5_DIMS) {
        let found = vectors.first().map(Vec::len).unwrap_or(0);
        return Err(EmbedError::new(format!(
            "model returned {found}-d vectors, expected {E5_DIMS}"
        )));
    }
    Ok(vectors)
}

impl Embedder for FastEmbedEmbedder {
    fn dims(&self) -> usize {
        E5_DIMS
    }

    fn model_hash(&self) -> &str {
        &self.model_hash
    }

    fn embed_passages(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        if passages.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_model()?;
        let texts: Vec<String> = passages.iter().map(|p| build_passage_text(p)).collect();
        let model = self.model.as_mut().expect("ensure_model just loaded it");
        let count = texts.len();
        model
            .embed(texts, Some(EMBED_BATCH))
            .map_err(|e| EmbedError::new(format!("embedding {count} passages: {e}")))
            .and_then(check_dims)
    }

    fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, EmbedError> {
        self.ensure_model()?;
        let model = self.model.as_mut().expect("ensure_model just loaded it");
        model
            .embed(vec![build_query_text(query)], Some(1))
            .map_err(|e| EmbedError::new(format!("embedding query: {e}")))
            .and_then(|mut vectors| {
                let vector = vectors.remove(0);
                if vector.len() != E5_DIMS {
                    return Err(EmbedError::new(format!(
                        "model returned {}-d vectors, expected {E5_DIMS}",
                        vector.len()
                    )));
                }
                Ok(vector)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anymatter-embed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_rejects_incomplete_model_dirs() {
        let dir = scratch_dir("incomplete");
        assert!(FastEmbedEmbedder::open(&dir).is_err());
        std::fs::write(dir.join("tokenizer.json"), b"{}").unwrap();
        assert!(FastEmbedEmbedder::open(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_hash_is_sha256_of_file_bytes_folded_with_dims() {
        let dir = scratch_dir("hash");
        let bytes = b"synthetic-model-bytes".to_vec();
        std::fs::write(dir.join(MODEL_FILE), &bytes).unwrap();
        for name in TOKENIZER_FILES {
            std::fs::write(dir.join(name), b"{}").unwrap();
        }

        let mut expected = Sha256::new();
        expected.update(&bytes);
        expected.update(&(E5_DIMS as u64).to_le_bytes());

        let embedder = FastEmbedEmbedder::open(&dir).unwrap();
        assert_eq!(embedder.model_hash(), expected.hex());
        assert_eq!(embedder.model_hash().len(), 64);
        assert_eq!(embedder.dims(), 384);

        // Stable across re-opens, different for different bytes.
        let again = FastEmbedEmbedder::open(&dir).unwrap();
        assert_eq!(again.model_hash(), embedder.model_hash());
        std::fs::write(dir.join(MODEL_FILE), b"different-bytes").unwrap();
        let changed = FastEmbedEmbedder::open(&dir).unwrap();
        assert_ne!(changed.model_hash(), embedder.model_hash());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "dev-machine only: set ANYMATTER_EMBEDDINGS_MODEL to a staged e5-small dir"]
    fn real_e5_model_semantics() {
        use super::super::embedder::ENV_MODEL_DIR;
        let Ok(dir) = std::env::var(ENV_MODEL_DIR) else {
            eprintln!("skipping: {ENV_MODEL_DIR} not set");
            return;
        };
        let mut embedder = FastEmbedEmbedder::open(Path::new(&dir)).expect("staged model opens");

        let query = embedder.embed_query("Wise receiving money").unwrap();
        assert_eq!(query.len(), 384);
        let norm: f32 = query.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-3, "unit norm expected, was {norm}");

        let passages = embedder
            .embed_passages(&[
                "Money received from Wise",
                "Argent reçu de Wise",
                "Meeting notes from last Tuesday",
            ])
            .unwrap();
        assert_eq!(passages.len(), 3);
        let cosine = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();

        let related = cosine(&query, &passages[0]);
        assert!(related > 0.75, "english paraphrase cosine was {related}");

        // Multilingual claim: the French paraphrase must beat the unrelated
        // passage for the same query.
        let french = cosine(&query, &passages[1]);
        let unrelated = cosine(&query, &passages[2]);
        assert!(
            french > unrelated,
            "french paraphrase ({french}) should outrank unrelated ({unrelated})"
        );
    }
}
