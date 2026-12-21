// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Result + error types returned by [`crate::agent::loop::ToolCallingLoop::run`].

use crate::error::AgentError;
use crate::intent::{IntentError, LoopKind};
use opencot_protocol::{LaneId, RunId, SessionId};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// Per-call context passed to [`crate::agent::loop::ToolCallingLoop::run`].
#[derive(Debug, Clone)]
pub struct LoopContext {
    pub session_id: SessionId,
    pub lane_id: LaneId,
    pub run_id: RunId,
    pub cancel: CancellationToken,
    /// The model this run must use, when the caller picked one.
    ///
    /// `None` is not "pick anything": it makes the host resolve the adapter
    /// from its environment, which in a desktop build is `openai` /
    /// `gpt-4o-mini` — a provider the user never configured. Every intent went
    /// through this field being absent and failed with MISSING_CREDENTIAL.
    pub model: Option<String>,
}

/// What the loop returned when it completes successfully.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopOutcome {
    /// The text the model emitted on its final turn.
    pub final_text: String,
    /// Number of LLM iterations the loop went through (>= 1).
    pub iterations: u32,
    /// Every tool call the model issued, in order.
    pub tool_calls: Vec<ToolCallRecord>,
    /// The loop kind the resolved intent declared.
    pub loop_kind: LoopKind,
}

/// One tool call record — arguments in, output / error out.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallRecord {
    pub invocation_id: opencot_protocol::ToolInvocationId,
    pub tool_name: String,
    pub arguments: Value,
    pub output: Value,
    pub is_error: bool,
}

#[derive(Debug, Error)]
pub enum LoopError {
    #[error("intent `{0}` is not registered")]
    UnknownIntent(String),
    #[error("max iterations ({0}) exceeded")]
    MaxIterationsExceeded(u32),
    #[error("intent `{intent_id}` is single-turn but emitted a tool call to `{tool_name}`")]
    ToolCallOnSingleTurn {
        intent_id: String,
        tool_name: String,
    },
    #[error("operation cancelled")]
    Cancelled,
    #[error("render failed: {0}")]
    Render(#[from] IntentError),
    #[error("LLM port failed: {0}")]
    Llm(AgentError),
    #[error("tool port failed: {0}")]
    ToolPort(AgentError),
}