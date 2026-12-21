// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `insert_edit_into_file` — MVP simplification: the LLM emits the
//! intended file contents and the tool writes them whole. Copilot's
//! `EditFileTool` does codemapper diffing to produce a WorkspaceEdit;
//! M2 deliberately drops that path. When the LLM output quality
//! justifies it, this tool can be upgraded to find the smallest edit
//! that transforms the current contents into `code` and apply it as
//! a single replace.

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

pub const INSERT_EDIT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "code": {"type": "string"},
        "explanation": {"type": "string"}
    },
    "required": ["filePath", "code"],
    "additionalProperties": false
}"#;

pub struct InsertEditIntoFileTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
    max_bytes: usize,
}

impl InsertEditIntoFileTool {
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
impl ToolExecutor for InsertEditIntoFileTool {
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
            .ok_or_else(|| {
                ToolError::InvalidArguments("insert_edit_into_file requires filePath".into())
            })?;
        let code = request
            .arguments
            .get("code")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("insert_edit_into_file requires code".into())
            })?;
        if code.len() > self.max_bytes {
            return Err(ToolError::OutputLimit {
                limit: self.max_bytes,
                actual: code.len(),
            });
        }
        let safe = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&safe) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        if let Some(parent) = safe.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let previous_bytes = tokio::fs::metadata(&safe)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(-1);
        tokio::fs::write(&safe, code.as_bytes()).await?;
        Ok(ToolResult::json(json!({
            "path": path,
            "written": true,
            "previousBytes": previous_bytes,
            "newBytes": code.len(),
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

    fn tool(dir: &Path) -> InsertEditIntoFileTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        InsertEditIntoFileTool::new(dir, ignore, 1024).unwrap()
    }

    #[tokio::test]
    async fn overwrites_existing_file() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "old content\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "insert_edit_into_file",
                    json!({"filePath": "a.txt", "code": "new content\n"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "new content\n"
        );
        assert_eq!(result.output["previousBytes"], json!(12));
    }

    #[tokio::test]
    async fn creates_missing_file_with_auto_mkdir() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "insert_edit_into_file",
                    json!({"filePath": "pkg/inner/a.txt", "code": "hi\n"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["previousBytes"], json!(-1));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("pkg/inner/a.txt")).unwrap(),
            "hi\n"
        );
    }

    #[tokio::test]
    async fn rejects_content_larger_than_max_bytes() {
        let dir = tempdir().unwrap();
        let ignore = Arc::new(IgnorePatternSet::load(dir.path()).unwrap());
        let tool = InsertEditIntoFileTool::new(dir.path(), ignore, 4).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "insert_edit_into_file",
                    json!({"filePath": "a.txt", "code": "hello world"}),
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
                    "insert_edit_into_file",
                    json!({"filePath": "../escape.txt", "code": "x"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_ignored_path() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "secret/\n").unwrap();
        std::fs::create_dir_all(dir.path().join("secret")).unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "insert_edit_into_file",
                    json!({"filePath": "secret/a.txt", "code": "x"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}
