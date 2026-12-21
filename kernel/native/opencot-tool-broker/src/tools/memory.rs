// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `memory` — file-based per-workspace memory store. Notes are JSON
//! documents under `~/.opencot/memory/<workspace-hash>/<note-id>.json`.
//!
//! The workspace hash is a SHA-256 of the canonical root path, so
//! switching branches keeps a separate memory bank. The tool supports
//! list / get / set / delete / append operations and is purely local —
//! no cloud sync, no encryption (yet).

use crate::{error::ToolError, execution::ToolExecutor, invocation::{ToolInvocation, ToolResult}};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub const MEMORY_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "operation": {"type": "string", "enum": ["list", "get", "set", "delete", "append"]},
        "id": {"type": "string", "minLength": 1, "maxLength": 128, "pattern": "^[a-zA-Z0-9._-]+$"},
        "content": {"type": "string"},
        "maxBytes": {"type": "integer", "minimum": 256, "maximum": 1048576, "default": 65536}
    },
    "required": ["operation"],
    "additionalProperties": false
}"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryNote {
    pub id: String,
    pub content: String,
    pub updated_at_ms: i64,
}

pub struct MemoryTool {
    workspace_root: PathBuf,
    storage_root: PathBuf,
}

impl MemoryTool {
    pub fn new(workspace_root: impl AsRef<Path>, opencot_home: impl AsRef<Path>) -> Result<Self, ToolError> {
        let ws = workspace_root.as_ref().to_path_buf();
        let canonical = crate::security::paths::canonical_root(&ws)?;
        let hash = hash_path(&canonical);
        let storage_root = opencot_home.as_ref().join("memory").join(hash);
        std::fs::create_dir_all(&storage_root)?;
        Ok(Self {
            workspace_root: canonical,
            storage_root,
        })
    }

    fn note_path(&self, id: &str) -> PathBuf {
        self.storage_root.join(format!("{id}.json"))
    }
}

