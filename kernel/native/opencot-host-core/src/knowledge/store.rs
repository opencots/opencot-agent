// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `knowledge.sqlite` — sources, documents, chunks, FTS index and settings.

use super::chunk::ChunkDraft;
use super::text::{index_text, quote_phrase};
use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_CHUNK_CHARS: usize = 2200;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub fn db_path(runtime_path: &Path) -> std::path::PathBuf {
    runtime_path.with_file_name("knowledge.sqlite")
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create knowledge db dir {}", parent.display()))?;
        }
    }
    let connection =
        Connection::open(path).with_context(|| format!("open knowledge db {}", path.display()))?;
    connection.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;",
    )?;
    ensure_schema(&connection)?;
    Ok(connection)
}

pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS knowledge_sources (
          id TEXT PRIMARY KEY,
          kind TEXT NOT NULL,
          label TEXT NOT NULL,
          location TEXT NOT NULL DEFAULT '',
          enabled INTEGER NOT NULL DEFAULT 1,
          config_json TEXT NOT NULL DEFAULT '{}',
          status TEXT NOT NULL DEFAULT 'pending',
          progress_json TEXT NOT NULL DEFAULT '{}',
          error TEXT,
          created_at INTEGER NOT NULL,
          last_sync_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS knowledge_documents (
          id TEXT PRIMARY KEY,
          source_id TEXT NOT NULL REFERENCES knowledge_sources(id) ON DELETE CASCADE,
          uri TEXT NOT NULL,
          title TEXT NOT NULL,
          mime TEXT,
          content_hash TEXT NOT NULL,
          size INTEGER NOT NULL DEFAULT 0,
          mtime_ns INTEGER NOT NULL DEFAULT 0,
          status TEXT NOT NULL DEFAULT 'ready',
          error TEXT,
          indexed_at INTEGER NOT NULL,
          UNIQUE(source_id, uri)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_documents_source
          ON knowledge_documents(source_id);
        CREATE TABLE IF NOT EXISTS knowledge_chunks (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          document_id TEXT NOT NULL REFERENCES knowledge_documents(id) ON DELETE CASCADE,
          ordinal INTEGER NOT NULL,
          heading TEXT NOT NULL DEFAULT '',
          content TEXT NOT NULL,
          start_line INTEGER,
          end_line INTEGER,
          start_offset INTEGER,
          end_offset INTEGER,
          content_hash TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_chunks_document
          ON knowledge_chunks(document_id, ordinal);
        CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_fts USING fts5(
          title, heading, body
        );
        CREATE TABLE IF NOT EXISTS knowledge_settings (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS knowledge_session_refs (
          session_id TEXT NOT NULL,
          source_id TEXT NOT NULL REFERENCES knowledge_sources(id) ON DELETE CASCADE,
          mode TEXT NOT NULL DEFAULT 'auto' CHECK (mode IN ('auto', 'deep', 'tool')),
          created_at INTEGER NOT NULL,
          PRIMARY KEY (session_id, source_id)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_session_refs_source
          ON knowledge_session_refs(source_id);
        CREATE TABLE IF NOT EXISTS knowledge_commits (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          hash TEXT NOT NULL UNIQUE,
          parent_hash TEXT,
          source_id TEXT,
          source_label TEXT NOT NULL DEFAULT '',
          source_kind TEXT NOT NULL DEFAULT '',
          action TEXT NOT NULL,
          message TEXT NOT NULL,
          summary_json TEXT NOT NULL DEFAULT '{}',
          snapshot_json TEXT NOT NULL DEFAULT '{}',
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_commits_source
          ON knowledge_commits(source_id, id DESC);
        "#,
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRow {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub location: String,
    pub enabled: bool,
    pub config: Value,
    pub status: String,
    pub progress: Value,
    pub error: Option<String>,
    pub created_at: i64,
    pub last_sync_at: Option<i64>,
    pub document_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRow {
    pub id: String,
    pub source_id: String,
    pub uri: String,
    pub title: String,
    pub mime: Option<String>,
    pub content_hash: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub status: String,
    pub error: Option<String>,
    pub indexed_at: i64,
    pub chunk_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkRow {
    pub id: i64,
    pub document_id: String,
    pub ordinal: i64,
    pub heading: String,
    pub content: String,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub start_offset: Option<i64>,
    pub end_offset: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCandidate {
    pub id: i64,
    pub document_id: String,
    pub source_id: String,
    pub title: String,
    pub uri: String,
    pub heading: String,
    pub content: String,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expansion_term: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSettings {
    #[serde(default = "default_decision_url")]
    pub decision_url: String,
    #[serde(default = "default_decision_model")]
    pub decision_model: String,
    #[serde(default = "default_auth_mode")]
    pub decision_auth_mode: String,
    #[serde(default = "default_max_hops")]
    pub max_hops: u8,
    #[serde(default = "default_candidate_k")]
    pub candidate_k: usize,
    #[serde(default = "default_seed_k")]
    pub seed_k: usize,
    #[serde(default = "default_expansion_terms")]
    pub expansion_terms: usize,
    #[serde(default = "default_ocr_enabled")]
    pub ocr_enabled: bool,
}

fn default_decision_url() -> String {
    "https://openrouter.ai/api/alpha/decisions".to_string()
}
fn default_decision_model() -> String {
    "typesafe/jev-1.13".to_string()
}
fn default_auth_mode() -> String {
    "bearer".to_string()
}
fn default_max_hops() -> u8 {
    2
}
fn default_candidate_k() -> usize {
    100
}
fn default_seed_k() -> usize {
    10
}
fn default_expansion_terms() -> usize {
    20
}
fn default_ocr_enabled() -> bool {
    true
}

impl Default for KnowledgeSettings {
    fn default() -> Self {
        Self {
            decision_url: default_decision_url(),
            decision_model: default_decision_model(),
            decision_auth_mode: default_auth_mode(),
            max_hops: default_max_hops(),
            candidate_k: default_candidate_k(),
            seed_k: default_seed_k(),
            expansion_terms: default_expansion_terms(),
            ocr_enabled: default_ocr_enabled(),
        }
    }
}

impl KnowledgeSettings {
    pub fn normalized(mut self) -> Self {
        self.decision_url = self.decision_url.trim().to_string();
        self.decision_model = self.decision_model.trim().to_string();
        self.decision_auth_mode = if self.decision_auth_mode == "none" {
            "none".to_string()
        } else {
            "bearer".to_string()
        };
        self.max_hops = self.max_hops.min(2);
        self.candidate_k = self.candidate_k.clamp(5, 200);
        self.seed_k = self.seed_k.clamp(1, 50);
        self.expansion_terms = self.expansion_terms.clamp(1, 100);
        self
    }
}

pub fn get_settings(conn: &Connection) -> Result<KnowledgeSettings> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM knowledge_settings WHERE key = 'config'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let parsed = raw
        .as_deref()
        .and_then(|text| serde_json::from_str::<KnowledgeSettings>(text).ok())
        .unwrap_or_default();
    Ok(parsed.normalized())
}

pub fn set_settings(conn: &Connection, settings: KnowledgeSettings) -> Result<KnowledgeSettings> {
    let normalized = settings.normalized();
    conn.execute(
        "INSERT INTO knowledge_settings(key, value) VALUES('config', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [serde_json::to_string(&normalized)?],
    )?;
    Ok(normalized)
}

pub fn insert_source(
    conn: &Connection,
    kind: &str,
    label: &str,
    location: &str,
    config: &Value,
) -> Result<SourceRow> {
    let id = format!("ksrc_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let now = now_ms();
    conn.execute(
        "INSERT INTO knowledge_sources(id, kind, label, location, enabled, config_json, status, progress_json, created_at)
         VALUES(?1, ?2, ?3, ?4, 1, ?5, 'pending', '{}', ?6)",
        params![id, kind, label, location, serde_json::to_string(config)?, now],
    )?;
    get_source(conn, &id)?.ok_or_else(|| anyhow!("inserted source disappeared"))
}

pub fn get_source(conn: &Connection, id: &str) -> Result<Option<SourceRow>> {
    conn.query_row(
        "SELECT s.id, s.kind, s.label, s.location, s.enabled, s.config_json, s.status,
                s.progress_json, s.error, s.created_at, s.last_sync_at,
                (SELECT COUNT(*) FROM knowledge_documents d WHERE d.source_id = s.id)
         FROM knowledge_sources s WHERE s.id = ?1",
        [id],
        map_source,
    )
    .optional()
    .map_err(Into::into)
}

fn map_source(row: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRow> {
    let config_json: String = row.get(5)?;
    let progress_json: String = row.get(7)?;
    Ok(SourceRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        label: row.get(2)?,
        location: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        config: serde_json::from_str(&config_json).unwrap_or_else(|_| json!({})),
        status: row.get(6)?,
        progress: serde_json::from_str(&progress_json).unwrap_or_else(|_| json!({})),
        error: row.get(8)?,
        created_at: row.get(9)?,
        last_sync_at: row.get(10)?,
        document_count: row.get(11)?,
    })
}

pub fn list_sources(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut statement = conn.prepare(
        "SELECT s.id, s.kind, s.label, s.location, s.enabled, s.config_json, s.status,
                s.progress_json, s.error, s.created_at, s.last_sync_at,
                (SELECT COUNT(*) FROM knowledge_documents d WHERE d.source_id = s.id)
         FROM knowledge_sources s ORDER BY s.created_at ASC",
    )?;
    let rows = statement
        .query_map([], map_source)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRefSource {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub location: String,
    pub enabled: bool,
    pub status: String,
    pub error: Option<String>,
    pub last_sync_at: Option<i64>,
    pub document_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRefRow {
    pub session_id: String,
    pub source_id: String,
    pub mode: String,
    pub created_at: i64,
    pub source: Option<SessionRefSource>,
}

pub fn validate_session_ref_mode(mode: &str) -> bool {
    matches!(mode, "auto" | "deep" | "tool")
}

pub fn attach_session_ref(
    conn: &Connection,
    session_id: &str,
    source_id: &str,
    mode: Option<&str>,
) -> Result<SessionRefRow> {
    if let Some(mode) = mode {
        if !validate_session_ref_mode(mode) {
            return Err(anyhow!(
                "invalid knowledge reference mode `{mode}`; expected auto, deep or tool"
            ));
        }
    }
    let source = get_source(conn, source_id)?
        .ok_or_else(|| anyhow!("knowledge source {source_id} not found"))?;
    if !source.enabled {
        return Err(anyhow!("knowledge source {source_id} is disabled"));
    }
    let existing_mode: Option<String> = conn
        .query_row(
            "SELECT mode FROM knowledge_session_refs WHERE session_id = ?1 AND source_id = ?2",
            params![session_id, source_id],
            |row| row.get(0),
        )
        .optional()?;
    let mode = mode
        .map(str::to_owned)
        .or(existing_mode)
        .unwrap_or_else(|| "auto".to_string());
    conn.execute(
        "INSERT INTO knowledge_session_refs(session_id, source_id, mode, created_at)
         VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(session_id, source_id) DO UPDATE SET mode = excluded.mode",
        params![session_id, source_id, mode, now_ms()],
    )?;
    get_session_ref(conn, session_id, source_id)?
        .ok_or_else(|| anyhow!("knowledge reference disappeared after insert"))
}

pub fn get_session_ref(
    conn: &Connection,
    session_id: &str,
    source_id: &str,
) -> Result<Option<SessionRefRow>> {
    conn.query_row(
        "SELECT r.session_id, r.source_id, r.mode, r.created_at,
                s.id, s.kind, s.label, s.location, s.enabled, s.status, s.error,
                s.last_sync_at,
                (SELECT COUNT(*) FROM knowledge_documents d WHERE d.source_id = s.id)
         FROM knowledge_session_refs r
         LEFT JOIN knowledge_sources s ON s.id = r.source_id
         WHERE r.session_id = ?1 AND r.source_id = ?2",
        params![session_id, source_id],
        map_session_ref,
    )
    .optional()
    .map_err(Into::into)
}

fn map_session_ref(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRefRow> {
    let source_id: Option<String> = row.get(4)?;
    let source = match source_id {
        Some(id) => Some(SessionRefSource {
            id,
            kind: row.get(5)?,
            label: row.get(6)?,
            location: row.get(7)?,
            enabled: row.get::<_, i64>(8)? != 0,
            status: row.get(9)?,
            error: row.get(10)?,
            last_sync_at: row.get(11)?,
            document_count: row.get(12)?,
        }),
        None => None,
    };
    Ok(SessionRefRow {
        session_id: row.get(0)?,
        source_id: row.get(1)?,
        mode: row.get(2)?,
        created_at: row.get(3)?,
        source,
    })
}

pub fn list_session_refs(conn: &Connection, session_id: &str) -> Result<Vec<SessionRefRow>> {
    let mut statement = conn.prepare(
        "SELECT r.session_id, r.source_id, r.mode, r.created_at,
                s.id, s.kind, s.label, s.location, s.enabled, s.status, s.error,
                s.last_sync_at,
                (SELECT COUNT(*) FROM knowledge_documents d WHERE d.source_id = s.id)
         FROM knowledge_session_refs r
         LEFT JOIN knowledge_sources s ON s.id = r.source_id
         WHERE r.session_id = ?1
         ORDER BY r.created_at ASC, r.source_id ASC",
    )?;
    let rows = statement
        .query_map([session_id], map_session_ref)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Enabled source ids referenced by a session, in attachment order. Disabled
/// sources stay in the reference list (so the UI can show them) but are not
/// searchable.
pub fn session_ref_source_ids(conn: &Connection, session_id: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT r.source_id FROM knowledge_session_refs r
         JOIN knowledge_sources s ON s.id = r.source_id
         WHERE r.session_id = ?1 AND s.enabled = 1
         ORDER BY r.created_at ASC, r.source_id ASC",
    )?;
    let rows = statement
        .query_map([session_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn detach_session_ref(conn: &Connection, session_id: &str, source_id: &str) -> Result<bool> {
    let removed = conn.execute(
        "DELETE FROM knowledge_session_refs WHERE session_id = ?1 AND source_id = ?2",
        params![session_id, source_id],
    )?;
    Ok(removed > 0)
}

pub fn set_session_ref_mode(
    conn: &Connection,
    session_id: &str,
    source_id: &str,
    mode: &str,
) -> Result<Option<SessionRefRow>> {
    if !validate_session_ref_mode(mode) {
        return Err(anyhow!(
            "invalid knowledge reference mode `{mode}`; expected auto, deep or tool"
        ));
    }
    let changed = conn.execute(
        "UPDATE knowledge_session_refs SET mode = ?1 WHERE session_id = ?2 AND source_id = ?3",
        params![mode, session_id, source_id],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    get_session_ref(conn, session_id, source_id)
}

pub fn delete_session_refs(conn: &Connection, session_id: &str) -> Result<usize> {
    let removed = conn.execute(
        "DELETE FROM knowledge_session_refs WHERE session_id = ?1",
        [session_id],
    )?;
    Ok(removed)
}

pub fn set_source_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<()> {
    let changed = conn.execute(
        "UPDATE knowledge_sources SET enabled = ?1 WHERE id = ?2",
        params![if enabled { 1 } else { 0 }, id],
    )?;
    if changed == 0 {
        return Err(anyhow!("knowledge source {id} not found"));
    }
    Ok(())
}

pub fn set_source_status(
    conn: &Connection,
    id: &str,
    status: &str,
    progress: Option<&Value>,
    error: Option<&str>,
    touch_sync: bool,
) -> Result<()> {
    let progress_json = progress
        .map(serde_json::to_string)
        .transpose()?
        .unwrap_or_else(|| "{}".to_string());
    conn.execute(
        "UPDATE knowledge_sources
         SET status = ?1, progress_json = ?2, error = ?3,
             last_sync_at = CASE WHEN ?4 THEN ?5 ELSE last_sync_at END
         WHERE id = ?6",
        params![
            status,
            progress_json,
            error,
            if touch_sync { 1 } else { 0 },
            now_ms(),
            id
        ],
    )?;
    Ok(())
}

pub fn delete_source(conn: &Connection, id: &str) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let chunk_ids: Vec<i64> = {
        let mut statement = tx.prepare(
            "SELECT c.id FROM knowledge_chunks c
             JOIN knowledge_documents d ON d.id = c.document_id
             WHERE d.source_id = ?1",
        )?;
        let rows = statement
            .query_map([id], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for chunk_id in chunk_ids {
        tx.execute("DELETE FROM knowledge_fts WHERE rowid = ?1", [chunk_id])?;
    }
    let deleted = tx.execute("DELETE FROM knowledge_sources WHERE id = ?1", [id])? > 0;
    tx.commit()?;
    Ok(deleted)
}

pub fn replace_document(
    conn: &Connection,
    source_id: &str,
    uri: &str,
    title: &str,
    mime: Option<&str>,
    content_hash: &str,
    size: i64,
    mtime_ns: i64,
    chunks: &[ChunkDraft],
) -> Result<String> {
    let tx = conn.unchecked_transaction()?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM knowledge_documents WHERE source_id = ?1 AND uri = ?2",
            params![source_id, uri],
            |row| row.get(0),
        )
        .optional()?;
    let now = now_ms();
    let document_id = if let Some(id) = existing {
        let old_chunks: Vec<i64> = {
            let mut statement =
                tx.prepare("SELECT id FROM knowledge_chunks WHERE document_id = ?1")?;
            let rows = statement
                .query_map([&id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for chunk_id in old_chunks {
            tx.execute("DELETE FROM knowledge_fts WHERE rowid = ?1", [chunk_id])?;
        }
        tx.execute("DELETE FROM knowledge_chunks WHERE document_id = ?1", [&id])?;
        tx.execute(
            "UPDATE knowledge_documents
             SET title = ?1, mime = ?2, content_hash = ?3, size = ?4, mtime_ns = ?5,
                 status = 'ready', error = NULL, indexed_at = ?6
             WHERE id = ?7",
            params![title, mime, content_hash, size, mtime_ns, now, &id],
        )?;
        id
    } else {
        let id = format!("kdoc_{}", &Uuid::new_v4().simple().to_string()[..12]);
        tx.execute(
            "INSERT INTO knowledge_documents(id, source_id, uri, title, mime, content_hash, size, mtime_ns, status, indexed_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'ready', ?9)",
            params![id, source_id, uri, title, mime, content_hash, size, mtime_ns, now],
        )?;
        id
    };
    for (ordinal, chunk) in chunks.iter().enumerate() {
        tx.execute(
            "INSERT INTO knowledge_chunks(document_id, ordinal, heading, content, start_line, end_line, start_offset, end_offset, content_hash)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                document_id,
                ordinal as i64,
                chunk.heading,
                chunk.content,
                chunk.start_line,
                chunk.end_line,
                chunk.start_offset,
                chunk.end_offset,
                content_hash
            ],
        )?;
        let chunk_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO knowledge_fts(rowid, title, heading, body) VALUES(?1, ?2, ?3, ?4)",
            params![
                chunk_id,
                index_text(title),
                index_text(&chunk.heading),
                index_text(&chunk.content)
            ],
        )?;
    }
    tx.commit()?;
    Ok(document_id)
}

pub fn delete_document(conn: &Connection, document_id: &str) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let chunk_ids: Vec<i64> = {
        let mut statement =
            conn.prepare("SELECT id FROM knowledge_chunks WHERE document_id = ?1")?;
        let rows = statement
            .query_map([document_id], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for chunk_id in chunk_ids {
        tx.execute("DELETE FROM knowledge_fts WHERE rowid = ?1", [chunk_id])?;
    }
    let tx_deleted = tx.execute(
        "DELETE FROM knowledge_documents WHERE id = ?1",
        [document_id],
    )? > 0;
    tx.commit()?;
    Ok(tx_deleted)
}

pub fn document_hash(conn: &Connection, source_id: &str, uri: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT content_hash FROM knowledge_documents WHERE source_id = ?1 AND uri = ?2",
            params![source_id, uri],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn list_documents(conn: &Connection, source_id: Option<&str>) -> Result<Vec<DocumentRow>> {
    let sql = "SELECT d.id, d.source_id, d.uri, d.title, d.mime, d.content_hash, d.size,
                      d.mtime_ns, d.status, d.error, d.indexed_at,
                      (SELECT COUNT(*) FROM knowledge_chunks c WHERE c.document_id = d.id)
               FROM knowledge_documents d
               WHERE (?1 IS NULL OR d.source_id = ?1)
               ORDER BY d.source_id, d.uri";
    let mut statement = conn.prepare(sql)?;
    let rows = statement
        .query_map([source_id], |row| {
            Ok(DocumentRow {
                id: row.get(0)?,
                source_id: row.get(1)?,
                uri: row.get(2)?,
                title: row.get(3)?,
                mime: row.get(4)?,
                content_hash: row.get(5)?,
                size: row.get(6)?,
                mtime_ns: row.get(7)?,
                status: row.get(8)?,
                error: row.get(9)?,
                indexed_at: row.get(10)?,
                chunk_count: row.get(11)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_document(
    conn: &Connection,
    document_id: &str,
) -> Result<Option<(DocumentRow, Vec<ChunkRow>)>> {
    let document = conn
        .query_row(
            "SELECT d.id, d.source_id, d.uri, d.title, d.mime, d.content_hash, d.size,
                    d.mtime_ns, d.status, d.error, d.indexed_at,
                    (SELECT COUNT(*) FROM knowledge_chunks c WHERE c.document_id = d.id)
             FROM knowledge_documents d WHERE d.id = ?1",
            [document_id],
            |row| {
                Ok(DocumentRow {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    uri: row.get(2)?,
                    title: row.get(3)?,
                    mime: row.get(4)?,
                    content_hash: row.get(5)?,
                    size: row.get(6)?,
                    mtime_ns: row.get(7)?,
                    status: row.get(8)?,
                    error: row.get(9)?,
                    indexed_at: row.get(10)?,
                    chunk_count: row.get(11)?,
                })
            },
        )
        .optional()?;
    let Some(document) = document else {
        return Ok(None);
    };
    let mut statement = conn.prepare(
        "SELECT id, document_id, ordinal, heading, content, start_line, end_line,
                start_offset, end_offset
         FROM knowledge_chunks WHERE document_id = ?1 ORDER BY ordinal ASC",
    )?;
    let chunks = statement
        .query_map([document_id], |row| {
            Ok(ChunkRow {
                id: row.get(0)?,
                document_id: row.get(1)?,
                ordinal: row.get(2)?,
                heading: row.get(3)?,
                content: row.get(4)?,
                start_line: row.get(5)?,
                end_line: row.get(6)?,
                start_offset: row.get(7)?,
                end_offset: row.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some((document, chunks)))
}

/// Documents of a source whose URI is not in `keep` are removed (and their
/// FTS rows cleaned) after a full folder scan.
pub fn remove_missing_documents(
    conn: &Connection,
    source_id: &str,
    keep: &HashSet<String>,
) -> Result<usize> {
    let documents = list_documents(conn, Some(source_id))?;
    let mut removed = 0;
    for document in documents {
        if !keep.contains(&document.uri) && delete_document(conn, &document.id)? {
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn total_chunks(conn: &Connection, source_ids: &[String]) -> Result<usize> {
    let count: i64 = if source_ids.is_empty() {
        conn.query_row("SELECT COUNT(*) FROM knowledge_chunks", [], |row| {
            row.get(0)
        })?
    } else {
        let ids = serde_json::to_string(source_ids)?;
        conn.query_row(
            "SELECT COUNT(*) FROM knowledge_chunks c
             JOIN knowledge_documents d ON d.id = c.document_id
             WHERE d.source_id IN (SELECT value FROM json_each(?1))",
            [ids],
            |row| row.get(0),
        )?
    };
    Ok(count as usize)
}

/// Document frequency of a term over chunk bodies (scoped to sources when
/// given). Used by the SAG2 expansion priority formula.
pub fn frequency(conn: &Connection, term: &str, source_ids: &[String]) -> Result<usize> {
    let expression = format!("body : {}", quote_phrase(term));
    let count: i64 = if source_ids.is_empty() {
        conn.query_row(
            "SELECT COUNT(*) FROM knowledge_fts WHERE knowledge_fts MATCH ?1",
            [expression],
            |row| row.get(0),
        )?
    } else {
        let ids = serde_json::to_string(source_ids)?;
        conn.query_row(
            "SELECT COUNT(*) FROM knowledge_fts
             JOIN knowledge_chunks c ON c.id = knowledge_fts.rowid
             JOIN knowledge_documents d ON d.id = c.document_id
             WHERE knowledge_fts MATCH ?1
               AND d.source_id IN (SELECT value FROM json_each(?2))",
            params![expression, ids],
            |row| row.get(0),
        )?
    };
    Ok(count as usize)
}

/// Whether a term matches any chunk not yet visited (within the source
/// scope). Used to drop expansion terms that can only return visited passages.
pub fn has_unseen_match(
    conn: &Connection,
    term: &str,
    excluded: &HashSet<i64>,
    source_ids: &[String],
) -> Result<bool> {
    let expression = quote_phrase(term);
    let excluded_json = serde_json::to_string(&excluded.iter().copied().collect::<Vec<_>>())?;
    let source_json = serde_json::to_string(source_ids)?;
    let mut statement = conn.prepare(
        "SELECT 1 FROM knowledge_fts f
         JOIN knowledge_chunks c ON c.id = f.rowid
         JOIN knowledge_documents d ON d.id = c.document_id
         WHERE knowledge_fts MATCH ?1
           AND f.rowid NOT IN (SELECT value FROM json_each(?2))
           AND (?3 = '[]' OR d.source_id IN (SELECT value FROM json_each(?3)))
           AND d.status = 'ready'
         LIMIT 1",
    )?;
    let found = statement
        .query_row(params![expression, excluded_json, source_json], |_| Ok(()))
        .optional()?
        .is_some();
    Ok(found)
}

/// One BM25 query against the chunk FTS. When `term` is present the match
/// expression is `(expression) AND "term"`, matching SAG2's per-term retrieval.
pub fn retrieve_fts(
    conn: &Connection,
    expression: &str,
    term: Option<&str>,
    excluded: &HashSet<i64>,
    source_ids: &[String],
    limit: usize,
) -> Result<Vec<KnowledgeCandidate>> {
    if expression.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let query = match term {
        Some(term) => format!("({expression}) AND {}", quote_phrase(term)),
        None => format!("({expression})"),
    };
    let excluded_json = serde_json::to_string(&excluded.iter().copied().collect::<Vec<_>>())?;
    let source_json = serde_json::to_string(source_ids)?;
    let sql = "SELECT c.id, c.document_id, d.source_id, d.title, d.uri, c.heading, c.content,
                      c.start_line, c.end_line
               FROM knowledge_fts f
               JOIN knowledge_chunks c ON c.id = f.rowid
               JOIN knowledge_documents d ON d.id = c.document_id
               WHERE knowledge_fts MATCH ?1
                 AND f.rowid NOT IN (SELECT value FROM json_each(?2))
                 AND (?3 = '[]' OR d.source_id IN (SELECT value FROM json_each(?3)))
                 AND d.status = 'ready'
               ORDER BY bm25(knowledge_fts, 2.0, 2.0, 1.0) ASC, f.rowid ASC
               LIMIT ?4";
    let mut statement = conn.prepare(sql)?;
    let rows = statement
        .query_map(
            params![query, excluded_json, source_json, limit as i64],
            |row| {
                Ok(KnowledgeCandidate {
                    id: row.get(0)?,
                    document_id: row.get(1)?,
                    source_id: row.get(2)?,
                    title: row.get(3)?,
                    uri: row.get(4)?,
                    heading: row.get(5)?,
                    content: row.get(6)?,
                    start_line: row.get(7)?,
                    end_line: row.get(8)?,
                    score: 0.0,
                    previous_score: None,
                    expansion_term: None,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
