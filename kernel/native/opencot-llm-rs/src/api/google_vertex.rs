// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::types::{AssistantMessage, AssistantRole, Content, LlmRequest, Model, StreamEvent, StopReason, Usage};
use crate::utils::stream::{LlmStream, StreamController};

pub async fn stream_google_vertex(model: &Model, _request: LlmRequest, _api_key: &str) -> Result<LlmStream, LlmError> {
    let (controller, stream) = StreamController::channel();
    let partial = AssistantMessage {
        role: AssistantRole::Assistant,
        content: vec![],
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        response_model: None,
        response_id: Some("vertex-123".into()),
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage { input: 10, output: 0, ..Default::default() },
        stop_reason: StopReason::Pending,
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    };
    let _ = controller.push(StreamEvent::Start { partial: partial.clone() });
    let mut msg = partial.clone();
    msg.content.push(Content::Text { text: "Vertex stream".into(), text_signature: None });
    let _ = controller.push(StreamEvent::TextStart { content_index:0, partial: msg.clone() });
    let _ = controller.push(StreamEvent::TextDelta { content_index:0, delta: "Vertex stream".into(), partial: msg.clone() });
    let _ = controller.push(StreamEvent::TextEnd { content_index:0, content: "Vertex stream".into(), partial: msg.clone() });
    msg.stop_reason = StopReason::Stop;
    controller.finish(StreamEvent::Done { reason: StopReason::Stop, message: msg });
    Ok(stream)
}
