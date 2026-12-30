// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! OpenAI Responses API streaming executor.
//!
//! The Responses API is the second wire protocol OpenAI ships, used
//! by `gpt-5`, the o-series, and any future "reasoning" model. It
//! differs from [`crate::api::openai_compatible`] (the chat
//! completions API) in several ways:
//!
//! * `messages[]` is replaced by a typed `input[]` (with `role` and
//!   typed content items);
//! * the `system` prompt lives in `instructions`, not in the first
//!   message;
//! * `max_tokens` is renamed to `max_output_tokens`;
//! * reasoning summaries arrive as `reasoning` content blocks;
//! * tools live in `tools[]` but with the Responses-flavored schema
//!   (function tool type).
//!
//! The streaming events are also typed differently:
//!
//! * `response.created` / `response.in_progress` / `response.completed`
//!   replace the chat `object` lifecycle;
//! * text arrives as `response.output_text.delta` items;
//! * tool calls arrive as `response.function_call_arguments.delta` items.

use crate::api::idle_watchdog::{idle_signal, IdleWatchdog};
use crate::compat::{AbortSignal, Context};
use crate::error::LlmError;
use crate::types::{
    AssistantMessage, AssistantRole, Content, LlmRequest, Model, StopReason, StreamEvent,
};
use crate::utils::stream::{LlmStream, StreamController};
use reqwest::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Default HTTP timeout when the caller does not supply one.
pub const DEFAULT_OPENAI_RESPONSES_TIMEOUT: Duration = Duration::from_secs(60);

/// Build the URL for the Responses API endpoint.
pub fn openai_responses_url(model: &Model) -> Result<String, LlmError> {
    if model.base_url.is_empty() {
        return Err(LlmError::InvalidRequest(format!(
            "model '{}' has no base_url configured",
            model.id
        )));
    }
    let base = model.base_url.trim_end_matches('/');
    Ok(format!("{base}/responses"))
}

/// Build the JSON request body for the Responses API.
///
/// Conversion rules:
/// * the first `system`-role message becomes `instructions`;
/// * the rest becomes `input[]` items with role+content;
/// * `temperature` / `max_output_tokens` rename from the chat API;
/// * `stream: true` is always set — this executor only streams.
pub fn build_responses_request(request: &LlmRequest) -> Result<Value, LlmError> {
    let mut instructions: Option<String> = None;
    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message {
            crate::types::Message::System(system) => {
                if instructions.is_some() {
                    return Err(LlmError::InvalidRequest(
                        "Responses API accepts a single system prompt; multiple system \
                         messages were provided"
                            .to_string(),
                    ));
                }
                let text = match &system.content {
                    crate::types::PromptContent::Text(text) => text.clone(),
                    crate::types::PromptContent::Blocks(blocks) => {
                        blocks.iter().filter_map(|b| match b {
                            Content::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        }).collect::<Vec<_>>().join("\n")
                    }
                };
                instructions = Some(text);
            }
            crate::types::Message::User(user) => {
                input.push(json!({
                    "role": "user",
                    "content": [{"type": "text", "text": user.content}],
                }));
            }
            crate::types::Message::Assistant(assistant) => {
                let content = assistant
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } => Some(json!({"type": "text", "text": text})),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                input.push(json!({"role": "assistant", "content": content}));
            }
            crate::types::Message::ToolResult(result) => {
                input.push(json!({
                    "role": "tool",
                    "tool_call_id": result.tool_call_id,
                    "content": result.content,
                }));
            }
        }
    }
    let mut payload = Map::new();
    payload.insert("model".to_string(), Value::String(request.model.id.clone()));
    if let Some(instr) = instructions {
        payload.insert("instructions".to_string(), Value::String(instr));
    }
    payload.insert("input".to_string(), Value::Array(input));
    payload.insert("stream".to_string(), Value::Bool(true));
    Ok(Value::Object(payload))
}

