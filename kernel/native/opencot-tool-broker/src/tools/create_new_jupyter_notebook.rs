// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `create_new_jupyter_notebook` — create a new Jupyter notebook (.ipynb)
//! with a template structure.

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
use tokio::fs;
use tokio_util::sync::CancellationToken;

pub const CREATE_NEW_JUPYTER_NOTEBOOK_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "path": {"type": "string", "minLength": 1},
        "title": {"type": "string"}
    },
    "required": ["path"],
    "additionalProperties": false
}"#;

pub struct CreateNewJupyterNotebookTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl CreateNewJupyterNotebookTool {
    pub fn new(
        root: impl AsRef<Path>,
        ignore: Arc<IgnorePatternSet>,
    ) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }

    fn render_notebook(title: Option<&str>) -> String {
        let title_cell = match title {
            Some(t) => format!(
                "    {{\n\
                 \x20     \"cell_type\": \"markdown\",\n\
                 \x20     \"metadata\": {{}},\n\
                 \x20     \"source\": [\n\
                 \x20       \"# {}\"\n\
                 \x20     ]\n\
                 \x20   }},\n",
                t
            ),
            None => String::new(),
        };

        format!(
            "{{\n\
             \x20\"cells\": [\n\
             {title_cell}\
             \x20   {{\n\
             \x20     \"cell_type\": \"code\",\n\
             \x20     \"execution_count\": null,\n\
             \x20     \"metadata\": {{}},\n\
             \x20     \"outputs\": [],\n\
             \x20     \"source\": []\n\
             \x20   }}\n\
             \x20 ],\n\
             \x20 \"metadata\": {{\n\
             \x20  \"kernelspec\": {{\n\
             \x20   \"display_name\": \"Python 3\",\n\
             \x20   \"language\": \"python\",\n\
             \x20   \"name\": \"python3\"\n\
             \x20  }},\n\
             \x20  \"language_info\": {{\n\
             \x20   \"name\": \"python\",\n\
             \x20   \"version\": \"3.8.0\"\n\
             \x20  }}\n\
             \x20 }},\n\
             \x20 \"nbformat\": 4,\n\
             \x20 \"nbformat_minor\": 4\n\
             }}"
        )
    }
}

#[async_trait]
impl ToolExecutor for CreateNewJupyterNotebookTool {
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
        let title = request
            .arguments
            .get("title")
            .and_then(|v| v.as_str());

        let notebook_path = secure_path(&scope_root, path)?;
        if self.ignore.is_ignored(&notebook_path) {
            return Err(ToolError::PathDenied {
                path: path.to_owned(),
            });
        }
        if notebook_path.exists() {
            return Err(ToolError::FileAlreadyExists {
                path: path.to_owned(),
            });
        }

        if let Some(parent) = notebook_path.parent() {
            fs::create_dir_all(parent).await?;
        }

        let content = Self::render_notebook(title);
        fs::write(&notebook_path, content.as_bytes()).await?;

        Ok(ToolResult::json(json!({
            "path": path,
            "title": title,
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

    fn tool(dir: &Path) -> CreateNewJupyterNotebookTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        CreateNewJupyterNotebookTool::new(dir, ignore).unwrap()
    }

    #[tokio::test]
    async fn creates_notebook() {
        let dir = tempdir().unwrap();
        let t = tool(dir.path());
        let result = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_jupyter_notebook",
                    json!({"path": "test.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        assert!(dir.path().join("test.ipynb").exists());
    }

    #[tokio::test]
    async fn creates_notebook_with_title() {
        let dir = tempdir().unwrap();
        let t = tool(dir.path());
        let result = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_jupyter_notebook",
                    json!({"path": "titled.ipynb", "title": "My Analysis"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["created"], json!(true));
        let content = std::fs::read_to_string(dir.path().join("titled.ipynb")).unwrap();
        assert!(content.contains("My Analysis"));
    }

    #[tokio::test]
    async fn rejects_existing_notebook() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("existing.ipynb"), "{}").unwrap();
        let t = tool(dir.path());
        let err = t
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "create_new_jupyter_notebook",
                    json!({"path": "existing.ipynb"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::FileAlreadyExists { .. }));
    }
}
