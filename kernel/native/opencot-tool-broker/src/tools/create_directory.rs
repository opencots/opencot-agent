// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `create_directory` — create a directory. Mirrors Copilot's
//! `mkdir -p` semantics: idempotent for parents, but the target
//! itself must not already exist as a non-directory.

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

pub const CREATE_DIRECTORY_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "explanation": {"type": "string"}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

pub struct CreateDirectoryTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl CreateDirectoryTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for CreateDirectoryTool {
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
                ToolError::InvalidArguments("create_directory requires filePath".into())
            })?;
        let safe = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&safe) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        // Disambiguate: refuse if the path exists and isn't a directory.
        // If the directory already exists we report success (`mkdir -p`
        // semantics); if it's a file we fail.
        match tokio::fs::metadata(&safe).await {
            Ok(metadata) if metadata.is_dir() => {
                return Ok(ToolResult::json(json!({
                    "path": path,
                    "created": false,
                    "existed": true,
                })));
            }
            Ok(_) => {
                return Err(ToolError::FileAlreadyExists {
                    path: path.to_owned(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::create_dir_all(&safe).await?;
            }
            Err(error) => return Err(ToolError::Io(error)),
        }
        Ok(ToolResult::json(json!({
            "path": path,
            "created": true,
            "existed": false,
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

    fn tool(dir: &Path) -> CreateDirectoryTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        CreateDirectoryTool::new(dir, ignore).unwrap()
    }

    #[tokio::test]
    async fn creates_a_new_directory() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_directory",
                    json!({"filePath": "pkg/inner"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        assert!(dir.path().join("pkg/inner").is_dir());
    }

    #[tokio::test]
    async fn existing_directory_is_idempotent() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("already")).unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_directory",
                    json!({"filePath": "already"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(false));
        assert_eq!(result.output["existed"], json!(true));
    }

    #[tokio::test]
    async fn existing_file_at_target_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("blocker"), "x").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_directory",
                    json!({"filePath": "blocker"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::FileAlreadyExists { .. }));
    }

    #[tokio::test]
    async fn rejects_ignored_path() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "secret/\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_directory",
                    json!({"filePath": "secret/sub"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}
