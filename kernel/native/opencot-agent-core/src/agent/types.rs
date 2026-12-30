// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{agent::state::RunStatus, context::messages::AgentMessage};
use opencot_protocol::{
    AgentMode, EventType, LaneId, OperationId, PermissionMode, RunId, SessionId,
    ThinkingLevel, ToolInvocationId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmRequest {
    pub session_id: SessionId,
    pub lane_id: LaneId,
    pub run_id: RunId,
    pub messages: Vec<AgentMessage>,
    pub tools: Vec<ToolDefinition>,
    pub model: Option<String>,
    #[serde(default)]
    pub settings: AgentRunSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunSettings {
    #[serde(default)]
    pub mode: AgentMode,
    #[serde(default)]
    pub thinking_level: ThinkingLevel,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    /// Cap on tokens generated for one response.
    ///
    /// Distinct from the model's context window: the window bounds the whole
    /// conversation, this bounds one answer. Leaving it `None` means "the
    /// model's own default", which is the right answer for a user who has not
    /// expressed a preference — sending an invented number would silently cap
    /// a model whose real allowance is larger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Token budget for the whole conversation, when the user set one.
    ///
    /// The compaction policy reads this; None means "no preference" and falls
    /// back to the runner's configured ceiling. Distinct from
    /// max_output_tokens, which bounds one answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_budget: Option<u64>,
    /// 用到预算的多少比例时自动折叠（0..=1）。`None` 走默认 0.9。
    ///
    /// 触发点与上限是两件事：上限说“这一轮最多发多少”，阈值说“到多少就该折”。
    /// 合成一个数会让“我希望 90% 就折”变成“我只允许用 90%”，两者语义不同。
    pub auto_compact_at: Option<f64>,
    /// Whether the selected model can receive tool definitions.
    ///
    /// None means "not stated" and keeps the pre-existing behaviour (send
    /// tools). Some(false) is a fact from the provider registry or the
    /// desktop's capability list, and the runner then sends no tools at all —
    /// offering tools to a model that cannot call them wastes prompt budget and
    /// invites a provider-side 400.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// Measured slices of the system prompt this run was composed with.
    ///
    /// The prompt itself is already one joined string by the time it reaches
    /// here — the boundaries are gone. Recording them where they are still
    /// known is what lets the UI say "消息 89.7% / 技能 1.3%" instead of only
    /// "128K used": a breakdown cannot be recovered from a merged string.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_segments: Vec<ContextSegment>,
}

/// One named slice of a request, measured in bytes.
///
/// Bytes rather than tokens on purpose: tokenizers differ per provider, and a
/// byte count is exact for every one of them. The renderer scales these onto
/// the provider's own `input` token count, so the total stays true and only the
/// split between slices is an estimate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSegment {
    /// `base` | `mode` | `instructions` | `skills` | `memory` | `tools` |
    /// `messages`.
    pub kind: String,
    pub bytes: u64,
}

impl Default for AgentRunSettings {
    fn default() -> Self {
        Self {
            mode: AgentMode::Agent,
            thinking_level: ThinkingLevel::Off,
            permission_mode: PermissionMode::Inherit,
            max_output_tokens: None,
            context_budget: None,
            auto_compact_at: None,
            supports_tools: None,
            system_prompt: None,
            context_segments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum LlmEvent {
    TextDelta { text: String },
    ThinkingDelta { text: String },
    ToolCall { request: ToolCallRequest },
    /// Token accounting for the round that just finished.
    ///
    /// Carried as its own event rather than as a field on `Completed` so that
    /// every producer and consumer of the stream keeps compiling, and so the
    /// numbers can be emitted the moment the provider reports them instead of
    /// being reconstructed later from a merged message.
    Usage {
        usage: LlmUsage,
        // Only the host's fixed-origin account adapter may attach this.
        // Never accept receipts from deserialized events or model metadata.
        #[serde(skip)]
        account_debit: Option<Value>,
    },
    Completed,
}

/// What one provider round cost, as the provider reported it.
///
/// Copied out of the provider's own usage object rather than counted here: the
/// only authoritative input count is the one the model actually billed, and a
/// locally estimated count would disagree with it on every long context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolScope {
    pub session_id: Option<SessionId>,
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRequest {
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    pub arguments: Value,
    #[serde(default)]
    pub permission_mode: PermissionMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub invocation_id: ToolInvocationId,
    pub output: Value,
    pub is_error: bool,
}

impl ToolResult {
    pub fn error(invocation_id: ToolInvocationId, error: impl Into<String>) -> Self {
        Self {
            invocation_id,
            output: serde_json::json!({
                "error": error.into(),
            }),
            is_error: true,
        }
    }

    pub fn pending_operation(&self) -> Option<(String, String)> {
        let status = self.output.get("status")?.as_str()?.to_owned();
        if !matches!(status.as_str(), "approval_required" | "question_required") {
            return None;
        }
        let operation_id = self.output.get("operationId")?.as_str()?.to_owned();
        Some((status, operation_id))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSnapshot {
    pub run_id: RunId,
    pub status: RunStatus,
    pub checkpoint: Option<crate::runtime::checkpoint::RunCheckpoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAgentEvent {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub lane_id: LaneId,
    pub operation_id: Option<OperationId>,
    pub event_type: EventType,
    pub payload: Value,
    pub occurred_at_ms: i64,
}