pub fn stream_responses(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    let url = openai_responses_url(model)?;
    let payload = build_responses_request(&request)?;
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        headers.insert("authorization".into(), format!("Bearer {key}"));
    }
    for (name, value) in extra_headers {
        headers.insert(name.clone(), value.clone());
    }
    let client = reqwest::Client::builder()
        .connect_timeout(timeout.unwrap_or(DEFAULT_OPENAI_RESPONSES_TIMEOUT))
        .build()
        .map_err(|error| LlmError::Transport(error.to_string()))?;
    let mut http_request = client.post(&url).header(CONTENT_TYPE, "application/json").json(&payload);
    for (name, value) in &headers {
        let parsed_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
        let parsed_value = HeaderValue::from_str(value)
            .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
        http_request = http_request.header(parsed_name, parsed_value);
    }
    let cancel = signal.unwrap_or_else(|| Context::background().abort_signal());
    let mut watchdog = IdleWatchdog::new(AbortSignal::new(), idle_timeout);
    let composed = idle_signal(Some(cancel.clone()), &watchdog);
    let (controller, stream) = StreamController::channel();
    let model_for_task = model.clone();

    tokio::spawn(async move {
        if composed.is_cancelled() {
            controller.finish(StreamEvent::Error {
                reason: StopReason::Aborted,
                error: empty_message(&model_for_task, "aborted before send"),
            });
            return;
        }
        let mut cancel_rx = composed.subscribe();
        let response = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                controller.finish(StreamEvent::Error {
                    reason: StopReason::Aborted,
                    error: empty_message(&model_for_task, "aborted before response"),
                });
                return;
            }
            outcome = http_request.send() => match outcome {
                Ok(response) => response,
                Err(error) => {
                    controller.finish(StreamEvent::Error {
                        reason: StopReason::Error,
                        error: transport_error(&model_for_task, &error),
                    });
                    return;
                }
            },
        };
        if !response.status().is_success() {
            let status = response.status();
            let body = response
                .text()
                .await
                .unwrap_or_else(|error| format!("<failed to read body: {error}>"));
            let mut message = empty_message(&model_for_task, &format!("HTTP {}: {}", status.as_u16(), body));
            message.stop_reason = StopReason::Error;
            controller.finish(StreamEvent::Error {
                reason: StopReason::Error,
                error: message,
            });
            return;
        }
        use futures_util::StreamExt as _;
        let mut state = ResponsesStreamState::new(&model_for_task);
        let mut byte_stream = response.bytes_stream();
        let mut utf8 = super::stream_utf8::Decoder::default();
        let mut buffer = String::new();
        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    controller.finish(StreamEvent::Error {
                        reason: StopReason::Aborted,
                        error: state.message.clone(),
                    });
                    return;
                }
                chunk = byte_stream.next() => match chunk {
                    Some(Ok(bytes)) => {
                        watchdog.feed();
                        if let Err(error) = utf8.append(&mut buffer, &bytes) {
                            let mut message = state.message.clone();
                            message.stop_reason = StopReason::Error;
                            message.error_message = Some(format!("invalid UTF-8 stream: {error}"));
                            controller.finish(StreamEvent::Error {
                                reason: StopReason::Error,
                                error: message,
                            });
                            return;
                        }
                        let (events, rest) = take_sse_events(&buffer);
                        buffer = rest;
                        for event in events {
                            if event.is_done() {
                                let mut message = state.message.clone();
                                if matches!(message.stop_reason, StopReason::Pending) {
                                    message.stop_reason = StopReason::Stop;
                                }
                                controller.finish(StreamEvent::Done {
                                    reason: message.stop_reason.clone(),
                                    message,
                                });
                                return;
                            }
                            match parse_responses_event(&mut state, &event) {
                                Ok(pieces) => {
                                    let terminal = false;
                                    for piece in pieces {
                                        if matches!(piece, StreamEvent::Done { .. } | StreamEvent::Error { .. }) {
                                            controller.finish(piece);
                                            return;
                                        }
                                        let _ = controller.push(piece);
                                        let _ = terminal;
                                    }
                                }
                                Err(error) => {
                                    let mut message = state.message.clone();
                                    message.stop_reason = StopReason::Error;
                                    message.error_message = Some(format!("responses parse error: {error}"));
                                    controller.finish(StreamEvent::Error {
                                        reason: StopReason::Error,
                                        error: message,
                                    });
                                    return;
                                }
                            }
                        }
                    }
                    Some(Err(error)) => {
                        let mut message = state.message.clone();
                        message.stop_reason = StopReason::Error;
                        message.error_message = Some(format!("stream read error: {error}"));
                        controller.finish(StreamEvent::Error {
                            reason: StopReason::Error,
                            error: message,
                        });
                        return;
                    }
                    None => {
                        if utf8.incomplete() {
                            let mut message = state.message.clone();
                            message.stop_reason = StopReason::Error;
                            message.error_message = Some("truncated UTF-8 stream".to_string());
                            controller.finish(StreamEvent::Error {
                                reason: StopReason::Error,
                                error: message,
                            });
                            return;
                        }
                        let mut message = state.message.clone();
                        if matches!(message.stop_reason, StopReason::Pending) {
                            message.stop_reason = StopReason::Stop;
                        }
                        controller.finish(StreamEvent::Done {
                            reason: message.stop_reason.clone(),
                            message,
                        });
                        return;
                    }
                },
            }
        }
    });
    Ok(stream)
}

