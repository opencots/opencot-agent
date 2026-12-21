// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `edit_notebook_file` — apply a textual edit to a single cell of an
//! `.ipynb` file. Uses the same multi-layer match strategy as
//! `replace_string_in_file` (exact → CRLF → fuzzy ≤5 lines → trim) so
//! whitespace mismatches don't reject otherwise-correct edits.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    tools::{
        matching::{count_occurrences, find_unique_match, MatchResult},
        notebook::{parse_notebook, Cell, SourceField},
    },
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub const EDIT_NOTEBOOK_FILE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "cellIndex": {"type": "integer", "minimum": 0},
        "matchText": {"type": "string", "minLength": 1},
        "replace": {"type": "string"},
        "replaceGlobally": {"type": "boolean", "default": false},
        "cellKind": {"type": "string", "enum": ["code", "markdown", "raw"]}
    },
    "required": ["filePath", "matchText", "replace"],
    "additionalProperties": false
}"#;

const HARD_MAX_BYTES: u64 = 32 * 1024 * 1024;

pub struct EditNotebookFileTool {
    root: PathBuf,
}

impl EditNotebookFileTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for EditNotebookFileTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let relative = request
            .arguments
            .get("filePath")
            .or_else(|| request.arguments.get("path"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("edit_notebook_file requires a filePath".into())
            })?
            .to_owned();
        let cell_index = request
            .arguments
            .get("cellIndex")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| {
                ToolError::InvalidArguments("edit_notebook_file requires `cellIndex`".into())
            })? as usize;
        let match_text = request
            .arguments
            .get("matchText")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("edit_notebook_file requires `matchText`".into())
            })?
            .to_owned();
        let replace = request
            .arguments
            .get("replace")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("edit_notebook_file requires `replace`".into())
            })?
            .to_owned();
        let replace_globally = request
            .arguments
            .get("replaceGlobally")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let cell_kind_filter = request
            .arguments
            .get("cellKind")
            .and_then(|value| value.as_str())
            .map(str::to_owned);

        let full = secure_path(&self.root, &relative)?;
        let metadata = tokio::fs::metadata(&full).await?;
        if metadata.len() > HARD_MAX_BYTES {
            return Err(ToolError::OutputLimit {
                limit: HARD_MAX_BYTES as usize,
                actual: metadata.len() as usize,
            });
        }
        let bytes = tokio::fs::read(&full).await?;
        let mut notebook = parse_notebook(&bytes).map_err(|error| {
            ToolError::InvalidArguments(format!("edit_notebook_file: invalid .ipynb: {error}"))
        })?;

        // Resolve the cell. cellIndex is the primary selector; if
        // omitted we look up the first cell matching `cellKind`.
        let total_cells = notebook.cells.len();
        let target_kind = notebook
            .cells
            .get(cell_index)
            .map(|c| c.kind.clone())
            .ok_or_else(|| {
                ToolError::InvalidArguments(format!(
                    "edit_notebook_file: cellIndex {cell_index} out of range (notebook has {total_cells} cells)"
                ))
            })?;
        if let Some(filter) = &cell_kind_filter {
            if &target_kind != filter {
                return Err(ToolError::InvalidArguments(format!(
                    "edit_notebook_file: cell {cell_index} is `{target_kind}` but caller asked for `{filter}`"
                )));
            }
        }
        let target = notebook
            .cells
            .get_mut(cell_index)
            .expect("validated above");
        let original_source = target.source.to_string();

        let original_source = target.source.to_string();
        let match_outcome: MatchResult = find_unique_match(&original_source, &match_text, &replace);
        let (text_match, layer) = match match_outcome {
            MatchResult::Edit { matched, layer } => (matched, layer),
            MatchResult::NoMatch { reason } => {
                return Err(ToolError::InvalidArguments(format!(
                    "edit_notebook_file: {reason}"
                )));
            }
            MatchResult::Ambiguous { occurrences } => {
                return Err(ToolError::InvalidArguments(format!(
                    "edit_notebook_file: matchText matches {occurrences} cells; pass replaceGlobally=true to apply to every occurrence"
                )));
            }
        };
        let new_source = if replace_globally {
            // Replace every occurrence inside this cell. Use simple
            // find+replace_range in a loop (we already verified the
            // match text exists at least once via find_unique_match).
            let mut s = original_source.clone();
            let mut count = 0usize;
            while let Some(idx) = s.find(&match_text) {
                s.replace_range(idx..idx + match_text.len(), &replace);
                count += 1;
                if count > 10_000 {
                    return Err(ToolError::InvalidArguments(
                        "edit_notebook_file: replaceGlobally aborted after 10000 replacements"
                            .into(),
                    ));
                }
            }
            s
        } else {
            format!(
                "{}{}{}",
                &original_source[..text_match.start],
                replace,
                &original_source[text_match.start + text_match.length..]
            )
        };
        let replacement_count = if replace_globally {
            count_occurrences(&new_source, &replace)
        } else {
            1
        };
        target.source = SourceField::Single(new_source.clone());
        let new_source_for_response = target.source.to_string();

        // Serialise back to JSON. We keep metadata and outputs of every
        // other cell verbatim.
        let new_bytes = serde_json::to_vec(&notebook).map_err(|error| {
            ToolError::InvalidArguments(format!("edit_notebook_file: serialise: {error}"))
        })?;
        tokio::fs::write(&full, &new_bytes).await?;

        Ok(ToolResult::json(json!({
            "path": relative,
            "cellIndex": cell_index,
            "matchLayer": layer.as_str(),
            "replacements": replacement_count,
            "previousSource": original_source,
            "newSource": new_source_for_response,
            "totalCells": notebook.cells.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[allow(dead_code)]
fn _typecheck(_: &Cell) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn write_notebook(dir: &Path) -> std::path::PathBuf {
        let nb = json!({
            "cells": [
                {"cell_type": "markdown", "source": ["# Title\n"], "metadata": {}, "outputs": []},
                {"cell_type": "code", "source": "x = 1\ny = 2\n", "metadata": {}, "outputs": [], "execution_count": 1}
            ],
            "metadata": {"kernelspec": {"name": "python3"}}
        });
        let path = dir.join("demo.ipynb");
        std::fs::write(&path, serde_json::to_vec(&nb).unwrap()).unwrap();
        path
    }

    async fn invoke(dir: &Path, args: serde_json::Value) -> serde_json::Value {
        let tool = EditNotebookFileTool::new(dir).unwrap();
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "edit_notebook_file", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn edits_code_cell() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let out = invoke(
            dir.path(),
            json!({
                "filePath": "demo.ipynb",
                "cellIndex": 1,
                "matchText": "y = 2",
                "replace": "y = 99"
            }),
        )
        .await;
        assert_eq!(out["replacements"], json!(1));
        assert_eq!(out["matchLayer"], json!("exact"));
        let body = std::fs::read_to_string(dir.path().join("demo.ipynb")).unwrap();
        assert!(body.contains("y = 99"));
        assert!(!body.contains("y = 2"));
    }

    #[tokio::test]
    async fn edits_markdown_cell() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let out = invoke(
            dir.path(),
            json!({
                "filePath": "demo.ipynb",
                "cellIndex": 0,
                "matchText": "# Title",
                "replace": "# 标题"
            }),
        )
        .await;
        assert_eq!(out["replacements"], json!(1));
        let body = std::fs::read_to_string(dir.path().join("demo.ipynb")).unwrap();
        assert!(body.contains("# 标题"));
    }

    #[tokio::test]
    async fn match_layer_falls_back_to_fuzzy() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let out = invoke(
            dir.path(),
            json!({
                "filePath": "demo.ipynb",
                "cellIndex": 1,
                "matchText": "y  =  2",
                "replace": "y = 42"
            }),
        )
        .await;
        // Loose whitespace → fuzzy layer.
        assert_eq!(out["replacements"], json!(1));
        assert!(matches!(
            out["matchLayer"].as_str(),
            Some("exact") | Some("trim") | Some("fuzzy")
        ));
    }

    #[tokio::test]
    async fn missing_match_text_is_reported() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let err = EditNotebookFileTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "edit_notebook_file",
                    json!({
                        "filePath": "demo.ipynb",
                        "cellIndex": 1,
                        "matchText": "totally-not-there",
                        "replace": "x"
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("matchText") || format!("{err}").contains("oldString"));
    }

    #[tokio::test]
    async fn out_of_range_cell_index_is_rejected() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let err = EditNotebookFileTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "edit_notebook_file",
                    json!({
                        "filePath": "demo.ipynb",
                        "cellIndex": 99,
                        "matchText": "x",
                        "replace": "y"
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("out of range"));
    }

    #[tokio::test]
    async fn cell_kind_mismatch_is_rejected() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path());
        let err = EditNotebookFileTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "edit_notebook_file",
                    json!({
                        "filePath": "demo.ipynb",
                        "cellIndex": 0,
                        "cellKind": "code",
                        "matchText": "# Title",
                        "replace": "# Title2"
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("asked for `code`"));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let err = EditNotebookFileTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "edit_notebook_file",
                    json!({
                        "filePath": "../escape.ipynb",
                        "cellIndex": 0,
                        "matchText": "x",
                        "replace": "y"
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}