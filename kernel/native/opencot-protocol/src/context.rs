// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{
        ContextId, DocumentId, EditorId, ExtensionInstanceId, PluginGeneration, PresentationId,
        ResourceId, RunId, SurfaceId, WorkspaceId,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshot {
    pub context_id: ContextId,
    pub revision: u64,
    pub generation: PluginGeneration,
    pub workspace: Option<WorkspaceId>,
    pub resource: Option<ResourceId>,
    pub document: Option<DocumentId>,
    pub editor: Option<EditorId>,
    pub surface: Option<SurfaceId>,
    pub presentation: Option<PresentationId>,
    pub extension_instance: Option<ExtensionInstanceId>,
    pub run: Option<RunId>,
    pub memory_refs: Vec<Value>,
    pub capabilities: Vec<String>,
}

impl ContextSnapshot {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("contextId", &self.context_id)?;
        if self.revision == 0 {
            return Err(ProtocolError::invalid_request(
                "revision must be greater than zero",
            ));
        }
        if let Some(workspace) = &self.workspace {
            require_id("workspace", workspace)?;
        }
        if let Some(resource) = &self.resource {
            require_id("resource", resource)?;
        }
        if let Some(document) = &self.document {
            require_id("document", document)?;
        }
        if let Some(editor) = &self.editor {
            require_id("editor", editor)?;
        }
        if let Some(surface) = &self.surface {
            require_id("surface", surface)?;
        }
        if let Some(presentation) = &self.presentation {
            require_id("presentation", presentation)?;
        }
        if let Some(extension_instance) = &self.extension_instance {
            require_id("extensionInstance", extension_instance)?;
        }
        if let Some(run) = &self.run {
            require_id("run", run)?;
        }
        for capability in &self.capabilities {
            if capability.trim().is_empty() {
                return Err(ProtocolError::invalid_request(
                    "capabilities must not contain blank values",
                ));
            }
        }
        Ok(())
    }
}
