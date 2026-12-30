// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Real Anthropic `/v1/messages` streaming executor.
//!
//! Anthropic emits typed SSE events with `event:` lines:
//!
//! ```text
//! event: message_start
//! data: {"type":"message_start","message":{...}}
//!
//! event: content_block_start
//! data: {"type":"content_block_start","index":0,"content_block":{...}}
//!
//! event: content_block_delta
//! data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}
//!
//! event: content_block_stop
//! event: message_delta
//! data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}
//!
//! event: message_stop
//! data: {"type":"message_stop"}
//! ```
//!
//! We translate each chunk to one or more [`StreamEvent`]s and feed
//! them into a [`StreamController`]. Cancellation propagates through
//! the supplied [`AbortSignal`].

use crate::api::anthropic::build_anthropic_request;
use crate::api::idle_watchdog::{idle_signal, IdleWatchdog};
use crate::compat::{AbortSignal, Context};
use crate::error::LlmError;
use crate::types::{
    AssistantMessage, AssistantRole, Content, LlmRequest, Model, StopReason, StreamEvent,
};
use crate::utils::sse::SseEvent;
use crate::utils::stream::{LlmStream, StreamController};
use reqwest::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// Default HTTP timeout when the caller doesn't supply one.
pub const DEFAULT_ANTHROPIC_TIMEOUT: Duration = Duration::from_secs(60);

/// Build the URL for Anthropic's `/v1/messages` endpoint from the
/// model's `base_url`. Falls back to the public Anthropic API host
/// when the model has no base_url configured.
pub fn anthropic_messages_url(model: &Model) -> String {
    let base = if model.base_url.is_empty() {
        "https://api.anthropic.com/v1"
    } else {
        model.base_url.trim_end_matches('/')
    };
    format!("{base}/messages")
}

/// Construct the standard header set for an Anthropic request.
pub fn build_anthropic_headers(
    api_key: Option<&str>,
    model: &Model,
    extra: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, LlmError> {
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        headers.insert("x-api-key".into(), key.to_string());
    }
    headers.insert("anthropic-version".into(), "2023-06-01".to_string());
    if let Some(extra_model) = &model.headers {
        for (name, value) in extra_model {
            headers.insert(name.clone(), value.clone());
        }
    }
    for (name, value) in extra {
        headers.insert(name.clone(), value.clone());
    }
    Ok(headers)
}

