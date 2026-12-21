// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{
    permissions::PermissionLevel,
    tools::{ToolRequest, ToolResultStatus},
    OperationId, PermissionMode, PluginGeneration, RunId, ToolInvocationId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{definition::ToolRequirements, error::ToolError, policy::ToolPermissions};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationScope {
    pub plugin_id: Option<opencot_protocol::PluginId>,
    pub permissions: ToolPermissions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// The directory this invocation is allowed to touch.
    ///
    /// Native tools are registered once, at process start, with whatever root
    /// the host happened to have then — which is the host's own working
    /// directory. That is not the workspace: a user who opens
    /// `D:\work\project` expects `run_in_terminal` to start there, and
    /// `read_file` to resolve against it. Carrying the root on the invocation
    /// is what lets one registered tool serve every workspace, and it is the
    /// only place the answer is not a guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_token: Option<String>,
    /// Tools this session already agreed to run without asking.
    ///
    /// An approval is per invocation, so "stop asking me about this one" had no
    /// expression short of `PermissionMode::Auto`, which stops asking about
    /// everything. The list travels on the scope rather than living in a
    /// broker-wide registry: a tool and its session are already correlated
    /// here, and a shared table would be one more thing to invalidate when a
    /// session is closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
}

impl InvocationScope {
    pub fn native() -> Self {
        Self {
            plugin_id: None,
            permissions: ToolPermissions::all(),
            workspace_id: None,
            workspace_root: None,
            session_id: None,
            run_id: None,
            mount_token: None,
            allowed_tools: Vec::new(),
        }
    }

    pub fn plugin(permissions: ToolPermissions) -> Self {
        Self {
            plugin_id: None,
            permissions,
            workspace_id: None,
            workspace_root: None,
            session_id: None,
            run_id: None,
            mount_token: None,
            allowed_tools: Vec::new(),
        }
    }

    pub fn for_plugin(plugin_id: opencot_protocol::PluginId, permissions: ToolPermissions) -> Self {
        Self {
            plugin_id: Some(plugin_id),
            permissions,
            workspace_id: None,
            workspace_root: None,
            session_id: None,
            run_id: None,
            mount_token: None,
            allowed_tools: Vec::new(),
        }
    }

