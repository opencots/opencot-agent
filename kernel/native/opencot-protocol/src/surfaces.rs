// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{
        EditorId, ExtensionInstanceId, PluginGeneration, PresentationId, ResourceId, SurfaceId,
        WindowId,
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

fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    require_id(name, value)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceRef {
    pub surface_id: SurfaceId,
    pub kind: String,
    pub owner: String,
    pub resource_id: Option<ResourceId>,
    pub editor_id: Option<EditorId>,
    pub extension_instance_id: Option<ExtensionInstanceId>,
    pub generation: PluginGeneration,
}

impl SurfaceRef {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("surfaceId", &self.surface_id)?;
        require_text("kind", &self.kind)?;
        require_text("owner", &self.owner)?;
        if let Some(resource_id) = &self.resource_id {
            require_id("resourceId", resource_id)?;
        }
        if let Some(editor_id) = &self.editor_id {
            require_id("editorId", editor_id)?;
        }
        if let Some(extension_instance_id) = &self.extension_instance_id {
            require_id("extensionInstanceId", extension_instance_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentationRef {
    pub presentation_id: PresentationId,
    pub surface_id: SurfaceId,
    pub window_id: WindowId,
    pub mode: String,
    pub mount_token: String,
    pub layout: Value,
}

impl PresentationRef {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("presentationId", &self.presentation_id)?;
        require_id("surfaceId", &self.surface_id)?;
        require_id("windowId", &self.window_id)?;
        if !matches!(
            self.mode.as_str(),
            "host" | "canvas" | "tiled" | "pane" | "detached"
        ) {
            return Err(ProtocolError::invalid_request(
                "mode must be one of: host, canvas, tiled, pane, detached",
            ));
        }
        require_text("mountToken", &self.mount_token)
    }
}
