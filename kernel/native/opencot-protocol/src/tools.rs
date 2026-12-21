// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Tool surface — L1 wire types shared by the broker and the host.
//!
//! The legacy `opencot-tool-broker` types remain the source of truth for
//! execution. The additive adapter in `opencot-tool-broker` converts
//! between these L1 DTOs and the legacy ones (spec §6).

use crate::{
    capabilities::Capability,
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    ids::{OperationId, PluginGeneration, PluginId, RunId, ToolInvocationId},
    permissions::PermissionLevel,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where a tool comes from. `core` tools ship with the host, `plugin`
/// tools come from a loaded plugin contribution, `external` tools come
/// from an out-of-process bridge (Electron extension etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    Core,
    Plugin,
    External,
}

impl ToolSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Plugin => "plugin",
            Self::External => "external",
        }
    }
}

/// Static, host-emitted metadata describing what a tool does and what
/// it needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDescriptor {
    /// The tool's wire name. NOT a typed ID — kept as `String` to match
    /// the existing tool broker registry (spec §4.1).
    pub name: String,
    /// Required for `plugin` and `external` sources; absent for `core`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<PluginGeneration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_plugin: Option<PluginId>,
    pub source: ToolSource,
    pub display_name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub annotations: ToolAnnotations,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

impl ToolDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("name", &self.name)?;
        require_text("displayName", &self.display_name)?;
        require_text("description", &self.description)?;
        if let Some(owner) = &self.owner_plugin {
            require_id("ownerPlugin", owner)?;
        }
        if !self.input_schema.is_object() {
            return Err(ProtocolError::invalid_request(
                "inputSchema must be a JSON object",
            ));
        }
        match self.source {
            ToolSource::Core => {
                if self.generation.is_some() || self.owner_plugin.is_some() {
                    return Err(ProtocolError::new(
                        ProtocolErrorCode::InvalidRequest,
                        "core tool descriptors must not carry generation or ownerPlugin",
                        false,
                    ));
                }
            }
            ToolSource::Plugin | ToolSource::External => {
                if self.generation.is_none() {
                    return Err(ProtocolError::new(
                        ProtocolErrorCode::InvalidRequest,
                        "plugin/external tool descriptors must include generation",
                        false,
                    ));
                }
                if self.owner_plugin.is_none() {
                    return Err(ProtocolError::new(
                        ProtocolErrorCode::InvalidRequest,
                        "plugin/external tool descriptors must include ownerPlugin",
                        false,
                    ));
                }
            }
        }
        for capability in &self.capabilities {
            capability.validate()?;
        }
        self.annotations.validate(self.source)?;
        Ok(())
    }
}

/// Behavior hints a host UI uses to decide whether to prompt, auto-run,
/// or warn. Per spec §4.4 these are advisory — the host policy engine
/// remains authoritative.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub destructive: bool,
    #[serde(default)]
    pub idempotent: bool,
    /// Tool requires a workspace root to be mounted.
    #[serde(default)]
    pub requires_workspace: bool,
    /// Tool needs explicit user confirmation even under AutoApprove.
    #[serde(default)]
    pub requires_confirmation: bool,
    /// Per-run execution cap (e.g. for shell tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_invocations_per_run: Option<u32>,
}

impl ToolAnnotations {
    pub fn validate(&self, _source: ToolSource) -> ProtocolResult<()> {
        Ok(())
    }
}

/// A single call to a tool. Carries the request-time context the
/// broker needs to enforce policy and correlate results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequest {
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<PluginGeneration>,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub permission_level: PermissionLevel,
}

impl ToolRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)?;
        require_text("toolName", &self.tool_name)?;
        if let Some(run) = &self.run_id {
            require_id("runId", run)?;
        }
        if !self.arguments.is_object() {
            return Err(ProtocolError::invalid_request(
                "tool arguments must be a JSON object",
            ));
        }
        Ok(())
    }
}

/// The terminal result of a `ToolRequest`. Wire shape: `status` is the
/// discriminator (see [`ToolResultStatus`]), `output` is the structured
/// payload, `operation_id` is set when the result includes a pending
/// approval so the host can route the user's decision back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub invocation_id: ToolInvocationId,
    pub status: ToolResultStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Wall-clock duration in milliseconds. -1 means "not measured".
    #[serde(default)]
    pub duration_ms: i64,
}

