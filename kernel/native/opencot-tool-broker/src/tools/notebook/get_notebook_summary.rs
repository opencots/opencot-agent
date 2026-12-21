// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `get_notebook_summary` — return a per-cell index of an `.ipynb` file.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    tools::notebook::{cell_kind_str, parse_notebook},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub const GET_NOTEBOOK_SUMMARY_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "maxCells": {"type": "integer", "minimum": 1, "maximum": 10000, "default": 1000}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_CELLS: usize = 1000;
const HARD_MAX_CELLS: usize = 10_000;
const HARD_MAX_BYTES: u64 = 32 * 1024 * 1024;

pub struct GetNotebookSummaryTool {
    root: PathBuf,
}

impl GetNotebookSummaryTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for GetNotebookSummaryTool {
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
                ToolError::InvalidArguments(
                    "get_notebook_summary requires a filePath string".into(),
                )
            })?;
        let max_cells = request
            .arguments
            .get("maxCells")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_MAX_CELLS))
            .unwrap_or(DEFAULT_MAX_CELLS);

        let full = secure_path(&self.root, relative)?;
        let metadata = tokio::fs::metadata(&full).await?;
        if metadata.len() > HARD_MAX_BYTES {
            return Err(ToolError::OutputLimit {
                limit: HARD_MAX_BYTES as usize,
                actual: metadata.len() as usize,
            });
        }
        let bytes = tokio::fs::read(&full).await?;
        let notebook = parse_notebook(&bytes).map_err(|error| {
            ToolError::InvalidArguments(format!("get_notebook_summary: invalid .ipynb: {error}"))
        })?;

        let cell_count = notebook.cells.len();
        let kernel = notebook
            .metadata
            .kernelspec
            .as_ref()
            .and_then(|ks| ks.display_name.clone().or_else(|| ks.name.clone()));
        let language = notebook
            .metadata
            .language_info
            .as_ref()
            .and_then(|li| li.name.clone());

        let mut cells: Vec<serde_json::Value> = Vec::new();
        let mut truncated = false;
        for (index, cell) in notebook.cells.iter().enumerate() {
            if cells.len() >= max_cells {
                truncated = true;
                break;
            }
            let first_line = cell
                .source
                .to_string()
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            cells.push(json!({
                "index": index,
                "kind": cell_kind_str(&cell.kind),
                "executionCount": cell.execution_count.clone(),
                "lineCount": cell.source.line_count(),
                "firstLine": first_line,
            }));
        }

        Ok(ToolResult::json(json!({
            "path": relative,
            "kernel": kernel,
            "language": language,
            "totalCells": cell_count,
            "maxCells": max_cells,
            "truncated": truncated,
            "cells": cells,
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

    fn write_notebook(dir: &Path, name: &str) -> std::path::PathBuf {
        let nb = json!({
            "cells": [
                {"cell_type": "markdown", "source": ["# Title\n"], "metadata": {}, "outputs": []},
                {"cell_type": "code", "source": "x = 1\ny = 2\n", "metadata": {}, "outputs": [], "execution_count": 1},
                {"cell_type": "code", "source": ["def f():\n", "    return 1\n"], "metadata": {}, "outputs": [], "execution_count": 2}
            ],
            "metadata": {
                "kernelspec": {"name": "python3", "display_name": "Python 3"},
                "language_info": {"name": "python"}
            }
        });
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_vec(&nb).unwrap()).unwrap();
        path
    }

    fn tool(dir: &Path) -> GetNotebookSummaryTool {
        GetNotebookSummaryTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn returns_summary_with_cell_index() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_notebook_summary",
                    json!({"filePath": "demo.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["kernel"], json!("Python 3"));
        assert_eq!(result.output["language"], json!("python"));
        assert_eq!(result.output["totalCells"], json!(3));
        assert_eq!(result.output["cells"][0]["kind"], json!("markdown"));
        assert_eq!(result.output["cells"][0]["firstLine"], json!("# Title"));
        assert_eq!(result.output["cells"][1]["kind"], json!("code"));
        assert_eq!(result.output["cells"][1]["lineCount"], json!(2));
        assert_eq!(result.output["cells"][2]["executionCount"], json!(2));
    }

    #[tokio::test]
    async fn max_cells_truncates() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_notebook_summary",
                    json!({"filePath": "demo.ipynb", "maxCells": 2}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["cells"].as_array().unwrap().len(), 2);
        assert_eq!(result.output["truncated"], json!(true));
        assert_eq!(result.output["totalCells"], json!(3));
    }

    #[tokio::test]
    async fn rejects_invalid_json() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("bad.ipynb"), b"not json").unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_notebook_summary",
                    json!({"filePath": "bad.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_notebook_summary",
                    json!({"filePath": "../outside.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn missing_path_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_notebook_summary",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}