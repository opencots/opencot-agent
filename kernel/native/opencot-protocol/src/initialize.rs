// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    capabilities::validate_capabilities,
    errors::{ProtocolError, ProtocolResult},
};
use serde::{Deserialize, Serialize};

fn require_non_blank(name: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

fn require_positive_protocol_version(protocol_version: u32) -> ProtocolResult<()> {
    if protocol_version == 0 {
        return Err(ProtocolError::invalid_request(
            "protocolVersion must be greater than zero",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInitialize {
    pub protocol_version: u32,
    pub client_id: String,
    pub client_type: String,
    pub workspace_id: Option<String>,
    pub capabilities: Vec<String>,
}

impl AgentInitialize {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_positive_protocol_version(self.protocol_version)?;
        require_non_blank("clientId", &self.client_id)?;
        require_non_blank("clientType", &self.client_type)?;
        if let Some(workspace_id) = &self.workspace_id {
            require_non_blank("workspaceId", workspace_id)?;
        }
        validate_capabilities(&self.capabilities)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInitializeResult {
    pub protocol_version: u32,
    pub server_instance_id: String,
    pub capabilities: Vec<String>,
}

impl AgentInitializeResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_positive_protocol_version(self.protocol_version)?;
        require_non_blank("serverInstanceId", &self.server_instance_id)?;
        validate_capabilities(&self.capabilities)
    }
}
