// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `read_project_structure` — fixed-depth workspace tree. Always
//! rooted at the workspace; the caller cannot redirect to another
//! directory.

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

pub const READ_PROJECT_STRUCTURE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "maxDepth": {"type": "integer", "default": 4, "minimum": 0, "maximum": 8}
    },
    "additionalProperties": false
}"#;

const DEFAULT_MAX_DEPTH: usize = 4;
const HARD_MAX_DEPTH: usize = 8;

pub struct ReadProjectStructureTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl ReadProjectStructureTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for ReadProjectStructureTool {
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
        let max_depth = request
            .arguments
            .get("maxDepth")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_DEPTH as u64) as usize)
            .unwrap_or(DEFAULT_MAX_DEPTH);
        let name = self
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<workspace>".to_owned());
        let tree = build_tree(&scope_root, &name, &scope_root, &self.ignore, max_depth)?;
        Ok(ToolResult::json(json!({
            "name": name,
            "maxDepth": max_depth,
            "tree": tree,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn build_tree(
    dir: &Path,
    label: &str,
    root: &Path,
    ignore: &IgnorePatternSet,
    remaining_depth: usize,
) -> Result<serde_json::Value, ToolError> {
    let mut children: Vec<serde_json::Value> = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| !ignore.is_ignored(path))
        .collect();
    entries.sort();
    for entry in entries {
        let file_name = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let relative = entry.strip_prefix(root).map_or_else(
            |_| file_name.clone(),
            |p| p.to_string_lossy().replace('\\', "/"),
        );
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            let child = if remaining_depth > 0 {
                build_tree(&entry, &file_name, root, ignore, remaining_depth - 1)?
            } else {
                json!({"name": file_name, "path": relative, "type": "directory"})
            };
            children.push(child);
        } else if metadata.is_file() {
            children.push(json!({
                "name": file_name,
                "path": relative,
                "type": "file",
                "size": metadata.len(),
            }));
        } else {
            children.push(json!({
                "name": file_name,
                "path": relative,
                "type": "other",
            }));
        }
    }
    Ok(json!({
        "name": label,
        "type": "directory",
        "children": children,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> ReadProjectStructureTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        ReadProjectStructureTool::new(dir, ignore).unwrap()
    }

    fn find<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("name").and_then(|v| v.as_str()) == Some(name) {
                    Some(value)
                } else {
                    map.get("children")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.iter().find_map(|c| find(c, name)))
                }
            }
            _ => None,
        }
    }

    #[tokio::test]
    async fn builds_nested_tree_up_to_max_depth() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/pkg/inner")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "x").unwrap();
        std::fs::write(dir.path().join("src/pkg/b.rs"), "x").unwrap();
        std::fs::write(dir.path().join("src/pkg/inner/c.rs"), "x").unwrap();
        std::fs::write(dir.path().join("README.md"), "x").unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_project_structure",
                    json!({"maxDepth": 3}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let tree = &out.output["tree"];
        assert!(find(tree, "src").is_some());
        let src = find(tree, "src").unwrap();
        assert!(find(src, "pkg").is_some());
        let pkg = find(src, "pkg").unwrap();
        // depth 3 reaches `src/pkg/inner` — verify c.rs is there.
        assert!(find(pkg, "inner").is_some());
        let inner = find(pkg, "inner").unwrap();
        assert!(find(inner, "c.rs").is_some());
    }

    #[tokio::test]
    async fn stops_descending_at_max_depth_zero() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub/inner")).unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_project_structure",
                    json!({"maxDepth": 0}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let tree = &out.output["tree"];
        // `sub/` is surfaced as a directory entry but the walker
        // must not descend into it — `inner/` must be absent.
        assert!(find(tree, "sub").is_some());
        assert!(find(tree, "inner").is_none());
        let sub = find(tree, "sub").unwrap();
        assert!(sub.get("children").is_none());
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "node_modules/\n").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("node_modules/x/index.js"), "x").unwrap();
        std::fs::write(dir.path().join("src/a.js"), "x").unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "read_project_structure",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let tree = &out.output["tree"];
        assert!(find(tree, "node_modules").is_none());
        assert!(find(tree, "src").is_some());
    }
}
