// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    agent::{state::RunStatus, types::ToolCallRequest},
    context::{compaction::CompactionMetadata, messages::AgentMessage},
    runtime::response_accumulator::AssistantResponse,
};
use opencot_protocol::{EventId, ResponseId, RunId, ToolInvocationId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCheckpoint {
    pub run_id: RunId,
    pub status: RunStatus,
    pub messages: Vec<AgentMessage>,
    /// The last provider-facing context after deterministic compaction.
    /// `messages` remains the complete transcript and is never replaced by
    /// this projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_messages: Option<Vec<AgentMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionMetadata>,
    pub pending_tool_calls: Vec<ToolCallRequest>,
    pub last_event_id: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<ResponseId>,
    #[serde(default)]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_response: Option<AssistantResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_tool_calls: Vec<ToolInvocationId>,
}
