// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::ToolInvocationId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "role")]
pub enum AgentMessage {
    User {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<opencot_protocol::Attachment>,
    },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        thinking: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<crate::agent::types::ToolCallRequest>,
    },
    Tool {
        invocation_id: ToolInvocationId,
        content: Value,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        tool_name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    System {
        content: String,
    },
}

impl AgentMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
            attachments: Vec::new(),
        }
    }

    pub fn user_with_attachments(
        content: impl Into<String>,
        attachments: Vec<opencot_protocol::Attachment>,
    ) -> Self {
        Self::User {
            content: content.into(),
            attachments,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant {
            content: content.into(),
            thinking: String::new(),
            tool_calls: Vec::new(),
        }
    }

    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<crate::agent::types::ToolCallRequest>,
    ) -> Self {
        Self::assistant_with_thinking_and_tool_calls(content, String::new(), tool_calls)
    }

    pub fn assistant_with_thinking_and_tool_calls(
        content: impl Into<String>,
        thinking: impl Into<String>,
        tool_calls: Vec<crate::agent::types::ToolCallRequest>,
    ) -> Self {
        Self::Assistant {
            content: content.into(),
            thinking: thinking.into(),
            tool_calls,
        }
    }

    pub fn tool(invocation_id: ToolInvocationId, content: Value) -> Self {
        Self::tool_with_metadata(invocation_id, String::new(), content, false)
    }

    pub fn tool_with_metadata(
        invocation_id: ToolInvocationId,
        tool_name: impl Into<String>,
        content: Value,
        is_error: bool,
    ) -> Self {
        Self::Tool {
            invocation_id,
            content,
            tool_name: tool_name.into(),
            is_error,
        }
    }
}
