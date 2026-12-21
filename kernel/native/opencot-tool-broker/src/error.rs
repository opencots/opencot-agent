// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::definition::ToolCapability;
use opencot_protocol::{OperationId, PluginGeneration, PluginId, RunId, ToolInvocationId};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("tool not found: {0}")]
    ToolNotFound(String),
    #[error("duplicate tool: {0}")]
    DuplicateTool(String),
    #[error("plugin generation stale for {plugin_id}: expected {expected}, got {actual}")]
    PluginGenerationStale {
        plugin_id: PluginId,
        expected: PluginGeneration,
        actual: PluginGeneration,
    },
    #[error("plugin generation is required for {plugin_id}")]
    PluginGenerationRequired { plugin_id: PluginId },
    #[error("plugin generation is unknown for {plugin_id}: {actual}")]
    PluginGenerationUnknown {
        plugin_id: PluginId,
        actual: PluginGeneration,
    },
    #[error("plugin generation is stopped for {plugin_id}: {generation}")]
    PluginGenerationStopped {
        plugin_id: PluginId,
        generation: PluginGeneration,
    },
    #[error("permission denied for tool {tool_name}; required capabilities: {required:?}")]
    PermissionDenied {
        tool_name: String,
        required: Vec<ToolCapability>,
    },
    #[error("path denied: {path}")]
    PathDenied { path: String },
    #[error("output exceeded limit {limit} bytes (actual {actual})")]
    OutputLimit { limit: usize, actual: usize },
    #[error("file already exists: {path} (pass overwrite=true to replace)")]
    FileAlreadyExists { path: String },
    #[error(
        "tool {tool} exceeded its per-run invocation cap ({current} of {max}) for run {run_id}"
    )]
    MaxInvocationsExceeded {
        tool: String,
        run_id: RunId,
        max: u32,
        current: u32,
    },
    #[error("schema validation failed for tool {tool}: {errors}")]
    SchemaRejected { tool: String, errors: String },
    #[error("approval required for operation {operation_id}")]
    ApprovalRequired { operation_id: OperationId },
    #[error("approval denied for operation {operation_id}")]
    ApprovalDenied { operation_id: OperationId },
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("invocation cancelled: {0}")]
    Cancelled(ToolInvocationId),
    #[error("executor unavailable: {0}")]
    ExecutorUnavailable(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}