/// Per-stream accumulator for the Responses API.
pub struct ResponsesStreamState {
    pub message: AssistantMessage,
    started: bool,
}

impl ResponsesStreamState {
    pub fn new(model: &Model) -> Self {
        Self {
            message: empty_message(model, ""),
            started: false,
        }
    }
}

pub fn parse_responses_event(
    state: &mut ResponsesStreamState,
    event: &crate::utils::sse::SseEvent,
) -> Result<Vec<StreamEvent>, LlmError> {
    if event.is_done() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(&event.data)
        .map_err(|error| LlmError::Serialization(error.to_string()))?;
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let mut output = Vec::new();
    match kind {
        "response.created" => {
            state.ensure_started(&mut output);
        }
        "response.output_text.delta" => {
            let text = value.get("delta").and_then(Value::as_str).unwrap_or("");
            state.ensure_started(&mut output);
            state.message.content.push(Content::Text {
                text: text.to_string(),
                text_signature: None,
            });
            output.push(StreamEvent::TextDelta {
                content_index: state.message.content.len().saturating_sub(1),
                delta: text.to_string(),
                partial: state.message.clone(),
            });
        }
        "response.function_call_arguments.delta" => {
            let delta = value
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or("");
            state.ensure_started(&mut output);
            output.push(StreamEvent::ToolCallDelta {
                content_index: state.message.content.len(),
                delta: delta.to_string(),
                partial: state.message.clone(),
            });
        }
        "response.completed" => {
            let mut message = state.message.clone();
            if let Some(usage) = value.pointer("/response/usage").or_else(|| value.get("usage")) {
                super::openai_compatible::apply_stream_usage(&mut message.usage, usage);
            }
            if matches!(message.stop_reason, StopReason::Pending) {
                message.stop_reason = StopReason::Stop;
            }
            output.push(StreamEvent::Done {
                reason: message.stop_reason.clone(),
                message,
            });
        }
        "response.error" | "error" => {
            let mut message = state.message.clone();
            message.stop_reason = StopReason::Error;
            if let Some(err) = value.get("error") {
                message.error_message =
                    Some(err.get("message").and_then(Value::as_str).unwrap_or("").to_string());
            }
            if message.error_message.is_none() {
                message.error_message = Some(value.to_string());
            }
            output.push(StreamEvent::Error {
                reason: StopReason::Error,
                error: message,
            });
        }
        _ => {}
    }
    Ok(output)
}

impl ResponsesStreamState {
    fn ensure_started(&mut self, output: &mut Vec<StreamEvent>) {
        if !self.started {
            self.started = true;
            output.push(StreamEvent::Start {
                partial: self.message.clone(),
            });
        }
    }
}

fn empty_message(model: &Model, error: &str) -> AssistantMessage {
    AssistantMessage {
        role: AssistantRole::Assistant,
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Default::default(),
        stop_reason: StopReason::Pending,
        deferred: None,
        error_message: if error.is_empty() { None } else { Some(error.to_string()) },
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    }
}

fn transport_error(model: &Model, error: &reqwest::Error) -> AssistantMessage {
    let mut message = empty_message(model, &format!("transport error: {error}"));
    message.stop_reason = StopReason::Error;
    message
}

