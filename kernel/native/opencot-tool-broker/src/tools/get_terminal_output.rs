// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `get_terminal_output` — read the last N bytes/lines of a log file inside
//! the workspace.
//!
//! VS Code exposes live IDE terminal buffers, but a standalone broker has
//! no such buffer. The next-best primitive is the "tail this file" pattern
//! that any well-behaved shell command will write to anyway (`tee`,
//! `> out.log`, the IDE's terminal log when "copy on exit" is enabled).
//! This tool gives the LLM a uniform way to inspect that output.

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

pub const GET_TERMINAL_OUTPUT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "maxBytes": {"type": "integer", "minimum": 64, "maximum": 1048576, "default": 16384},
        "maxLines": {"type": "integer", "minimum": 1, "maximum": 10000, "default": 200},
        "fromEnd": {"type": "boolean", "default": true}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_BYTES: usize = 16 * 1024;
const DEFAULT_MAX_LINES: usize = 200;
const HARD_MAX_BYTES: usize = 1024 * 1024;
const HARD_MAX_LINES: usize = 10_000;

pub struct GetTerminalOutputTool {
    root: PathBuf,
}

impl GetTerminalOutputTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for GetTerminalOutputTool {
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
        let relative = request
            .arguments
            .get("filePath")
            .or_else(|| request.arguments.get("path"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("get_terminal_output requires a filePath".into())
            })?;
        let max_bytes = request
            .arguments
            .get("maxBytes")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_MAX_BYTES))
            .unwrap_or(DEFAULT_MAX_BYTES);
        let max_lines = request
            .arguments
            .get("maxLines")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_MAX_LINES))
            .unwrap_or(DEFAULT_MAX_LINES);
        let from_end = request
            .arguments
            .get("fromEnd")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);

        let full = secure_path(&scope_root, relative)?;
        let bytes = tokio::fs::read(&full).await?;
        let total_bytes = bytes.len();
        let truncated_to_bytes = total_bytes > max_bytes && from_end;
        let window = if from_end && total_bytes > max_bytes {
            &bytes[total_bytes - max_bytes..]
        } else {
            &bytes[..]
        };
        let mut text = String::from_utf8_lossy(window).into_owned();
        // Trim the leading partial line if we chopped mid-content.
        if from_end && total_bytes > max_bytes {
            if let Some(idx) = text.find('\n') {
                text = text[idx + 1..].to_owned();
            }
        }
        // Apply line cap by counting from the end (or start).
        let lines: Vec<&str> = if from_end {
            let all: Vec<&str> = text.lines().collect();
            let start = all.len().saturating_sub(max_lines);
            all[start..].to_vec()
        } else {
            text.lines().take(max_lines).collect()
        };
        let line_truncated = lines.len() >= max_lines;
        let body = lines.join("\n");
        Ok(ToolResult::json(json!({
            "path": relative,
            "fromEnd": from_end,
            "totalBytes": total_bytes,
            "maxBytes": max_bytes,
            "truncatedToBytes": truncated_to_bytes,
            "lineCount": lines.len(),
            "maxLines": max_lines,
            "lineTruncated": line_truncated,
            "content": body,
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

    fn tool(dir: &Path) -> GetTerminalOutputTool {
        GetTerminalOutputTool::new(dir).unwrap()
    }

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    async fn invoke(tool: &GetTerminalOutputTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "get_terminal_output", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn tails_last_n_bytes_from_end() {
        let dir = tempdir().unwrap();
        let body = (0..50)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        write(dir.path(), "out.log", &body);
        let out = invoke(
            &tool(dir.path()),
            json!({"filePath": "out.log", "maxBytes": 60, "fromEnd": true}),
        )
        .await;
        // We expect the tail.
        assert!(out["content"].as_str().unwrap().ends_with("line 49"));
        // The first line should be a complete line (we trimmed the head partial).
        let lines: Vec<&str> = out["content"].as_str().unwrap().lines().collect();
        for line in &lines {
            assert!(line.starts_with("line "), "got {line:?}");
        }
    }

    #[tokio::test]
    async fn reads_from_start_when_from_end_is_false() {
        let dir = tempdir().unwrap();
        let body = (0..10)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        write(dir.path(), "out.log", &body);
        let out = invoke(
            &tool(dir.path()),
            json!({"filePath": "out.log", "fromEnd": false, "maxLines": 3}),
        )
        .await;
        assert_eq!(out["content"].as_str().unwrap(), "line 0\nline 1\nline 2");
    }

    #[tokio::test]
    async fn caps_at_max_lines_from_end() {
        let dir = tempdir().unwrap();
        let body = (0..100)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        write(dir.path(), "out.log", &body);
        let out = invoke(
            &tool(dir.path()),
            json!({"filePath": "out.log", "maxLines": 5, "fromEnd": true}),
        )
        .await;
        let lines: Vec<&str> = out["content"].as_str().unwrap().lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines.last().copied(), Some("line 99"));
        assert_eq!(out["lineTruncated"], json!(true));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_terminal_output",
                    json!({"filePath": "../escape.log"}),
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
                    "get_terminal_output",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn missing_file_returns_io_error() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_terminal_output",
                    json!({"filePath": "nope.log"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Io(_)));
    }
}