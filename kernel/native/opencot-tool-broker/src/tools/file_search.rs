// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `file_search` — glob-based workspace file finder.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::canonical_root,
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use globset::Glob;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const FILE_SEARCH_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "maxResults": {"type": "integer", "default": 50, "minimum": 1, "maximum": 1000}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_RESULTS: usize = 50;
const HARD_MAX_RESULTS: usize = 1000;

pub struct FileSearchTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl FileSearchTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for FileSearchTool {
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
        let query = request
            .arguments
            .get("query")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("file_search requires query".into()))?;
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_RESULTS as u64) as usize)
            .unwrap_or(DEFAULT_MAX_RESULTS);
        let glob = Glob::new(query).map_err(|error| {
            ToolError::InvalidArguments(format!("file_search: invalid glob `{query}`: {error}"))
        })?;
        let matcher = glob.compile_matcher();

        let mut results: Vec<String> = Vec::new();
        let mut truncated = false;
        for entry in walkdir::WalkDir::new(&scope_root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !self.ignore.is_ignored(entry.path()))
        {
            if cancel.is_cancelled() {
                return Err(ToolError::Cancelled(request.invocation_id));
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            // Match against the workspace-relative path (with forward
            // slashes so glob patterns match what users actually type).
            let relative = entry
                .path()
                .strip_prefix(&scope_root)
                .unwrap_or(entry.path());
            let candidate = relative.to_string_lossy().replace('\\', "/");
            if matcher.is_match(&candidate) {
                if results.len() >= max_results {
                    truncated = true;
                    break;
                }
                results.push(candidate);
            }
        }
        // We bound the loop above so this is purely cosmetic for
        // unused-variable linting.
        Ok(ToolResult::json(json!({
            "results": results,
            "truncated": truncated,
            "count": results.len(),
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

    fn tool(dir: &Path) -> FileSearchTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        FileSearchTool::new(dir, ignore).unwrap()
    }

    fn write(dir: &Path, path: &str, body: &str) {
        let full = dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, body).unwrap();
    }

    #[tokio::test]
    async fn matches_files_by_glob_extension() {
        let dir = tempdir().unwrap();
        write(dir.path(), "src/foo.rs", "fn foo() {}");
        write(dir.path(), "src/bar.txt", "data");
        write(dir.path(), "lib/baz.rs", "fn baz() {}");
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "file_search",
                    json!({"query": "**/*.rs"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths = result.output["results"].as_array().unwrap();
        let names: Vec<&str> = paths.iter().map(|v| v.as_str().unwrap()).collect();
        assert!(names.contains(&"src/foo.rs"));
        assert!(names.contains(&"lib/baz.rs"));
        assert!(!names.iter().any(|p| p.ends_with(".txt")));
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "node_modules/\n");
        write(dir.path(), "node_modules/lib.js", "ignored");
        write(dir.path(), "src/keep.js", "kept");
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "file_search",
                    json!({"query": "**/*.js"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let names: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(names.iter().any(|p| p.ends_with("keep.js")));
        assert!(!names.iter().any(|p| p.contains("node_modules")));
    }

    #[tokio::test]
    async fn truncates_at_max_results() {
        let dir = tempdir().unwrap();
        for i in 0..5 {
            write(dir.path(), &format!("a/file{i}.txt"), "x");
        }
        let tool = tool(dir.path());
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "file_search",
                    json!({"query": "**/*.txt", "maxResults": 2}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["truncated"], json!(true));
        assert_eq!(result.output["count"], json!(2));
    }

    #[tokio::test]
    async fn rejects_invalid_glob() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "file_search",
                    json!({"query": "[unclosed"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn requires_query_argument() {
        let dir = tempdir().unwrap();
        let tool = tool(dir.path());
        let err = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "file_search", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}
