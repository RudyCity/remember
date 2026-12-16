use crate::memory::{Embedder, Result};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use std::collections::HashMap;
use std::sync::Mutex;

/// EmbeddingGemma 300M, 4-bit quantized ONNX, running fully locally via
/// fastembed. The model file (~300 MB) is downloaded once from Hugging
/// Face on first use and cached by fastembed afterwards; inference
/// itself needs no network. Results are cached per text in-process, so
/// repeated recall queries over the same entries stay cheap.
pub struct GemmaQ4Embedder {
    model: Mutex<TextEmbedding>,
    cache: Mutex<HashMap<String, Vec<f32>>>,
    model_name: String,
}

impl GemmaQ4Embedder {
    pub fn new() -> Result<Self> {
        Self::with_model("gemma-q4")
    }

    /// Supported ids: `gemma-q4` (EmbeddingGemma 300M Q4, 768d),
    /// `bge-base` (bge-base-en-v1.5, 768d), `bge-small` (bge-small-en-v1.5,
    /// 384d). BERT-family models (BGE) run well on the CUDA execution
    /// provider; EmbeddingGemma's graph mostly falls back to CPU there.
    pub fn with_model(id: &str) -> Result<Self> {
        let (embedding_model, model_name) = match id {
            "gemma-q4" => (
                EmbeddingModel::EmbeddingGemma300MQ4,
                "embeddinggemma-300m-q4",
            ),
            "bge-base" => (EmbeddingModel::BGEBaseENV15, "bge-base-en-v1.5"),
            "bge-small" => (EmbeddingModel::BGESmallENV15, "bge-small-en-v1.5"),
            other => {
                return Err(format!(
                    "unknown embedding model '{other}' (gemma-q4|bge-base|bge-small)"
                )
                .into())
            }
        };
        let mut options = TextInitOptions::new(embedding_model).with_show_download_progress(true);
        if std::env::var("REMEMBER_EMBED_DEVICE").is_ok_and(|v| v.eq_ignore_ascii_case("cuda")) {
            options = options.with_execution_providers(vec![
                ort::ep::CUDA::default().build(),
                ort::ep::CPU::default().build(),
            ]);
        }
        let model = TextEmbedding::try_new(options)
            .map_err(|e| format!("failed to load {model_name} (first run downloads it): {e}"))?;
        Ok(Self {
            model: Mutex::new(model),
            cache: Mutex::new(HashMap::new()),
            model_name: model_name.to_string(),
        })
    }
}

impl Embedder for GemmaQ4Embedder {
    fn name(&self) -> &str {
        &self.model_name
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut missing: Vec<String> = Vec::new();
        {
            let cache = self
                .cache
                .lock()
                .map_err(|_| "embedding cache lock poisoned")?;
            for text in texts {
                if !cache.contains_key(text) && !missing.iter().any(|m| m == text) {
                    missing.push(text.clone());
                }
            }
        }
        if !missing.is_empty() {
            let embedded = {
                let mut model = self
                    .model
                    .lock()
                    .map_err(|_| "embedding model lock poisoned")?;
                model
                    .embed(missing.clone(), None)
                    .map_err(|e| format!("EmbeddingGemma inference failed: {e}"))?
            };
            if embedded.len() != missing.len() {
                return Err(format!(
                    "EmbeddingGemma returned {} vectors for {} texts",
                    embedded.len(),
                    missing.len()
                )
                .into());
            }
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| "embedding cache lock poisoned")?;
            for (text, vector) in missing.into_iter().zip(embedded) {
                cache.insert(text, vector);
            }
        }
        let cache = self
            .cache
            .lock()
            .map_err(|_| "embedding cache lock poisoned")?;
        let mut out = Vec::with_capacity(texts.len());
        for text in texts {
            let vector = cache
                .get(text)
                .cloned()
                .ok_or_else(|| format!("embedding missing for text starting: {:.40}", text))?;
            out.push(vector);
        }
        Ok(out)
    }
}

/// Embeddings over an OpenAI-compatible `/embeddings` endpoint — the GPU
/// path that actually engages on this machine: a local llama-server
/// (Vulkan/CUDA) holding a GGUF embedding model. Configuration via env:
/// `REMEMBER_EMBED_BASE_URL` (default `http://127.0.0.1:8081/v1`),
/// `REMEMBER_EMBED_MODEL` (default `bge-small-en-v1.5-q8_0`; llama-server
/// routes by loaded model, some servers ignore the field),
/// `REMEMBER_EMBED_API_KEY` (optional; omitted for localhost endpoints
/// that do not check it).
pub struct HttpEmbedder {
    base_url: String,
    model: String,
    api_key: Option<String>,
    display_name: String,
}

fn parse_embeddings_response(body: &serde_json::Value) -> Result<Vec<Vec<f32>>> {
    let data = body["data"]
        .as_array()
        .ok_or("embeddings response has no data array")?;
    let mut indexed: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
    for item in data {
        let idx = item["index"].as_u64().unwrap_or(0) as usize;
        let floats = item["embedding"]
            .as_array()
            .ok_or("embedding item has no embedding array")?;
        let vector: Vec<f32> = floats
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();
        indexed.push((idx, vector));
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, v)| v).collect())
}

