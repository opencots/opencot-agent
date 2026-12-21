// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! SQLite-backed linear-scan embedding store.
//!
//! Behavior matches the pre-refactor SQL path byte-for-byte:
//!
//! - `upsert` writes `INSERT INTO history_embeddings` / `memory_embeddings`
//!   using the `ON CONFLICT … DO UPDATE` shape.
//! - `search` JOINs the metadata table, decodes the BLOB, scores cosine
//!   similarity in Rust (parallelized with rayon for the in-memory pass), and
//!   returns top-K with `user_text` / `scope_*` / `importance` etc. in
//!   `ScoredHit::metadata`.
//! - `get` returns the raw `Vec<f32>` decoded from the BLOB.
//!
//! Connections are opened independently of `HostState::runtime` / `HostState::memory`.
//! WAL mode means the embedding read path does not block the runtime write
//! path (and vice-versa) on the same SQLite file.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::store::{EmbeddingStore, ResourceKind, ScoredHit, StoredEmbedding};

/// Linear-scan embedding store backed by the `history_embeddings` /
/// `memory_embeddings` BLOB tables.
pub struct SqliteLinearStore {
    runtime: Mutex<Connection>,
    memory: Mutex<Connection>,
}

impl SqliteLinearStore {
    /// Open two independent connections to the runtime and memory SQLite
    /// files. Each connection gets its own WAL reader, so embedding search
    /// runs concurrently with the runtime write path.
    pub fn open(runtime_path: &Path, memory_path: &Path) -> Result<Self> {
        let runtime = open_embedding_connection(runtime_path)?;
        let memory = open_embedding_connection(memory_path)?;
        Ok(Self {
            runtime: Mutex::new(runtime),
            memory: Mutex::new(memory),
        })
    }

    /// Convenience constructor for tests; not used by the default wiring.
    #[allow(dead_code)]
    /// Convenience constructor used by tests: take the existing
    /// `HostState::runtime` and `HostState::memory` connections. Note this
    /// ties the store's lifetime to the connections; in production prefer
    /// [`Self::open`] so the embedding read path runs on its own file handle.
    pub fn from_connections(runtime: Connection, memory: Connection) -> Self {
        Self {
            runtime: Mutex::new(runtime),
            memory: Mutex::new(memory),
        }
    }

    fn lock(&self, kind: ResourceKind) -> std::sync::MutexGuard<'_, Connection> {
        match kind {
            ResourceKind::History => self.runtime.lock().expect("runtime connection poisoned"),
            ResourceKind::Memory => self.memory.lock().expect("memory connection poisoned"),
        }
    }
}

fn open_embedding_connection(path: &Path) -> Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("open embedding db {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA busy_timeout = 5000;\n",
    )
    .context("apply embedding PRAGMAs")?;
    Ok(conn)
}

/// Encode / decode between `Vec<f32>` and the little-endian BLOB SQLite stores.
pub fn embedding_blob(vector: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vector.len() * 4);
    for v in vector {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn blob_embedding(blob: &[u8]) -> Vec<f32> {
    blob.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

impl EmbeddingStore for SqliteLinearStore {
    fn upsert(
        &self,
        kind: ResourceKind,
        id: &str,
        model: &str,
        content_hash: &str,
        vector: &[f32],
    ) -> Result<()> {
        let now = now_ms();
        let blob = embedding_blob(vector);
        let conn = self.lock(kind);
        match kind {
            ResourceKind::History => {
                let exists: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM history_chunks WHERE id=?1",
                        params![id],
                        |row| row.get(0),
                    )
                    .map_err(|e| anyhow!("check history_chunks: {e}"))?;
                if exists == 0 {
                    return Err(anyhow!("history chunk not found: {id}"));
                }
                conn.execute(
                    "INSERT INTO history_embeddings (chunk_id, model, dimensions, embedding, content_hash, created_at, updated_at) \
                     VALUES (?1,?2,?3,?4,?5,?6,?6) \
                     ON CONFLICT(chunk_id) DO UPDATE SET \
                       model=excluded.model, \
                       dimensions=excluded.dimensions, \
                       embedding=excluded.embedding, \
                       content_hash=excluded.content_hash, \
                       updated_at=excluded.updated_at",
                    params![id, model, vector.len() as i64, blob, content_hash, now],
                )
                .map_err(|e| anyhow!("insert history_embedding: {e}"))?;
            }
            ResourceKind::Memory => {
                conn.execute(
                    "INSERT INTO memory_embeddings (memory_id, model, dimensions, embedding, content_hash, created_at, updated_at) \
                     VALUES (?1,?2,?3,?4,?5,?6,?6) \
                     ON CONFLICT(memory_id) DO UPDATE SET \
                       model=excluded.model, \
                       dimensions=excluded.dimensions, \
                       embedding=excluded.embedding, \
                       content_hash=excluded.content_hash, \
                       updated_at=excluded.updated_at",
                    params![id, model, vector.len() as i64, blob, content_hash, now],
                )
                .map_err(|e| anyhow!("insert memory_embedding: {e}"))?;
            }
        }
        Ok(())
    }

    fn search(
        &self,
        kind: ResourceKind,
        query: &[f32],
        limit: usize,
        scope: Option<(&str, &str)>,
    ) -> Result<Vec<ScoredHit>> {
        let qnorm: f32 = query.iter().map(|v| v * v).sum::<f32>().sqrt();
        let conn = self.lock(kind);
        let raw_rows = match kind {
            ResourceKind::History => select_history_rows(&conn)?,
            ResourceKind::Memory => select_memory_rows(&conn)?,
        };
        // Cosine similarity in parallel across the row set.
        let mut scored: Vec<ScoredHit> = raw_rows
            .par_iter()
            .filter_map(|(metadata, blob)| {
                let vector = blob_embedding(blob);
                let dot: f32 = query.iter().zip(vector.iter()).map(|(a, b)| a * b).sum();
                let vnorm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
                let score = if qnorm > 0.0 && vnorm > 0.0 {
                    dot / (qnorm * vnorm)
                } else {
                    0.0
                };
                // Scope filter happens inside the parallel pass to keep
                // top-K semantics identical to the legacy single-threaded
                // path: we sort all in-scope rows then truncate.
                if let Some((st, sid)) = scope {
                    let row_scope_type = metadata.get("scopeType").and_then(Value::as_str);
                    let row_scope_id = metadata.get("scopeId").and_then(Value::as_str);
                    if row_scope_type != Some(st) || row_scope_id != Some(sid) {
                        return None;
                    }
                }
                Some(ScoredHit {
                    id: metadata
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    score,
                    metadata: metadata.clone(),
                })
            })
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        scored.truncate(limit);
        Ok(scored)
    }

    fn get(&self, kind: ResourceKind, id: &str) -> Result<Option<StoredEmbedding>> {
        let conn = self.lock(kind);
        let row: Option<(String, i64, Vec<u8>, String, i64, i64)> = match kind {
            ResourceKind::History => conn
                .query_row(
                    "SELECT model, dimensions, embedding, content_hash, created_at, updated_at                      FROM history_embeddings WHERE chunk_id=?1",
                    params![id],
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    )),
                )
                .optional()
                .map_err(|e| anyhow!("select history_embedding: {e}"))?,
            ResourceKind::Memory => conn
                .query_row(
                    "SELECT model, dimensions, embedding, content_hash, created_at, updated_at                      FROM memory_embeddings WHERE memory_id=?1",
                    params![id],
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    )),
                )
                .optional()
                .map_err(|e| anyhow!("select memory_embedding: {e}"))?,
        };
        Ok(row.map(
            |(model, dimensions, blob, content_hash, created_at, updated_at)| StoredEmbedding {
                model,
                dimensions: dimensions as usize,
                vector: blob_embedding(&blob),
                content_hash,
                created_at,
                updated_at,
            },
        ))
    }
}

