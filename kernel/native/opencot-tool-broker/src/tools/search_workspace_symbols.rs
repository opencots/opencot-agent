// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `search_workspace_symbols` — heuristic symbol search over the workspace.
//!
//! Phase 1 ships a regex-only baseline that recognises the most common
//! declaration forms (function / class / trait / interface / struct / enum /
//! def / function). Phase 3 will wire an optional `LspBridge` so the same
//! tool can fan out to the host's language server when available.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::canonical_root,
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use globset::{Glob, GlobMatcher};
use opencot_protocol::ToolInvocationId;
use regex::Regex;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SEARCH_WORKSPACE_SYMBOLS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "kind": {
            "type": "string",
            "enum": ["function", "class", "trait", "interface", "struct", "enum", "method", "all"],
            "default": "all"
        },
        "includePattern": {"type": "string"},
        "excludePattern": {"type": "string"},
        "maxResults": {"type": "integer", "default": 200, "minimum": 1, "maximum": 2000}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_RESULTS: usize = 200;
const HARD_MAX_RESULTS: usize = 2000;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Recognised declaration prefixes. Stored as `(kind, regex)` tuples so a
/// single file scan emits `Symbol { kind, name, … }` for every hit.
fn declaration_patterns() -> Vec<(&'static str, &'static str)> {
    vec![
        // fn name( … )        — Rust / JS / TS / Kotlin / Swift / Go (with func)
        ("function", r"\b(?:fn|function|func|def|fun)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("),
        // class Foo           — JS / TS / Python / Ruby / PHP / Swift
        ("class", r"\b(?:class|final\s+class|abstract\s+class)\s+([A-Za-z_][A-Za-z0-9_]*)"),
        // trait Foo / interface Foo — Rust / TS / Java / Kotlin / Go
        ("trait", r"\b(?:trait|interface)\s+([A-Za-z_][A-Za-z0-9_]*)"),
        // struct Foo / type Foo — Rust / Go / C
        ("struct", r"\b(?:struct|type)\s+([A-Za-z_][A-Za-z0-9_]*)"),
        // enum Foo
        ("enum", r"\b(?:enum)\s+([A-Za-z_][A-Za-z0-9_]*)"),
        // method receiver     — Rust `fn` inside `impl`, JS `name(...)` on indented line, Python `def name(`
        ("method", r"(?m)^\s+(?:async\s+)?(?:fn|def|function|public\s+fn|private\s+fn|protected\s+fn|pub\s+fn|public\s+function|private\s+function|protected\s+function|static\s+fn|static\s+function|public\s+def|private\s+def)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("),
    ]
}

pub struct SearchWorkspaceSymbolsTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl SearchWorkspaceSymbolsTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for SearchWorkspaceSymbolsTool {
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
            .ok_or_else(|| {
                ToolError::InvalidArguments("search_workspace_symbols requires query".into())
            })?;
        let kind = request
            .arguments
            .get("kind")
            .and_then(|value| value.as_str())
            .unwrap_or("all");
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_RESULTS as u64) as usize)
            .unwrap_or(DEFAULT_MAX_RESULTS);

        let include = compile_glob(request.arguments.get("includePattern"), "includePattern")?;
        let exclude = compile_glob(request.arguments.get("excludePattern"), "excludePattern")?;

        let name_regex = match Regex::new(&regex::escape(query)) {
            Ok(regex) => regex,
            Err(error) => {
                return Err(ToolError::InvalidArguments(format!(
                    "search_workspace_symbols: invalid query regex: {error}"
                )))
            }
        };

        let patterns: Vec<(&str, Regex)> = declaration_patterns()
            .into_iter()
            .filter(|(k, _)| kind_matches(kind, k))
            .filter_map(|(k, pat)| Regex::new(pat).ok().map(|r| (k, r)))
            .collect();

        let mut symbols: Vec<serde_json::Value> = Vec::new();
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
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(include) = include.as_ref() {
                if !include.is_match(&relative) {
                    continue;
                }
            }
            if let Some(exclude) = exclude.as_ref() {
                if exclude.is_match(&relative) {
                    continue;
                }
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(entry.path()) else {
                continue;
            };

            for (kind_name, regex) in &patterns {
                for capture in regex.captures_iter(&content) {
                    let Some(name_match) = capture.get(1) else {
                        continue;
                    };
                    let name = name_match.as_str();
                    if !name_regex.is_match(name) {
                        continue;
                    }
                    let line = byte_to_line(&content, name_match.start());
                    symbols.push(json!({
                        "name": name,
                        "kind": kind_name,
                        "path": relative,
                        "line": line,
                    }));
                    if symbols.len() >= max_results {
                        truncated = true;
                        break;
                    }
                }
                if truncated {
                    break;
                }
            }
            if truncated {
                break;
            }
        }

        Ok(ToolResult::json(json!({
            "symbols": symbols,
            "truncated": truncated,
            "count": symbols.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn kind_matches(filter: &str, kind: &str) -> bool {
    filter == "all" || filter == kind
}

fn compile_glob(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Option<GlobMatcher>, ToolError> {
    value
        .and_then(|value| value.as_str())
        .map(|pattern| {
            Glob::new(pattern)
                .map(|glob| glob.compile_matcher())
                .map_err(|error| {
                    ToolError::InvalidArguments(format!(
                        "search_workspace_symbols: invalid {field}: {error}"
                    ))
                })
        })
        .transpose()
}

fn byte_to_line(content: &str, byte_offset: usize) -> usize {
    content[..byte_offset.min(content.len())]
        .matches('\n')
        .count()
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> SearchWorkspaceSymbolsTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        SearchWorkspaceSymbolsTool::new(dir, ignore).unwrap()
    }

    fn write(dir: &Path, path: &str, body: &str) {
        let full = dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, body).unwrap();
    }

    async fn invoke(tool: &SearchWorkspaceSymbolsTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "search_workspace_symbols", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn finds_rust_function_symbols() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "src/lib.rs",
            "pub fn hello_world() {}\npub fn goodbye() {}\n",
        );
        let out = invoke(&tool(dir.path()), json!({"query": "hello"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert_eq!(out["symbols"][0]["name"], json!("hello_world"));
        assert_eq!(out["symbols"][0]["kind"], json!("function"));
        assert_eq!(out["symbols"][0]["path"], json!("src/lib.rs"));
        assert_eq!(out["symbols"][0]["line"].as_u64().unwrap(), 1);
    }

    #[tokio::test]
    async fn finds_python_class_symbols() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "pkg/mod.py",
            "class UserService:\n    pass\n\ndef helper():\n    pass\n",
        );
        let out = invoke(&tool(dir.path()), json!({"query": "UserService"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert_eq!(out["symbols"][0]["kind"], json!("class"));
    }

    #[tokio::test]
    async fn finds_typescript_interface_symbols() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "types.d.ts",
            "export interface UserAccount { id: string }\nexport interface Order { id: string }\n",
        );
        let out = invoke(&tool(dir.path()), json!({"query": "Order"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert_eq!(out["symbols"][0]["kind"], json!("trait")); // 'interface' bucket
        assert_eq!(out["symbols"][0]["name"], json!("Order"));
    }

    #[tokio::test]
    async fn kind_filter_narrows_results() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "a.rs",
            "fn make() {}\nstruct Apple {}\nenum Color { Red }\n",
        );
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "App", "kind": "struct"}),
        )
        .await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert_eq!(out["symbols"][0]["kind"], json!("struct"));
        assert_eq!(out["symbols"][0]["name"], json!("Apple"));
    }

    #[tokio::test]
    async fn include_pattern_restricts_paths() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.rs", "fn keep() {}\n");
        write(dir.path(), "skip.md", "fn keep() {}\n");
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "keep", "includePattern": "**/*.rs"}),
        )
        .await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert!(out["symbols"][0]["path"].as_str().unwrap().ends_with(".rs"));
    }

    #[tokio::test]
    async fn ignore_set_is_respected() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "generated/\n");
        write(dir.path(), "generated/x.rs", "fn api() {}\n");
        write(dir.path(), "src/x.rs", "fn api() {}\n");
        let out = invoke(&tool(dir.path()), json!({"query": "api"})).await;
        assert_eq!(out["count"].as_u64().unwrap(), 1);
        assert!(out["symbols"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with("src/"));
    }

    #[tokio::test]
    async fn max_results_truncates() {
        let dir = tempdir().unwrap();
        let body = (0..10)
            .map(|i| format!("pub fn f{i}() {{}}\n"))
            .collect::<String>();
        write(dir.path(), "a.rs", &body);
        let out = invoke(
            &tool(dir.path()),
            json!({"query": "f", "maxResults": 3}),
        )
        .await;
        assert_eq!(out["truncated"], json!(true));
        assert_eq!(out["count"].as_u64().unwrap(), 3);
    }

    #[tokio::test]
    async fn missing_query_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "search_workspace_symbols",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn invalid_glob_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "search_workspace_symbols",
                    json!({"query": "x", "includePattern": "[invalid"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}