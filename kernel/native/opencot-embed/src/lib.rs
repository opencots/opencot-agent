// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Local text embeddings, in-process.
//!
//! The memory engine wants vectors; this crate produces them without asking
//! anyone's server. It loads a HuggingFace-style ONNX export from disk:
//!
//! ```text
//! <model>/config.json
//! <model>/tokenizer.json
//! <model>/onnx/model.onnx
//! ```
//!
//! which is exactly the layout transformers.js writes (Xenova/* models), so the
//! models a JS-side tool already downloaded work here unchanged.
//!
//! ## Why tract and not `ort`
//!
//! `ort` is faster, but it links an ONNX Runtime shared library that has to be
//! fetched at build time or shipped next to the binary. That turns "does
//! semantic memory work" into "did the dll land in the right directory on this
//! machine". tract is pure Rust: one build, no runtime dependency. For
//! e5-small over a handful of short memories, the speed difference is not worth
//! that failure mode.
//!
//! ## Pooling
//!
//! Mean pooling over the token embeddings, masked by attention, then L2
//! normalisation — the same recipe the model card specifies. E5 models also
//! expect a prefix: `query: ` for a search and `passage: ` for a stored text.
//! Getting that wrong does not error; it just makes every similarity slightly
//! worse, which is the kind of bug nobody notices. [`Embedder::embed_query`] and
//! [`Embedder::embed_passage`] apply it for you.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;
use tokenizers::Tokenizer;
use tract_onnx::prelude::*;

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("embedding model directory {0} does not exist")]
    MissingDirectory(String),
    #[error("embedding model is incomplete: {0}")]
    MissingFile(String),
    #[error("failed to load tokenizer: {0}")]
    Tokenizer(String),
    #[error("failed to load onnx model: {0}")]
    Model(String),
    #[error("embedding inference failed: {0}")]
    Inference(String),
    #[error("model produced no output")]
    EmptyOutput,
}

/// The parts of `config.json` this crate needs. Everything else is ignored on
/// purpose: a model export carries a hundred fields, and pinning them would
/// break on the next revision for no reason.
#[derive(Debug, Deserialize)]
struct ModelConfig {
    #[serde(default)]
    hidden_size: Option<usize>,
    #[serde(default)]
    max_position_embeddings: Option<usize>,
    #[serde(default)]
    model_type: Option<String>,
}

/// One loaded model, ready to embed.
pub struct Embedder {
    model: RunnableModel<TypedFact, Box<dyn TypedOp>, TypedModel>,
    tokenizer: Tokenizer,
    dims: usize,
    max_tokens: usize,
    /// E5 models are trained with `query:` / `passage:` prefixes. Detected from
    /// the model's own name so a plain BERT export is not given prefixes it was
    /// never trained with.
    e5: bool,
    model_dir: PathBuf,
}

impl Embedder {
    /// Load `<dir>` (the directory that holds `config.json`).
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, EmbedError> {
        let dir = dir.as_ref();
        if !dir.is_dir() {
            return Err(EmbedError::MissingDirectory(dir.display().to_string()));
        }
        let config_path = dir.join("config.json");
        let tokenizer_path = dir.join("tokenizer.json");
        // transformers.js writes `onnx/model.onnx`; a quantised export is
        // `onnx/model_quantized.onnx`. Accept either rather than forcing a
        // download that is ten times the size.
        let model_path = ["onnx/model_quantized.onnx", "onnx/model.onnx", "model.onnx"]
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| EmbedError::MissingFile("onnx/model.onnx".to_string()))?;
        if !config_path.is_file() {
            return Err(EmbedError::MissingFile("config.json".to_string()));
        }
        if !tokenizer_path.is_file() {
            return Err(EmbedError::MissingFile("tokenizer.json".to_string()));
        }

        let config: ModelConfig = serde_json::from_str(
            &std::fs::read_to_string(&config_path)
                .map_err(|error| EmbedError::MissingFile(format!("config.json: {error}")))?,
        )
        .map_err(|error| EmbedError::Model(format!("config.json: {error}")))?;

        let tokenizer = Tokenizer::from_file(&tokenizer_path)
            .map_err(|error| EmbedError::Tokenizer(error.to_string()))?;

        let model = tract_onnx::onnx()
            .model_for_path(&model_path)
            .map_err(|error| EmbedError::Model(error.to_string()))?
            // No input facts are pinned. The export already declares a symbolic
            // sequence dimension, and `InferenceFact::dt_shape` refuses symbols
            // (it asserts every dimension is concrete), so pinning broke on the
            // one thing that must stay open: how long the text is.
            .into_optimized()
            .and_then(|model| model.into_runnable())
            .map_err(|error| EmbedError::Model(error.to_string()))?;

