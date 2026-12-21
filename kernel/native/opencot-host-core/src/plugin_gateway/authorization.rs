// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::contributions::{PluginConnectorRegistration, PluginToolRegistration};
use anyhow::{anyhow, Result};

pub fn validate(input: &PluginToolRegistration) -> Result<()> {
    for (name, value) in [
        ("packageId", input.package_id.as_str()),
        ("pluginId", input.plugin_id.as_str()),
        ("runtime", input.runtime.as_str()),
        ("mountToken", input.mount_token.as_str()),
        ("toolName", input.tool_name.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(anyhow!("{name} must not be blank"));
        }
    }
    if input.generation == 0 {
        return Err(anyhow!("generation must be positive"));
    }
    if !matches!(
        input.runtime.as_str(),
        "cordis" | "vscode" | "agent-plugins" | "mcp"
    ) {
        return Err(anyhow!("unsupported plugin runtime"));
    }
    if input.runtime == "mcp" && input.connector_id.as_deref().is_none() {
        return Err(anyhow!(
            "connectorId is required for MCP tool registrations"
        ));
    }
    if !matches!(
        input.capability.as_str(),
        "read" | "write" | "execute" | "network"
    ) {
        return Err(anyhow!("unsupported tool capability"));
    }
    if input
        .workspace_id
        .as_deref()
        .is_some_and(|v| v.trim().is_empty())
        || input
            .session_id
            .as_deref()
            .is_some_and(|v| v.trim().is_empty())
    {
        return Err(anyhow!("scope identifiers must not be blank"));
    }
    Ok(())
}

pub fn validate_connector(input: &PluginConnectorRegistration) -> Result<()> {
    for (name, value) in [
        ("connectorId", input.connector_id.as_str()),
        ("packageId", input.package_id.as_str()),
        ("pluginId", input.plugin_id.as_str()),
        ("mountToken", input.mount_token.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(anyhow!("{name} must not be blank"));
        }
    }
    if input.generation == 0 {
        return Err(anyhow!("generation must be positive"));
    }
    if !matches!(
        input.status.as_str(),
        "starting" | "ready" | "failed" | "stopped"
    ) {
        return Err(anyhow!("invalid connector status"));
    }
    if !input.spec.is_object() {
        return Err(anyhow!("connector spec must be an object"));
    }
    Ok(())
}