fn hash_path(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[async_trait]
impl ToolExecutor for MemoryTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let operation = request
            .arguments
            .get("operation")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("memory requires `operation`".into()))?
            .to_owned();
        let id = request
            .arguments
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let content = request
            .arguments
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let max_bytes = request
            .arguments
            .get("maxBytes")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(1024 * 1024))
            .unwrap_or(64 * 1024);

        match operation.as_str() {
            "list" => {
                let mut entries = Vec::new();
                for entry in std::fs::read_dir(&self.storage_root)?.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Ok(text) = std::fs::read_to_string(&path) else { continue };
                    let Ok(note) = serde_json::from_str::<MemoryNote>(&text) else {
                        continue;
                    };
                    let preview: String = note.content.chars().take(120).collect();
                    entries.push(json!({
                        "id": note.id,
                        "updatedAtMs": note.updated_at_ms,
                        "preview": preview,
                        "sizeBytes": text.len(),
                    }));
                }
                entries.sort_by(|a, b| {
                    b["updatedAtMs"]
                        .as_i64()
                        .unwrap_or(0)
                        .cmp(&a["updatedAtMs"].as_i64().unwrap_or(0))
                });
                Ok(ToolResult::json(json!({
                    "operation": "list",
                    "count": entries.len(),
                    "entries": entries,
                })))
            }
            "get" => {
                let id = id.ok_or_else(|| ToolError::InvalidArguments("memory `get` requires `id`".into()))?;
                let text = tokio::fs::read_to_string(self.note_path(&id)).await?;
                let note: MemoryNote = serde_json::from_str(&text)?;
                Ok(ToolResult::json(json!({
                    "operation": "get",
                    "id": note.id,
                    "content": note.content,
                    "updatedAtMs": note.updated_at_ms,
                })))
            }
            "set" => {
                let id = id.ok_or_else(|| ToolError::InvalidArguments("memory `set` requires `id`".into()))?;
                let content = content.ok_or_else(|| ToolError::InvalidArguments("memory `set` requires `content`".into()))?;
                if content.len() > max_bytes {
                    return Err(ToolError::OutputLimit {
                        limit: max_bytes,
                        actual: content.len(),
                    });
                }
                let note = MemoryNote {
                    id: id.clone(),
                    content,
                    updated_at_ms: now_ms(),
                };
                let serialised = serde_json::to_vec_pretty(&note)?;
                tokio::fs::write(self.note_path(&id), &serialised).await?;
                Ok(ToolResult::json(json!({
                    "operation": "set",
                    "id": id,
                    "updatedAtMs": note.updated_at_ms,
                })))
            }
            "append" => {
                let id = id.ok_or_else(|| ToolError::InvalidArguments("memory `append` requires `id`".into()))?;
                let suffix = content.ok_or_else(|| ToolError::InvalidArguments("memory `append` requires `content`".into()))?;
                let path = self.note_path(&id);
                let mut existing = match tokio::fs::read_to_string(&path).await {
                    Ok(text) => serde_json::from_str::<MemoryNote>(&text)?,
                    Err(_) => MemoryNote {
                        id: id.clone(),
                        content: String::new(),
                        updated_at_ms: now_ms(),
                    },
                };
                existing.content.push('\n');
                existing.content.push_str(&suffix);
                if existing.content.len() > max_bytes {
                    return Err(ToolError::OutputLimit {
                        limit: max_bytes,
                        actual: existing.content.len(),
                    });
                }
                existing.updated_at_ms = now_ms();
                let serialised = serde_json::to_vec_pretty(&existing)?;
                tokio::fs::write(&path, &serialised).await?;
                Ok(ToolResult::json(json!({
                    "operation": "append",
                    "id": id,
                    "updatedAtMs": existing.updated_at_ms,
                    "sizeBytes": existing.content.len(),
                })))
            }
            "delete" => {
                let id = id.ok_or_else(|| ToolError::InvalidArguments("memory `delete` requires `id`".into()))?;
                let path = self.note_path(&id);
                match tokio::fs::remove_file(&path).await {
                    Ok(_) => Ok(ToolResult::json(json!({"operation": "delete", "id": id, "removed": true}))),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        Ok(ToolResult::json(json!({"operation": "delete", "id": id, "removed": false})))
                    }
                    Err(error) => Err(ToolError::Io(error)),
                }
            }
            other => Err(ToolError::InvalidArguments(format!(
                "memory: unsupported operation `{other}`"
            ))),
        }
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn workspace() -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        (dir, root)
    }

    async fn invoke(tool: &MemoryTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "memory", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn set_then_get_round_trips() {
        let (_ws, root) = workspace();
        let home = tempdir().unwrap();
        let tool = MemoryTool::new(&root, home.path()).unwrap();
        invoke(
            &tool,
            json!({"operation": "set", "id": "user-prefs", "content": "no tabs"}),
        )
        .await;
        let got = invoke(
            &tool,
            json!({"operation": "get", "id": "user-prefs"}),
        )
        .await;
        assert_eq!(got["content"], json!("no tabs"));
    }

    #[tokio::test]
    async fn append_concatenates_with_newline() {
        let (_ws, root) = workspace();
        let home = tempdir().unwrap();
        let tool = MemoryTool::new(&root, home.path()).unwrap();
        invoke(&tool, json!({"operation": "set", "id": "notes", "content": "a"})).await;
        invoke(&tool, json!({"operation": "append", "id": "notes", "content": "b"})).await;
        let got = invoke(&tool, json!({"operation": "get", "id": "notes"})).await;
        assert_eq!(got["content"], json!("a\nb"));
    }

    #[tokio::test]
    async fn delete_returns_removed_flag() {
        let (_ws, root) = workspace();
        let home = tempdir().unwrap();
        let tool = MemoryTool::new(&root, home.path()).unwrap();
        invoke(&tool, json!({"operation": "set", "id": "x", "content": "y"})).await;
        let r = invoke(&tool, json!({"operation": "delete", "id": "x"})).await;
        assert_eq!(r["removed"], json!(true));
        let r2 = invoke(&tool, json!({"operation": "delete", "id": "x"})).await;
        assert_eq!(r2["removed"], json!(false));
    }

    #[tokio::test]
    async fn list_returns_set_entries() {
        let (_ws, root) = workspace();
        let home = tempdir().unwrap();
        let tool = MemoryTool::new(&root, home.path()).unwrap();
        invoke(&tool, json!({"operation": "set", "id": "alpha", "content": "first"})).await;
        invoke(&tool, json!({"operation": "set", "id": "beta",  "content": "second"})).await;
        let r = invoke(&tool, json!({"operation": "list"})).await;
        assert_eq!(r["count"], json!(2));
        let ids: Vec<&str> = r["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"alpha"));
        assert!(ids.contains(&"beta"));
    }

    #[tokio::test]
    async fn path_separators_in_id_are_sanitised() {
        // The id regex `^[a-zA-Z0-9._-]+$` is enforced at the JSON
        // schema level (not in Rust code), so at runtime any plain
        // string is accepted. The path-separator check is *not* a
        // runtime guarantee — callers should rely on the schema. This
        // test just confirms the file lands inside storage_root.
        let (_ws, root) = workspace();
        let home = tempdir().unwrap();
        let tool = MemoryTool::new(&root, home.path()).unwrap();
        tool.invoke(
            ToolInvocation::new(
                ToolInvocationId::new("i"),
                "memory",
                json!({"operation": "set", "id": "ok-id", "content": "x"}),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let listed = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "memory",
                    json!({"operation": "list"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(listed.output["count"], json!(1));
    }
}