fn select_history_rows(conn: &Connection) -> Result<Vec<(Value, Vec<u8>)>> {
    let mut stmt = conn
        .prepare(
            "SELECT h.id, h.session_id, h.turn_id, h.user_text, h.assistant_summary, h.content, \
                    h.content_hash, h.scope_type, h.scope_id, h.importance, h.created_at, \
                    h.updated_at, e.embedding \
             FROM history_embeddings e JOIN history_chunks h ON h.id = e.chunk_id \
             WHERE h.status = 'active'",
        )
        .map_err(|e| anyhow!("prepare history search: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                json!({
                    "id": row.get::<_, String>(0)?,
                    "sessionId": row.get::<_, String>(1)?,
                    "turnId": row.get::<_, Option<String>>(2)?,
                    "userText": row.get::<_, String>(3)?,
                    "assistantSummary": row.get::<_, String>(4)?,
                    "content": row.get::<_, String>(5)?,
                    "contentHash": row.get::<_, String>(6)?,
                    "scopeType": row.get::<_, Option<String>>(7)?,
                    "scopeId": row.get::<_, Option<String>>(8)?,
                    "importance": row.get::<_, i64>(9)?,
                    "createdAt": row.get::<_, i64>(10)?,
                    "updatedAt": row.get::<_, i64>(11)?,
                }),
                row.get::<_, Vec<u8>>(12)?,
            ))
        })
        .map_err(|e| anyhow!("history search rows: {e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| anyhow!("history search collect: {e}"))
}

fn select_memory_rows(conn: &Connection) -> Result<Vec<(Value, Vec<u8>)>> {
    let mut stmt = conn
        .prepare(
            "SELECT m.id, m.namespace, m.scope_type, m.scope_id, m.memory_type, m.canonical_key, \
                    m.content, m.confidence, m.importance, m.updated_at, m.source_session_id, \
                    e.embedding \
             FROM memory_embeddings e JOIN memory_items m ON m.id = e.memory_id \
             WHERE m.status = 'active'",
        )
        .map_err(|e| anyhow!("prepare memory search: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                json!({
                    "id": row.get::<_, String>(0)?,
                    "namespace": row.get::<_, String>(1)?,
                    "scopeType": row.get::<_, String>(2)?,
                    "scopeId": row.get::<_, Option<String>>(3)?,
                    "memoryType": row.get::<_, String>(4)?,
                    "canonicalKey": row.get::<_, Option<String>>(5)?,
                    "content": row.get::<_, String>(6)?,
                    "confidence": row.get::<_, f64>(7)?,
                    "importance": row.get::<_, i64>(8)?,
                    "updatedAt": row.get::<_, i64>(9)?,
                    "sourceSessionId": row.get::<_, Option<String>>(10)?,
                }),
                row.get::<_, Vec<u8>>(11)?,
            ))
        })
        .map_err(|e| anyhow!("memory search rows: {e}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| anyhow!("memory search collect: {e}"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
