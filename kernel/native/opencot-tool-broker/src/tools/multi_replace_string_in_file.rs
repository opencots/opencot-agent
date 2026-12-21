// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `multi_replace_string_in_file` — apply a batch of replacements to
//! a single file atomically. Mirrors Copilot's
//! `multiReplaceStringTool.tsx`: every replacement is matched
//! individually with the four-layer fallback; conflicts (overlapping
//! ranges after sorting) are reported before any write happens.

use super::matching::{apply_edits, detect_conflicts, find_unique_match, telemetry_attrs};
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

pub const MULTI_REPLACE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "replacements": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "oldString": {"type": "string", "minLength": 1},
                    "newString": {"type": "string"}
                },
                "required": ["oldString", "newString"],
                "additionalProperties": false
            }
        },
        "explanation": {"type": "string"}
    },
    "required": ["filePath", "replacements"],
    "additionalProperties": false
}"#;

pub struct MultiReplaceStringInFileTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
    max_bytes: usize,
}

impl MultiReplaceStringInFileTool {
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
impl ToolExecutor for MultiReplaceStringInFileTool {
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
                ToolError::InvalidArguments("multi_replace_string_in_file requires filePath".into())
            })?;
        let replacements = request
            .arguments
            .get("replacements")
            .and_then(|value| value.as_array())
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "multi_replace_string_in_file requires replacements array".into(),
                )
            })?;
        if replacements.is_empty() {
            return Err(ToolError::InvalidArguments(
                "multi_replace_string_in_file requires at least one replacement".into(),
            ));
        }

        let safe = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&safe) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        let doc = tokio::fs::read_to_string(&safe).await?;

        // First pass: collect every successful match. Failures are
        // tallied but do not abort the batch — Copilot surfaces them
        // so the LLM can correct the bad replacement and re-issue.
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        let mut successes = 0u32;
        let mut failures: Vec<serde_json::Value> = Vec::new();
        for (index, repl) in replacements.iter().enumerate() {
            let old = repl
                .get("oldString")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArguments(format!(
                        "replacements[{index}] is missing oldString"
                    ))
                })?;
            let new = repl
                .get("newString")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArguments(format!(
                        "replacements[{index}] is missing newString"
                    ))
                })?;
            match find_unique_match(&doc, old, new) {
                super::matching::MatchResult::Edit { matched, .. } => {
                    edits.push((
                        matched.start,
                        matched.start + matched.length,
                        new.to_owned(),
                    ));
                    successes += 1;
                }
                other => {
                    failures.push(json!({
                        "index": index,
                        "oldString": old,
                        "layer": telemetry_attrs(&other),
                    }));
                }
            }
        }

        // Conflict detection: every match must produce a disjoint
        // range after sorting. Failures are reported before any write
        // so the caller can re-issue with corrected context.
        if let Some((prev_end, next_start)) =
            detect_conflicts(&edits.iter().map(|(s, e, _)| (*s, *e)).collect::<Vec<_>>())
        {
            return Err(ToolError::InvalidArguments(format!(
                "multi_replace_string_in_file has overlapping replacements: [{prev_end},{next_start})"
            )));
        }

        let updated = apply_edits(
            &doc,
            &edits
                .iter()
                .map(|(s, e, r)| (*s, *e, r.as_str()))
                .collect::<Vec<_>>(),
        );
        if updated.len() > self.max_bytes {
            return Err(ToolError::OutputLimit {
                limit: self.max_bytes,
                actual: updated.len(),
            });
        }
        tokio::fs::write(&safe, updated.as_bytes()).await?;
        Ok(ToolResult::json(json!({
            "path": path,
            "applied": successes,
            "failures": failures,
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

    fn tool(dir: &Path) -> MultiReplaceStringInFileTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        MultiReplaceStringInFileTool::new(dir, ignore, 1024).unwrap()
    }

    #[tokio::test]
    async fn applies_multiple_independent_edits() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nbeta\ngamma\ndelta\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "multi_replace_string_in_file",
                    json!({
                        "filePath": "a.txt",
                        "replacements": [
                            {"oldString": "alpha", "newString": "ALPHA"},
                            {"oldString": "gamma", "newString": "GAMMA"}
                        ]
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["applied"], json!(2));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ALPHA\nbeta\nGAMMA\ndelta\n"
        );
    }

    #[tokio::test]
    async fn overlapping_edits_are_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "multi_replace_string_in_file",
                    json!({
                        "filePath": "a.txt",
                        "replacements": [
                            {"oldString": "hello world", "newString": "HELLO WORLD"},
                            {"oldString": "world", "newString": "rust"}
                        ]
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("overlapping"));
        // File must not be modified when validation fails.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello world"
        );
    }

    #[tokio::test]
    async fn unmatchable_replacement_is_tallied_but_does_not_abort() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nbeta\n").unwrap();
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "multi_replace_string_in_file",
                    json!({
                        "filePath": "a.txt",
                        "replacements": [
                            {"oldString": "alpha", "newString": "ALPHA"},
                            {"oldString": "missing", "newString": "x"}
                        ]
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["applied"], json!(1));
        assert_eq!(result.output["failures"].as_array().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ALPHA\nbeta\n"
        );
    }

    #[tokio::test]
    async fn empty_replacements_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "multi_replace_string_in_file",
                    json!({"filePath": "a.txt", "replacements": []}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("at least one replacement"));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "multi_replace_string_in_file",
                    json!({
                        "filePath": "../escape.txt",
                        "replacements": [{"oldString": "x", "newString": "y"}]
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}
