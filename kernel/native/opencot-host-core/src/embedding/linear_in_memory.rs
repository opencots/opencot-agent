// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! LinearInMemoryStore: in-memory embedding index with SQLite-backed metadata.
//!
//! Owns its own SQLite connections (separate from `HostState`'s), stores
//! vectors + content_hashes in memory, and reads the joinable metadata
//! (`scope_type`, `scope_id`, `user_text`, etc.) from SQLite at search
//! time. Scope filtering now actually works for the `*embedding.search`
//! RPC and `get_*_embedding` stays consistent with `upsert_*_embedding`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::sqlite_linear::{blob_embedding, embedding_blob};
use super::store::{EmbeddingStore, ResourceKind, ScoredHit, StoredEmbedding};

struct IndexSide {
    vectors: Vec<Vec<f32>>,
    metadata: Vec<Value>,
    content_hashes: Vec<String>,
}

impl IndexSide {
    fn new() -> Self {
        Self {
            vectors: Vec::new(),
            metadata: Vec::new(),
            content_hashes: Vec::new(),
        }
    }
    fn upsert(&mut self, id: &str, content_hash: &str, vector: &[f32], metadata: Value) {
        if let Some(idx) = self
            .metadata
            .iter()
            .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
        {
            self.vectors[idx] = vector.to_vec();
            self.metadata[idx] = metadata;
            self.content_hashes[idx] = content_hash.to_string();
            return;
        }
        self.vectors.push(vector.to_vec());
        self.metadata.push(metadata);
        self.content_hashes.push(content_hash.to_string());
    }
    fn search(&self, query: &[f32], limit: usize) -> Vec<(f32, &Value)> {
        let qnorm: f32 = query.iter().map(|v| v * v).sum::<f32>().sqrt();
        let mut scored: Vec<(f32, &Value)> = self
            .vectors
            .par_iter()
            .zip(self.metadata.par_iter())
            .map(|(v, m)| {
                let dot: f32 = query.iter().zip(v.iter()).map(|(a, b)| a * b).sum();
                let vnorm: f32 = v.iter().map(|v| v * v).sum::<f32>().sqrt();
                let score = if qnorm > 0.0 && vnorm > 0.0 {
                    dot / (qnorm * vnorm)
                } else {
                    0.0
                };
                (score, m)
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        scored
    }
    fn get(&self, id: &str) -> Option<&Vec<f32>> {
        self.metadata
            .iter()
            .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
            .map(|idx| &self.vectors[idx])
    }
    fn content_hash(&self, id: &str) -> Option<&String> {
        self.metadata
            .iter()
            .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
            .map(|idx| &self.content_hashes[idx])
    }
    fn model(&self, id: &str) -> Option<String> {
        self.metadata
            .iter()
            .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
            .and_then(|idx| {
                self.metadata[idx]
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
    }
}

pub struct LinearInMemoryStore {
    history_index: Mutex<IndexSide>,
    memory_index: Mutex<IndexSide>,
    runtime_conn: Mutex<Connection>,
    memory_conn: Mutex<Connection>,
    #[allow(dead_code)]
    meta_dir: PathBuf,
}

impl LinearInMemoryStore {
    pub fn open(
        meta_dir: &Path,
        runtime_conn: Connection,
        memory_conn: Connection,
    ) -> Result<Self> {
        std::fs::create_dir_all(meta_dir)
            .with_context(|| format!("create meta_dir {}", meta_dir.display()))?;
        for conn in [&runtime_conn, &memory_conn] {
            conn.execute_batch("PRAGMA journal_mode = WAL;\nPRAGMA synchronous = NORMAL;\nPRAGMA busy_timeout = 5000;\n")
                .context("apply linear_in_memory PRAGMAs")?;
        }
        Ok(Self {
            history_index: Mutex::new(IndexSide::new()),
            memory_index: Mutex::new(IndexSide::new()),
            runtime_conn: Mutex::new(runtime_conn),
            memory_conn: Mutex::new(memory_conn),
            meta_dir: meta_dir.to_path_buf(),
        })
    }
    #[allow(dead_code)]
    pub fn save(&self) -> Result<()> {
        Ok(())
    }
}

fn fetch_history_metadata(conn: &Connection, chunk_id: &str, model: &str) -> Result<Value> {
    let row = conn.query_row(
        "SELECT h.id, h.session_id, h.turn_id, h.user_text, h.assistant_summary, h.content, h.content_hash, h.scope_type, h.scope_id, h.importance, h.created_at, h.updated_at FROM history_chunks h WHERE h.id = ?1 AND h.status = 'active'",
        params![chunk_id],
        |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?, "sessionId": row.get::<_, String>(1)?, "turnId": row.get::<_, Option<String>>(2)?,
                "userText": row.get::<_, String>(3)?, "assistantSummary": row.get::<_, String>(4)?, "content": row.get::<_, String>(5)?,
                "contentHash": row.get::<_, String>(6)?, "scopeType": row.get::<_, Option<String>>(7)?, "scopeId": row.get::<_, Option<String>>(8)?,
                "importance": row.get::<_, i64>(9)?, "createdAt": row.get::<_, i64>(10)?, "updatedAt": row.get::<_, i64>(11)?,
                "model": model,
            }))
        },
    ).map_err(|e| anyhow!("history chunk `{chunk_id}` metadata: {e}"))?;
    Ok(row)
}