        // The token type ids input is optional: BERT exports have it, sentence
        // transformers (and some quantised exports) do not. Reading the real
        // input count beats guessing and failing at inference time.
        let dims = config.hidden_size.unwrap_or(384);
        let e5 = dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.to_lowercase().contains("e5"))
            .unwrap_or(false);
        Ok(Self {
            model,
            tokenizer,
            dims,
            max_tokens: config.max_position_embeddings.unwrap_or(512).min(512),
            e5,
            model_dir: dir.to_path_buf(),
        })
    }

    pub fn dimensions(&self) -> usize {
        self.dims
    }

    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    pub fn uses_prefixes(&self) -> bool {
        self.e5
    }

    /// Embed a search query.
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let prepared = if self.e5 {
            format!("query: {}", text.trim())
        } else {
            text.trim().to_string()
        };
        self.embed_one(&prepared)
    }

    /// Embed a stored text.
    pub fn embed_passage(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let prepared = if self.e5 {
            format!("passage: {}", text.trim())
        } else {
            text.trim().to_string()
        };
        self.embed_one(&prepared)
    }

    pub fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        texts.iter().map(|text| self.embed_passage(text)).collect()
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|error| EmbedError::Tokenizer(error.to_string()))?;
        let mut ids: Vec<i64> = encoding.get_ids().iter().take(self.max_tokens).map(|id| *id as i64).collect();
        if ids.is_empty() {
            return Err(EmbedError::Inference("text produced no tokens".to_string()));
        }
        let mut mask: Vec<i64> = vec![1; ids.len()];
        let mut types: Vec<i64> = vec![0; ids.len()];
        ids.shrink_to_fit();
        mask.shrink_to_fit();
        types.shrink_to_fit();

        let length = ids.len();
        let ids_tensor: Tensor = tract_ndarray::Array2::from_shape_vec((1, length), ids)
            .map_err(|error| EmbedError::Inference(error.to_string()))?
            .into();
        let mask_tensor: Tensor = tract_ndarray::Array2::from_shape_vec((1, length), mask.clone())
            .map_err(|error| EmbedError::Inference(error.to_string()))?
            .into();
        let types_tensor: Tensor = tract_ndarray::Array2::from_shape_vec((1, length), types)
            .map_err(|error| EmbedError::Inference(error.to_string()))?
            .into();

        let inputs = self.model.model().input_outlets().map_err(|error| {
            EmbedError::Inference(error.to_string())
        })?;
        // Match by input count: 2 inputs means (ids, mask); 3 adds token types.
        let outputs = if inputs.len() >= 3 {
            self.model
                .run(tvec!(ids_tensor.into(), mask_tensor.into(), types_tensor.into()))
        } else {
            self.model.run(tvec!(ids_tensor.into(), mask_tensor.into()))
        }
        .map_err(|error| EmbedError::Inference(error.to_string()))?;

        // `last_hidden_state` is [1, seq, dims]; a pooled output, when present,
        // is already [1, dims] but is *not* what e5 was trained to use.
        let hidden = outputs.first().ok_or(EmbedError::EmptyOutput)?;
        let view = hidden
            .to_array_view::<f32>()
            .map_err(|error| EmbedError::Inference(error.to_string()))?;
        let shape = view.shape().to_vec();
        if shape.len() != 3 {
            return Err(EmbedError::Inference(format!(
                "expected [1, seq, dims] from the model, got {shape:?}"
            )));
        }
        let (_, sequence, dims) = (shape[0], shape[1], shape[2]);
        let mut pooled = vec![0f32; dims];
        let mut counted = 0f32;
        for token in 0..sequence {
            // Mask the padding: a padded position contributes zeros, and
            // averaging them in would dilute the vector by how much padding the
            // batch happened to have.
            if mask[token] == 0 {
                continue;
            }
            for index in 0..dims {
                pooled[index] += view[[0, token, index]];
            }
            counted += 1.0;
        }
        if counted == 0.0 {
            return Err(EmbedError::EmptyOutput);
        }
        for value in &mut pooled {
            *value /= counted;
        }
        l2_normalize(&mut pooled);
        Ok(pooled)
    }
}

/// L2 normalise in place, so a dot product is a cosine similarity.
pub fn l2_normalize(vector: &mut [f32]) {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in vector.iter_mut() {
            *value /= norm;
        }
    }
}

/// Cosine similarity for already-normalised vectors (a plain dot product).
pub fn cosine(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right.iter())
        .map(|(a, b)| a * b)
        .sum::<f32>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalising_makes_the_dot_product_a_cosine() {
        let mut a = vec![3.0, 4.0];
        l2_normalize(&mut a);
        assert!((a[0] - 0.6).abs() < 1e-6);
        assert!((a[1] - 0.8).abs() < 1e-6);

        let mut b = vec![6.0, 8.0];
        l2_normalize(&mut b);
        // Parallel vectors are the same direction no matter the magnitude.
        assert!((cosine(&a, &b) - 1.0).abs() < 1e-6);

        let orthogonal = vec![1.0, 0.0];
        let vertical = vec![0.0, 1.0];
        assert!(cosine(&orthogonal, &vertical).abs() < 1e-6);
    }

    #[test]
    fn a_zero_vector_does_not_divide_by_zero() {
        let mut zeros = vec![0.0f32; 4];
        l2_normalize(&mut zeros);
        assert_eq!(zeros, vec![0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn a_missing_directory_is_reported_not_panicked() {
        // `unwrap_err()` needs `Embedder: Debug`, and the loaded model holds a
        // `Box<dyn TypedOp>` that cannot derive it. Matching on the result
        // asserts the same thing without demanding a `Debug` impl on a type
        // that cannot have a useful one.
        let error = match Embedder::load("Z:\\definitely\\not\\a\\model") {
            Ok(_) => panic!("loading a missing model directory must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, EmbedError::MissingDirectory(_)));
    }
}
