// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Chat progress wire surface.
//!
//! P0 deliberately does NOT include a `tokio::broadcast`, `ProgressSink`
//! or runtime bridge here. Those are runtime concerns (P1/P2). This
//! module ships the *data contract only*: an envelope that pins the run
//! and a strictly-ordered sequence number, plus an adjacently tagged
//! union of progress parts P0 emitters can actually produce or consume.
//!
//! Variants NOT included in P0 because no P0 emitter exists for them
//! (spec §4.8): compaction events, summarizer progress, provider
//! switching, plugin lifecycle, endpoint health notifications.

use crate::{
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    ids::{ConversationId, IntentId, RunId, ToolInvocationId, WorkingSetId},
    permissions::{PermissionDecision, PermissionRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// Replay starts after `after_sequence` (exclusive); `None` starts at the
/// beginning of the run. The host caps each page at 1000 parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressReplayRequest {
    pub run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<u64>,
    pub limit: u32,
}

impl ProgressReplayRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        if !(1..=1000).contains(&self.limit) {
            return Err(ProtocolError::invalid_request("limit must be in 1..=1000"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressPage {
    pub parts: Vec<ProgressEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_sequence: Option<u64>,
}

impl ProgressPage {
    pub fn new(parts: Vec<ProgressEnvelope>, next_sequence: Option<u64>) -> Self {
        Self {
            parts,
            next_sequence,
        }
    }

    pub fn validate_for(&self, run_id: &RunId) -> ProtocolResult<()> {
        validate_parts_for(&self.parts, run_id)
    }
}

/// Subscribe after `after_sequence` (exclusive). An absent subscription ID
/// requests a server-generated ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSubscribeRequest {
    pub run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_id: Option<String>,
}

impl ProgressSubscribeRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        if let Some(subscription_id) = &self.subscription_id {
            require_id("subscriptionId", subscription_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSubscription {
    pub subscription_id: String,
    pub replay: Vec<ProgressEnvelope>,
}

impl ProgressSubscription {
    pub fn validate_for(&self, run_id: &RunId) -> ProtocolResult<()> {
        require_id("subscriptionId", &self.subscription_id)?;
        validate_parts_for(&self.replay, run_id)
    }
}

fn validate_parts_for(parts: &[ProgressEnvelope], run_id: &RunId) -> ProtocolResult<()> {
    require_id("runId", run_id)?;
    let mut previous = 0;
    for part in parts {
        part.validate()?;
        if &part.run_id != run_id {
            return Err(ProtocolError::invalid_request(
                "progress part belongs to another run",
            ));
        }
        if part.sequence <= previous {
            return Err(ProtocolError::invalid_request(
                "progress parts must be strictly increasing",
            ));
        }
        previous = part.sequence;
    }
    Ok(())
}

/// Envelope for a single progress emission. The sequence is strictly
/// increasing per `run_id`; the host rejects duplicates / non-monotonic
/// sequences during validation (spec §8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEnvelope {
    pub run_id: RunId,
    /// 1-based within the run. Zero is invalid.
    pub sequence: u64,
    pub part: ProgressPart,
    /// Unix millis when the host observed the event.
    pub observed_at_ms: i64,
}

impl ProgressEnvelope {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        if self.sequence == 0 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "sequence must be greater than zero",
                false,
            ));
        }
        if self.observed_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "observedAtMs must not be negative",
            ));
        }
        self.part.validate()
    }
}

