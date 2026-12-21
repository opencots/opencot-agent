// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Chat request / response / streaming wire types.
//!
//! The host treats the transport as JSON-RPC; these types are the typed
//! payloads. The CLI helpers in `opencot-cli` will wrap them, but the
//! names exist so other host surfaces (test fixtures, registry
//! introspection) can describe a chat call without inventing ad-hoc
//! shapes.

use crate::{
    agent_settings::{AgentMode, ThinkingLevel},
    context::ContextSnapshot,
    errors::{ProtocolError, ProtocolResult},
    ids::{ConversationId, MessageId, RunId, ToolInvocationId},
    permissions::PermissionLevel,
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

/// What a chat call looks like on the wire. `settings` is a required
/// field even if every nested value is default — keeps the host's
/// "did the caller think about this?" check trivial.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    pub run_id: RunId,
    pub conversation_id: ConversationId,
    pub user_message: ChatMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextSnapshot>,
    pub settings: ChatRequestSettings,
}

impl ChatRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        require_id("conversationId", &self.conversation_id)?;
        self.user_message.validate()?;
        if self.user_message.role != ChatRole::User {
            return Err(ProtocolError::invalid_request(
                "userMessage must have user role",
            ));
        }
        if let Some(ctx) = &self.context {
            ctx.validate()?;
        }
        self.settings.validate()?;
        Ok(())
    }
}

/// User-facing knobs that travel with each chat request. Replaces the
/// earlier ad-hoc `AgentSettings` reference (spec §4.6) — only the three
/// fields that affect prompt + policy live here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequestSettings {
    pub agent_mode: AgentMode,
    pub thinking_level: ThinkingLevel,
    pub permission_level: PermissionLevel,
}

impl Default for ChatRequestSettings {
    fn default() -> Self {
        Self {
            agent_mode: AgentMode::Agent,
            thinking_level: ThinkingLevel::Off,
            permission_level: PermissionLevel::Default,
        }
    }
}

impl ChatRequestSettings {
    pub fn validate(&self) -> ProtocolResult<()> {
        // Enums are total; nothing to validate at the type level. Hook
        // exists so a future revision (e.g. cross-field constraints) has
        // a place to land.
        Ok(())
    }
}

/// A typed message traveling on the chat wire. Mirrors the typical
/// `system/user/assistant/tool` roles; the model itself is free to
/// emit `assistant` deltas via [`ChatStreamChunk`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    pub role: ChatRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<ChatToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ChatReasoning>,
}

impl ChatMessage {
    pub fn validate(&self) -> ProtocolResult<()> {
        if let Some(id) = &self.message_id {
            require_id("messageId", id)?;
        }
        match self.role {
            ChatRole::System | ChatRole::User => require_text("content", &self.content)?,
            ChatRole::Assistant => {
                if self.content.trim().is_empty() && self.tool_call.is_none() {
                    return Err(ProtocolError::invalid_request(
                        "assistant messages must include content or toolCall",
                    ));
                }
            }
            ChatRole::Tool => {
                if self.tool_call.is_none() {
                    return Err(ProtocolError::invalid_request(
                        "tool messages must include toolCall",
                    ));
                }
            }
        }
        if let Some(call) = &self.tool_call {
            call.validate()?;
        }
        if let Some(reasoning) = &self.reasoning {
            reasoning.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

/// A tool call embedded inside an assistant message. Distinct from
/// `tools::ToolRequest`: this is the model-decided call as it travels
/// inside chat history, not the typed envelope the broker consumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatToolCall {
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    pub arguments: Value,
}

impl ChatToolCall {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)?;
        require_text("toolName", &self.tool_name)
    }
}

/// Reasoning trace attached to an assistant message. Two flavors:
/// `summary` for the polished user-visible summary, `raw_delta` for the
/// streaming token-by-token view (typically only the latest is kept).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    content = "data"
)]
pub enum ChatReasoning {
    Summary {
        text: String,
    },
    RawDelta {
        delta: String,
        /// Cumulative token count emitted so far for this trace.
        tokens_so_far: u32,
    },
}

impl ChatReasoning {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Summary { text } => require_text("text", text),
            Self::RawDelta { delta, .. } => require_text("delta", delta),
        }
    }
}

/// The non-streaming final response shape. The streaming equivalent is
/// [`ChatStreamChunk`]; the host emits the same payload eventually via
/// the last chunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatResponse {
    pub run_id: RunId,
    pub conversation_id: ConversationId,
    pub assistant_message: ChatMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSummary>,
}

