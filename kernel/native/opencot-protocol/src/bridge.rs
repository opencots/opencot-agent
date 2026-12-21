// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! JSON-safe contracts for the host-core <-> Electron external tool bridge.

use crate::ids::{OperationId, PluginGeneration, PluginId, RunId, ToolInvocationId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TOOL_EXTERNAL_INVOKE_METHOD: &str = "tool.external.invoke";
pub const TOOL_EXTERNAL_CANCEL_METHOD: &str = "tool.external.cancel";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolScope {
    pub workspace_id: String,
    pub session_id: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolInvoke {
    pub tool_name: String,
    pub invocation_id: ToolInvocationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<PluginId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<PluginGeneration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_token: Option<String>,
    pub arguments: Value,
    pub scope: ExternalToolScope,
    pub process_epoch: String,
    pub connection_epoch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolCancel {
    pub invocation_id: ToolInvocationId,
    pub process_epoch: String,
    pub connection_epoch: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolResult {
    pub invocation_id: ToolInvocationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<PluginId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<PluginGeneration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_token: Option<String>,
    pub process_epoch: String,
    pub connection_epoch: String,
    pub status: ExternalToolResultStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ExternalToolError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalToolResultStatus {
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl ExternalToolResult {
    pub fn cancelled(
        invocation_id: ToolInvocationId,
        process_epoch: impl Into<String>,
        connection_epoch: impl Into<String>,
    ) -> Self {
        Self {
            invocation_id,
            operation_id: None,
            run_id: None,
            plugin_id: None,
            generation: None,
            mount_token: None,
            process_epoch: process_epoch.into(),
            connection_epoch: connection_epoch.into(),
            status: ExternalToolResultStatus::Cancelled,
            output: None,
            error: None,
        }
    }
}
