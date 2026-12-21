// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `replace_string_in_file` — single-shot string replacement with a
//! four-layer fallback (exact → CRLF/LF normalised → fuzzy ≤5 lines →
//! trim trailing whitespace). Ported from VS Code's
//! [`AbstractReplaceStringTool.tsx`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/abstractReplaceStringTool.tsx)
//! / [`findReplaceMatch.ts`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/findReplaceMatch.ts).

use super::matching::{find_unique_match, telemetry_attrs, MatchResult};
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

pub const REPLACE_STRING_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "oldString": {"type": "string", "minLength": 1},
        "newString": {"type": "string"},
        "explanation": {"type": "string"}
    },
    "required": ["filePath", "oldString", "newString"],
    "additionalProperties": false
}"#;

pub struct ReplaceStringInFileTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
    max_bytes: usize,
}

impl ReplaceStringInFileTool {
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
impl ToolExecutor for ReplaceStringInFileTool {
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
                ToolError::InvalidArguments("replace_string_in_file requires filePath".into())
            })?;
        let old = request
            .arguments
            .get("oldString")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("replace_string_in_file requires oldString".into())
            })?;
        let new = request
            .arguments
            .get("newString")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("replace_string_in_file requires newString".into())
            })?;
        let safe = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&safe) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        let doc = tokio::fs::read_to_string(&safe).await?;
        let result = find_unique_match(&doc, old, new);
        let layer = telemetry_attrs(&result);
        let matched = match result {
            MatchResult::Edit { matched, .. } => matched,
            other => return other.into_edit().map(|_| unreachable!()),
        };
        let mut updated = String::with_capacity(doc.len() + new.len());
        updated.push_str(&doc[..matched.start]);
        updated.push_str(new);
        updated.push_str(&doc[matched.start + matched.length..]);
        if updated.len() > self.max_bytes {
            return Err(ToolError::OutputLimit {
                limit: self.max_bytes,
                actual: updated.len(),
            });
        }
        tokio::fs::write(&safe, updated.as_bytes()).await?;
        Ok(ToolResult::json(json!({
            "path": path,
            "replaced": true,
            "match": layer,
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

    fn tool(dir: &Path) -> ReplaceStringInFileTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        ReplaceStringInFileTool::new(dir, ignore, 1024).unwrap()
    }

    #[tokio::test]
    async fn replaces_an_exact_substring() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "world", "newString": "rust"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello rust\n"
        );
        assert_eq!(result.output["match"]["layer"], json!("exact"));
    }

    #[tokio::test]
    async fn ambiguous_match_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x x x\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "x", "newString": "y"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("matches 3 locations"));
    }

    #[tokio::test]
    async fn line_normalised_matches_crlf() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\r\nbeta\r\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "beta\n", "newString": "BETA"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "alpha\r\nBETA\r\n"
        );
        assert_eq!(result.output["match"]["layer"], json!("line_normalised"));
    }

    #[tokio::test]
    async fn fuzzy_layer_handles_typo() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "betx", "newString": "BETA"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["match"]["layer"], json!("fuzzy"));
    }

    #[tokio::test]
    async fn trimmed_layer_handles_trailing_whitespace() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha   \nbeta\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "alpha\n", "newString": "ALPHA"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["match"]["layer"], json!("trimmed"));
    }

    #[tokio::test]
    async fn no_match_returns_invalid_arguments() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "missing", "newString": "x"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn empty_old_string_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "", "newString": "y"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("oldString must not be empty"));
    }

    #[tokio::test]
    async fn rejects_when_output_exceeds_max_bytes() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
        let ignore = Arc::new(IgnorePatternSet::load(dir.path()).unwrap());
        let tool = ReplaceStringInFileTool::new(dir.path(), ignore, 8).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "a.txt", "oldString": "x", "newString": "0123456789"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::OutputLimit { .. }));
    }

    #[tokio::test]
    async fn rejects_ignored_path() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "secret/\n").unwrap();
        std::fs::create_dir(dir.path().join("secret")).unwrap();
        std::fs::write(dir.path().join("secret/x.txt"), "x\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "replace_string_in_file",
                    json!({"filePath": "secret/x.txt", "oldString": "x", "newString": "y"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}