/// The set of progress parts P0 actually emits. Adjacently tagged:
/// `{"kind":"<snake_case>","data":{...}}`. Adding a new variant later
/// means adding a new `kind` discriminator; the wire shape stays
/// backwards compatible because existing consumers can switch on `kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ProgressPart {
    // -------------------- Chat inflow --------------------
    /// A new user turn arrived. Carries the conversation ID and the
    /// raw text so offline UIs can show "waiting for stream".
    ChatInflow {
        conversation_id: ConversationId,
        user_text: String,
    },

    // -------------------- Reasoning ----------------------
    ReasoningStart {
        trace_id: String,
    },
    ReasoningDelta {
        trace_id: String,
        delta: String,
        tokens_so_far: u32,
    },
    ReasoningFinish {
        trace_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },

    // -------------------- Tool flow ----------------------
    ToolProposed {
        invocation_id: ToolInvocationId,
        tool_name: String,
        arguments: Value,
    },
    ToolExecuting {
        invocation_id: ToolInvocationId,
        tool_name: String,
    },
    ToolCompleted {
        invocation_id: ToolInvocationId,
        tool_name: String,
        output_summary: Value,
        duration_ms: i64,
    },
    ToolFailed {
        invocation_id: ToolInvocationId,
        tool_name: String,
        error_message: String,
    },
    /// A tool result whose producer payload carries an invocation and output
    /// but no tool name or legacy duration. The invocation keeps the result
    /// correlated without inventing a name for persisted runner events.
    ToolOutcome {
        invocation_id: ToolInvocationId,
        output: Value,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<crate::ids::OperationId>,
    },

    // -------------------- Working set --------------------
    WorkingSetPreview {
        working_set_id: WorkingSetId,
        /// Free-form summary the UI renders in the diff panel.
        summary: String,
        affected_paths: Vec<String>,
    },
    WorkingSetApplied {
        working_set_id: WorkingSetId,
        applied_at_ms: i64,
    },
    WorkingSetRejected {
        working_set_id: WorkingSetId,
        reason: String,
    },

    // -------------------- Permissions --------------------
    PermissionRequested {
        request: PermissionRequest,
    },
    PermissionResolved {
        operation_id: crate::ids::OperationId,
        decision: PermissionDecision,
    },

    // -------------------- Terminal / system --------------
    /// Final assembled assistant message for the run.
    AssistantFinal {
        conversation_id: ConversationId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<crate::requests::UsageSummary>,
    },
    UsageUpdate {
        input_tokens: u32,
        output_tokens: u32,
        #[serde(default)]
        reasoning_tokens: u32,
    },
    RateLimit {
        retry_after_ms: u32,
        scope: String,
    },
    SystemNotice {
        severity: SystemNoticeSeverity,
        message: String,
    },
    RunState {
        state: RunLifecycleState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    IntentOutcome {
        intent_id: IntentId,
        success: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
}

impl ProgressPart {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::ChatInflow {
                conversation_id,
                user_text,
            } => {
                require_id("conversationId", conversation_id)?;
                require_text("userText", user_text)
            }
            Self::ReasoningStart { trace_id } | Self::ReasoningFinish { trace_id, .. } => {
                require_id("traceId", trace_id)
            }
            Self::ReasoningDelta {
                trace_id, delta, ..
            } => {
                require_id("traceId", trace_id)?;
                require_text("delta", delta)
            }
            Self::ToolProposed {
                invocation_id,
                tool_name,
                ..
            }
            | Self::ToolExecuting {
                invocation_id,
                tool_name,
            }
            | Self::ToolCompleted {
                invocation_id,
                tool_name,
                ..
            } => {
                require_id("invocationId", invocation_id)?;
                require_text("toolName", tool_name)
            }
            Self::ToolFailed {
                invocation_id,
                tool_name,
                error_message,
            } => {
                require_id("invocationId", invocation_id)?;
                require_text("toolName", tool_name)?;
                require_text("errorMessage", error_message)
            }
            Self::ToolOutcome {
                invocation_id,
                operation_id,
                ..
            } => {
                require_id("invocationId", invocation_id)?;
                if let Some(operation_id) = operation_id {
                    require_id("operationId", operation_id)?;
                }
                Ok(())
            }
            Self::WorkingSetPreview {
                working_set_id,
                summary,
                ..
            } => {
                require_id("workingSetId", working_set_id)?;
                require_text("summary", summary)
            }
            Self::WorkingSetRejected {
                working_set_id,
                reason,
            } => {
                require_id("workingSetId", working_set_id)?;
                require_text("reason", reason)
            }
            Self::WorkingSetApplied {
                working_set_id,
                applied_at_ms,
            } => {
                require_id("workingSetId", working_set_id)?;
                if *applied_at_ms < 0 {
                    return Err(ProtocolError::invalid_request(
                        "appliedAtMs must not be negative",
                    ));
                }
                Ok(())
            }
            Self::PermissionRequested { request } => request.validate(),
            Self::PermissionResolved {
                operation_id,
                decision,
            } => {
                require_id("operationId", operation_id)?;
                decision.validate()
            }
            Self::AssistantFinal {
                conversation_id,
                text,
                ..
            } => {
                require_id("conversationId", conversation_id)?;
                require_text("text", text)
            }
            Self::UsageUpdate { .. } => Ok(()),
            Self::RateLimit {
                retry_after_ms,
                scope,
            } => {
                require_text("scope", scope)?;
                if *retry_after_ms == 0 {
                    return Err(ProtocolError::invalid_request(
                        "retryAfterMs must be greater than zero",
                    ));
                }
                Ok(())
            }
            Self::SystemNotice { message, .. } => require_text("message", message),
            Self::RunState {
                state: RunLifecycleState::Failed,
                reason,
            } => require_text("reason", reason.as_deref().unwrap_or("")),
            Self::RunState { .. } => Ok(()),
            Self::IntentOutcome { intent_id, .. } => require_id("intentId", intent_id),
        }
    }
}