/// Drive an Anthropic messages stream for `model` and `request`.
///
/// Behaviour mirrors [`crate::api::openai_compatible::stream_chat_completion`]:
/// the returned [`LlmStream`] becomes available immediately; HTTP I/O
/// happens on a tokio task.
pub fn stream_anthropic_messages(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    let url = anthropic_messages_url(model);
    let payload = build_anthropic_request(&request);
    let headers = build_anthropic_headers(api_key, model, extra_headers)?;
    let client = reqwest::Client::builder()
        .connect_timeout(timeout.unwrap_or(DEFAULT_ANTHROPIC_TIMEOUT))
        .build()
        .map_err(|error| LlmError::Transport(error.to_string()))?;

    let (controller, stream) = StreamController::channel();
    let mut http_request = client
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .json(&payload);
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
    let model_for_task = model.clone();
    let controller_for_task = controller;

    tokio::spawn(async move {
        if cancel.is_cancelled() {
            let mut message = empty_message(&model_for_task);
            message.error_message = Some("aborted before send".to_string());
            message.stop_reason = StopReason::Aborted;
            controller_for_task.finish(StreamEvent::Error {
                reason: StopReason::Aborted,
                error: message,
            });
            return;
        }
        let mut cancel_rx = composed.subscribe();
        let response = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                let mut message = empty_message(&model_for_task);
                message.error_message = Some("aborted before response".to_string());
                controller_for_task.finish(StreamEvent::Error {
                    reason: StopReason::Aborted,
                    error: message,
                });
                return;
            }
            outcome = http_request.send() => match outcome {
                Ok(response) => response,
                Err(error) => {
                    let mut message = empty_message(&model_for_task);
                    message.error_message = Some(format!("transport error: {error}"));
                    controller_for_task.finish(StreamEvent::Error {
                        reason: StopReason::Error,
                        error: message,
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
            let mut message = empty_message(&model_for_task);
            message.error_message = Some(format!("HTTP {}: {}", status.as_u16(), body));
            controller_for_task.finish(StreamEvent::Error {
                reason: StopReason::Error,
                error: message,
            });
            return;
        }

        let mut state = AnthropicStreamState::new(&model_for_task);
        let mut buffer = String::new();
        let mut byte_stream = response.bytes_stream();
        let mut utf8 = super::stream_utf8::Decoder::default();
        use futures_util::StreamExt as _;
        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    let mut message = state.message.clone();
                    message.stop_reason = StopReason::Aborted;
                    if message.error_message.is_none() {
                        message.error_message = Some("aborted during stream".to_string());
                    }
                    controller_for_task.finish(StreamEvent::Error {
                        reason: StopReason::Aborted,
                        error: message,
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
                            controller_for_task.finish(StreamEvent::Error {
                                reason: StopReason::Error,
                                error: message,
                            });
                            return;
                        }
                        let (events, rest) = take_sse_events(&buffer);
                        buffer = rest;
                        for event in events {
                            match parse_anthropic_event(&mut state, &event) {
                                Ok(pieces) => {
                                    for piece in pieces {
                                        if matches!(piece, StreamEvent::Done { .. } | StreamEvent::Error { .. }) {
                                            controller_for_task.finish(piece);
                                            return;
                                        } else {
                                            let _ = controller_for_task.push(piece);
                                        }
                                    }
                                }
                                Err(error) => {
                                    let mut message = state.message.clone();
                                    message.stop_reason = StopReason::Error;
                                    message.error_message = Some(format!("anthropic parse error: {error}"));
                                    controller_for_task.finish(StreamEvent::Error {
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
                        controller_for_task.finish(StreamEvent::Error {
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
                            controller_for_task.finish(StreamEvent::Error {
                                reason: StopReason::Error,
                                error: message,
                            });
                            return;
                        }
                        let mut message = state.message.clone();
                        if matches!(message.stop_reason, StopReason::Pending) {
                            message.stop_reason = StopReason::Stop;
                        }
                        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
                            controller_for_task.finish(StreamEvent::Error {
                                reason: message.stop_reason.clone(),
                                error: message,
                            });
                        } else {
                            controller_for_task.finish(StreamEvent::Done {
                                reason: message.stop_reason.clone(),
                                message,
                            });
                        }
                        return;
                    }
                },
            }
        }
    });

    Ok(stream)
}

/// Per-stream accumulator for Anthropic events.
pub struct AnthropicStreamState {
    pub message: AssistantMessage,
    /// Tracks whether we've emitted a `Start` event.
    started: bool,
    /// Tracks text-block state by content index.
    text_blocks: BTreeMap<usize, TextBlockState>,
    /// Tracks thinking-block state by content index.
    thinking_blocks: BTreeMap<usize, ThinkingBlockState>,
    /// Tracks tool-use block state by content index.
    tool_blocks: BTreeMap<usize, ToolBlockState>,
}

struct TextBlockState {
    started: bool,
    ended: bool,
}

struct ThinkingBlockState {
    #[allow(dead_code)]
    started: bool,
    ended: bool,
}

struct ToolBlockState {
    id: String,
    name: String,
    #[allow(dead_code)]
    started: bool,
    ended: bool,
    input_json: String,
}

impl AnthropicStreamState {
    pub fn new(model: &Model) -> Self {
        Self {
            message: AssistantMessage {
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
                error_message: None,
                raw_stop_reason: None,
                end_turn: None,
                timestamp: 0,
            },
            started: false,
            text_blocks: BTreeMap::new(),
            thinking_blocks: BTreeMap::new(),
            tool_blocks: BTreeMap::new(),
        }
    }

    fn ensure_started(&mut self, output: &mut Vec<StreamEvent>) {
        if !self.started {
            self.started = true;
            output.push(StreamEvent::Start {
                partial: self.message.clone(),
            });
        }
    }
}

/// Translate one Anthropic SSE event into zero or more
/// [`StreamEvent`]s and update `state`.
pub fn parse_anthropic_event(
    state: &mut AnthropicStreamState,
    event: &SseEvent,
) -> Result<Vec<StreamEvent>, LlmError> {
    if event.is_done() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(&event.data)
        .map_err(|error| LlmError::Serialization(error.to_string()))?;
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let mut output = Vec::new();
    match kind {
        "message_start" => {
            if let Some(message) = value.get("message") {
                if let Some(id) = message.get("id").and_then(Value::as_str) {
                    state.message.response_id = Some(id.to_string());
                }
                if let Some(model) = message.get("model").and_then(Value::as_str) {
                    state.message.response_model = Some(model.to_string());
                }
                if let Some(usage) = message.get("usage") {
                    apply_usage(&mut state.message, usage);
                }
            }
            state.ensure_started(&mut output);
        }
        "content_block_start" => {
            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let block = value.get("content_block").cloned().unwrap_or(Value::Null);
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
            state.ensure_started(&mut output);
            match block_type {
                "text" => {
                    state
                        .message
                        .content
                        .push(Content::Text { text: String::new(), text_signature: None });
                    state
                        .text_blocks
                        .insert(index, TextBlockState { started: true, ended: false });
                    output.push(StreamEvent::TextStart {
                        content_index: state.message.content.len() - 1,
                        partial: state.message.clone(),
                    });
                }
                "thinking" => {
                    state.message.content.push(Content::Thinking {
                        thinking: String::new(),
                        thinking_signature: None,
                        redacted: None,
                    });
                    state.thinking_blocks.insert(
                        index,
                        ThinkingBlockState { started: true, ended: false },
                    );
                    output.push(StreamEvent::ThinkingStart {
                        content_index: state.message.content.len() - 1,
                        partial: state.message.clone(),
                    });
                }
                "tool_use" => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    state.message.content.push(Content::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: BTreeMap::new(),
                        thought_signature: None,
                        namespace: None,
                    });
                    state.tool_blocks.insert(
                        index,
                        ToolBlockState {
                            id,
                            name,
                            started: true,
                            ended: false,
                            input_json: String::new(),
                        },
                    );
                    output.push(StreamEvent::ToolCallStart {
                        content_index: state.message.content.len() - 1,
                        partial: state.message.clone(),
                    });
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let delta = value.get("delta").cloned().unwrap_or(Value::Null);
            let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
            state.ensure_started(&mut output);
            match delta_type {
                "text_delta" => {
                    let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                    if let Some(block) = state.text_blocks.get(&index) {
                        if !block.started {
                            // No content_block_start seen – synthesise.
                            state
                                .message
                                .content
                                .push(Content::Text { text: String::new(), text_signature: None });
                            output.push(StreamEvent::TextStart {
                                content_index: state.message.content.len() - 1,
                                partial: state.message.clone(),
                            });
                        }
                    }
                    if let Some(last_text) = state
                        .message
                        .content
                        .iter_mut()
                        .rev()
                        .find_map(|block| match block {
                            Content::Text { text, .. } => Some(text),
                            _ => None,
                        })
                    {
                        last_text.push_str(text);
                    }
                    output.push(StreamEvent::TextDelta {
                        content_index: state.message.content.len().saturating_sub(1),
                        delta: text.to_string(),
                        partial: state.message.clone(),
                    });
                }
                "thinking_delta" => {
                    let thinking = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                    if let Some(last_thinking) = state
                        .message
                        .content
                        .iter_mut()
                        .rev()
                        .find_map(|block| match block {
                            Content::Thinking { thinking, .. } => Some(thinking),
                            _ => None,
                        })
                    {
                        last_thinking.push_str(thinking);
                    }
                    output.push(StreamEvent::ThinkingDelta {
                        content_index: state.message.content.len().saturating_sub(1),
                        delta: thinking.to_string(),
                        partial: state.message.clone(),
                    });
                }
                "input_json_delta" => {
                    let partial = delta
                        .get("partial_json")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(tool) = state.tool_blocks.get_mut(&index) {
                        tool.input_json.push_str(partial);
                    }
                    output.push(StreamEvent::ToolCallDelta {
                        content_index: state.message.content.len().saturating_sub(1),
                        delta: partial.to_string(),
                        partial: state.message.clone(),
                    });
                }
                _ => {}
            }
        }
        "content_block_stop" => {
            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            state.ensure_started(&mut output);
            if let Some(block) = state.text_blocks.remove(&index) {
                if !block.ended {
                    let text = state
                        .message
                        .content
                        .iter()
                        .rev()
                        .find_map(|content| match content {
                            Content::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    output.push(StreamEvent::TextEnd {
                        content_index: state.message.content.len().saturating_sub(1),
                        content: text,
                        partial: state.message.clone(),
                    });
                }
            } else if let Some(block) = state.thinking_blocks.remove(&index) {
                if !block.ended {
                    let thinking = state
                        .message
                        .content
                        .iter()
                        .rev()
                        .find_map(|content| match content {
                            Content::Thinking { thinking, .. } => Some(thinking.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    output.push(StreamEvent::ThinkingEnd {
                        content_index: state.message.content.len().saturating_sub(1),
                        content: thinking,
                        partial: state.message.clone(),
                    });
                }
            } else if let Some(block) = state.tool_blocks.remove(&index) {
                if !block.ended {
                    let arguments = crate::tools::validation::stream_partial_json(&block.input_json)
                        .and_then(|value| {
                            value
                                .as_object()
                                .map(|object| {
                                    object
                                        .iter()
                                        .map(|(k, v)| (k.clone(), v.clone()))
                                        .collect::<BTreeMap<_, _>>()
                                })
                        })
                        .unwrap_or_default();
                    // Find the slot for this block and replace its arguments.
                    let slot = state
                        .message
                        .content
                        .iter()
                        .position(|content| {
                            matches!(content, Content::ToolCall { id, .. } if id == &block.id)
                        })
                        .unwrap_or(state.message.content.len().saturating_sub(1));
                    let tool_call = Content::ToolCall {
                        id: block.id.clone(),
                        name: block.name.clone(),
                        arguments,
                        thought_signature: None,
                        namespace: None,
                    };
                    if slot < state.message.content.len() {
                        state.message.content[slot] = tool_call.clone();
                    }
                    output.push(StreamEvent::ToolCallEnd {
                        content_index: slot,
                        tool_call,
                        partial: state.message.clone(),
                    });
                }
            }
        }
        "message_delta" => {
            if let Some(delta) = value.get("delta") {
                if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                    state.message.raw_stop_reason = Some(reason.to_string());
                    state.message.stop_reason = map_anthropic_stop_reason(reason);
                }
            }
            if let Some(usage) = value.get("usage") {
                apply_usage(&mut state.message, usage);
            }
            state.ensure_started(&mut output);
        }
        "message_stop" => {
            let mut message = state.message.clone();
            if matches!(message.stop_reason, StopReason::Pending) {
                message.stop_reason = StopReason::Stop;
            }
            if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
                output.push(StreamEvent::Error {
                    reason: message.stop_reason.clone(),
                    error: message,
                });
            } else {
                output.push(StreamEvent::Done {
                    reason: message.stop_reason.clone(),
                    message,
                });
            }
        }
        "error" => {
            let mut message = state.message.clone();
            message.stop_reason = StopReason::Error;
            if let Some(error) = value.get("error") {
                message.error_message = Some(error.get("message").and_then(Value::as_str).unwrap_or("").to_string());
            }
            if message.error_message.is_none() {
                message.error_message = Some(value.to_string());
            }
            output.push(StreamEvent::Error {
                reason: StopReason::Error,
                error: message,
            });
        }
        "ping" | "" => {}
        _ => {}
    }
    Ok(output)
}

fn apply_usage(message: &mut AssistantMessage, usage: &Value) {
    if let Some(input) = usage.get("input_tokens").and_then(Value::as_u64) {
        message.usage.input = input;
    }
    if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
        message.usage.output = output;
    }
    if let Some(cache_read) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
        message.usage.cache_read = cache_read;
    }
    if let Some(cache_write) = usage.get("cache_creation_input_tokens").and_then(Value::as_u64) {
        message.usage.cache_write = cache_write;
    }
    message.usage.total_tokens = message.usage.input.saturating_add(message.usage.output)
        .saturating_add(message.usage.cache_read)
        .saturating_add(message.usage.cache_write);
}

fn map_anthropic_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::Stop,
        "max_tokens" => StopReason::Length,
        "tool_use" => StopReason::ToolUse,
        "stop_sequence" => StopReason::Stop,
        _ => StopReason::Stop,
    }
}

fn empty_message(model: &Model) -> AssistantMessage {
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
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    }
}

fn take_sse_events(buffer: &str) -> (Vec<SseEvent>, String) {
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
