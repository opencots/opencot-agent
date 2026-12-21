// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::types::{AssistantMessage, AssistantRole, Content, LlmRequest, Model, StreamEvent, StopReason, Usage};
use crate::utils::stream::{LlmStream, StreamController};
use serde_json::json;

pub async fn stream_anthropic(
    model: &Model,
    request: LlmRequest,
    _api_key: &str,
) -> Result<LlmStream, LlmError> {
    let (controller, stream) = StreamController::channel();

    // Build request body similar to Anthropic Messages API
    let messages = request.messages.iter().map(|_m| {
        // Simplified mapping
        json!({
            "role": "user",
            "content": "test"
        })
    }).collect::<Vec<_>>();

    let _body = json!({
        "model": model.id,
        "messages": messages,
        "max_tokens": model.max_tokens,
        "stream": true
    });

    // Note: Real implementation would use reqwest to POST to https://api.anthropic.com/v1/messages
    // with headers x-api-key, anthropic-version, etc., and parse SSE events.
    // For now we emit a stub event to prove the pipeline works.
    let partial = AssistantMessage {
        role: AssistantRole::Assistant,
        content: vec![],
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason: StopReason::Pending,
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    };
    let _ = controller.push(StreamEvent::Start { partial: partial.clone() });
    let mut msg = partial.clone();
    msg.content.push(Content::Text { text: "Anthropic stream stub".into(), text_signature: None });
    let _ = controller.push(StreamEvent::TextStart { content_index: 0, partial: msg.clone() });
    let _ = controller.push(StreamEvent::TextDelta { content_index: 0, delta: "Anthropic stream stub".into(), partial: msg.clone() });
    let _ = controller.push(StreamEvent::TextEnd { content_index: 0, content: "Anthropic stream stub".into(), partial: msg.clone() });
    msg.stop_reason = StopReason::Stop;
    controller.finish(StreamEvent::Done { reason: StopReason::Stop, message: msg });

    Ok(stream)
}