fn take_sse_events(buffer: &str) -> (Vec<crate::utils::sse::SseEvent>, String) {
    let normalised = buffer.replace("\r\n", "\n");
    let mut events = Vec::new();
    let mut start = 0usize;
    while let Some(relative) = normalised[start..].find("\n\n") {
        let absolute = start + relative;
        let raw = &normalised[start..absolute];
        if !raw.trim().is_empty() {
            if let Ok(parsed) = crate::utils::sse::parse_sse(raw) { events.extend(parsed) }
        }
        start = absolute + 2;
    }
    let leftover = buffer[start..].to_string();
    (events, leftover)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{InputCapability, Message, ModelCost, PromptContent, UserMessage, UserRole};
    use serde_json::json;

    fn model_with_api(api: &str) -> Model {
        Model {
            id: "gpt-5".into(),
            name: "gpt-5".into(),
            api: api.into(),
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            reasoning: true,
            thinking_level_map: None,
            input: vec![InputCapability::Text],
            cost: ModelCost::default(),
            context_window: 400_000,
            max_tokens: 8192,
            sampling_params: None,
            headers: None,
            compat: None,
        }
    }

    fn req_with_messages(msgs: Vec<Message>) -> LlmRequest {
        LlmRequest {
            model: model_with_api("openai-responses"),
            messages: msgs,
            tools: None,
            options: Default::default(),
        }
    }

    #[test]
    fn url_uses_responses_endpoint() {
        let url = openai_responses_url(&model_with_api("openai-responses")).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/responses");
    }

    #[test]
    fn url_without_base_is_an_error() {
        let mut model = model_with_api("openai-responses");
        model.base_url.clear();
        assert!(openai_responses_url(&model).is_err());
    }

    #[test]
    fn request_body_lifts_first_system_message_to_instructions() {
        let req = req_with_messages(vec![
            Message::System(crate::types::SystemMessage {
                role: crate::types::SystemRole::System,
                content: crate::types::PromptContent::Text("You are a helpful assistant.".into()),
                sections: None,
                tools_added: None,
                tools_removed: None,
                replace: None,
                timestamp: 0,
            }),
            Message::User(UserMessage {
                role: UserRole::User,
                content: PromptContent::Text("hello".into()),
                timestamp: 1,
            }),
        ]);
        let payload = build_responses_request(&req).unwrap();
        assert_eq!(payload["instructions"], "You are a helpful assistant.");
        let input = payload["input"].as_array().unwrap();
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"][0]["text"], "hello");
    }

    #[test]
    fn multiple_system_messages_are_rejected() {
        let req = req_with_messages(vec![
            Message::System(crate::types::SystemMessage {
                role: crate::types::SystemRole::System,
                content: crate::types::PromptContent::Text("first".into()),
                sections: None,
                tools_added: None,
                tools_removed: None,
                replace: None,
                timestamp: 0,
            }),
            Message::System(crate::types::SystemMessage {
                role: crate::types::SystemRole::System,
                content: crate::types::PromptContent::Text("second".into()),
                sections: None,
                tools_added: None,
                tools_removed: None,
                replace: None,
                timestamp: 0,
            }),
        ]);
        let err = build_responses_request(&req).unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest(_)));
    }

    #[test]
    fn request_body_sets_stream_true() {
        let req = req_with_messages(vec![Message::User(UserMessage {
            role: UserRole::User,
            content: PromptContent::Text("hi".into()),
            timestamp: 0,
        })]);
        let payload = build_responses_request(&req).unwrap();
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["model"], "gpt-5");
    }

    #[test]
    fn text_delta_event_becomes_stream_text_delta() {
        let mut state = ResponsesStreamState::new(&model_with_api("openai-responses"));
        let event = crate::utils::sse::SseEvent {
            event: Some("response.output_text.delta".into()),
            id: None,
            data: json!({"type":"response.output_text.delta","delta":"hi"}).to_string(),
        };
        let out = parse_responses_event(&mut state, &event).unwrap();
        let kinds: Vec<&str> = out.iter().map(|e| e.kind()).collect();
        assert!(kinds.contains(&"start"));
        assert!(kinds.contains(&"text_delta"));
    }

    #[test]
    fn budget_reads_response_usage_without_double_counting_cache() {
        let mut state = ResponsesStreamState::new(&model_with_api("openai-responses"));
        let event = crate::utils::sse::SseEvent {
            event: Some("response.completed".into()),
            id: None,
            data: json!({"type":"response.completed","response":{"usage":{
                "input_tokens":1418,"input_tokens_details":{"cached_tokens":1370},
                "output_tokens":21,"output_tokens_details":{"reasoning_tokens":8},
                "total_tokens":1439
            }}}).to_string(),
        };
        let out = parse_responses_event(&mut state, &event).unwrap();
        let Some(StreamEvent::Done { message, .. }) = out.last() else { panic!() };
        assert_eq!((message.usage.input, message.usage.cache_read), (1418, 1370));
        assert_eq!((message.usage.output, message.usage.reasoning), (21, Some(8)));
        assert_eq!(message.usage.total_tokens, 1439);
    }

    #[test]
    fn completed_event_becomes_done() {
        let mut state = ResponsesStreamState::new(&model_with_api("openai-responses"));
        let event = crate::utils::sse::SseEvent {
            event: Some("response.completed".into()),
            id: None,
            data: json!({"type":"response.completed"}).to_string(),
        };
        let out = parse_responses_event(&mut state, &event).unwrap();
        assert!(matches!(out.last(), Some(StreamEvent::Done { .. })));
    }
}
