// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Git-style version history for the built-in knowledge base.
//!
//! Every source mutation (import, sync, enable/disable, remove, restore) records
//! a commit with:
//!
//!   - a content-addressed hash and its parent hash,
//!   - an action + human readable summary,
//!   - a diff against the previous snapshot of the same source,
//!   - a full source snapshot (`knowledge_sources` row + documents + chunks)
//!     that can rebuild the source, its chunks and the FTS index.
//!
//! Restoring an older commit is itself a new commit (like `git revert`), so
//! history is append-only and a restore can always be undone.
//!
//! Settings changes are recorded as metadata-only commits (`source_id = NULL`).

use super::chunk::ChunkDraft;
use super::store::{self, now_ms};
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotChunk {
    pub ordinal: i64,
    pub heading: String,
    pub content: String,
    pub start_line: i64,
    pub end_line: i64,
    pub start_offset: i64,
    pub end_offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDocument {
    pub uri: String,
    pub title: String,
    pub mime: Option<String>,
    pub content_hash: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub status: String,
    pub indexed_at: i64,
    pub chunks: Vec<SnapshotChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSource {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub location: String,
    pub enabled: bool,
    pub config: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSnapshot {
    pub source: SnapshotSource,
    pub documents: Vec<SnapshotDocument>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocumentChange {
    pub uri: String,
    pub title: String,
    /// `added` | `modified` | `removed`
    pub change: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommitSummary {
    #[serde(default)]
    pub documents: usize,
    #[serde(default)]
    pub chunks: usize,
    #[serde(default)]
    pub added: usize,
    #[serde(default)]
    pub modified: usize,
    #[serde(default)]
    pub removed: usize,
    #[serde(default)]
    pub changes: Vec<DocumentChange>,
    #[serde(default)]
    pub changed_keys: Vec<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRow {
    pub id: i64,
    pub hash: String,
    pub parent_hash: Option<String>,
    pub source_id: Option<String>,
    pub source_label: String,
    pub source_kind: String,
    pub action: String,
    pub message: String,
    pub summary: CommitSummary,
    pub snapshot_available: bool,
    pub created_at: i64,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Full snapshot of one source: its row metadata plus every document and chunk.
pub fn snapshot_source(conn: &Connection, source_id: &str) -> Result<Option<SourceSnapshot>> {
    let Some(source) = store::get_source(conn, source_id)? else {
        return Ok(None);
    };
    let documents = store::list_documents(conn, Some(source_id))?;
    let mut snap_docs = Vec::with_capacity(documents.len());
    for document in documents {
        let chunks = store::get_document(conn, &document.id)?
            .map(|(_, chunks)| {
                chunks
                    .into_iter()
                    .map(|chunk| SnapshotChunk {
                        ordinal: chunk.ordinal,
                        heading: chunk.heading,
                        content: chunk.content,
                        start_line: chunk.start_line.unwrap_or(0),
                        end_line: chunk.end_line.unwrap_or(0),
                        start_offset: chunk.start_offset.unwrap_or(0),
                        end_offset: chunk.end_offset.unwrap_or(0),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        snap_docs.push(SnapshotDocument {
            uri: document.uri,
            title: document.title,
            mime: document.mime,
            content_hash: document.content_hash,
            size: document.size,
            mtime_ns: document.mtime_ns,
            status: document.status,
            indexed_at: document.indexed_at,
            chunks,
        });
    }
    Ok(Some(SourceSnapshot {
        source: SnapshotSource {
            id: source.id,
            kind: source.kind,
            label: source.label,
            location: source.location,
            enabled: source.enabled,
            config: source.config,
            created_at: source.created_at,
        },
        documents: snap_docs,
    }))
}

fn diff_summary(
    previous: Option<&SourceSnapshot>,
    current: &SourceSnapshot,
    action: &str,
) -> CommitSummary {
    let mut summary = CommitSummary {
        documents: current.documents.len(),
        chunks: current.documents.iter().map(|doc| doc.chunks.len()).sum(),
        ..CommitSummary::default()
    };
    summary.state = match action {
        "baseline" => Some("baseline".to_string()),
        "enable" => Some("enabled".to_string()),
        "disable" => Some("disabled".to_string()),
        "remove" => Some("removed".to_string()),
        "restore" => Some("restored".to_string()),
        _ => None,
    };
    if action == "baseline" {
        return summary;
    }
    let Some(previous) = previous else {
        summary.added = current.documents.len();
        summary.changes = current
            .documents
            .iter()
            .map(|doc| DocumentChange {
                uri: doc.uri.clone(),
                title: doc.title.clone(),
                change: "added".to_string(),
            })
            .collect();
        return summary;
    };
    let previous_by_uri: HashMap<&str, &SnapshotDocument> = previous
        .documents
        .iter()
        .map(|doc| (doc.uri.as_str(), doc))
        .collect();
    let current_uris: HashMap<&str, ()> = current
        .documents
        .iter()
        .map(|doc| (doc.uri.as_str(), ()))
        .collect();
    let mut changes = Vec::new();
    for document in &current.documents {
        match previous_by_uri.get(document.uri.as_str()) {
            None => {
                summary.added += 1;
                changes.push(DocumentChange {
                    uri: document.uri.clone(),
                    title: document.title.clone(),
                    change: "added".to_string(),
                });
            }
            Some(old)
                if old.content_hash != document.content_hash || old.title != document.title =>
            {
                summary.modified += 1;
                changes.push(DocumentChange {
                    uri: document.uri.clone(),
                    title: document.title.clone(),
                    change: "modified".to_string(),
                });
            }
            _ => {}
        }
    }
    for document in &previous.documents {
        if !current_uris.contains_key(document.uri.as_str()) {
            summary.removed += 1;
            changes.push(DocumentChange {
                uri: document.uri.clone(),
                title: document.title.clone(),
                change: "removed".to_string(),
            });
        }
    }
    summary.changes = changes;
    summary
}

fn default_message(action: &str, label: &str, summary: &CommitSummary) -> String {
    match action {
        "baseline" => format!("记录基线版本「{label}」"),
        "import" => format!("导入来源「{label}」：{} 个文档", summary.documents),
        "sync" => {
            let mut parts = Vec::new();
            if summary.added > 0 {
                parts.push(format!("新增 {}", summary.added));
            }
            if summary.modified > 0 {
                parts.push(format!("更新 {}", summary.modified));
            }
            if summary.removed > 0 {
                parts.push(format!("移除 {}", summary.removed));
            }
            if parts.is_empty() {
                format!("同步来源「{label}」")
            } else {
                format!("同步「{label}」：{}", parts.join("、"))
            }
        }
        "enable" => format!("启用来源「{label}」"),
        "disable" => format!("停用来源「{label}」"),
        "remove" => format!("移除来源「{label}」"),
        "restore" => format!("恢复来源「{label}」"),
        other => format!("{other}「{label}」"),
    }
}

fn parent_hash(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT hash FROM knowledge_commits ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?)
}

fn next_hash(
    conn: &Connection,
    parent: Option<&str>,
    source_id: Option<&str>,
    action: &str,
    snapshot_json: &str,
    now: i64,
) -> Result<String> {
    let mut salt = 0u32;
    loop {
        let material = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            parent.unwrap_or(""),
            source_id.unwrap_or(""),
            action,
            now,
            salt,
            snapshot_json
        );
        let hash = sha256_hex(material.as_bytes());
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_commits WHERE hash = ?1)",
            [&hash],
            |row| row.get(0),
        )?;
        if exists == 0 {
            return Ok(hash);
        }
        salt += 1;
    }
}

fn insert_commit(
    conn: &Connection,
    snapshot: Option<&SourceSnapshot>,
    source_id: Option<&str>,
    source_label: &str,
    source_kind: &str,
    action: &str,
    message: &str,
    summary: &CommitSummary,
) -> Result<CommitRow> {
    let snapshot_json = match snapshot {
        Some(snapshot) => serde_json::to_string(snapshot)?,
        None => "{}".to_string(),
    };
    let summary_json = serde_json::to_string(summary)?;
    let parent = parent_hash(conn)?;
    let now = now_ms();
    let hash = next_hash(
        conn,
        parent.as_deref(),
        source_id,
        action,
        &snapshot_json,
        now,
    )?;
    conn.execute(
        "INSERT INTO knowledge_commits(
           hash, parent_hash, source_id, source_label, source_kind, action, message,
           summary_json, snapshot_json, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            hash,
            parent,
            source_id,
            source_label,
            source_kind,
            action,
            message,
            summary_json,
            snapshot_json,
            now
        ],
    )?;
    Ok(CommitRow {
        id: conn.last_insert_rowid(),
        hash,
        parent_hash: parent,
        source_id: source_id.map(str::to_owned),
        source_label: source_label.to_string(),
        source_kind: source_kind.to_string(),
        action: action.to_string(),
        message: message.to_string(),
        summary: summary.clone(),
        snapshot_available: snapshot.is_some(),
        created_at: now,
    })
}

fn previous_commit_snapshot(conn: &Connection, source_id: &str) -> Result<Option<SourceSnapshot>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT snapshot_json FROM knowledge_commits
             WHERE source_id = ?1 AND snapshot_json != '{}'
             ORDER BY id DESC LIMIT 1",
            [source_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|text| serde_json::from_str::<SourceSnapshot>(&text).ok()))
}

/// Record the current state of a source as a commit.
///
/// `previous_override` lets restore compute its diff against the live state
/// before the restore instead of the previous stored snapshot. `sync` returns
/// `None` when the documents did not change, so a no-op sync does not create
/// noise in the history.
pub fn commit_source_change(
    conn: &Connection,
    source_id: &str,
    action: &str,
    message_override: Option<&str>,
    previous_override: Option<&SourceSnapshot>,
) -> Result<Option<CommitRow>> {
    let Some(snapshot) = snapshot_source(conn, source_id)? else {
        return Ok(None);
    };
    let previous = match previous_override {
        Some(previous) => Some(previous.clone()),
        None => previous_commit_snapshot(conn, source_id)?,
    };
    let summary = diff_summary(previous.as_ref(), &snapshot, action);
    if action == "sync" && summary.changes.is_empty() {
        return Ok(None);
    }
    let message = message_override
        .map(str::to_owned)
        .unwrap_or_else(|| default_message(action, &snapshot.source.label, &summary));
    let commit = insert_commit(
        conn,
        Some(&snapshot),
        Some(&snapshot.source.id),
        &snapshot.source.label,
        &snapshot.source.kind,
        action,
        &message,
        &summary,
    )?;
    Ok(Some(commit))
}

/// Snapshot a source immediately before deleting it and record the removal.
pub fn record_removed_source(
    conn: &Connection,
    snapshot: &SourceSnapshot,
) -> Result<CommitRow> {
    let previous = previous_commit_snapshot(conn, &snapshot.source.id)?;
    let summary = diff_summary(previous.as_ref(), snapshot, "remove");
    let message = default_message("remove", &snapshot.source.label, &summary);
    insert_commit(
        conn,
        Some(snapshot),
        Some(&snapshot.source.id),
        &snapshot.source.label,
        &snapshot.source.kind,
        "remove",
        &message,
        &summary,
    )
}

/// Record a metadata-only commit for settings changes.
pub fn record_settings_commit(
    conn: &Connection,
    changed_keys: &[String],
) -> Result<Option<CommitRow>> {
    if changed_keys.is_empty() {
        return Ok(None);
    }
    let summary = CommitSummary {
        changed_keys: changed_keys.to_vec(),
        ..CommitSummary::default()
    };
    let message = format!("更新知识库设置：{}", changed_keys.join("、"));
    let commit = insert_commit(
        conn,
        None,
        None,
        "知识库设置",
        "settings",
        "settings.update",
        &message,
        &summary,
    )?;
    Ok(Some(commit))
}

fn row_to_commit(row: &rusqlite::Row<'_>) -> rusqlite::Result<(CommitRow, String)> {
    let summary_json: String = row.get(8)?;
    let snapshot_json: String = row.get(9)?;
    let summary =
        serde_json::from_str::<CommitSummary>(&summary_json).unwrap_or_default();
    let snapshot_available = snapshot_json != "{}" && !snapshot_json.is_empty();
    Ok((
        CommitRow {
            id: row.get(0)?,
            hash: row.get(1)?,
            parent_hash: row.get(2)?,
            source_id: row.get(3)?,
            source_label: row.get(4)?,
            source_kind: row.get(5)?,
            action: row.get(6)?,
            message: row.get(7)?,
            summary,
            snapshot_available,
            created_at: row.get(10)?,
        },
        snapshot_json,
    ))
}

const COMMIT_COLUMNS: &str = "id, hash, parent_hash, source_id, source_label, source_kind, action, message, summary_json, snapshot_json, created_at";

pub fn list_commits(
    conn: &Connection,
    source_id: Option<&str>,
    limit: usize,
) -> Result<Vec<CommitRow>> {
    let limit = limit.clamp(1, 500) as i64;
    let sql = format!(
        "SELECT {COMMIT_COLUMNS} FROM knowledge_commits
         WHERE (?1 IS NULL OR source_id = ?1)
         ORDER BY id DESC LIMIT ?2"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement
        .query_map(params![source_id, limit], |row| row_to_commit(row).map(|(commit, _)| commit))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_commit_detail(
    conn: &Connection,
    hash: &str,
) -> Result<Option<(CommitRow, Option<SourceSnapshot>)>> {
    let sql = format!("SELECT {COMMIT_COLUMNS} FROM knowledge_commits WHERE hash = ?1");
    let row = conn
        .query_row(&sql, [hash], row_to_commit)
        .optional()?;
    Ok(row.map(|(commit, snapshot_json)| {
        let snapshot = if snapshot_json == "{}" || snapshot_json.is_empty() {
            None
        } else {
            serde_json::from_str::<SourceSnapshot>(&snapshot_json).ok()
        };
        (commit, snapshot)
    }))
}

/// Make sure every existing source has at least one commit, so history is
/// immediately useful for sources created before versioning existed.
pub fn ensure_baselines(conn: &Connection) -> Result<()> {
    let now = now_ms();
    for source in store::list_sources(conn)? {
        // An indexing run will write its own import/sync commit when it ends;
        // creating a baseline mid-flight would race it.
        if source.status == "pending" || source.status == "indexing" {
            continue;
        }
        // A source that just finished indexing sets `last_sync_at` slightly
        // before its indexer thread writes the import commit. Skipping fresh
        // sources avoids racing that commit with a spurious baseline.
        if source
            .last_sync_at
            .is_some_and(|synced| now.saturating_sub(synced) < 10_000)
        {
            continue;
        }
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_commits WHERE source_id = ?1)",
            [&source.id],
            |row| row.get(0),
        )?;
        if exists != 0 {
            continue;
        }
        let Some(snapshot) = snapshot_source(conn, &source.id)? else {
            continue;
        };
        let summary = diff_summary(None, &snapshot, "baseline");
        let message = default_message("baseline", &snapshot.source.label, &summary);
        insert_commit(
            conn,
            Some(&snapshot),
            Some(&snapshot.source.id),
            &snapshot.source.label,
            &snapshot.source.kind,
            "baseline",
            &message,
            &summary,
        )?;
    }
    Ok(())
}

/// Rebuild a source (metadata, documents, chunks and FTS) from a commit snapshot
/// and append a new `restore` commit describing the change.
pub fn restore_commit(conn: &Connection, hash: &str) -> Result<(CommitRow, String)> {
    let (original, snapshot) = get_commit_detail(conn, hash)?
        .ok_or_else(|| anyhow!("knowledge version {hash} not found"))?;
    let snapshot = snapshot.ok_or_else(|| {
        anyhow!("knowledge version {hash} has no content snapshot to restore")
    })?;
    let source_id = snapshot.source.id.clone();
    let current = snapshot_source(conn, &source_id)?;
    let now = now_ms();
    let config_json = serde_json::to_string(&snapshot.source.config)?;
    let existing = store::get_source(conn, &source_id)?;
    if existing.is_some() {
        conn.execute(
            "UPDATE knowledge_sources
             SET kind = ?1, label = ?2, location = ?3, enabled = ?4, config_json = ?5,
                 status = 'ready', progress_json = '{}', error = NULL, last_sync_at = ?6
             WHERE id = ?7",
            params![
                snapshot.source.kind,
                snapshot.source.label,
                snapshot.source.location,
                if snapshot.source.enabled { 1 } else { 0 },
                config_json,
                now,
                source_id
            ],
        )?;
    } else {
        let created_at = if snapshot.source.created_at > 0 {
            snapshot.source.created_at
        } else {
            now
        };
        conn.execute(
            "INSERT INTO knowledge_sources(
               id, kind, label, location, enabled, config_json, status, progress_json,
               error, created_at, last_sync_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'ready', '{}', NULL, ?7, ?8)",
            params![
                source_id,
                snapshot.source.kind,
                snapshot.source.label,
                snapshot.source.location,
                if snapshot.source.enabled { 1 } else { 0 },
                config_json,
                created_at,
                now
            ],
        )?;
    }
    // Replace the live documents/chunks/FTS with the snapshot.
    for document in store::list_documents(conn, Some(&source_id))? {
        store::delete_document(conn, &document.id)?;
    }
    for document in &snapshot.documents {
        let chunks: Vec<ChunkDraft> = document
            .chunks
            .iter()
            .map(|chunk| ChunkDraft {
                heading: chunk.heading.clone(),
                content: chunk.content.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                start_offset: chunk.start_offset,
                end_offset: chunk.end_offset,
            })
            .collect();
        store::replace_document(
            conn,
            &source_id,
            &document.uri,
            &document.title,
            document.mime.as_deref(),
            &document.content_hash,
            document.size,
            document.mtime_ns,
            &chunks,
        )?;
    }
    let short = &original.hash[..original.hash.len().min(8)];
    let message = format!("恢复到版本 {short}：{}", original.message);
    let restored = commit_source_change(
        conn,
        &source_id,
        "restore",
        Some(&message),
        current.as_ref(),
    )?
    .ok_or_else(|| anyhow!("could not record restore commit"))?;
    Ok((restored, source_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::indexer::index_source;
    use serde_json::json;
    use std::collections::HashSet;

    fn search_hits(conn: &Connection, query: &str) -> Vec<crate::knowledge::store::KnowledgeCandidate> {
        let expression = crate::knowledge::text::match_query(query);
        store::retrieve_fts(conn, &expression, None, &HashSet::new(), &[], 10).unwrap()
    }

    #[test]
    fn sync_history_diff_and_restore_rebuilds_index() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        let alpha = docs.join("alpha.md");
        std::fs::write(&alpha, "# Alpha\nalphaone marker\n").unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source = store::insert_source(
            &conn,
            "folder",
            "Docs",
            &docs.to_string_lossy(),
            &json!({}),
        )
        .unwrap();
        index_source(&conn, &source).unwrap();
        let first = commit_source_change(&conn, &source.id, "import", None, None)
            .unwrap()
            .unwrap();
        assert_eq!(first.summary.added, 1);
        assert_eq!(first.summary.changes[0].change, "added");

        std::fs::write(&alpha, "# Alpha\nalphatwo marker\n").unwrap();
        index_source(&conn, &source).unwrap();
        let second = commit_source_change(&conn, &source.id, "sync", None, None)
            .unwrap()
            .unwrap();
        assert_eq!(second.summary.modified, 1);
        assert_eq!(second.parent_hash.as_deref(), Some(first.hash.as_str()));
        assert!(second.summary.changes.iter().any(|c| c.change == "modified"));

        // A no-op sync is not a commit.
        assert!(commit_source_change(&conn, &source.id, "sync", None, None)
            .unwrap()
            .is_none());

        let commits = list_commits(&conn, Some(&source.id), 10).unwrap();
        assert_eq!(commits.len(), 2);

        // Current content is the second generation.
        assert!(!search_hits(&conn, "alphatwo").is_empty());
        assert!(search_hits(&conn, "alphaone").is_empty());

        let (restored, restored_source) = restore_commit(&conn, &first.hash).unwrap();
        assert_eq!(restored_source, source.id);
        assert_eq!(restored.action, "restore");
        assert_eq!(restored.summary.modified, 1);
        assert!(!search_hits(&conn, "alphaone").is_empty());
        assert!(search_hits(&conn, "alphatwo").is_empty());

        let detail = get_commit_detail(&conn, &first.hash).unwrap().unwrap();
        let snapshot = detail.1.unwrap();
        assert_eq!(snapshot.documents.len(), 1);
        assert!(snapshot.documents[0].chunks[0].content.contains("alphaone"));
    }

    #[test]
    fn removed_source_keeps_history_and_can_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source = store::insert_source(
            &conn,
            "text",
            "Pasted",
            "",
            &json!({"content": "nebula restore me", "title": "Pasted"}),
        )
        .unwrap();
        index_source(&conn, &source).unwrap();
        let imported = commit_source_change(&conn, &source.id, "import", None, None)
            .unwrap()
            .unwrap();
        let snapshot = snapshot_source(&conn, &source.id).unwrap().unwrap();
        assert!(store::delete_source(&conn, &source.id).unwrap());
        let removed = record_removed_source(&conn, &snapshot).unwrap();
        assert_eq!(removed.action, "remove");
        assert!(store::get_source(&conn, &source.id).unwrap().is_none());

        let restored = restore_commit(&conn, &imported.hash).unwrap();
        assert_eq!(restored.1, source.id);
        let source_row = store::get_source(&conn, &source.id).unwrap().unwrap();
        assert_eq!(source_row.label, "Pasted");
        assert_eq!(source_row.status, "ready");
        assert!(!search_hits(&conn, "restore me").is_empty());
        // Removing and restoring are both in the log.
        let commits = list_commits(&conn, Some(&source.id), 20).unwrap();
        assert!(commits.iter().any(|c| c.action == "remove"));
        assert!(commits.iter().any(|c| c.action == "restore"));
    }

    #[test]
    fn baselines_are_created_once_and_settings_commits_have_no_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source = store::insert_source(
            &conn,
            "text",
            "Note",
            "",
            &json!({"content": "baseline body", "title": "Note"}),
        )
        .unwrap();
        index_source(&conn, &source).unwrap();
        conn.execute(
            "UPDATE knowledge_sources SET last_sync_at = 1 WHERE id = ?1",
            [&source.id],
        )
        .unwrap();
        ensure_baselines(&conn).unwrap();
        ensure_baselines(&conn).unwrap();
        assert_eq!(list_commits(&conn, None, 10).unwrap().len(), 1);
        let settings_commit = record_settings_commit(&conn, &["ocrEnabled".to_string()])
            .unwrap()
            .unwrap();
        assert!(!settings_commit.snapshot_available);
        let detail = get_commit_detail(&conn, &settings_commit.hash).unwrap().unwrap();
        assert!(detail.1.is_none());
        assert!(restore_commit(&conn, &settings_commit.hash).is_err());
    }
}
