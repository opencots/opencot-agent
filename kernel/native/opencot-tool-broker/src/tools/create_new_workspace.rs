// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `create_new_workspace` — scaffold a new workspace (package.json / Cargo.toml / pyproject.toml).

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
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs;
use tokio_util::sync::CancellationToken;

pub const CREATE_NEW_WORKSPACE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "path": {"type": "string", "minLength": 1},
        "template": {"type": "string", "enum": ["node", "rust", "python"]}
    },
    "required": ["path", "template"],
    "additionalProperties": false
}"#;

pub struct CreateNewWorkspaceTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl CreateNewWorkspaceTool {
    pub fn new(
        root: impl AsRef<Path>,
        ignore: Arc<IgnorePatternSet>,
    ) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }

    fn render_template(template: &str, workspace_name: &str) -> HashMap<String, String> {
        let mut files = HashMap::new();
        match template {
            "node" => {
                files.insert(
                    "package.json".to_string(),
                    json!({
                        "name": workspace_name,
                        "version": "0.1.0",
                        "description": "",
                        "main": "index.js",
                        "scripts": {
                            "test": "echo \"Error: no test specified\" && exit 1"
                        },
                        "keywords": [],
                        "author": "",
                        "license": "ISC"
                    })
                    .to_string(),
                );
                files.insert("README.md".to_string(), format!("# {workspace_name}\n"));
                files.insert(".gitignore".to_string(), "node_modules/\n".to_string());
            }
            "rust" => {
                files.insert(
                    "Cargo.toml".to_string(),
                    format!(
                        "[package]\n\
                         name = \"{workspace_name}\"\n\
                         version = \"0.1.0\"\n\
                         edition = \"2021\"\n\
                         \n\
                         [dependencies]\n"
                    ),
                );
                files.insert(
                    "src/main.rs".to_string(),
                    "fn main() {\n    println!(\"Hello, world!\");\n}\n".to_string(),
                );
                files.insert(".gitignore".to_string(), "target/\n".to_string());
            }
            "python" => {
                files.insert(
                    "pyproject.toml".to_string(),
                    format!(
                        "[project]\n\
                         name = \"{workspace_name}\"\n\
                         version = \"0.1.0\"\n\
                         description = \"\"\n\
                         readme = \"README.md\"\n\
                         requires-python = \">=3.8\"\n\
                         \n\
                         [build-system]\n\
                         requires = [\"setuptools>=61.0\"]\n\
                         build-backend = \"setuptools.build_meta\"\n"
                    ),
                );
                files.insert("README.md".to_string(), format!("# {workspace_name}\n"));
                files.insert(
                    ".gitignore".to_string(),
                    "__pycache__/\n*.pyc\n.venv/\n".to_string(),
                );
            }
            _ => {}
        }
        files
    }
}

#[async_trait]
impl ToolExecutor for CreateNewWorkspaceTool {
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
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("missing 'path' field".into()))?;
        let template = request
            .arguments
            .get("template")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("missing 'template' field".into()))?;

        let workspace_path = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&workspace_path) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        if workspace_path.exists() {
            return Err(ToolError::FileAlreadyExists {
                path: path.to_owned(),
            });
        }

        let workspace_name = workspace_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace");

        fs::create_dir_all(&workspace_path).await?;

        let files = Self::render_template(template, workspace_name);
        let mut created_files = Vec::new();

        for (file_name, content) in &files {
            let file_path = workspace_path.join(file_name);
            if let Some(parent) = file_path.parent() {
                fs::create_dir_all(parent).await?;
            }
            fs::write(&file_path, content.as_bytes()).await?;
            created_files.push(file_name.clone());
        }

        Ok(ToolResult::json(json!({
            "path": path,
            "template": template,
            "files": created_files,
            "created": true,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::IgnorePatternSet;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> CreateNewWorkspaceTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        CreateNewWorkspaceTool::new(dir, ignore).unwrap()
    }

    #[tokio::test]
    async fn creates_node_workspace() {
        let dir = tempdir().unwrap();
        let t = tool(dir.path());
        let result = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_workspace",
                    json!({"path": "my-project", "template": "node"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        assert!(dir.path().join("my-project/package.json").exists());
        assert!(dir.path().join("my-project/README.md").exists());
    }

    #[tokio::test]
    async fn creates_rust_workspace() {
        let dir = tempdir().unwrap();
        let t = tool(dir.path());
        let result = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_workspace",
                    json!({"path": "rust-app", "template": "rust"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        assert!(dir.path().join("rust-app/Cargo.toml").exists());
        assert!(dir.path().join("rust-app/src/main.rs").exists());
    }

    #[tokio::test]
    async fn rejects_existing_workspace() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("existing")).unwrap();
        let t = tool(dir.path());
        let err = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_workspace",
                    json!({"path": "existing", "template": "node"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::FileAlreadyExists { .. }));
    }
}
