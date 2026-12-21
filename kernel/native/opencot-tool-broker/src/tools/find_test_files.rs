// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `find_test_files` — heuristic test-file discovery. Given a source
//! file (or the whole workspace), surface the test files that are
//! most likely to cover it based on framework conventions:
//!
//! * Jest / Vitest: `*.test.{ts,tsx,js,jsx}` / `*.spec.{ts,tsx,js,jsx}`
//! * pytest: `test_*.py` and `*_test.py`
//! * Go: `*_test.go`
//! * Rust: `tests/` siblings, `#[cfg(test)]` modules (heuristic only)
//! * Catch-all `*test*` / `*spec*` glob as a fallback

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::canonical_root,
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const FIND_TEST_FILES_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string"},
        "maxResults": {"type": "integer", "default": 20, "minimum": 1, "maximum": 200}
    },
    "additionalProperties": false
}"#;

const DEFAULT_MAX_RESULTS: usize = 20;
const HARD_MAX_RESULTS: usize = 200;

pub struct FindTestFilesTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl FindTestFilesTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for FindTestFilesTool {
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
        let file_path = request
            .arguments
            .get("filePath")
            .and_then(|value| value.as_str())
            .map(|value| value.to_owned());
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_RESULTS as u64) as usize)
            .unwrap_or(DEFAULT_MAX_RESULTS);

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(file) = file_path.as_deref() {
            let stem = stem_from_path(file);
            if let Some(stem) = stem {
                push_test_candidates(&scope_root, &stem, &mut candidates);
            }
        } else {
            // Whole-workspace: scan for any test-shaped file.
            for entry in walkdir::WalkDir::new(&scope_root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|entry| !self.ignore.is_ignored(entry.path()))
            {
                let Ok(entry) = entry else { continue };
                if !entry.file_type().is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy();
                if is_test_filename(&name) {
                    candidates.push(entry.into_path());
                }
            }
        }

        // Deduplicate, drop ignored, sort, cap.
        candidates.sort();
        candidates.dedup();
        let filtered: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|path| !self.ignore.is_ignored(path))
            .take(max_results)
            .collect();
        let count = filtered.len();
        let results: Vec<serde_json::Value> = filtered
            .into_iter()
            .map(|path| {
                let relative = path
                    .strip_prefix(&scope_root)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| path.display().to_string());
                json!({
                    "path": relative,
                    "framework": framework_hint(&relative),
                })
            })
            .collect();
        Ok(ToolResult::json(json!({
            "results": results,
            "count": count,
            "truncated": count >= max_results,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn stem_from_path(file_path: &str) -> Option<String> {
    // Return the path without its final extension, preserving any
    // directory prefix (`src/foo.ts` → `src/foo`). The caller needs
    // the parent directory to probe for siblings that live next to
    // the source file (e.g. `src/foo.test.ts` next to `src/foo.ts`),
    // so `Path::file_stem()` (which discards the directory) is the
    // wrong primitive here.
    let candidate = Path::new(file_path);
    let parent = candidate
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let stem = candidate.file_stem()?.to_string_lossy().into_owned();
    if stem.is_empty() {
        return None;
    }
    Some(parent.join(&stem).to_string_lossy().into_owned())
}

fn push_test_candidates(root: &Path, stem: &str, out: &mut Vec<PathBuf>) {
    // `stem` is the user's `filePath` minus the final extension, and
    // may carry a directory prefix (`src/foo` from `src/foo.ts`).
    // Strip conventional test suffixes the user might pass in
    // (e.g. `foo.test.ts` → `foo`); for prefixed stems this keeps
    // the directory intact.
    let stem_path = Path::new(stem);
    let dir_part = stem_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut s = stem_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| stem.to_owned());
    for suffix in [".test", ".spec"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_owned();
            break;
        }
    }

    let variants = [
        format!("{s}.test.ts"),
        format!("{s}.test.tsx"),
        format!("{s}.test.js"),
        format!("{s}.test.jsx"),
        format!("{s}.spec.ts"),
        format!("{s}.spec.tsx"),
        format!("{s}.spec.js"),
        format!("{s}.spec.jsx"),
        format!("test_{s}.py"),
        format!("{s}_test.py"),
        format!("{s}_test.go"),
    ];

    // (a) Probe inside the source file's directory: this is the
    //     most common Jest/Vitest/Go convention (`src/foo.ts`
    //     ↔ `src/foo.test.ts`, `pkg/foo.go` ↔ `pkg/foo_test.go`).
    for variant in &variants {
        let path = root.join(&dir_part).join(variant);
        if path.exists() {
            out.push(path);
        }
    }
    // (b) Probe at the workspace root — useful when the caller
    //     passes a bare filename like `"foo.ts"` or `"foo.py"`.
    for variant in &variants {
        let path = root.join(variant);
        if path.exists() {
            out.push(path);
        }
    }
    // Sibling `tests/` directories: `src/foo.py` ↔ `tests/foo_test.py`,
    // `src/foo.rs` ↔ `src/foo/tests.rs` (Rust inline test module) — we
    // can only discover files that exist on disk, so probe the
    // standard locations.
    for dir in ["tests", "test", "__tests__", "spec"] {
        let dir_path = root.join(dir);
        if !dir_path.is_dir() {
            continue;
        }
        for suffix in [
            format!("{s}.test.ts"),
            format!("{s}.spec.ts"),
            format!("test_{s}.py"),
            format!("{s}_test.py"),
            format!("{s}_test.go"),
        ] {
            let path = dir_path.join(&suffix);
            if path.exists() {
                out.push(path);
            }
        }
    }
}

fn is_test_filename(name: &str) -> bool {
    if name.starts_with(".") {
        return false;
    }
    if name.contains(".test.") || name.contains(".spec.") {
        return true;
    }
    if name.starts_with("test_") && name.ends_with(".py") {
        return true;
    }
    if name.ends_with("_test.py") || name.ends_with("_test.go") {
        return true;
    }
    false
}

fn framework_hint(path: &str) -> &'static str {
    if path.ends_with(".py") {
        "pytest"
    } else if path.ends_with(".go") {
        "go-test"
    } else if path.ends_with(".ts") || path.ends_with(".tsx") {
        "jest-or-vitest"
    } else if path.ends_with(".js") || path.ends_with(".jsx") {
        "jest"
    } else if path.ends_with(".rs") {
        "rust-integration"
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> FindTestFilesTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        FindTestFilesTool::new(dir, ignore).unwrap()
    }

    fn write(dir: &Path, path: &str, body: &str) {
        let full = dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, body).unwrap();
    }

    #[tokio::test]
    async fn finds_jest_test_for_typescript_source() {
        let dir = tempdir().unwrap();
        write(dir.path(), "src/foo.ts", "export const x = 1;\n");
        write(dir.path(), "src/foo.test.ts", "test('x', () => {});\n");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "find_test_files",
                    json!({"filePath": "src/foo.ts"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"src/foo.test.ts"));
    }

    #[tokio::test]
    async fn finds_pytest_test_sibling() {
        let dir = tempdir().unwrap();
        write(dir.path(), "src/foo.py", "def foo(): pass\n");
        write(dir.path(), "tests/test_foo.py", "def test_foo(): pass\n");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "find_test_files",
                    json!({"filePath": "src/foo.py"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("test_foo.py")));
    }

    #[tokio::test]
    async fn finds_go_test_with_suffix_convention() {
        let dir = tempdir().unwrap();
        write(dir.path(), "pkg/foo.go", "package pkg\n");
        write(dir.path(), "pkg/foo_test.go", "package pkg\n");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "find_test_files",
                    json!({"filePath": "pkg/foo.go"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("foo_test.go")));
    }

    #[tokio::test]
    async fn workspace_scan_finds_any_test_file() {
        let dir = tempdir().unwrap();
        write(dir.path(), "a.test.ts", "");
        write(dir.path(), "src/b.ts", "");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "find_test_files", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"a.test.ts"));
        assert!(!paths.contains(&"src/b.ts"));
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "node_modules/\n");
        write(dir.path(), "node_modules/foo.test.js", "");
        write(dir.path(), "src/foo.test.ts", "");
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "find_test_files", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(!paths.iter().any(|p| p.contains("node_modules")));
        assert!(paths.iter().any(|p| p.ends_with("foo.test.ts")));
    }

    #[tokio::test]
    async fn truncated_when_max_results_exceeded() {
        let dir = tempdir().unwrap();
        for i in 0..5 {
            write(dir.path(), &format!("foo{i}.test.ts"), "");
        }
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "find_test_files",
                    json!({"maxResults": 2}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["count"], json!(2));
        assert_eq!(result.output["truncated"], json!(true));
    }
}