impl ToolResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)?;
        if let Some(operation) = &self.operation_id {
            require_id("operationId", operation)?;
        }
        if self.duration_ms < -1 {
            return Err(ProtocolError::invalid_request(
                "durationMs must be -1 (unknown) or non-negative",
            ));
        }
        if self.status == ToolResultStatus::ApprovalRequired && self.operation_id.is_none() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "approvalRequired results must include operationId",
                false,
            ));
        }
        if matches!(
            self.status,
            ToolResultStatus::UserDenied | ToolResultStatus::InternalError
        ) && self.error_message.is_none()
        {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "denied / error results must include errorMessage",
                false,
            ));
        }
        Ok(())
    }
}

/// Outcome discriminator for a [`ToolResult`]. Wire spelling per spec
/// §4.4. `UserDenied` and `ApprovalRequired` are distinct so the UI can
/// tell "user said no" apart from "user hasn't seen this yet".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultStatus {
    Ok,
    UserDenied,
    RateLimited,
    ToolNotFound,
    InvalidArguments,
    ApprovalRequired,
    InternalError,
    Timeout,
    Cancelled,
}

impl ToolResultStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::UserDenied => "user_denied",
            Self::RateLimited => "rate_limited",
            Self::ToolNotFound => "tool_not_found",
            Self::InvalidArguments => "invalid_arguments",
            Self::ApprovalRequired => "approval_required",
            Self::InternalError => "internal_error",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Approval request the host emits when a tool is gated behind a
/// durable confirmation (e.g. "Allow every `Bash` call this run?").
/// `operation_id` is what the human's [`crate::permissions::PermissionDecision`] rides back on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolConfirmRequest {
    pub operation_id: OperationId,
    pub invocation_id: ToolInvocationId,
    pub request: ToolRequest,
    pub reason: String,
    /// Unix millis when this approval expires (host clock).
    pub expires_at_ms: i64,
}

impl ToolConfirmRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)?;
        require_id("invocationId", &self.invocation_id)?;
        require_text("reason", &self.reason)?;
        if self.expires_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "expiresAtMs must not be negative",
            ));
        }
        self.request.validate()?;
        if self.invocation_id != self.request.invocation_id {
            return Err(ProtocolError::invalid_request(
                "invocationId must match request.invocationId",
            ));
        }
        Ok(())
    }
}

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn core_descriptor_can_require_confirmation() {
        let descriptor = ToolDescriptor {
            name: "delete_file".into(),
            generation: None,
            owner_plugin: None,
            source: ToolSource::Core,
            display_name: "Delete".into(),
            description: "Delete a file".into(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations {
                requires_confirmation: true,
                ..Default::default()
            },
            capabilities: vec![],
        };
        assert!(descriptor.validate().is_ok());
    }

    #[test]
    fn confirmation_invocation_must_match_original_request() {
        let confirmation = ToolConfirmRequest {
            operation_id: OperationId::from("op-1"),
            invocation_id: ToolInvocationId::from("outer"),
            request: ToolRequest {
                invocation_id: ToolInvocationId::from("inner"),
                tool_name: "delete_file".into(),
                generation: None,
                arguments: json!({}),
                run_id: None,
                permission_level: PermissionLevel::Default,
            },
            reason: "Delete file?".into(),
            expires_at_ms: 1,
        };
        assert!(confirmation.validate().is_err());
        assert!(ToolConfirmRequest {
            invocation_id: ToolInvocationId::from("inner"),
            ..confirmation
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn core_descriptor_rejects_generation() {
        let descriptor = ToolDescriptor {
            name: "read_file".into(),
            generation: Some(PluginGeneration::new(1)),
            owner_plugin: None,
            source: ToolSource::Core,
            display_name: "Read".into(),
            description: "Read a file".into(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations::default(),
            capabilities: vec![],
        };
        assert!(descriptor.validate().is_err());
    }

    #[test]
    fn plugin_descriptor_requires_generation_and_owner() {
        let missing_generation = ToolDescriptor {
            name: "plugin.tool".into(),
            generation: None,
            owner_plugin: Some(PluginId::from("plugin.foo")),
            source: ToolSource::Plugin,
            display_name: "Foo".into(),
            description: "Foo".into(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations::default(),
            capabilities: vec![],
        };
        assert!(missing_generation.validate().is_err());
    }

    #[test]
    fn approval_required_result_must_carry_operation_id() {
        let result = ToolResult {
            invocation_id: ToolInvocationId::from("inv-1"),
            status: ToolResultStatus::ApprovalRequired,
            output: None,
            operation_id: None,
            error_message: None,
            duration_ms: 0,
        };
        assert!(result.validate().is_err());
    }

    #[test]
    fn result_status_wire_shape_is_snake_case() {
        let status = ToolResultStatus::UserDenied;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"user_denied\"");
    }
}
