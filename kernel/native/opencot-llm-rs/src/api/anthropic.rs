// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::api::thinking;
use crate::types::{Content, LlmRequest, Message, PromptContent, StreamEvent};
use serde_json::{json, Map, Value};

pub fn build_anthropic_request(request: &LlmRequest) -> Value {
    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(request.model.id.clone()));

    let messages = request
        .messages
        .iter()
        .map(message_to_anthropic)
        .collect::<Vec<Value>>();
    body.insert("messages".to_string(), Value::Array(messages));
    body.insert("stream".to_string(), Value::Bool(true));

    if let Some(max_tokens) = request.options.max_tokens {
        body.insert("max_tokens".to_string(), json!(max_tokens));
    }
    if let Some(temperature) = request.options.temperature {
        body.insert("temperature".to_string(), json!(temperature));
    }
    // This builder used to drop the thinking level entirely — it read neither
    // `metadata` nor anything else, so a level chosen in the UI never reached
    // Anthropic. Anthropic takes a token budget rather than an effort word, so
    // the translation cannot be a field rename.
    for (key, value) in thinking::thinking_fragment(&request.model, request.options.thinking_level) {
        body.insert(key, value);
    }

    Value::Object(body)
}

fn message_to_anthropic(message: &Message) -> Value {
    match message {
        Message::System(msg) => json!({
            "role": "system",
            "content": prompt_content_to_string(&msg.content)
        }),
        Message::User(msg) => json!({
            "role": "user",
            "content": prompt_content_to_string(&msg.content)
        }),
        Message::Assistant(msg) => json!({
            "role": "assistant",
            "content": content_vec_to_string(&msg.content)
        }),
        Message::ToolResult(msg) => json!({
            "role": "user",
            "content": content_vec_to_string(&msg.content)
        }),
    }
}

fn prompt_content_to_string(content: &PromptContent) -> String {
    match content {
        PromptContent::Text(t) => t.clone(),
        PromptContent::Blocks(blocks) => content_vec_to_string(blocks),
    }
}

fn content_vec_to_string(contents: &[Content]) -> String {
    contents
        .iter()
        .filter_map(|c| match c {
            Content::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<String>>()
        .join("\n")
}

pub fn parse_anthropic_event(_data: &str) -> Vec<StreamEvent> {
    // Skeleton implementation: return empty stream events
    Vec::new()
}