    pub fn with_host_scope(
        mut self,
        workspace_id: impl Into<String>,
        session_id: impl Into<String>,
        run_id: impl Into<String>,
    ) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self.session_id = Some(session_id.into());
        self.run_id = Some(run_id.into());
        self
    }

    /// Tell the tool which directory this call is allowed to touch.
    ///
    /// Set alongside [`Self::with_host_scope`] by the host, from the workspace
    /// row the run belongs to. An empty string is not a root, so it is
    /// dropped rather than resolved to the process directory.
    pub fn with_workspace_root(mut self, workspace_root: Option<&str>) -> Self {
        self.workspace_root = workspace_root
            .map(str::trim)
            .filter(|root| !root.is_empty())
            .map(str::to_owned);
        self
    }

    /// Tools this session has already agreed to run without asking.
    pub fn with_allowed_tools(mut self, tools: impl IntoIterator<Item = String>) -> Self {
        self.allowed_tools = tools.into_iter().collect();
        self
    }

    /// Whether `tool_name` is already covered by this session's whitelist.
    ///
    /// Matching is exact and case-sensitive on purpose: tool names are
    /// identifiers the broker dispatches on, so a case-insensitive match would
    /// approve a name that then fails to resolve.
    pub fn permits_tool_without_asking(&self, tool_name: &str) -> bool {
        self.allowed_tools.iter().any(|name| name == tool_name)
    }

    pub fn with_mount_token(mut self, mount_token: impl Into<String>) -> Self {
        self.mount_token = Some(mount_token.into());
        self
    }

    pub fn allows(&self, requirements: &ToolRequirements) -> bool {
        self.permissions.allows(requirements)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInvocation {
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub plugin_generation: Option<PluginGeneration>,
    pub operation_id: Option<OperationId>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<InvocationScope>,
}
impl ToolInvocation {
    pub fn try_from_request(request: ToolRequest) -> Result<Self, ToolError> {
        request
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let permission_mode = match request.permission_level {
            PermissionLevel::Default => PermissionMode::Ask,
            PermissionLevel::Assisted => PermissionMode::AcceptEdits,
            PermissionLevel::AutoApprove => PermissionMode::Auto,
            PermissionLevel::Autopilot => {
                return Err(ToolError::InvalidArguments(
                    "autopilot permission level is not supported by the tool broker".into(),
                ))
            }
        };
        Ok(Self {
            invocation_id: request.invocation_id,
            tool_name: request.tool_name,
            arguments: request.arguments,
            run_id: request.run_id,
            plugin_generation: request.generation,
            operation_id: None,
            permission_mode,
            scope: None,
        })
    }

    pub fn to_request(&self) -> Result<ToolRequest, ToolError> {
        if self.scope.is_some() || self.operation_id.is_some() {
            return Err(ToolError::InvalidArguments(
                "invocation scope and operation ID have no ToolRequest equivalent".into(),
            ));
        }
        let permission_level = match self.permission_mode {
            PermissionMode::Ask => PermissionLevel::Default,
            PermissionMode::AcceptEdits => PermissionLevel::Assisted,
            PermissionMode::Auto => PermissionLevel::AutoApprove,
            PermissionMode::Inherit | PermissionMode::Plan => {
                return Err(ToolError::InvalidArguments(
                    "inherit and plan permission modes have no protocol equivalent".into(),
                ))
            }
        };
        let request = ToolRequest {
            invocation_id: self.invocation_id.clone(),
            tool_name: self.tool_name.clone(),
            generation: self.plugin_generation,
            arguments: self.arguments.clone(),
            run_id: self.run_id.clone(),
            permission_level,
        };
        request
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        Ok(request)
    }

    pub fn new(
        invocation_id: ToolInvocationId,
        tool_name: impl Into<String>,
        arguments: Value,
    ) -> Self {
        Self {
            invocation_id,
            tool_name: tool_name.into(),
            arguments,
            run_id: None,
            plugin_generation: None,
            operation_id: None,
            permission_mode: PermissionMode::Inherit,
            scope: None,
        }
    }
    pub fn with_run_id(mut self, run_id: RunId) -> Self {
        self.run_id = Some(run_id);
        self
    }
    pub fn with_plugin_generation(mut self, generation: PluginGeneration) -> Self {
        self.plugin_generation = Some(generation);
        self
    }
    pub fn with_operation_id(mut self, operation_id: OperationId) -> Self {
        self.operation_id = Some(operation_id);
        self
    }

    pub fn with_permission_mode(mut self, permission_mode: PermissionMode) -> Self {
        self.permission_mode = permission_mode;
        self
    }

    pub fn with_scope(mut self, scope: InvocationScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// The directory this call must resolve paths against.
    ///
    /// Falls back to the root the tool was registered with, so a call that
    /// carries no workspace scope (a plugin tool, a test, an old client)
    /// behaves exactly as before. A scoped call never silently borrows the
    /// process directory: that would land a write in the wrong repository
    /// while looking successful.
    ///
    /// The scoped root is canonicalized because the path fences compare with
    /// `starts_with`, and on Windows an un-normalized prefix (`C:\x`) never
    /// matches the canonical form (`\\?\C:\x`) — every path would look like an
    /// escape. When the directory is gone the raw path is returned rather than
    /// the fallback: a workspace that no longer exists must fail closed, not
    /// quietly retarget the host's own directory.
    pub fn workspace_root_or(&self, fallback: &std::path::Path) -> std::path::PathBuf {
        match self
            .scope
            .as_ref()
            .and_then(|scope| scope.workspace_root.as_deref())
        {
            Some(root) => {
                let raw = std::path::PathBuf::from(root);
                raw.canonicalize().unwrap_or(raw)
            }
            None => fallback.to_path_buf(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub output: Value,
    pub operation_id: Option<OperationId>,
}
impl ToolResult {
    /// Recover a legacy success or pending approval without discarding its
    /// output or operation ID. Invocation ID and duration remain caller-owned
    /// envelope metadata, supplied explicitly when projecting back to protocol.
    pub fn try_from_protocol(
        result: opencot_protocol::tools::ToolResult,
    ) -> Result<Self, ToolError> {
        result
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        if !matches!(
            result.status,
            ToolResultStatus::Ok | ToolResultStatus::ApprovalRequired
        ) || (result.status == ToolResultStatus::Ok && result.operation_id.is_some())
            || result.error_message.is_some()
        {
            return Err(ToolError::InvalidArguments(
                "protocol result status or metadata cannot be represented by a legacy success"
                    .into(),
            ));
        }
        let output = result.output.ok_or_else(|| {
            ToolError::InvalidArguments("a legacy result requires an output value".into())
        })?;
        Ok(Self {
            output,
            operation_id: result.operation_id,
        })
    }

    pub fn to_protocol(
        &self,
        invocation_id: ToolInvocationId,
        duration_ms: i64,
    ) -> opencot_protocol::tools::ToolResult {
        opencot_protocol::tools::ToolResult {
            invocation_id,
            status: if self.operation_id.is_some() {
                ToolResultStatus::ApprovalRequired
            } else {
                ToolResultStatus::Ok
            },
            output: Some(self.output.clone()),
            operation_id: self.operation_id.clone(),
            error_message: None,
            duration_ms,
        }
    }

    pub fn json(output: Value) -> Self {
        Self {
            output,
            operation_id: None,
        }
    }
    pub fn approval_required(&self) -> bool {
        self.operation_id.is_some()
    }
    pub fn operation_id(&self) -> Option<&OperationId> {
        self.operation_id.as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalToolRequest {
    pub invocation: ToolInvocation,
    pub definition: ToolDefinitionRef,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinitionRef {
    pub name: String,
    pub plugin_id: Option<opencot_protocol::PluginId>,
    pub generation: Option<PluginGeneration>,
    /// Carried so an executor that loses the outcome knows whether retrying
    /// could execute a write twice. `None` means the connector did not declare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
}
