// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

/// JSON Schema for the `read_file` tool. Matches the wire shape used
/// by Copilot: `filePath` is the only required argument; `startLine` /
/// `endLine` are optional inclusive bounds (1-based) for ranged reads.
pub const READ_FILE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {
            "type": "string",
            "minLength": 1
        },
        "startLine": {
            "type": "integer",
            "minimum": 1
        },
        "endLine": {
            "type": "integer",
            "minimum": 1
        }
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

pub struct ReadTool {
    root: PathBuf,
    max_bytes: usize,
}

impl ReadTool {
    pub fn new(root: impl AsRef<Path>, max_bytes: usize) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            max_bytes,
        })
    }

    fn file_path<'a>(&self, request: &'a ToolInvocation) -> Result<&'a str, ToolError> {
        request
            .arguments
            .get("filePath")
            .or_else(|| request.arguments.get("path"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("read_file requires a filePath string".into())
            })
    }

    fn range(&self, request: &ToolInvocation) -> Result<Option<(usize, usize)>, ToolError> {
        let start = request
            .arguments
            .get("startLine")
            .and_then(|value| value.as_u64());
        let end = request
            .arguments
            .get("endLine")
            .and_then(|value| value.as_u64());
        match (start, end) {
            (None, None) => Ok(None),
            (Some(start), Some(end)) => {
                if start == 0 || end == 0 || end < start {
                    return Err(ToolError::InvalidArguments(format!(
                        "read_file range must satisfy 1 <= startLine <= endLine (got {start}..{end})"
                    )));
                }
                Ok(Some((start as usize, end as usize)))
            }
            _ => Err(ToolError::InvalidArguments(
                "read_file requires both startLine and endLine when either is set".into(),
            )),
        }
    }
}

#[async_trait]
impl ToolExecutor for ReadTool {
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
        let relative = self.file_path(&request)?;
        let full = secure_path(&scope_root, relative)?;
        // "io error: 系统找不到指定的路径。 (os error 3)" is what the raw io error
        // says, and it names neither the path nor the root it was resolved
        // against — so a model that guessed a path outside the workspace has
        // nothing to correct and retries the same thing with different shell
        // commands until its tool rounds run out.
        let bytes = match std::fs::read(&full) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::InvalidArguments(format!(
                    "read: no file at `{relative}` (resolved to `{}`). `path` is relative to the \
                     workspace root; files outside it cannot be read with this tool.",
                    full.display()
                )));
            }
            Err(error) => {
                return Err(ToolError::InvalidArguments(format!(
                    "read: `{relative}` (resolved to `{}`) could not be read: {error}",
                    full.display()
                )));
            }
        };
        let truncated = bytes.len() > self.max_bytes;
        let slice = if truncated {
            &bytes[..self.max_bytes]
        } else {
            &bytes[..]
        };
        let content = String::from_utf8_lossy(slice).into_owned();
        let total_lines =
            content.matches('\n').count() + if content.ends_with('\n') { 0 } else { 1 };
        let (start_line, end_line) = match self.range(&request)? {
            Some(range) => range,
            None => (1, total_lines.max(1)),
        };
        let body: String = content
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let one_based = index + 1;
                if one_based >= start_line && one_based <= end_line {
                    Some(line)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ToolResult::json(json!({
            "path": relative,
            "content": body,
            "lineCount": total_lines,
            "truncated": truncated,
            "startLine": start_line,
            "endLine": end_line.min(total_lines.max(1)),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn reads_whole_file_when_no_range_given() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.txt"),
            "alpha\nbeta\ngamma\ndelta\nepsilon\n",
        )
        .unwrap();
        let tool = ReadTool::new(dir.path(), 1024).unwrap();
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "a.txt"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            result.output,
            json!({
                "path": "a.txt",
                "content": "alpha\nbeta\ngamma\ndelta\nepsilon",
                "lineCount": 5,
                "truncated": false,
                "startLine": 1,
                "endLine": 5,
            })
        );
    }

    /// A tool is registered once, in whatever directory the host process
    /// started; the call is what says which workspace it belongs to. Without
    /// this the agent reads (and writes) the host's own directory instead of
    /// the project the user opened, and every path still looks valid.
    #[tokio::test]
    async fn resolves_paths_against_the_scope_root_not_the_registration_root() {
        let registered = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        std::fs::write(registered.path().join("a.txt"), "host process directory\n").unwrap();
        std::fs::write(workspace.path().join("a.txt"), "the workspace the user opened\n").unwrap();

        let result = ReadTool::new(registered.path(), 1024)
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "a.txt"}),
                )
                .with_scope(
                    crate::InvocationScope::native()
                        .with_workspace_root(workspace.path().to_str()),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["content"], "the workspace the user opened");
    }

    #[tokio::test]
    async fn reads_a_subrange() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "1\n2\n3\n4\n5\n").unwrap();
        let tool = ReadTool::new(dir.path(), 1024).unwrap();
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "a.txt", "startLine": 2, "endLine": 4}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["content"], "2\n3\n4");
        assert_eq!(result.output["startLine"], 2);
        assert_eq!(result.output["endLine"], 4);
    }

    #[tokio::test]
    async fn rejects_partial_range() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "1\n").unwrap();
        let tool = ReadTool::new(dir.path(), 1024).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "a.txt", "startLine": 2}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn truncates_when_bytes_exceed_limit() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("big.txt"), "x".repeat(64)).unwrap();
        let tool = ReadTool::new(dir.path(), 16).unwrap();
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "big.txt"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["truncated"], true);
        assert_eq!(result.output["content"].as_str().unwrap().len(), 16);
    }

    /// The error a missing file produces has to name the path and the root it
    /// was resolved against. A bare `os error 3` tells the caller nothing about
    /// which of the two was wrong, and a model that cannot tell retries instead
    /// of correcting.
    #[tokio::test]
    async fn a_missing_file_says_which_path_and_which_root() {
        let dir = tempdir().unwrap();
        let tool = ReadTool::new(dir.path(), 1024).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "native/missing.rs"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("native/missing.rs"), "{message}");
        assert!(
            message.contains(&dir.path().display().to_string()),
            "the root has to be named: {message}"
        );
        assert!(message.contains("workspace root"), "{message}");
    }

    #[tokio::test]
    async fn path_outside_root_is_denied() {
        let dir = tempdir().unwrap();
        let tool = ReadTool::new(dir.path(), 1024).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read",
                    json!({"filePath": "../escape.txt"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}
