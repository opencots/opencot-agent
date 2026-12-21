// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! Runtime configuration for host-core.
//!
//! The primary consumer is `HostState::open_split`, which calls
//! [`EmbeddingConfig::from_path_or_default`] to decide whether to wire up the
//! SQLite-linear store or the LinearInMemoryStore alternative.
//!
//! Format: minimal TOML. We deliberately avoid a TOML dependency for the
//! loader so the binary stays light; the parser below handles exactly the
//! keys we expose plus comments.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, Context, Result};

/// Which embedding backend to instantiate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EmbeddingBackend {
    /// Default. Stores vectors in `history_embeddings` / `memory_embeddings`
    /// BLOBs and does a linear scan + cosine in Rust. Behavior matches the
    /// pre-refactor SQL path.
    #[default]
    SqliteLinear,
    /// In-memory ANN index, persisted to `<host_home>/embeddings/`. Today a
    /// linear-scan placeholder; switching is a config-only change.
    LinearInMemory,
}

impl EmbeddingBackend {
    fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sqlite-linear" | "sqlite_linear" | "sqlite" => Ok(Self::SqliteLinear),
            "linear-in-memory" | "linear_in_memory" | "linear" => Ok(Self::LinearInMemory),
            // deprecated aliases for backward compat with old host-core.toml files
            "hnsw" | "in-memory" | "in_memory" => Ok(Self::LinearInMemory),
            other => Err(anyhow!(
                "unknown [embedding] backend `{other}`; expected `sqlite-linear` or `hnsw`"
            )),
        }
    }

    #[allow(dead_code)]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SqliteLinear => "sqlite-linear",
            Self::LinearInMemory => "linear-in-memory",
        }
    }
}

/// Embedding backend selection. Tuning knobs (linear_m, parallel_chunk) are
/// unused by the skeleton — they are recorded so the wiring matches the spec'd
/// end state and a future `instant-distance` backend can read them.
#[derive(Debug, Clone)]
pub struct EmbeddingConfig {
    pub backend: EmbeddingBackend,
    #[allow(dead_code)]
    pub linear_m: usize,
    #[allow(dead_code)]
    pub parallel_chunk: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            backend: EmbeddingBackend::SqliteLinear,
            linear_m: 16,
            parallel_chunk: 1024,
        }
    }
}

impl EmbeddingConfig {
    /// Load `[embedding]` from `<host_home>/host-core.toml` if present, then
    /// layer env-var overrides (`HOST_CORE_EMBEDDING_BACKEND`) on top.
    /// Falls back to defaults on any error.
    pub fn from_path_or_default(path: &Path) -> Self {
        let mut cfg = if path.exists() {
            match fs::read_to_string(path) {
                Ok(body) => parse_toml(&body).unwrap_or_else(|e| {
                    eprintln!(
                        "[host-core.config] failed to parse {}: {e}; using defaults",
                        path.display()
                    );
                    EmbeddingConfig::default()
                }),
                Err(e) => {
                    eprintln!(
                        "[host-core.config] could not read {}: {e}; using defaults",
                        path.display()
                    );
                    EmbeddingConfig::default()
                }
            }
        } else {
            EmbeddingConfig::default()
        };

        if let Ok(raw) = std::env::var("HOST_CORE_EMBEDDING_BACKEND") {
            match EmbeddingBackend::parse(&raw) {
                Ok(backend) => cfg.backend = backend,
                Err(e) => eprintln!("[host-core.config] env override: {e}"),
            }
        }

        cfg
    }
}

/// Minimal TOML parser — handles `[section]`, `key = value`, `#` comments,
/// unquoted strings, integers, and the small subset of values we expose.
fn parse_toml(body: &str) -> Result<EmbeddingConfig> {
    let mut cfg = EmbeddingConfig::default();
    let mut current_section: Option<&str> = None;
    for (lineno, raw_line) in body.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = Some(line[1..line.len() - 1].trim());
            continue;
        }
        if current_section != Some("embedding") {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| anyhow!("line {}: expected `key = value`", lineno + 1))?;
        let key = key.trim();
        let value = value.trim().trim_matches('"');
        match key {
            "backend" => {
                cfg.backend = EmbeddingBackend::parse(value)
                    .with_context(|| format!("line {}: bad backend", lineno + 1))?;
            }
            "linear_m" => {
                cfg.linear_m = value.parse().context("linear_m must be an integer")?;
            }
            "parallel_chunk" => {
                cfg.parallel_chunk = value.parse().context("parallel_chunk must be an integer")?;
            }
            // legacy aliases for backward compat with old host-core.toml files
            "hnsw_m" => {
                cfg.linear_m = value.parse().context("hnsw_m must be an integer")?;
            }
            "hnsw_ef_construction" => {
                cfg.parallel_chunk = value
                    .parse()
                    .context("hnsw_ef_construction must be an integer")?;
            }
            other => eprintln!(
                "[host-core.config] line {}: unknown key `{}` in [embedding]; ignoring",
                lineno + 1,
                other
            ),
        }
    }
    Ok(cfg)
}