fn fetch_memory_metadata(conn: &Connection, memory_id: &str, model: &str) -> Result<Value> {
    let row = conn.query_row(
        "SELECT m.id, m.namespace, m.scope_type, m.scope_id, m.memory_type, m.canonical_key, m.content, m.confidence, m.importance, m.updated_at, m.source_session_id FROM memory_items m WHERE m.id = ?1 AND m.status = 'active'",
        params![memory_id],
        |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?, "namespace": row.get::<_, String>(1)?, "scopeType": row.get::<_, String>(2)?,
                "scopeId": row.get::<_, Option<String>>(3)?, "memoryType": row.get::<_, String>(4)?, "canonicalKey": row.get::<_, Option<String>>(5)?,
                "content": row.get::<_, String>(6)?, "confidence": row.get::<_, f64>(7)?, "importance": row.get::<_, i64>(8)?,
                "updatedAt": row.get::<_, i64>(9)?, "sourceSessionId": row.get::<_, Option<String>>(10)?, "model": model,
            }))
        },
    ).map_err(|e| anyhow!("memory item `{memory_id}` metadata: {e}"))?;
    Ok(row)
}

impl EmbeddingStore for LinearInMemoryStore {
    fn upsert(
        &self,
        kind: ResourceKind,
        id: &str,
        model: &str,
        content_hash: &str,
        vector: &[f32],
    ) -> Result<()> {
        let metadata = match kind {
            ResourceKind::History => {
                let conn = self.runtime_conn.lock().expect("runtime poisoned");
                fetch_history_metadata(&conn, id, model)?
            }
            ResourceKind::Memory => {
                let conn = self.memory_conn.lock().expect("memory poisoned");
                fetch_memory_metadata(&conn, id, model)?
            }
        };
        let _ = embedding_blob(vector);
        let mut side = match kind {
            ResourceKind::History => self.history_index.lock().expect("history poisoned"),
            ResourceKind::Memory => self.memory_index.lock().expect("memory poisoned"),
        };
        side.upsert(id, content_hash, vector, metadata);
        Ok(())
    }

    fn search(
        &self,
        kind: ResourceKind,
        query: &[f32],
        limit: usize,
        scope: Option<(&str, &str)>,
    ) -> Result<Vec<ScoredHit>> {
        let fetch = limit.max(1).saturating_mul(4);
        let side = match kind {
            ResourceKind::History => self.history_index.lock().expect("history poisoned"),
            ResourceKind::Memory => self.memory_index.lock().expect("memory poisoned"),
        };
        let raw = side.search(query, fetch);
        let mut hits: Vec<ScoredHit> = raw
            .into_iter()
            .map(|(score, metadata)| ScoredHit {
                id: metadata
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                score,
                metadata: metadata.clone(),
            })
            .collect();
        if let Some((st, sid)) = scope {
            hits.retain(|h| {
                h.metadata.get("scopeType").and_then(Value::as_str) == Some(st)
                    && h.metadata.get("scopeId").and_then(Value::as_str) == Some(sid)
            });
        }
        hits.truncate(limit);
        Ok(hits)
    }

    fn get(&self, kind: ResourceKind, id: &str) -> Result<Option<StoredEmbedding>> {
        let side = match kind {
            ResourceKind::History => self.history_index.lock().expect("history poisoned"),
            ResourceKind::Memory => self.memory_index.lock().expect("memory poisoned"),
        };
        let cached_vector: Option<Vec<f32>> = side.get(id).cloned();
        let cached_hash: Option<String> = side.content_hash(id).cloned();
        let cached_model: Option<String> = side.model(id);

        let conn = match kind {
            ResourceKind::History => self.runtime_conn.lock().expect("runtime poisoned"),
            ResourceKind::Memory => self.memory_conn.lock().expect("memory poisoned"),
        };
        let sql = match kind {
            ResourceKind::History => "SELECT model, dimensions, embedding, content_hash, created_at, updated_at FROM history_embeddings WHERE chunk_id = ?1",
            ResourceKind::Memory => "SELECT model, dimensions, embedding, content_hash, created_at, updated_at FROM memory_embeddings WHERE memory_id = ?1",
        };
        let row: Option<(String, i64, Vec<u8>, String, i64, i64)> = conn
            .query_row(sql, params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .optional()
            .map_err(|e| anyhow!("linear_in_memory.get {kind:?} {id}: {e}"))?;
        let Some((db_model, dimensions, blob, db_hash, created_at, updated_at)) = row else {
            return Ok(None);
        };
        let vector = cached_vector.unwrap_or_else(|| blob_embedding(&blob));
        Ok(Some(StoredEmbedding {
            model: cached_model.unwrap_or(db_model),
            dimensions: dimensions as usize,
            vector,
            content_hash: cached_hash.unwrap_or(db_hash),
            created_at,
            updated_at,
        }))
    }
}
