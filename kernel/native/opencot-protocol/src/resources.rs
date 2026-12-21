// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::ids::{DocumentId, EditorId, ResourceId, WorkspaceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOpen {
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    pub root_path: String,
    pub name: Option<String>,
}

impl WorkspaceOpen {
    pub fn validate(&self) -> Result<(), String> {
        if self
            .workspace_id
            .as_ref()
            .is_some_and(WorkspaceId::is_blank)
        {
            return Err("workspaceId must not be blank".to_owned());
        }
        if self.root_path.trim().is_empty() {
            return Err("rootPath must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceList {
    pub workspace_id: WorkspaceId,
    pub relative_path: Option<String>,
}

impl ResourceList {
    pub fn validate(&self) -> Result<(), String> {
        if self.workspace_id.is_blank() {
            return Err("workspaceId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceOpen {
    pub workspace_id: WorkspaceId,
    pub resource_id: Option<ResourceId>,
    pub uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceReconcile {
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default)]
    pub opened_only: bool,
}

impl ResourceReconcile {
    pub fn validate(&self) -> Result<(), String> {
        if self
            .workspace_id
            .as_ref()
            .is_some_and(|workspace_id| workspace_id.is_blank())
        {
            return Err("workspaceId must not be blank".to_owned());
        }
        Ok(())
    }
}

impl ResourceOpen {
    pub fn validate(&self) -> Result<(), String> {
        if self.workspace_id.is_blank() {
            return Err("workspaceId must not be blank".to_owned());
        }
        if self.resource_id.is_none() && self.uri.as_deref().unwrap_or("").trim().is_empty() {
            return Err("resourceId or uri is required".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRead {
    pub document_id: DocumentId,
}

impl DocumentRead {
    pub fn validate(&self) -> Result<(), String> {
        if self.document_id.is_blank() {
            return Err("documentId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentWrite {
    pub document_id: DocumentId,
    pub expected_version: i64,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentUpdate {
    pub document_id: DocumentId,
    pub content: String,
}

impl DocumentUpdate {
    pub fn validate(&self) -> Result<(), String> {
        if self.document_id.is_blank() {
            return Err("documentId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentReload {
    pub document_id: DocumentId,
}

impl DocumentReload {
    pub fn validate(&self) -> Result<(), String> {
        if self.document_id.is_blank() {
            return Err("documentId must not be blank".to_owned());
        }
        Ok(())
    }
}

impl DocumentWrite {
    pub fn validate(&self) -> Result<(), String> {
        if self.document_id.is_blank() {
            return Err("documentId must not be blank".to_owned());
        }
        if self.expected_version < 1 {
            return Err("expectedVersion must be positive".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorOpen {
    pub workspace_id: WorkspaceId,
    pub resource_id: ResourceId,
}

impl EditorOpen {
    pub fn validate(&self) -> Result<(), String> {
        if self.workspace_id.is_blank() {
            return Err("workspaceId must not be blank".to_owned());
        }
        if self.resource_id.is_blank() {
            return Err("resourceId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorClose {
    pub editor_id: EditorId,
}

impl EditorClose {
    pub fn validate(&self) -> Result<(), String> {
        if self.editor_id.is_blank() {
            return Err("editorId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorGet {
    pub editor_id: EditorId,
}

impl EditorGet {
    pub fn validate(&self) -> Result<(), String> {
        if self.editor_id.is_blank() {
            return Err("editorId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorList {
    pub workspace_id: WorkspaceId,
}

impl EditorList {
    pub fn validate(&self) -> Result<(), String> {
        if self.workspace_id.is_blank() {
            return Err("workspaceId must not be blank".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorUpdateViewState {
    pub editor_id: EditorId,
    pub view_state: Value,
}

impl EditorUpdateViewState {
    pub fn validate(&self) -> Result<(), String> {
        if self.editor_id.is_blank() {
            return Err("editorId must not be blank".to_owned());
        }
        if !self.view_state.is_object() {
            return Err("viewState must be an object".to_owned());
        }
        Ok(())
    }
}
