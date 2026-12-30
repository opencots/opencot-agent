// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::types::{LlmEvent, LlmUsage, ToolCallRequest};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantResponse {
    pub content: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCallRequest>,
    /// What the provider said this round cost. Zero when it said nothing —
    /// some OpenAI-compatible endpoints omit usage on streamed responses, and
    /// inventing a number there would be worse than showing nothing.
    pub usage: LlmUsage,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResponseAccumulator {
    content: String,
    thinking: String,
    tool_calls: Vec<ToolCallRequest>,
    usage: LlmUsage,
}

impl ResponseAccumulator {
    pub fn apply(&mut self, event: LlmEvent) {
        match event {
            LlmEvent::TextDelta { text } => self.content.push_str(&text),
            LlmEvent::ThinkingDelta { text } => self.thinking.push_str(&text),
            LlmEvent::ToolCall { request } => self.tool_calls.push(request),
            // Last one wins: a round reports usage once, at the end, and a
            // retried round overwrites the abandoned attempt rather than
            // adding to it.
            LlmEvent::Usage { usage, .. } => self.usage = usage,
            LlmEvent::Completed => {}
        }
    }

    pub fn finish(self) -> AssistantResponse {
        AssistantResponse {
            content: self.content,
            thinking: self.thinking,
            tool_calls: self.tool_calls,
            usage: self.usage,
        }
    }

    pub fn snapshot(&self) -> AssistantResponse {
        AssistantResponse {
            content: self.content.clone(),
            thinking: self.thinking.clone(),
            tool_calls: self.tool_calls.clone(),
            usage: self.usage,
        }
    }
}
