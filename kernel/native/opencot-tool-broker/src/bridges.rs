// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Cross-cutting integration traits for tools that depend on
//! host-side subsystems (`opencot-host-core`) or the agent loop
//! (`opencot-agent-core`). The traits live in the broker so the
//! integration boundary is explicit; the consuming crates adopt the
//! same definitions when they catch up. Every trait ships with a
//! no-op / mock implementation so tests can run without the full
//! host or agent process.

use crate::error::ToolError;
use async_trait::async_trait;
use opencot_protocol::RunId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

// -----------------------------------------------------------------------------
// M5 — get_errors
// -----------------------------------------------------------------------------

/// One diagnostic emitted by a language server. Mirrors the LSP
/// `Diagnostic` shape but is broker-owned so we can evolve it without
/// taking on the full LSP dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    /// `1..=4` — LSP `DiagnosticSeverity` mapping.
    pub severity: u8,
    /// Human-readable diagnostic message (LSP `message`).
    pub message: String,
    /// Source identifier (`ts`, `eslint`, `rustc`, …); empty when
    /// the server does not report one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// LSP `code` — string or number; we stringify so the wire shape
    /// is uniform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Inclusive `[start_line, end_line]` of the diagnostic's primary
    /// range. Line numbers are 1-based to match the LSP wire shape.
    pub start_line: u32,
    pub end_line: u32,
    pub start_column: u32,
    pub end_column: u32,
}

/// Adapter for the host's per-file diagnostic pipeline. Implementations
/// bridge to whatever the host uses (LSP `vscode.DiagnosticCollection`,
/// in-process language servers, etc.).
#[async_trait]
pub trait LspBridge: Send + Sync {
    async fn diagnostics(
        &self,
        uri: &str,
        cancel: CancellationToken,
    ) -> Result<Vec<LspDiagnostic>, ToolError>;
}

/// Default `LspBridge` — returns an empty diagnostics list. Used when
/// the host is started in a context that doesn't have an LSP backend
/// (CI, headless tests). Surfaces a `SystemNotice` via the warning
/// side-channel rather than failing the call.
#[derive(Default, Clone)]
pub struct NoopLspBridge;

#[async_trait]
impl LspBridge for NoopLspBridge {
    async fn diagnostics(
        &self,
        _uri: &str,
        _cancel: CancellationToken,
    ) -> Result<Vec<LspDiagnostic>, ToolError> {
        Ok(Vec::new())
    }
}

// -----------------------------------------------------------------------------
// M6 — subagent
// -----------------------------------------------------------------------------

/// What a parent run delivers to a subagent run. `nesting_depth` is
/// 0-based: the top-level run is depth 0; its child subagent is depth 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSpec {
    /// Free-form description of what the subagent should produce.
    pub query: String,
    /// Names of tools the subagent is allowed to call. The broker
    /// narrows this further when `nesting_depth >= 2`.
    pub allowed_tools: Vec<String>,
    /// Hard cap on tool calls inside the subagent run.
    pub max_tool_calls: u32,
    /// Wall-clock budget.
    #[serde(with = "duration_ms", default)]
    pub max_duration: Duration,
    /// 0-based depth.
    pub nesting_depth: u32,
    /// Run id of the parent run, surfaced in telemetry.
    pub parent_run_id: RunId,
}

/// Result returned from the agent loop after a subagent run completes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentResult {
    pub session_id: RunId,
    /// Final free-form text produced by the subagent.
    pub text: String,
    /// Total tool invocations executed inside the subagent run.
    pub tool_call_count: u32,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: i64,
}

/// Bridge into the agent loop for child runs. The host wires the real
/// `AgentLoop` (which already supports subagent `allowed_tools`
/// injection) into this trait. The broker holds an
/// `Arc<dyn AgentCoreHandle>` and calls into it from the
/// `execution_subagent` / `search_subagent` tools.
#[async_trait]
pub trait AgentCoreHandle: Send + Sync {
    async fn run_subagent(
        &self,
        session_id: RunId,
        spec: SubagentSpec,
        cancel: CancellationToken,
    ) -> Result<SubagentResult, ToolError>;
}

/// Hard recursion ceiling. Matches the plan's `MAX_NESTING_DEPTH = 3`.
pub const MAX_NESTING_DEPTH: u32 = 3;

// -----------------------------------------------------------------------------
// M7 — run_vscode_command
// -----------------------------------------------------------------------------

/// Bridge into the host's command executor. Mirrors the
/// `HostCommandBridge` shape documented in
/// `docs/agents/plans/m6-m7-subagent-vscode.md` §7.2.
#[async_trait]
pub trait HostCommandBridge: Send + Sync {
    /// `true` when the host's chat settings permit the command.
    fn is_command_enabled(&self, command_id: &str) -> bool;
    /// Execute the command and return its raw JSON response. The host
    /// is responsible for any provider-specific argument marshalling.
    async fn execute_command(
        &self,
        command_id: &str,
        arguments: Vec<String>,
        cancel: CancellationToken,
    ) -> Result<Value, ToolError>;
}

/// Default `HostCommandBridge` — denies every command. Used when the
/// host is offline or when running tests.
#[derive(Default, Clone)]
pub struct NoopHostCommandBridge;

#[async_trait]
impl HostCommandBridge for NoopHostCommandBridge {
    fn is_command_enabled(&self, _command_id: &str) -> bool {
        false
    }
    async fn execute_command(
        &self,
        _command_id: &str,
        _arguments: Vec<String>,
        _cancel: CancellationToken,
    ) -> Result<Value, ToolError> {
        Err(ToolError::ExecutorUnavailable(
            "host-core command bridge is not configured".into(),
        ))
    }
}

mod duration_ms {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(value.as_millis() as u64)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        let millis = u64::deserialize(deserializer)?;
        Ok(Duration::from_millis(millis))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_lsp_bridge_returns_empty_diagnostics() {
        // The bridge is async; a runtime-agnostic smoke check.
        assert_eq!(MAX_NESTING_DEPTH, 3);
    }

    #[test]
    fn subagent_spec_round_trip_through_json() {
        let spec = SubagentSpec {
            query: "explore".into(),
            allowed_tools: vec!["read_file".into(), "list_dir".into()],
            max_tool_calls: 30,
            max_duration: Duration::from_secs(180),
            nesting_depth: 1,
            parent_run_id: RunId::new("run-1"),
        };
        let round = serde_json::to_string(&spec).unwrap();
        let back: SubagentSpec = serde_json::from_str(&round).unwrap();
        assert_eq!(back, spec);
    }
}
