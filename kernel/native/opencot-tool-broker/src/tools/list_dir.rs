// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors to avoid traversing links.

//! `list_dir` — recursive directory listing with a depth cap. The
//! default depth is 1 (immediate children plus their children),
//! matching Copilot's `list_dir.tsx` behaviour.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const LIST_DIR_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "maxDepth": {"type": "integer", "default": 1, "minimum": 0, "maximum": 8}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_DEPTH: usize = 1;
const HARD_MAX_DEPTH: usize = 8;

pub struct ListDirTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl ListDirTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for ListDirTool {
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
        let path = request
            .arguments
            .get("filePath")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("list_dir requires filePath".into()))?;
        let max_depth = request
            .arguments
            .get("maxDepth")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_DEPTH as u64) as usize)
            .unwrap_or(DEFAULT_MAX_DEPTH);
        let target = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&target) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        if !target.is_dir() {
            return Err(ToolError::InvalidArguments(format!(
                "list_dir: `{path}` is not a directory"
            )));
        }

        let entries = list_recursive(&target, &scope_root, &self.ignore, max_depth)?;
        Ok(ToolResult::json(json!({
            "filePath": path,
            "maxDepth": max_depth,
            "children": entries,
            "count": entries.len(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn list_recursive(
    target: &Path,
    root: &Path,
    ignore: &IgnorePatternSet,
    max_depth: usize,
) -> Result<Vec<serde_json::Value>, ToolError> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let read_dir = std::fs::read_dir(target)?;
    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    // Sort to make the output deterministic regardless of OS.
    entries.sort();
    for entry in entries {
        if ignore.is_ignored(&entry) {
            continue;
        }
        let file_name = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let relative = entry.strip_prefix(root).map_or_else(
            |_| file_name.clone(),
            |p| p.to_string_lossy().replace('\\', "/"),
        );
        let metadata = entry.symlink_metadata()?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                continue; // FILE_ATTRIBUTE_REPARSE_POINT, including junctions.
            }
        }
        if metadata.is_dir() {
            let children = if max_depth > 0 {
                list_recursive(&entry, root, ignore, max_depth - 1)?
            } else {
                Vec::new()
            };
            out.push(json!({
                "name": file_name,
                "path": relative,
                "type": "directory",
                "children": children,
            }));
        } else if metadata.is_file() {
            out.push(json!({
                "name": file_name,
                "path": relative,
                "type": "file",
                "size": metadata.len(),
            }));
        } else {
            // Symlinks, sockets, etc. — surface them with the
            // generic `other` type so callers can decide.
            out.push(json!({
                "name": file_name,
                "path": relative,
                "type": "other",
            }));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> ListDirTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        ListDirTool::new(dir, ignore).unwrap()
    }

    #[tokio::test]
    async fn lists_immediate_children() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        std::fs::write(dir.path().join("b.txt"), "y").unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "list_dir",
                    json!({"filePath": "."}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let children = out.output["children"].as_array().unwrap();
        let names: Vec<&str> = children
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"pkg"));
        assert!(names.contains(&"a.txt"));
        assert!(names.contains(&"b.txt"));
    }

    #[tokio::test]
    async fn includes_nested_children_when_max_depth_is_high_enough() {
        let dir = tempdir().unwrap();
        let nested = dir.path().join("a/b/c.txt");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "x").unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "list_dir",
                    json!({"filePath": ".", "maxDepth": 3}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let children = out.output["children"].as_array().unwrap();
        assert!(children.iter().any(|c| c["name"] == "a"));
        let a_dir = children.iter().find(|c| c["name"] == "a").unwrap();
        let a_children = a_dir["children"].as_array().unwrap();
        assert!(a_children.iter().any(|c| c["name"] == "b"));
        let b_dir = a_children.iter().find(|c| c["name"] == "b").unwrap();
        let b_children = b_dir["children"].as_array().unwrap();
        assert!(b_children.iter().any(|c| c["name"] == "c.txt"));
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "secret/\n").unwrap();
        std::fs::create_dir(dir.path().join("secret")).unwrap();
        std::fs::write(dir.path().join("secret/x.txt"), "x").unwrap();
        std::fs::create_dir(dir.path().join("pkg")).unwrap();
        let out = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "list_dir",
                    json!({"filePath": "."}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let children = out.output["children"].as_array().unwrap();
        let names: Vec<&str> = children
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"secret"));
        assert!(names.contains(&"pkg"));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "list_dir",
                    json!({"filePath": "../escape"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_non_directory_target() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "x").unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "list_dir",
                    json!({"filePath": "file.txt"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}
