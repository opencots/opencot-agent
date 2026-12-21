// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::types::{ToolCallRequest, ToolResult};

pub fn append_tool_result(
    messages: &mut Vec<crate::context::messages::AgentMessage>,
    result: ToolResult,
) {
    messages.push(crate::context::messages::AgentMessage::tool_with_metadata(
        result.invocation_id,
        "",
        result.output,
        result.is_error,
    ));
}

pub fn tool_request(event: &crate::agent::types::LlmEvent) -> Option<&ToolCallRequest> {
    match event {
        crate::agent::types::LlmEvent::ToolCall { request } => Some(request),
        _ => None,
    }
}
