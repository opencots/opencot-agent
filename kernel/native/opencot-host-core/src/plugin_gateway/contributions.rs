// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolRegistration {
    pub package_id: String,
    pub plugin_id: String,
    pub runtime: String,
    pub generation: u64,
    pub mount_token: String,
    pub tool_name: String,
    #[serde(default)]
    pub connector_id: Option<String>,
    pub description: String,
    pub input_schema: Value,
    pub capability: String,
    /// MCP `readOnlyHint` annotation. `None` means the connector did not
    /// declare it, which must stay distinct from `Some(false)` (a declared
    /// write tool) so downstream retry decisions can be conservative.
    #[serde(default)]
    pub read_only_hint: Option<bool>,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginConnectorRegistration {
    pub connector_id: String,
    pub package_id: String,
    pub plugin_id: String,
    pub generation: u64,
    pub mount_token: String,
    pub spec: Value,
    #[serde(default = "default_connector_status")]
    pub status: String,
    #[serde(default)]
    pub last_error: Option<String>,
}

fn default_connector_status() -> String {
    "stopped".to_owned()
}
