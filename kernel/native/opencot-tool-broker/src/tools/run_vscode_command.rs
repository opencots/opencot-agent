// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `run_vscode_command` — proxy a command through the host's
//! command registry. Mirrors the plan's §7 design: a local allow /
//! deny list (`CommandRegistry`) gates every command before the
//! `HostCommandBridge` sees it.

use crate::{
    bridges::{HostCommandBridge, NoopHostCommandBridge},
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const RUN_VSCODE_COMMAND_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "commandId": {"type": "string", "minLength": 1},
        "arguments": {
            "type": "array",
            "items": {"type": "string"}
        }
    },
    "required": ["commandId"],
    "additionalProperties": false
}"#;

/// Default dangerous-command deny set. Wired into [`CommandRegistry`]
/// so the broker never executes a command the host has flagged as
/// unsafe.
pub const DEFAULT_DENY_LIST: &[&str] = &[
    "workbench.action.terminal.killAll",
    "workbench.action.uninstall",
    "extension.uninstall",
    "workbench.action.quit",
    "workbench.action.reloadWindow",
];

pub struct CommandRegistry {
    allow: HashSet<String>,
    deny: HashSet<String>,
}

impl CommandRegistry {
    pub fn new(allow: impl IntoIterator<Item = String>) -> Self {
        Self {
            allow: allow.into_iter().collect(),
            deny: DEFAULT_DENY_LIST
                .iter()
                .map(|value| value.to_string())
                .collect(),
        }
    }

    pub fn with_deny_list(
        allow: impl IntoIterator<Item = String>,
        deny: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            allow: allow.into_iter().collect(),
            deny: deny.into_iter().collect(),
        }
    }

    pub fn allow(&mut self, command_id: impl Into<String>) {
        self.allow.insert(command_id.into());
    }

    pub fn deny(&mut self, command_id: impl Into<String>) {
        self.deny.insert(command_id.into());
    }

    pub fn is_allowed(&self, command_id: &str) -> bool {
        !self.deny.contains(command_id) && self.allow.contains(command_id)
    }

    pub fn allowed(&self) -> impl Iterator<Item = &str> {
        self.allow.iter().map(|value| value.as_str())
    }

    pub fn denied(&self) -> impl Iterator<Item = &str> {
        self.deny.iter().map(|value| value.as_str())
    }
}

impl Default for CommandRegistry {
    fn default() -> Self {
        // Default whitelist = the chat-relevant subset of VS Code's
        // built-in commands. The host rehydrates this from user
        // settings at startup; this is the safe fallback.
        Self::new(
            [
                "workbench.action.files.save",
                "workbench.action.files.saveAll",
                "workbench.action.files.openFolder",
                "workbench.action.terminal.new",
                "workbench.action.terminal.sendSequence",
                "workbench.action.gotoLine",
                "workbench.action.gotoSymbol",
                "workbench.action.showCommands",
                "workbench.view.explorer",
                "workbench.view.search",
                "workbench.view.scm",
                "workbench.action.problems.toggle",
                "editor.action.formatDocument",
                "editor.action.formatSelection",
                "editor.action.organizeImports",
                "editor.action.sourceAction.sourceOrganizeImports",
            ]
            .into_iter()
            .map(String::from),
        )
    }
}

pub struct RunVscodeCommandTool {
    bridge: Arc<dyn HostCommandBridge>,
    registry: CommandRegistry,
}

impl RunVscodeCommandTool {
    pub fn new(bridge: Arc<dyn HostCommandBridge>, registry: CommandRegistry) -> Self {
        Self { bridge, registry }
    }
}

impl Default for RunVscodeCommandTool {
    fn default() -> Self {
        Self::new(Arc::new(NoopHostCommandBridge), CommandRegistry::default())
    }
}

#[async_trait]
impl ToolExecutor for RunVscodeCommandTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let command_id = request
            .arguments
            .get("commandId")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("run_vscode_command requires commandId".into())
            })?
            .to_owned();
        let arguments = request
            .arguments
            .get("arguments")
            .and_then(|value| value.as_array())
            .map(|array| {
                array
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        if !self.registry.is_allowed(&command_id) {
            return Err(ToolError::InvalidArguments(format!(
                "run_vscode_command: `{command_id}` is not in the allow list"
            )));
        }
        if !self.bridge.is_command_enabled(&command_id) {
            return Err(ToolError::PermissionDenied {
                tool_name: self.tool_name(),
                required: vec![],
            });
        }

        let response = tokio::select! {
            outcome = self.bridge.execute_command(&command_id, arguments, cancel.child_token()) => outcome?,
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(request.invocation_id)),
        };

        Ok(ToolResult::json(json!({
            "commandId": command_id,
            "result": response,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

impl RunVscodeCommandTool {
    fn tool_name(&self) -> String {
        "run_vscode_command".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridges::HostCommandBridge;
    use async_trait::async_trait;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    struct StubBridge {
        enabled: HashSet<String>,
    }

    #[async_trait]
    impl HostCommandBridge for StubBridge {
        fn is_command_enabled(&self, command_id: &str) -> bool {
            self.enabled.contains(command_id)
        }
        async fn execute_command(
            &self,
            command_id: &str,
            arguments: Vec<String>,
            _cancel: CancellationToken,
        ) -> Result<serde_json::Value, ToolError> {
            Ok(json!({"echo": command_id, "args": arguments}))
        }
    }

    fn tool(enabled: &[&str], allow: &[&str]) -> RunVscodeCommandTool {
        let bridge = Arc::new(StubBridge {
            enabled: enabled.iter().map(|value| value.to_string()).collect(),
        });
        let registry = CommandRegistry::new(allow.iter().map(|value| value.to_string()));
        RunVscodeCommandTool::new(bridge, registry)
    }

    #[tokio::test]
    async fn executes_an_allowed_command() {
        let tool = tool(
            &["workbench.action.files.save"],
            &["workbench.action.files.save"],
        );
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_vscode_command",
                    json!({"commandId": "workbench.action.files.save", "arguments": ["active"]}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            result.output["result"]["echo"],
            json!("workbench.action.files.save")
        );
        assert_eq!(result.output["result"]["args"], json!(["active"]));
    }

    #[tokio::test]
    async fn rejects_command_not_in_allow_list() {
        let tool = tool(&["other.command"], &["other.command"]);
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_vscode_command",
                    json!({"commandId": "unauthorised.command"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("not in the allow list"));
    }

    #[tokio::test]
    async fn rejects_command_denied_by_user() {
        let tool = tool(&[], &["workbench.action.files.save"]);
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_vscode_command",
                    json!({"commandId": "workbench.action.files.save"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PermissionDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_default_dangerous_commands_even_when_allow_lists_them() {
        let tool = tool(&["workbench.action.quit"], &["workbench.action.quit"]);
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_vscode_command",
                    json!({"commandId": "workbench.action.quit"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("not in the allow list"));
    }

    #[tokio::test]
    async fn missing_command_id_is_rejected() {
        let tool = tool(&[], &[]);
        let err = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "run_vscode_command", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[test]
    fn command_registry_default_includes_safe_commands() {
        let registry = CommandRegistry::default();
        assert!(registry.is_allowed("workbench.action.files.save"));
        assert!(!registry.is_allowed("workbench.action.quit"));
    }
}