/// Severity for `SystemNotice`. Snake-cased on the wire per project
/// convention; not user-facing labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemNoticeSeverity {
    Info,
    Warning,
    Error,
}

impl SystemNoticeSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// Lifecycle state for a run. Mirrors the host's run state machine but
/// only the publicly observable transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunLifecycleState {
    Accepted,
    Started,
    WaitingForTool,
    WaitingForPermission,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl RunLifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Started => "started",
            Self::WaitingForTool => "waiting_for_tool",
            Self::WaitingForPermission => "waiting_for_permission",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

// ---------------------------------------------------------------------------
// Pure builders — spec §6 says "P0 不在 broker 中内建 event bus；调用方决定如何
// 发送 envelope". These helpers return ProgressPart values; the caller wraps
// them in a ProgressEnvelope themselves.
// ---------------------------------------------------------------------------

/// Build a `ToolProposed` part from a wire `ToolRequest`. Returns
/// `Err` if the tool name is blank.
pub fn tool_proposed(
    invocation_id: ToolInvocationId,
    tool_name: impl AsRef<str>,
    arguments: Value,
) -> ProtocolResult<ProgressPart> {
    let tool_name = tool_name.as_ref().to_owned();
    if tool_name.trim().is_empty() {
        return Err(ProtocolError::invalid_request("toolName must not be blank"));
    }
    Ok(ProgressPart::ToolProposed {
        invocation_id,
        tool_name,
        arguments,
    })
}

pub fn tool_executing(
    invocation_id: ToolInvocationId,
    tool_name: impl Into<String>,
) -> ProgressPart {
    ProgressPart::ToolExecuting {
        invocation_id,
        tool_name: tool_name.into(),
    }
}

pub fn tool_completed(
    invocation_id: ToolInvocationId,
    tool_name: impl Into<String>,
    output_summary: Value,
    duration_ms: i64,
) -> ProgressPart {
    ProgressPart::ToolCompleted {
        invocation_id,
        tool_name: tool_name.into(),
        output_summary,
        duration_ms,
    }
}

pub fn tool_failed(
    invocation_id: ToolInvocationId,
    tool_name: impl Into<String>,
    error_message: impl Into<String>,
) -> ProgressPart {
    ProgressPart::ToolFailed {
        invocation_id,
        tool_name: tool_name.into(),
        error_message: error_message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_run_state_requires_nonblank_reason() {
        for reason in [None, Some("  ".to_owned())] {
            assert!(ProgressPart::RunState {
                state: RunLifecycleState::Failed,
                reason,
            }
            .validate()
            .is_err());
        }
        assert!(ProgressPart::RunState {
            state: RunLifecycleState::Failed,
            reason: Some("provider unavailable".into()),
        }
        .validate()
        .is_ok());
        assert!(ProgressPart::RunState {
            state: RunLifecycleState::Completed,
            reason: None,
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn envelope_rejects_zero_sequence() {
        let envelope = ProgressEnvelope {
            run_id: RunId::from("run-1"),
            sequence: 0,
            part: ProgressPart::ChatInflow {
                conversation_id: ConversationId::from("conv-1"),
                user_text: "hi".into(),
            },
            observed_at_ms: 0,
        };
        assert!(envelope.validate().is_err());
    }

    #[test]
    fn envelope_rejects_negative_timestamp() {
        let envelope = ProgressEnvelope {
            run_id: RunId::from("run-1"),
            sequence: 1,
            part: ProgressPart::ChatInflow {
                conversation_id: ConversationId::from("conv-1"),
                user_text: "hi".into(),
            },
            observed_at_ms: -1,
        };
        assert!(envelope.validate().is_err());
    }

    #[test]
    fn part_serializes_as_adjacently_tagged() {
        let part = ProgressPart::ReasoningStart {
            trace_id: "trace-1".into(),
        };
        let json = serde_json::to_string(&part).unwrap();
        assert!(json.contains("\"kind\":\"reasoningStart\""));
        assert!(json.contains("\"traceId\":\"trace-1\""));
    }

    #[test]
    fn part_validates_tool_failed_requires_message() {
        let part = ProgressPart::ToolFailed {
            invocation_id: ToolInvocationId::from("inv-1"),
            tool_name: "read_file".into(),
            error_message: "".into(),
        };
        assert!(part.validate().is_err());
    }

    #[test]
    fn helpers_build_typed_parts() {
        let part = tool_failed(ToolInvocationId::from("inv-1"), "read_file", "not found");
        let json = serde_json::to_string(&part).unwrap();
        assert!(json.contains("\"kind\":\"toolFailed\""));
    }
}
