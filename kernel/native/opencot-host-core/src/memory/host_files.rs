// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors to anonymize test fixtures.

//! Host files: markdown the person writes, indexed but never rewritten.
//!
//! This is the one way a memory enters without passing through the extractor.
//! Someone who already knows what they want remembered should be able to type
//! it into `AGENTS.md` and have it recalled — routing that through a model would
//! be slower, lossier, and would rewrite their words.
//!
//! The split is deliberate: **this module never touches the filesystem**. The
//! desktop reads the files (it already owns the workspace roots and the fs
//! permissions) and hands over `(path, size, mtime, content)`; this layer
//! decides what changed and keeps the index honest. A Rust process walking
//! workspace directories would duplicate the path-safety rules the host already
//! enforces.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::store::{fts_match, normalize_namespace, now_ms, segment_cjk, sha256_hex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFileInput {
    pub path: String,
    /// `doc` for a workspace document (AGENTS.md), `memory` for a memory file.
    #[serde(default = "default_kind")]
    pub kind: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub content: String,
}

fn default_kind() -> String {
    "doc".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFileRow {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub indexed_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFileHit {
    pub path: String,
    pub kind: String,
    /// The matching text, trimmed to something a prompt can hold.
    pub excerpt: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub added: i64,
    pub updated: i64,
    pub removed: i64,
    pub unchanged: i64,
}

pub struct MemoryHostFiles<'a> {
    connection: &'a Connection,
    namespace: String,
    workspace_id: Option<String>,
}

impl<'a> MemoryHostFiles<'a> {
    pub fn new(connection: &'a Connection, namespace: &str, workspace_id: Option<&str>) -> Self {
        Self {
            connection,
            namespace: normalize_namespace(namespace),
            workspace_id: workspace_id.map(str::to_owned),
        }
    }

    /// Bring the index in line with the files the caller just read.
    ///
    /// `(size, mtime_ns)` is the change test, which is what every poller does:
    /// hashing every file on every scan costs more than it saves, and a file
    /// whose size and nanosecond mtime both match has not changed.
    pub fn sync(&self, files: &[HostFileInput]) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        let existing: Vec<(String, String, i64, i64)> = {
            let mut statement = self.connection.prepare(
                "SELECT path, id, size, mtime_ns FROM memory_host_files WHERE namespace = ?1",
            )?;
            let rows = statement.query_map([&self.namespace], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut known: std::collections::HashMap<&str, (&str, i64, i64)> = existing
            .iter()
            .map(|(path, id, size, mtime)| (path.as_str(), (id.as_str(), *size, *mtime)))
            .collect();

        for file in files {
            let path = file.path.trim();
            if path.is_empty() {
                continue;
            }
            match known.remove(path) {
                Some((_, size, mtime)) if size == file.size && mtime == file.mtime_ns => {
                    report.unchanged += 1;
                }
                Some((id, _, _)) => {
                    self.write(id, file)?;
                    report.updated += 1;
                }
                None => {
                    let id = format!(
                        "hf-{}",
                        &sha256_hex(&format!("{}|{}", self.namespace, path))[..24]
                    );
                    self.write(&id, file)?;
                    report.added += 1;
                }
            }
        }

        for (path, (id, _, _)) in known {
            self.connection.execute(
                "DELETE FROM memory_host_files WHERE namespace = ?1 AND path = ?2",
                params![self.namespace, path],
            )?;
            self.connection.execute(
                "DELETE FROM memory_host_files_fts WHERE file_id = ?1",
                params![id],
            )?;
            report.removed += 1;
        }
        Ok(report)
    }

    fn write(&self, id: &str, file: &HostFileInput) -> Result<()> {
        let content = file.content.trim();
        let hash = sha256_hex(content);
        self.connection.execute(
            "INSERT INTO memory_host_files
               (id, namespace, workspace_id, path, kind, size, mtime_ns, content,
                content_hash, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(namespace, path) DO UPDATE SET
               workspace_id = excluded.workspace_id,
               kind = excluded.kind,
               size = excluded.size,
               mtime_ns = excluded.mtime_ns,
               content = excluded.content,
               content_hash = excluded.content_hash,
               indexed_at = excluded.indexed_at",
            params![
                id,
                self.namespace,
                self.workspace_id,
                file.path.trim(),
                file.kind.trim(),
                file.size,
                file.mtime_ns,
                content,
                hash,
                now_ms()
            ],
        )?;
        self.connection.execute(
            "DELETE FROM memory_host_files_fts WHERE file_id = ?1",
            params![id],
        )?;
        self.connection.execute(
            "INSERT INTO memory_host_files_fts (file_id, namespace, path, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                id,
                self.namespace,
                segment_cjk(file.path.trim()),
                segment_cjk(content)
            ],
        )?;
        Ok(())
    }

    /// Files that mention the query. Whole-file matches, with an excerpt around
    /// the first hit rather than the whole document — the prompt gets the part
    /// that was asked about.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<HostFileHit>> {
        let expression = fts_match(query);
        if expression.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT f0.path, f0.content, f.file_id
             FROM memory_host_files_fts f
             JOIN memory_host_files f0 ON f0.id = f.file_id
             WHERE memory_host_files_fts MATCH ?1 AND f0.namespace = ?2
             ORDER BY bm25(memory_host_files_fts)
             LIMIT ?3",
        )?;
        let mut rows = statement.query(params![expression, self.namespace, limit as i64])?;
        let mut hits = Vec::new();
        let mut rank = 0usize;
        while let Some(row) = rows.next()? {
            let content: String = row.get(1)?;
            hits.push(HostFileHit {
                path: row.get(0)?,
                kind: "doc".to_string(),
                excerpt: excerpt(&content, query, 400),
                score: 1.0 / (1.0 + rank as f64),
            });
            rank += 1;
        }
        Ok(hits)
    }

    pub fn list(&self) -> Result<Vec<HostFileRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, path, kind, size, mtime_ns, indexed_at
             FROM memory_host_files WHERE namespace = ?1 ORDER BY path ASC",
        )?;
        let rows = statement
            .query_map([&self.namespace], |row| {
                Ok(HostFileRow {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    kind: row.get(2)?,
                    size: row.get(3)?,
                    mtime_ns: row.get(4)?,
                    indexed_at: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get(&self, path: &str) -> Result<Option<String>> {
        let row = self
            .connection
            .query_row(
                "SELECT content FROM memory_host_files WHERE namespace = ?1 AND path = ?2",
                params![self.namespace, path.trim()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row)
    }
}

/// A window of the document around the first matching term.
///
/// A 4 KB `AGENTS.md` pasted whole would take the entire recall budget for one
/// file; the paragraph that matched is what the caller asked for.
fn excerpt(content: &str, query: &str, max_chars: usize) -> String {
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= max_chars {
        return content.trim().to_owned();
    }
    let needle = super::store::fts_terms(query)
        .into_iter()
        .next()
        .unwrap_or_default();
    let needle_chars: Vec<char> = needle.chars().collect();
    let at = if needle_chars.is_empty() {
        None
    } else {
        chars
            .windows(needle_chars.len())
            .position(|window| window == needle_chars.as_slice())
    };
    let center = at.unwrap_or(0);
    let half = max_chars / 2;
    let start = center.saturating_sub(half);
    let end = (start + max_chars).min(chars.len());
    let mut text: String = chars[start..end].iter().collect();
    let mut text = text.trim().to_owned();
    if start > 0 {
        text.insert(0, '…');
    }
    if end < chars.len() {
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_state<T>(run: impl FnOnce(&crate::HostState) -> T) -> T {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        run(&state)
    }

    fn file(path: &str, size: i64, mtime: i64, content: &str) -> HostFileInput {
        HostFileInput {
            path: path.to_string(),
            kind: "doc".to_string(),
            size,
            mtime_ns: mtime,
            content: content.to_string(),
        }
    }

    #[test]
    fn syncing_is_incremental_and_removes_vanished_files() {
        with_state(|state| {
            let store = MemoryHostFiles::new(&state.memory, "agent_test", Some("ws-1"));
            let first = store
                .sync(&[file("AGENTS.md", 10, 1, "本项目使用 Rust 和 SQLite"), file("memory/notes.md", 4, 1, "备注")])
                .unwrap();
            assert_eq!(first.added, 2);

            // Same size and mtime: no work. This is the whole point of not
            // hashing every file on every poll.
            let again = store
                .sync(&[file("AGENTS.md", 10, 1, "本项目使用 Rust 和 SQLite"), file("memory/notes.md", 4, 1, "备注")])
                .unwrap();
            assert_eq!(again.unchanged, 2);
            assert_eq!(again.updated, 0);

            // Changed content, changed mtime.
            let updated = store
                .sync(&[file("AGENTS.md", 12, 2, "本项目使用 Rust 和 SQLite，走 WAL")])
                .unwrap();
            assert_eq!(updated.updated, 1);
            assert_eq!(updated.removed, 1, "the file that vanished leaves the index");
            assert_eq!(store.list().unwrap().len(), 1);
        });
    }

    #[test]
    fn hand_written_files_are_searchable_alongside_memories() {
        with_state(|state| {
            let store = MemoryHostFiles::new(&state.memory, "agent_test", None);
            store
                .sync(&[file(
                    "AGENTS.md",
                    40,
                    1,
                    "# 约定\n\n提交署名用示例作者。\n\n## 许可\n\nLGPL-3.0-or-later。",
                )])
                .unwrap();
            let hits = store.search("提交署名", 5).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].path, "AGENTS.md");
            assert!(hits[0].excerpt.contains("示例作者"));
            assert!(store.search("完全无关", 5).unwrap().is_empty());
        });
    }

    #[test]
    fn a_long_document_is_excerpted_not_pasted_whole() {
        let body = "前言".repeat(500);
        let text = excerpt(&format!("{body}目标段落{body}"), "目标段落", 100);
        assert!(text.chars().count() <= 102, "got {} chars", text.chars().count());
        assert!(text.contains("目标段落"));
        assert!(text.starts_with('…'));
    }
}
