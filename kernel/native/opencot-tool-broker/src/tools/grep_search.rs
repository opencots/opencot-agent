// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `grep_search` — substring or regex content search over a workspace.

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
use regex::{escape as regex_escape, RegexBuilder};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const GREP_SEARCH_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "isRegexp": {"type": "boolean", "default": false},
        "isCaseSensitive": {"type": "boolean", "default": false},
        "includePattern": {"type": "string"},
        "excludePattern": {"type": "string"},
        "maxResults": {"type": "integer", "default": 100, "minimum": 1, "maximum": 1000}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_RESULTS: usize = 100;
const HARD_MAX_RESULTS: usize = 1000;
/// Hard cap on bytes read from any single file. The default keeps
/// the search responsive on large logs and prevents a malicious
/// caller from probing for the existence of binary files.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

pub struct GrepSearchTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl GrepSearchTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for GrepSearchTool {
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
            .ok_or_else(|| ToolError::InvalidArguments("grep_search requires query".into()))?;
        let is_regexp = request
            .arguments
            .get("isRegexp")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let is_case_sensitive = request
            .arguments
            .get("isCaseSensitive")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_RESULTS as u64) as usize)
            .unwrap_or(DEFAULT_MAX_RESULTS);

        // Compile the pattern once. For literal searches we run the
        // query through `regex::escape` so regex metacharacters are
        // treated as literals — `regex` 1.x doesn't support the
        // Perl `\Q...\E` literal-quote syntax.
        let pattern: String = if is_regexp {
            query.to_owned()
        } else {
            regex_escape(query)
        };
        let regex = match RegexBuilder::new(&pattern)
            .multi_line(true)
            .case_insensitive(!is_case_sensitive)
            .build()
        {
            Ok(regex) => regex,
            Err(error) => {
                return Err(ToolError::InvalidArguments(format!(
                    "grep_search: invalid regex `{query}`: {error}"
                )));
            }
        };

        let include = request
            .arguments
            .get("includePattern")
            .and_then(|value| value.as_str())
            .map(|pattern| {
                Glob::new(pattern)
                    .map_err(|error| {
                        ToolError::InvalidArguments(format!(
                            "grep_search: invalid includePattern: {error}"
                        ))
                    })
                    .map(|glob| glob.compile_matcher())
            })
            .transpose()?;
        let exclude = request
            .arguments
            .get("excludePattern")
            .and_then(|value| value.as_str())
            .map(|pattern| {
                Glob::new(pattern)
                    .map_err(|error| {
                        ToolError::InvalidArguments(format!(
                            "grep_search: invalid excludePattern: {error}"
                        ))
                    })
                    .map(|glob| glob.compile_matcher())
            })
            .transpose()?;

        let mut results: Vec<serde_json::Value> = Vec::new();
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
            let relative = entry
                .path()
                .strip_prefix(&scope_root)
                .unwrap_or(entry.path());
            let candidate = relative.to_string_lossy().replace('\\', "/");
            if let Some(include) = include.as_ref() {
                if !include.is_match(&candidate) {
                    continue;
                }
            }
            if let Some(exclude) = exclude.as_ref() {
                if exclude.is_match(&candidate) {
                    continue;
                }
            }
            // Skip files larger than the safety cap. A binary log or
            // large generated artifact should not be slurped for a
            // single grep call.
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let mut per_file: Vec<serde_json::Value> = Vec::new();
            for (index, line) in content.lines().enumerate() {
                if regex.is_match(line) {
                    per_file.push(json!({
                        "line": index + 1,
                        "content": line,
                    }));
                    if results.len() + per_file.len() >= max_results {
                        truncated = true;
                        break;
                    }
                }
            }
            if !per_file.is_empty() {
                results.push(json!({
                    "path": candidate,
                    "matches": per_file,
                }));
                if truncated {
                    break;
                }
            }
        }

        let total_matches: usize = results
            .iter()
            .map(|entry| {
                entry["matches"]
                    .as_array()
                    .map(|matches| matches.len())
                    .unwrap_or(0)
            })
            .sum();
        Ok(ToolResult::json(json!({
            "results": results,
            "truncated": truncated,
            "count": total_matches,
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

    fn tool(dir: &Path) -> GrepSearchTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        GrepSearchTool::new(dir, ignore).unwrap()
    }

    fn write(dir: &Path, path: &str, body: &str) {
        let full = dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, body).unwrap();
    }

    async fn invoke(tool: &GrepSearchTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "grep_search", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn literal_match_returns_matching_lines() {
        let dir = tempdir().unwrap();
        write(dir.path(), "src/a.rs", "alpha\nbeta\ngamma\nbeta\n");
        let out = invoke(&tool(dir.path()), json!({"query": "beta"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 2);
        let lines: Vec<&str> = out["results"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(lines, vec!["beta", "beta"]);
    }

    #[tokio::test]
    async fn regex_match_finds_pattern() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.txt", "alpha 1\nbeta 22\ngamma 333\n");
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "\\d{2,}", "isRegexp": true}),
        )
        .await;
        let lines: Vec<String> = out["results"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(lines, vec!["beta 22", "gamma 333"]);
    }

    #[tokio::test]
    async fn case_insensitive_default() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.txt", "Alpha\nalpha\nALPHA\n");
        let out = invoke(&tool(dir.path()), json!({"query": "alpha"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 3);
    }

    #[tokio::test]
    async fn case_sensitive_flag_dedupes() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.txt", "Alpha\nalpha\nALPHA\n");
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "alpha", "isCaseSensitive": true}),
        )
        .await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
    }

    #[tokio::test]
    async fn include_pattern_filters_paths() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.rs", "needle");
        write(dir.path(), "a.txt", "needle");
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "needle", "includePattern": "**/*.rs"}),
        )
        .await;
        let results = out["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0]["path"].as_str().unwrap().ends_with(".rs"));
    }

    #[tokio::test]
    async fn exclude_pattern_filters_paths() {
        let dir = tempdir().unwrap();
        write(dir.path(), "keep.txt", "needle");
        write(dir.path(), "drop.txt", "needle");
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "needle", "excludePattern": "drop.txt"}),
        )
        .await;
        let paths: Vec<&str> = out["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("keep.txt")));
        assert!(!paths.iter().any(|p| p.ends_with("drop.txt")));
    }

    #[tokio::test]
    async fn truncated_flag_when_max_results_is_reached() {
        let dir = tempdir().unwrap();
        let mut body = String::new();
        for i in 0..10 {
            body.push_str(&format!("match {i}\n"));
        }
        write(dir.path(), "a.txt", &body);
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "match", "maxResults": 3}),
        )
        .await;
        assert_eq!(out["truncated"], json!(true));
        assert_eq!(out["count"].as_u64().unwrap(), 3);
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "secret/\n");
        write(dir.path(), "secret/a.txt", "needle");
        write(dir.path(), "src/a.txt", "needle");
        let out = invoke(&tool(dir.path()), json!({"query": "needle"})).await;
        let paths: Vec<&str> = out["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(!paths.iter().any(|p| p.starts_with("secret/")));
    }

    #[tokio::test]
    async fn invalid_regex_is_reported_with_message() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "grep_search",
                    json!({"query": "(", "isRegexp": true}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn missing_query_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "grep_search", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}
