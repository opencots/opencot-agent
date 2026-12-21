// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! EmbeddingStore trait + shared types.
//!
//! The trait is the seam between the embedding-aware RPC handlers
//! (memory.embedding.upsert/search, history.embedding.upsert/search) and
//! the backing storage. Implementations are responsible for vector IO and
//! retrieval semantics; the RPC layer is responsible for input parsing and
//! for stitching ScoredHit::metadata into the JSON response shape that
//! callers already see.
//!
//! Send + Sync so the store can be shared across the JSON-RPC worker thread
//! and any background embedding jobs without copying.

use serde_json::Value;

/// Which logical collection a vector belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    History,
    Memory,
}

impl ResourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceKind::History => "history",
            ResourceKind::Memory => "memory",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScoredHit {
    pub id: String,
    pub score: f32,
    pub metadata: Value,
}

/// Everything the RPC layer needs to render *embedding.get. Going
/// through this struct (instead of a bare Vec<f32>) keeps the two
/// backends honest: if LinearInMemoryStore upserts a vector but never
/// writes the BLOB row, get still has to surface model,
/// content_hash, etc.
#[derive(Debug, Clone)]
pub struct StoredEmbedding {
    pub model: String,
    pub dimensions: usize,
    pub vector: Vec<f32>,
    pub content_hash: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Vector embedding storage backend.
pub trait EmbeddingStore: Send + Sync {
    fn upsert(
        &self,
        kind: ResourceKind,
        id: &str,
        model: &str,
        content_hash: &str,
        vector: &[f32],
    ) -> anyhow::Result<()>;

    fn search(
        &self,
        kind: ResourceKind,
        query: &[f32],
        limit: usize,
        scope: Option<(&str, &str)>,
    ) -> anyhow::Result<Vec<ScoredHit>>;

    /// Fetch the full embedding record by id. Returns None if no
    /// embedding is stored for (kind, id).
    fn get(&self, kind: ResourceKind, id: &str) -> anyhow::Result<Option<StoredEmbedding>>;
}
