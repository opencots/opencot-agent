// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use super::Provider;
use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::types::{
    AssistantMessage, AssistantRole, Content, EmbeddingData, EmbeddingInput,
    EmbeddingRequest, EmbeddingResponse, EmbeddingUsage, LlmRequest, Model,
    StopReason, StreamEvent, StreamOptions, Usage,
};
use crate::utils::stream::{LlmStream, StreamController};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

pub struct FauxProvider {
    id: String,
    name: String,
    auth: AuthPolicy,
    models: Vec<Model>,
    responses: Mutex<VecDeque<AssistantMessage>>,
    embeddings: Mutex<VecDeque<EmbeddingResponse>>,
    fallback_dim: usize,
}

impl FauxProvider {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        auth: AuthPolicy,
        models: Vec<Model>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            auth,
            models,
            responses: Mutex::new(VecDeque::new()),
            embeddings: Mutex::new(VecDeque::new()),
            fallback_dim: 0,
        }
    }

    pub fn with_fallback_dimension(mut self, dim: usize) -> Self {
        self.fallback_dim = dim;
        self
    }

    pub fn queue_embedding(&self, response: EmbeddingResponse) {
        self.embeddings
            .lock()
            .expect("faux embedding queue poisoned")
            .push_back(response);
    }

    pub fn queue_response(&self, response: AssistantMessage) {
        self.responses
            .lock()
            .expect("faux response queue poisoned")
            .push_back(response);
    }
}

pub fn faux_message(model: &Model, text: impl Into<String>) -> AssistantMessage {
    AssistantMessage {
        role: AssistantRole::Assistant,
        content: vec![Content::Text {
            text: text.into(),
            text_signature: None,
        }],
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    }
}

impl Provider for FauxProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn models(&self) -> &[Model] {
        &self.models
    }

    fn auth(&self) -> &AuthPolicy {
        &self.auth
    }

    fn stream(
        &self,
        model: &Model,
        _request: LlmRequest,
        _options: StreamOptions,
    ) -> Result<LlmStream, LlmError> {
        let response = self
            .responses
            .lock()
            .expect("faux response queue poisoned")
            .pop_front();
        let response = response.unwrap_or_else(|| {
            let mut message = faux_message(model, "");
            message.stop_reason = StopReason::Error;
            message.error_message = Some("No more faux responses queued".to_string());
            message
        });

        let (controller, stream) = StreamController::channel();
        let mut partial = response.clone();
        partial.content.clear();
        partial.stop_reason = StopReason::Pending;
        controller.push(StreamEvent::Start {
            partial: partial.clone(),
        })?;

        for block in &response.content {
            let index = partial.content.len();
            match block {
                Content::Text { text, .. } => {
                    partial.content.push(Content::Text {
                        text: String::new(),
                        text_signature: None,
                    });
                    controller.push(StreamEvent::TextStart {
                        content_index: index,
                        partial: partial.clone(),
                    })?;
                    if let Content::Text { text: current, .. } = &mut partial.content[index] {
                        current.push_str(text);
                    }
                    controller.push(StreamEvent::TextDelta {
                        content_index: index,
                        delta: text.clone(),
                        partial: partial.clone(),
                    })?;
                    controller.push(StreamEvent::TextEnd {
                        content_index: index,
                        content: text.clone(),
                        partial: partial.clone(),
                    })?;
                }
                Content::Thinking {
                    thinking,
                    thinking_signature,
                    redacted,
                } => {
                    partial.content.push(Content::Thinking {
                        thinking: String::new(),
                        thinking_signature: thinking_signature.clone(),
                        redacted: *redacted,
                    });
                    controller.push(StreamEvent::ThinkingStart {
                        content_index: index,
                        partial: partial.clone(),
                    })?;
                    if let Content::Thinking {
                        thinking: current, ..
                    } = &mut partial.content[index]
                    {
                        current.push_str(thinking);
                    }
                    controller.push(StreamEvent::ThinkingDelta {
                        content_index: index,
                        delta: thinking.clone(),
                        partial: partial.clone(),
                    })?;
                    controller.push(StreamEvent::ThinkingEnd {
                        content_index: index,
                        content: thinking.clone(),
                        partial: partial.clone(),
                    })?;
                }
                Content::ToolCall {
                    id,
                    name,
                    arguments,
                    thought_signature,
                    namespace,
                } => {
                    partial.content.push(Content::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: BTreeMap::new(),
                        thought_signature: thought_signature.clone(),
                        namespace: namespace.clone(),
                    });
                    controller.push(StreamEvent::ToolCallStart {
                        content_index: index,
                        partial: partial.clone(),
                    })?;
                    controller.push(StreamEvent::ToolCallDelta {
                        content_index: index,
                        delta: serde_json::to_string(arguments)
                            .map_err(|error| LlmError::Serialization(error.to_string()))?,
                        partial: partial.clone(),
                    })?;
                    partial.content[index] = Content::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                        thought_signature: thought_signature.clone(),
                        namespace: namespace.clone(),
                    };
                    controller.push(StreamEvent::ToolCallEnd {
                        content_index: index,
                        tool_call: block.clone(),
                        partial: partial.clone(),
                    })?;
                }
                Content::Image { .. } => {
                    partial.content.push(block.clone());
                }
            }
        }

        if matches!(
            response.stop_reason,
            StopReason::Error | StopReason::Aborted
        ) {
            controller.finish(StreamEvent::Error {
                reason: response.stop_reason.clone(),
                error: response,
            });
        } else {
            controller.finish(StreamEvent::Done {
                reason: response.stop_reason.clone(),
                message: response,
            });
        }
        Ok(stream)
    }

    fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, LlmError> {
        // Try the queue first so test callers can pre-bake a response
        // and assert exact cosine behaviour.
        if let Some(queued) = self
            .embeddings
            .lock()
            .expect("faux embedding queue poisoned")
            .pop_front()
        {
            return Ok(queued);
        }
        // Fall back to a deterministic hash-derived vector per input
        // text. The caller should configure fallback_dim to match
        // the embedding model it declared; we default to 8.
        let dim = if self.fallback_dim == 0 { 8 } else { self.fallback_dim };
        let texts: Vec<String> = match &request.input {
            EmbeddingInput::Single(t) => vec![t.clone()],
            EmbeddingInput::Batch(items) => items.clone(),
        };
        let data: Vec<EmbeddingData> = texts
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let mut vec = vec![0.0_f32; dim];
                let h = faux_hash(&text);
                vec[h % dim] = 1.0;
                EmbeddingData {
                    index,
                    object: "embedding".to_string(),
                    embedding: vec,
                }
            })
            .collect();
        Ok(EmbeddingResponse {
            model: request.model.id.clone(),
            data,
            usage: EmbeddingUsage {
                prompt_tokens: 0,
                total_tokens: 0,
            },
        })
    }
}
fn faux_hash(text: &str) -> usize {
    let mut h: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        h ^= *byte as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h as usize
}
