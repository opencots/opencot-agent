// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `run_notebook_cell` — execute a single cell of an `.ipynb` file via
//! `jupyter nbconvert --execute --to notebook --stdout` and return the
//! updated outputs.
//!
//! The strategy mirrors VS Code's behaviour: don't talk to a live
//! kernel manager (which would require `jupyter_client` / websockets),
//! just shell out to the converter. The downside is a few seconds of
//! cold-start per execution; the upside is zero runtime dependencies
//! on a running Jupyter daemon.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    tools::notebook::parse_notebook,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub const RUN_NOTEBOOK_CELL_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "cellIndex": {"type": "integer", "minimum": 0},
        "maxWaitMs": {"type": "integer", "minimum": 0, "maximum": 600000, "default": 120000},
        "kernel": {"type": "string"}
    },
    "required": ["filePath", "cellIndex"],
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const HARD_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub struct RunNotebookCellTool {
    root: PathBuf,
}

impl RunNotebookCellTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for RunNotebookCellTool {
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
                ToolError::InvalidArguments("run_notebook_cell requires filePath".into())
            })?
            .to_owned();
        let cell_index = request
            .arguments
            .get("cellIndex")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| {
                ToolError::InvalidArguments("run_notebook_cell requires cellIndex".into())
            })? as usize;
        let max_wait = request
            .arguments
            .get("maxWaitMs")
            .and_then(|value| value.as_u64())
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_TIMEOUT)
            .min(HARD_TIMEOUT);
        let kernel = request
            .arguments
            .get("kernel")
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

        // Validate cell existence up front for a cleaner error than
        // letting nbconvert fail mid-flight.
        let bytes = tokio::fs::read(&full).await?;
        let notebook = parse_notebook(&bytes).map_err(|error| {
            ToolError::InvalidArguments(format!("run_notebook_cell: invalid .ipynb: {error}"))
        })?;
        if cell_index >= notebook.cells.len() {
            return Err(ToolError::InvalidArguments(format!(
                "run_notebook_cell: cellIndex {cell_index} out of range (notebook has {} cells)",
                notebook.cells.len()
            )));
        }

        let mut cmd = Command::new("jupyter");
        cmd.arg("nbconvert")
            .arg("--execute")
            .arg("--to")
            .arg("notebook")
            .arg("--stdout")
            .arg(&full)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("OPENCOT_WORKSPACE", &self.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if let Some(name) = kernel {
            cmd.arg("--ExecutePreprocessor.kernel_name").arg(name);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "run_notebook_cell: failed to spawn jupyter: {error}"
                )));
            }
        };

        let stdout_task = read_pipe_to_string(child.stdout.take());
        let stderr_task = read_pipe_to_string(child.stderr.take());

        let exit_status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.start_kill();
                return Err(ToolError::Cancelled(request.invocation_id));
            }
            _ = tokio::time::sleep(max_wait) => {
                let _ = child.start_kill();
                return Err(ToolError::InvalidArguments(format!(
                    "run_notebook_cell: exceeded maxWaitMs ({:?})",
                    max_wait
                )));
            }
            result = child.wait() => result,
        };
        let stdout = stdout_task.await;
        let stderr = stderr_task.await;
        let exit_code = exit_status.ok().and_then(|s| s.code());

        // Re-parse the updated notebook; we only surface a small
        // summary of the targeted cell's outputs.
        let updated_bytes = stdout.as_bytes();
        let summary = if updated_bytes.len() > HARD_MAX_BYTES as usize {
            json!({"warning": "executed notebook too large to summarise"})
        } else if updated_bytes.is_empty() {
            json!({"warning": "nbconvert produced no output"})
        } else {
            match parse_notebook(updated_bytes) {
                Ok(updated) => {
                    let cell = updated.cells.get(cell_index);
                    json!({
                        "executionCount": cell.and_then(|c| c.execution_count.clone()),
                        "outputs": cell.map(|c| &c.outputs).cloned().unwrap_or_default(),
                    })
                }
                Err(_) => json!({"warning": "executed notebook was not parseable"}),
            }
        };

        Ok(ToolResult::json(json!({
            "path": relative,
            "cellIndex": cell_index,
            "exitCode": exit_code,
            "success": exit_code == Some(0),
            "summary": summary,
            "stderr": stderr,
            "stdoutBytes": stdout.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

async fn read_pipe_to_string<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    pipe: Option<R>,
) -> String {
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut buf = Vec::with_capacity(8 * 1024);
    let mut chunk = [0u8; 4096];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() >= 8 * 1024 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn missing_path_is_rejected() {
        let dir = tempdir().unwrap();
        let err = RunNotebookCellTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_notebook_cell",
                    json!({"filePath": "nope.ipynb", "cellIndex": 0}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Io(_)));
    }

    #[tokio::test]
    async fn out_of_range_cell_index_is_rejected() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nb.ipynb");
        let nb = json!({
            "cells": [
                {"cell_type": "code", "source": "x = 1\n", "metadata": {}, "outputs": []}
            ],
            "metadata": {}
        });
        std::fs::write(&path, serde_json::to_vec(&nb).unwrap()).unwrap();
        let err = RunNotebookCellTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_notebook_cell",
                    json!({"filePath": "nb.ipynb", "cellIndex": 99}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("out of range"));
    }

    #[tokio::test]
    async fn invalid_notebook_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("bad.ipynb"), b"not json").unwrap();
        let err = RunNotebookCellTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_notebook_cell",
                    json!({"filePath": "bad.ipynb", "cellIndex": 0}),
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
        let err = RunNotebookCellTool::new(dir.path())
            .unwrap()
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_notebook_cell",
                    json!({"filePath": "../escape.ipynb", "cellIndex": 0}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }
}