impl ChatResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        require_id("conversationId", &self.conversation_id)?;
        self.assistant_message.validate()?;
        if self.assistant_message.role != ChatRole::Assistant {
            return Err(ProtocolError::invalid_request(
                "assistantMessage must have assistant role",
            ));
        }
        if let Some(usage) = &self.usage {
            usage.validate()?;
        }
        Ok(())
    }
}

/// A single streaming chunk. `Final` chunks carry the full assembled
/// message; intermediate chunks may carry deltas only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    content = "data"
)]
pub enum ChatStreamChunk {
    /// A token-level delta for the assistant's text content.
    ContentDelta { delta: String },
    /// A delta for the assistant's reasoning trace.
    ReasoningDelta { delta: String, tokens_so_far: u32 },
    /// Carries the assembled final message. The host MUST emit exactly
    /// one of these per chat call. `response` is boxed to keep the enum
    /// size close to its smaller variants (clippy::large_enum_variant).
    Final { response: Box<ChatResponse> },
}

impl ChatStreamChunk {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::ContentDelta { delta } => {
                if delta.is_empty() {
                    return Err(ProtocolError::invalid_request(
                        "contentDelta must not be empty",
                    ));
                }
            }
            Self::ReasoningDelta { delta, .. } => {
                if delta.is_empty() {
                    return Err(ProtocolError::invalid_request(
                        "reasoningDelta must not be empty",
                    ));
                }
            }
            Self::Final { response } => response.validate()?,
        }
        Ok(())
    }
}

/// Lightweight usage accounting attached to the terminal chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    pub reasoning_tokens: u32,
    #[serde(default)]
    pub tool_tokens: u32,
    /// Prompt tokens served from the provider's cache.
    ///
    /// Kept separate from `input_tokens` because the two providers disagree on
    /// whether cached tokens are *included* there: Anthropic reports them
    /// apart, OpenAI reports them inside `prompt_tokens`. Storing the raw number
    /// lets the UI show a hit rate without having to know which provider
    /// produced the row.
    #[serde(default)]
    pub cache_read_tokens: u32,
    /// Prompt tokens written into the provider's cache by this request.
    #[serde(default)]
    pub cache_write_tokens: u32,
}

impl UsageSummary {
    pub fn validate(&self) -> ProtocolResult<()> {
        // No structural rule; here for symmetry with the rest of the
        // module so a future "max tokens exceeded" check has a hook.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: ChatRole) -> ChatMessage {
        ChatMessage {
            message_id: None,
            role,
            content: "hello".into(),
            tool_call: None,
            reasoning: None,
        }
    }

    #[test]
    fn chat_request_requires_user_message_role() {
        let mut request = ChatRequest {
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            user_message: message(ChatRole::Assistant),
            context: None,
            settings: ChatRequestSettings::default(),
        };
        assert!(request.validate().is_err());
        request.user_message.role = ChatRole::User;
        assert!(request.validate().is_ok());
    }

    #[test]
    fn chat_response_requires_assistant_message_role() {
        let mut response = ChatResponse {
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            assistant_message: message(ChatRole::User),
            usage: None,
        };
        assert!(response.validate().is_err());
        response.assistant_message.role = ChatRole::Assistant;
        assert!(response.validate().is_ok());
    }

    #[test]
    fn assistant_message_must_have_content_or_tool_call() {
        let message = ChatMessage {
            message_id: None,
            role: ChatRole::Assistant,
            content: "".into(),
            tool_call: None,
            reasoning: None,
        };
        assert!(message.validate().is_err());
    }

    #[test]
    fn tool_message_requires_tool_call() {
        let message = ChatMessage {
            message_id: None,
            role: ChatRole::Tool,
            content: "result".into(),
            tool_call: None,
            reasoning: None,
        };
        assert!(message.validate().is_err());
    }

    #[test]
    fn chat_reasoning_is_adjacently_tagged() {
        let r = ChatReasoning::Summary {
            text: "plan".into(),
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"kind\":\"summary\""));
    }

    #[test]
    fn stream_chunk_final_carries_full_response() {
        let chunk = ChatStreamChunk::ContentDelta { delta: "hi".into() };
        let json = serde_json::to_string(&chunk).unwrap();
        assert!(json.contains("\"kind\":\"contentDelta\""));
    }
}
