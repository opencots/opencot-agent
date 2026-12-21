// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors for safe, exclusive creation.

//! `create_file` — write a new file with auto-created parent
//! directories. Mirrors VS Code's `createFileTool.tsx` schema.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const CREATE_FILE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "content": {"type": "string"},
        "explanation": {"type": "string"}
    },
    "required": ["filePath", "content"],
    "additionalProperties": false
}"#;

pub struct CreateFileTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
    max_bytes: usize,
}

impl CreateFileTool {
    pub fn new(
        root: impl AsRef<Path>,
        ignore: Arc<IgnorePatternSet>,
        max_bytes: usize,
    ) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
            max_bytes,
        })
    }
}

#[async_trait]
impl ToolExecutor for CreateFileTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        // The scope carries the workspace this call belongs to; the field is
        // only the directory the host process happened to start in.
        let scope_root = request.workspace_root_or(&self.root);
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let path = request
            .arguments
            .get("filePath")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("create_file requires filePath".into()))?;
        let content = request
            .arguments
            .get("content")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("create_file requires content as a string".into())
            })?;
        if content.len() > self.max_bytes {
            return Err(ToolError::OutputLimit {
                limit: self.max_bytes,
                actual: content.len(),
            });
        }
        if path.split(['/', '\\']).any(|part| part.is_empty() || part.starts_with('.')
            || part.contains(':') || part.ends_with(['.', ' ']) || part.chars().any(char::is_control)) {
            return Err(ToolError::PathDenied { path: path.to_owned() });
        }
        let safe = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&safe) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        if safe.exists() {
            return Err(ToolError::FileAlreadyExists {
                path: path.to_owned(),
            });
        }
        if let Some(parent) = safe.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new().create_new(true).write(true).open(&safe).await?;
        file.write_all(content.as_bytes()).await?;
        file.flush().await?;
        Ok(ToolResult::json(json!({
            "path": path,
            "created": true,
            "bytes": content.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::IgnorePatternSet;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> CreateFileTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        CreateFileTool::new(dir, ignore, 1024).unwrap()
    }

    #[tokio::test]
    async fn creates_a_file_with_auto_mkdir_parent() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let nested = "pkg/inner/note.txt";
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": nested, "content": "hello"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        assert_eq!(result.output["bytes"], json!(5));
        let written = std::fs::read_to_string(dir.path().join(nested)).unwrap();
        assert_eq!(written, "hello");
    }

    #[tokio::test]
    async fn rejects_when_file_already_exists() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        std::fs::write(dir.path().join("x.txt"), "old").unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": "x.txt", "content": "new"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::FileAlreadyExists { .. }));
    }

    #[tokio::test]
    async fn rejects_when_path_is_ignored() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "secret/\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": "secret/x.txt", "content": "x"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_content_larger_than_max_bytes() {
        let dir = tempdir().unwrap();
        let ignore = Arc::new(IgnorePatternSet::load(dir.path()).unwrap());
        let tool = CreateFileTool::new(dir.path(), ignore, 4).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": "x.txt", "content": "hello world"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::OutputLimit { .. }));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": "../escape.txt", "content": "x"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_missing_required_argument() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_file",
                    json!({"filePath": "x.txt"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}
