// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `read_notebook_cell_output` — return the source and outputs of a single
//! cell inside an `.ipynb` file.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    tools::notebook::{parse_notebook, SourceField},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub const READ_NOTEBOOK_CELL_OUTPUT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "cellIndex": {"type": "integer", "minimum": 0},
        "cellKind": {"type": "string", "enum": ["code", "markdown", "raw"]},
        "maxOutputBytes": {"type": "integer", "minimum": 256, "maximum": 10485760, "default": 524288}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

const HARD_MAX_BYTES: u64 = 32 * 1024 * 1024;
const DEFAULT_OUTPUT_CAP: usize = 512 * 1024;
const HARD_OUTPUT_CAP: usize = 10 * 1024 * 1024;

pub struct ReadNotebookCellOutputTool {
    root: PathBuf,
}

impl ReadNotebookCellOutputTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for ReadNotebookCellOutputTool {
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
                    "read_notebook_cell_output requires a filePath string".into(),
                )
            })?;
        let max_output_bytes = request
            .arguments
            .get("maxOutputBytes")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_OUTPUT_CAP))
            .unwrap_or(DEFAULT_OUTPUT_CAP);
        let cell_index = request.arguments.get("cellIndex").and_then(|v| v.as_u64());
        let cell_kind_filter = request
            .arguments
            .get("cellKind")
            .and_then(|value| value.as_str())
            .map(str::to_owned);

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
            ToolError::InvalidArguments(format!(
                "read_notebook_cell_output: invalid .ipynb: {error}"
            ))
        })?;

        // Resolve the target cell. Two modes:
        //   (1) explicit cellIndex → must match; missing → error.
        //   (2) cellKind → return the first cell of that kind (handy for
        //       "show me the latest code cell output").
        let mut resolved: Option<(usize, &crate::tools::notebook::Cell)> = None;
        if let Some(idx) = cell_index {
            if let Some(cell) = notebook.cells.get(idx as usize) {
                resolved = Some((idx as usize, cell));
            }
        } else if let Some(kind_filter) = &cell_kind_filter {
            for (i, cell) in notebook.cells.iter().enumerate() {
                if &cell.kind == kind_filter {
                    resolved = Some((i, cell));
                    break;
                }
            }
        } else {
            return Err(ToolError::InvalidArguments(
                "read_notebook_cell_output requires cellIndex or cellKind".into(),
            ));
        }

        let Some((resolved_index, cell)) = resolved else {
            return Err(ToolError::InvalidArguments(format!(
                "read_notebook_cell_output: no matching cell in {} cells",
                notebook.cells.len()
            )));
        };

        // Cap outputs by JSON length to avoid serialising giant blobs.
        let mut serialized_outputs: Vec<serde_json::Value> = Vec::new();
        let mut bytes_used = 0usize;
        let mut outputs_truncated = false;
        for output in &cell.outputs {
            let serialized = serde_json::to_value(output).unwrap_or(Value::Null);
            let serialized_len = serialized.to_string().len();
            if bytes_used + serialized_len > max_output_bytes {
                outputs_truncated = true;
                break;
            }
            bytes_used += serialized_len;
            serialized_outputs.push(serialized);
        }

        let source_text = match &cell.source {
            SourceField::Empty => String::new(),
            SourceField::Single(s) => s.clone(),
            SourceField::Multi(parts) => parts.join(""),
        };
        let source_lines = {
            let newlines = source_text.matches('\n').count();
            if source_text.is_empty() {
                0
            } else if source_text.ends_with('\n') {
                newlines
            } else {
                newlines + 1
            }
        };

        Ok(ToolResult::json(json!({
            "path": relative,
            "cellIndex": resolved_index,
            "kind": cell.kind,
            "executionCount": cell.execution_count.clone(),
            "source": source_text,
            "lineCount": source_lines,
            "outputs": serialized_outputs,
            "outputsTruncated": outputs_truncated,
            "totalOutputs": cell.outputs.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

use serde_json::Value;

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
                {"cell_type": "code", "source": "x = 1\ny = 2\n", "metadata": {},
                 "outputs": [
                    {"output_type": "stream", "name": "stdout", "text": ["x=1\n"]},
                    {"output_type": "execute_result", "execution_count": 1,
                     "data": {"text/plain": "1"}}
                 ],
                 "execution_count": 1}
            ],
            "metadata": {
                "kernelspec": {"name": "python3", "display_name": "Python 3"}
            }
        });
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_vec(&nb).unwrap()).unwrap();
        path
    }

    fn tool(dir: &Path) -> ReadNotebookCellOutputTool {
        ReadNotebookCellOutputTool::new(dir).unwrap()
    }

    #[tokio::test]
    async fn reads_cell_by_index() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "demo.ipynb", "cellIndex": 1}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["kind"], json!("code"));
        assert_eq!(result.output["executionCount"], json!(1));
        assert_eq!(result.output["source"], json!("x = 1\ny = 2\n"));
        assert_eq!(result.output["lineCount"], json!(2));
        assert_eq!(result.output["totalOutputs"], json!(2));
    }

    #[tokio::test]
    async fn reads_first_cell_by_kind() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "demo.ipynb", "cellKind": "markdown"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["cellIndex"], json!(0));
        assert_eq!(result.output["source"], json!("# Title\n"));
    }

    #[tokio::test]
    async fn out_of_range_cell_index_is_rejected() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "demo.ipynb", "cellIndex": 99}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn missing_cell_index_and_kind_is_rejected() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "demo.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn truncates_outputs_when_max_output_bytes_is_small() {
        let dir = tempdir().unwrap();
        write_notebook(dir.path(), "demo.ipynb");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "demo.ipynb", "cellIndex": 1, "maxOutputBytes": 10}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["outputsTruncated"], json!(true));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_notebook_cell_output",
                    json!({"filePath": "../escape.ipynb", "cellIndex": 0}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}