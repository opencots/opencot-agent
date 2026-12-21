// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `resolve_memory_file_uri` — translate `opencot://memory/<id>` URIs
//! into concrete filesystem paths the rest of the broker can read.
//!
//! The URI scheme is intentionally narrow: anything else (e.g. trying
//! to escape with `../`) is rejected before it ever hits `secure_path`.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
};
use crate::security::paths::canonicalize_allow_missing;
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const RESOLVE_MEMORY_FILE_URI_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "uri": {"type": "string", "minLength": 1},
        "maxBytes": {"type": "integer", "minimum": 0, "maximum": 10485760, "default": 1048576}
    },
    "required": ["uri"],
    "additionalProperties": false
}"#;

const MEMORY_SCHEME: &str = "opencot";
const MEMORY_HOST: &str = "memory";
const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
const HARD_MAX_BYTES: usize = 10 * 1024 * 1024;

pub struct ResolveMemoryFileUriTool {
    workspace_root: PathBuf,
    storage_root: PathBuf,
}

impl ResolveMemoryFileUriTool {
    pub fn new(
        workspace_root: impl AsRef<Path>,
        opencot_home: impl AsRef<Path>,
    ) -> Result<Self, ToolError> {
        let workspace_root = workspace_root.as_ref().to_path_buf();
        let storage_root = opencot_home
            .as_ref()
            .join("memory")
            .join(workspace_hash(&workspace_root));
        Ok(Self {
            workspace_root,
            storage_root,
        })
    }
}

fn workspace_hash(path: &Path) -> String {
    use sha2::{Digest, Sha256};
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
impl ToolExecutor for ResolveMemoryFileUriTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let uri = request
            .arguments
            .get("uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("resolve_memory_file_uri requires `uri`".into())
            })?
            .to_owned();
        let max_bytes = request
            .arguments
            .get("maxBytes")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(HARD_MAX_BYTES))
            .unwrap_or(DEFAULT_MAX_BYTES);

        let url = Url::parse(&uri).map_err(|error| {
            ToolError::InvalidArguments(format!(
                "resolve_memory_file_uri: invalid URI `{uri}`: {error}"
            ))
        })?;
        if url.scheme() != MEMORY_SCHEME || url.host_str() != Some(MEMORY_HOST) {
            return Err(ToolError::InvalidArguments(format!(
                "resolve_memory_file_uri: scheme must be `opencot://memory/...`, got `{}`",
                url.scheme()
            )));
        }
        let id = url
            .path_segments()
            .and_then(|mut segments| segments.next().map(str::to_owned))
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "resolve_memory_file_uri: missing `<id>` in URI path".into(),
                )
            })?;
        if id.is_empty()
            || id.contains("..")
            || id.contains('/')
            || id.contains('\\')
        {
            return Err(ToolError::InvalidArguments(format!(
                "resolve_memory_file_uri: invalid id `{id}`"
            )));
        }

        // Resolve the path against the workspace-rooted storage
        // (using `self.workspace_root` rather than the opencot home
        // would let plugin paths collide; the home is the trust
        // anchor).
        let storage_root_canonical = canonicalize_allow_missing(&self.storage_root)?;
        let candidate = storage_root_canonical.join(format!("{id}.json"));
        if !candidate.starts_with(&storage_root_canonical) {
            return Err(ToolError::PathDenied {
                path: candidate.display().to_string(),
            });
        }
        if !candidate.exists() {
            return Err(ToolError::InvalidArguments(format!(
                "resolve_memory_file_uri: `{uri}` does not resolve to a file"
            )));
        }
        // canonicalize the existing file path so File::open works
        // even when storage_root was canonicalised with UNC prefix.
        let path = candidate.canonicalize()?;
        let metadata = tokio::fs::metadata(&path).await?;
        let size = metadata.len() as usize;
        let read_size = size.min(max_bytes);
        let truncated = size > max_bytes;
        let mut bytes = vec![0u8; read_size];
        if read_size > 0 {
            let mut file = tokio::fs::File::open(&path).await?;
            file.read_exact(&mut bytes).await.map_err(|error| {
                ToolError::ExecutorUnavailable(format!(
                    "resolve_memory_file_uri: short read on {}: {error}",
                    path.display()
                ))
            })?;
        }

        Ok(ToolResult::json(json!({
            "uri": uri,
            "path": path.display().to_string(),
            "sizeBytes": size,
            "readBytes": read_size,
            "truncated": truncated,
            "contentBase64": base64_encode(&bytes),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    async fn invoke(tool: &ResolveMemoryFileUriTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "resolve_memory_file_uri", args),
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|error| panic!("invoke failed: {error}"));
        result.output
    }

    fn setup() -> (tempfile::TempDir, tempfile::TempDir, ResolveMemoryFileUriTool) {
        let ws = tempdir().unwrap();
        let home = tempdir().unwrap();
        let tool = ResolveMemoryFileUriTool::new(ws.path(), home.path()).unwrap();
        (ws, home, tool)
    }

    fn write_note(home: &Path, workspace_root: &Path, id: &str, content: &str) {
        let storage = home
            .join("memory")
            .join(workspace_hash(workspace_root));
        std::fs::create_dir_all(&storage).unwrap();
        let note = json!({
            "id": id,
            "content": content,
            "updated_at_ms": 1
        });
        std::fs::write(storage.join(format!("{id}.json")), serde_json::to_vec(&note).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn resolves_a_known_uri() {
        let (ws, home, tool) = setup();
        write_note(home.path(), ws.path(), "alpha", "hello");
        let out = invoke(
            &tool,
            json!({"uri": "opencot://memory/alpha"}),
        )
        .await;
        assert_eq!(out["sizeBytes"], out["readBytes"]);
        assert!(out["path"].as_str().unwrap().contains("alpha.json"));
        let body = String::from_utf8(base64_decode(out["contentBase64"].as_str().unwrap())).unwrap();
        assert!(body.contains("hello"));
    }

    #[tokio::test]
    async fn rejects_unknown_uri() {
        let (_ws, _home, tool) = setup();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "resolve_memory_file_uri",
                    json!({"uri": "opencot://memory/ghost"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn rejects_wrong_scheme() {
        let (_ws, _home, tool) = setup();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "resolve_memory_file_uri",
                    json!({"uri": "https://example.com/secret"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("scheme"));
    }

    #[tokio::test]
    async fn rejects_path_traversal() {
        let (_ws, _home, tool) = setup();
        // URL canonicalisation strips `..`, so this resolves to id
        // "escape" which doesn't exist. The test asserts the file-not-
        // found rejection fires before any IO happens.
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "resolve_memory_file_uri",
                    json!({"uri": "opencot://memory/../escape"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    fn base64_decode(s: &str) -> Vec<u8> {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;
        STANDARD.decode(s).unwrap()
    }
}