impl HttpEmbedder {
    pub fn from_env() -> Result<Self> {
        let base_url = std::env::var("REMEMBER_EMBED_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8081/v1".to_string())
            .trim_end_matches('/')
            .to_string();
        let model = std::env::var("REMEMBER_EMBED_MODEL")
            .unwrap_or_else(|_| "bge-small-en-v1.5-q8_0".to_string());
        let api_key = std::env::var("REMEMBER_EMBED_API_KEY")
            .ok()
            .filter(|k| !k.is_empty());
        Ok(Self {
            display_name: format!("http:{model}@{base_url}"),
            base_url,
            model,
            api_key,
        })
    }

    fn embed_chunk(&self, texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, String> {
        let inputs: Vec<String> = texts
            .iter()
            .map(|t| {
                // BGE-class models train at 512 tokens and llama.cpp's
                // embedding path asserts above that (observed crashes at
                // ~515 positions with dense token text). 300 chars keeps
                // even token-dense inputs near ~150 tokens, safely under.
                if t.chars().count() > 300 {
                    t.chars().take(300).collect()
                } else {
                    t.clone()
                }
            })
            .collect();
        let url = format!("{}/embeddings", self.base_url);
        let mut last_error = String::new();
        for attempt in 0..6 {
            let mut request = ureq::post(&url).header("Content-Type", "application/json");
            if let Some(key) = &self.api_key {
                request = request.header("Authorization", format!("Bearer {key}"));
            }
            let sent = request.send_json(serde_json::json!({
                "model": self.model,
                "input": inputs,
            }));
            match sent {
                Ok(mut response) => {
                    let body: serde_json::Value = response
                        .body_mut()
                        .read_json()
                        .map_err(|e| format!("parse embeddings response: {e:?}"))?;
                    return parse_embeddings_response(&body).map_err(|e| e.to_string());
                }
                Err(e) => {
                    last_error = format!("{e:?}");
                    std::thread::sleep(std::time::Duration::from_secs(1 << attempt.min(5)));
                }
            }
        }
        Err(format!(
            "embeddings request failed after 6 attempts: {last_error}"
        ))
    }
}

impl Embedder for HttpEmbedder {
    fn name(&self) -> &str {
        &self.display_name
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let workers: usize = std::env::var("REMEMBER_EMBED_PARALLEL")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4)
            .clamp(1, 8);
        // Texts per HTTP request. Default 4 (the llama-server Vulkan
        // stability limit); hosted OpenAI-compatible APIs accept far
        // larger batches — raise via REMEMBER_EMBED_CHUNK there.
        let chunk_size: usize = std::env::var("REMEMBER_EMBED_CHUNK")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4)
            .clamp(1, 256);
        if workers <= 1 || texts.len() <= 8 {
            let mut out = Vec::with_capacity(texts.len());
            for chunk in texts.chunks(chunk_size) {
                out.extend(self.embed_chunk(chunk)?);
            }
            return Ok(out);
        }
        // Contiguous groups, one thread each (server slots are parallel too).
        let group_size = texts.len().div_ceil(workers);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for (group_idx, group) in texts.chunks(group_size).enumerate() {
                let tx = tx.clone();
                scope.spawn(move || {
                    let mut vectors = Vec::with_capacity(group.len());
                    let mut result: std::result::Result<(), String> = Ok(());
                    for chunk in group.chunks(chunk_size) {
                        match self.embed_chunk(chunk) {
                            Ok(chunk_vectors) => vectors.extend(chunk_vectors),
                            Err(e) => {
                                result = Err(e);
                                break;
                            }
                        }
                    }
                    let _ = tx.send((group_idx, result.map(|()| vectors)));
                });
            }
            drop(tx);
        });
        let mut groups: Vec<Option<Vec<Vec<f32>>>> = vec![None; texts.chunks(group_size).count()];
        let mut first_err: Option<String> = None;
        for (group_idx, result) in rx {
            if group_idx >= groups.len() {
                continue;
            }
            match result {
                Ok(vectors) => groups[group_idx] = Some(vectors),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e.into());
        }
        let mut out = Vec::with_capacity(texts.len());
        for group in groups.into_iter().flatten() {
            out.extend(group);
        }
        if out.len() != texts.len() {
            return Err(format!(
                "embeddings endpoint returned {} vectors for {} texts",
                out.len(),
                texts.len()
            )
            .into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_embeddings_orders_by_index() {
        let body: serde_json::Value = serde_json::json!({
            "data": [
                {"index": 1, "embedding": [0.0, 1.0]},
                {"index": 0, "embedding": [1.0, 0.0]}
            ]
        });
        let vectors = parse_embeddings_response(&body).unwrap();
        assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    }
}
