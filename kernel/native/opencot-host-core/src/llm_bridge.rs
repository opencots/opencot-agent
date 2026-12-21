// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! Bridge between host-core's RPC surface and opencot-llm-rs providers.
//!
//! Embeddings still use the worker adapter below. Chat requests use the
//! request-response `llm.stream` RPC for now: the provider is driven to
//! completion inside host-core and the serialized stream events are returned
//! as one response. Electron exposes those events as an `AsyncIterable` until
//! the JSON-RPC transport grows notifications.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use std::future::Future;
use opencot_llm_rs::error::LlmError;
use opencot_llm_rs::providers::Provider;
use opencot_llm_rs::types::{
    AssistantMessage, AssistantRole, Content, EmbeddingInput, EmbeddingRequest, EmbeddingResponse,
    InputCapability, LlmRequest, Message, Model, ModelCost, PromptContent, StopReason,
    StreamOptions, SystemMessage, SystemRole, Tool, ToolResultMessage, ToolResultRole, Usage,
    UserMessage, UserRole,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::worker::{EmbeddingProvider, ProcessOutcome, TaskAgent};

/// Tracks provider streams started through the live notification RPC.
///
/// A request id is the client-visible handle used by `llm.stream.cancel`.
/// Registering an existing id cancels the old stream before replacing it,
/// which prevents a stale request from surviving a retry with the same id.
#[derive(Clone, Default)]
pub struct LiveRequestRegistry {
    active: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
}

impl LiveRequestRegistry {
    pub async fn register(&self, request_id: &str) -> CancellationToken {
        let mut active = self.active.lock().await;
        if let Some(previous) = active.remove(request_id) {
            previous.cancel();
        }
        let token = CancellationToken::new();
        active.insert(request_id.to_owned(), token.clone());
        token
    }

    pub async fn cancel(&self, request_id: &str) -> bool {
        self.active
            .lock()
            .await
            .remove(request_id)
            .map(|token| {
                token.cancel();
                true
            })
            .unwrap_or(false)
    }

    pub async fn remove(&self, request_id: &str) {
        self.active.lock().await.remove(request_id);
    }

    pub async fn cancel_all(&self) {
        let active = std::mem::take(&mut *self.active.lock().await);
        for token in active.into_values() {
            token.cancel();
        }
    }
}

/// Route the LLM method without coupling it to the session database state.
pub fn route(method: &str, params: &Value) -> Option<Result<Value, Value>> {
    match method {
        "llm.stream" => Some(stream_rpc(params)),
        _ => None,
    }
}

fn stream_rpc(params: &Value) -> Result<Value, Value> {
    let input = parse_stream_input(params)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| rpc_error(-32010, "TRANSPORT", &error.to_string(), true))?;
    runtime.block_on(collect_stream(input))
}

/// Async entry point for callers that already run inside Tokio.
///
/// The synchronous `route` API remains available for legacy dispatch callers,
/// while the stdio runtime uses this function to avoid nesting `block_on`.
pub async fn stream_rpc_async(params: &Value) -> Result<Value, Value> {
    collect_stream(parse_stream_input(params)?).await
}

/// Drive a provider stream while forwarding each normalized provider event to
/// the caller. The legacy `llm.stream` request/response API remains intact;
/// stdio uses this entry point for the low-latency notification API.
pub async fn stream_rpc_live<F, Fut>(
    params: &Value,
    cancel: CancellationToken,
    mut emit: F,
) -> Result<Value, Value>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<(), Value>>,
{
    let input = parse_stream_input(params)?;
    let request_id = input.request_id.clone();
    let StreamInput { model, request, options, extra_headers, timeout, .. } = input;
    if cancel.is_cancelled() {
        return Err(llm_rpc_error(&LlmError::Cancelled));
    }
    let request_cancel = cancel.clone();
    let abort_signal = opencot_llm_rs::compat::AbortSignal::new();
    let abort_signal_for_bridge = abort_signal.clone();
    let cancellation_bridge = tokio::spawn(async move {
        cancel.cancelled().await;
        abort_signal_for_bridge.abort();
    });
    let mut stream = opencot_llm_rs::api::protocols::build_provider_stream(
        &model,
        request,
        options.api_key.as_deref(),
        &extra_headers,
        timeout,
        Some(abort_signal.clone()),
        timeout,
    )
    .map_err(|error| {
        cancellation_bridge.abort();
        llm_rpc_error(&error)
    })?;
    while let Some(event) = tokio::select! {
        _ = request_cancel.cancelled() => {
            cancellation_bridge.abort();
            return Err(llm_rpc_error(&LlmError::Cancelled));
        }
        event = stream.next() => event
    } {
        let event = event.map_err(|error| {
            cancellation_bridge.abort();
            llm_rpc_error(&error)
        })?;
        let payload = serde_json::to_value(event)
            .map_err(|error| rpc_error(-32010, "SERIALIZATION", &error.to_string(), false))?;
        emit(json!({
            "jsonrpc": "2.0",
            "method": "llm.event",
            "params": {"requestId": request_id, "event": payload}
        }))
        .await?;
    }
    cancellation_bridge.abort();
    emit(json!({
        "jsonrpc": "2.0",
        "method": "llm.completed",
        "params": {"requestId": request_id}
    }))
    .await?;
    Ok(json!({"requestId": request_id, "accepted": true}))
}

struct StreamInput {
    request_id: String,
    model: Model,
    request: LlmRequest,
    options: StreamOptions,
    extra_headers: BTreeMap<String, String>,
    timeout: Option<Duration>,
}

fn parse_stream_input(params: &Value) -> Result<StreamInput, Value> {
    let request_id = params
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let model = params
        .get("model")
        .cloned()
        .ok_or_else(|| rpc_error(-32602, "INVALID_REQUEST", "model is required", false))?;
    let model: Model = serde_json::from_value(model).map_err(|error| {
        rpc_error(
            -32602,
            "INVALID_REQUEST",
            &format!("invalid model: {error}"),
            false,
        )
    })?;
    let messages =
        parse_messages(params.get("messages"), &model).map_err(|error| llm_rpc_error(&error))?;
    let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
    let options: StreamOptions = serde_json::from_value(options).map_err(|error| {
        rpc_error(
            -32602,
            "INVALID_REQUEST",
            &format!("invalid options: {error}"),
            false,
        )
    })?;
    let extra_headers = options
        .headers
        .as_ref()
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| value.clone().map(|value| (name.clone(), value)))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let timeout = options.timeout_ms.map(Duration::from_millis);
    let tools = parse_tools(params.get("tools"))?;
    let request = LlmRequest {
        model: model.clone(),
        messages,
        tools,
        options: options.clone(),
    };

    Ok(StreamInput {
        request_id,
        model,
        request,
        options,
        extra_headers,
        timeout,
    })
}

fn parse_tools(value: Option<&Value>) -> Result<Option<Vec<Tool>>, Value> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(rpc_error(
            -32602,
            "INVALID_REQUEST",
            "tools must be an array",
            false,
        ));
    };
    let mut tools = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            rpc_error(-32602, "INVALID_REQUEST", "tool must be an object", false)
        })?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| rpc_error(-32602, "INVALID_REQUEST", "tool name is required", false))?;
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let parameters = object
            .get("parameters")
            .cloned()
            .or_else(|| object.get("inputSchema").cloned())
            .unwrap_or_else(|| json!({ "type": "object" }));
        tools.push(Tool {
            name: name.to_owned(),
            description: description.to_owned(),
            parameters,
            constrained_sampling: None,
        });
    }
    Ok(Some(tools))
}

async fn collect_stream(input: StreamInput) -> Result<Value, Value> {
    let StreamInput {
        request_id,
        model,
        request,
        options,
        extra_headers,
        timeout,
    } = input;
    let mut stream = opencot_llm_rs::api::protocols::build_provider_stream(
        &model,
        request,
        options.api_key.as_deref(),
        &extra_headers,
        timeout,
        None,
        timeout,
    )
    .map_err(|error| llm_rpc_error(&error))?;
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        let event = event.map_err(|error| llm_rpc_error(&error))?;
        events.push(
            serde_json::to_value(event)
                .map_err(|error| rpc_error(-32010, "SERIALIZATION", &error.to_string(), false))?,
        );
    }
    Ok(json!({ "requestId": request_id, "events": events }))
}

fn parse_messages(value: Option<&Value>, model: &Model) -> Result<Vec<Message>, LlmError> {
    let Some(Value::Array(items)) = value else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .map(|item| parse_message(item, model))
        .collect()
}

fn parse_message(value: &Value, model: &Model) -> Result<Message, LlmError> {
    let object = value
        .as_object()
        .ok_or_else(|| LlmError::InvalidRequest("each message must be an object".to_string()))?;
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| LlmError::InvalidRequest("message role is required".to_string()))?;
    let timestamp = object.get("timestamp").and_then(Value::as_u64).unwrap_or(0);
    match role {
        "system" => Ok(Message::System(SystemMessage {
            role: SystemRole::System,
            content: prompt_content(object.get("content")),
            sections: None,
            tools_added: None,
            tools_removed: None,
            replace: None,
            timestamp,
        })),
        "user" => Ok(Message::User(UserMessage {
            role: UserRole::User,
            content: prompt_content(object.get("content")),
            timestamp,
        })),
        "assistant" => Ok(Message::Assistant(AssistantMessage {
            role: AssistantRole::Assistant,
            content: content_blocks(object.get("content"))?,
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
            timestamp,
        })),
        "tool" => Ok(Message::ToolResult(ToolResultMessage {
            role: ToolResultRole::ToolResult,
            tool_call_id: object
                .get("toolCallId")
                .or_else(|| object.get("tool_call_id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_name: object
                .get("toolName")
                .or_else(|| object.get("tool_name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            content: content_blocks(object.get("content"))?,
            details: None,
            usage: None,
            is_error: false,
            timestamp,
        })),
        _ => Err(LlmError::InvalidRequest(format!(
            "unsupported message role: {role}"
        ))),
    }
}

fn prompt_content(value: Option<&Value>) -> PromptContent {
    match value {
        Some(Value::String(text)) => PromptContent::Text(text.clone()),
        Some(Value::Array(items)) => PromptContent::Blocks(
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<Content>(item.clone()).ok())
                .collect(),
        ),
        Some(other) => PromptContent::Text(other.to_string()),
        None => PromptContent::Text(String::new()),
    }
}

fn content_blocks(value: Option<&Value>) -> Result<Vec<Content>, LlmError> {
    match value {
        Some(Value::String(text)) => Ok(vec![Content::Text {
            text: text.clone(),
            text_signature: None,
        }]),
        Some(Value::Array(items)) => items
            .iter()
            .cloned()
            .map(|item| {
                serde_json::from_value(item).map_err(|error| {
                    LlmError::InvalidRequest(format!("invalid assistant content: {error}"))
                })
            })
            .collect(),
        Some(other) => Ok(vec![Content::Text {
            text: other.to_string(),
            text_signature: None,
        }]),
        None => Ok(Vec::new()),
    }
}

fn rpc_error(rpc_code: i64, error_code: &str, message: &str, retryable: bool) -> Value {
    json!({
        "rpcCode": rpc_code,
        "errorCode": error_code,
        "message": message,
        "retryable": retryable,
    })
}

fn llm_rpc_error(error: &LlmError) -> Value {
    let public_code = match error {
        LlmError::UnsupportedApi { .. } | LlmError::UnsupportedProvider { .. } => {
            "UNSUPPORTED_PROVIDER"
        }
        LlmError::Authentication(_) => "AUTH",
        LlmError::Cancelled => "ABORTED",
        LlmError::Timeout => "TIMEOUT",
        LlmError::Transport(_) => "TRANSPORT",
        LlmError::InvalidRequest(_) => "INVALID_REQUEST",
        LlmError::Serialization(_) => "SERIALIZATION",
        LlmError::Provider(_) => match error.code().as_str() {
            "SERVER" => "SERVER",
            "RATE_LIMIT" => "RATE_LIMIT",
            "QUOTA_EXCEEDED" => "QUOTA",
            "AUTH" => "AUTH",
            "TIMEOUT" => "TIMEOUT",
            "TRANSPORT" => "TRANSPORT",
            _ => "LLM_ERROR",
        },
    };
    rpc_error(
        -32010,
        public_code,
        &error.to_string(),
        error.is_retryable(),
    )
}

/// Adapter that turns any opencot-llm-rs [`Provider`] into a
/// host-core [`EmbeddingProvider`]. Each embedding call drives a
/// short-lived current-thread tokio runtime; the alternative (a
/// shared Handle across worker threads) needs Send-bound futures
/// or per-thread Handles, neither of which is worth the complexity
/// for the handful of embedding calls we expect per minute.
pub struct LlmEmbeddingProvider {
    provider: Arc<dyn Provider>,
    model: Model,
}

impl LlmEmbeddingProvider {
    pub fn new(provider: Arc<dyn Provider>) -> Self {
        let model = pick_default_model(&provider);
        Self { provider, model }
    }

    pub fn with_model(mut self, model: Model) -> Self {
        self.model = model;
        self
    }
}

fn pick_default_model(provider: &Arc<dyn Provider>) -> Model {
    if let Some(m) = provider.models().iter().find(|m| m.api == "embeddings") {
        return m.clone();
    }
    let mut fallback = provider.models().first().cloned().unwrap_or_else(|| Model {
        id: "text-embedding-3-small".to_string(),
        name: "text-embedding-3-small".to_string(),
        api: "embeddings".to_string(),
        provider: provider.id().to_string(),
        base_url: String::new(),
        reasoning: false,
        thinking_level_map: None,
        input: vec![InputCapability::Text],
        cost: ModelCost::default(),
        context_window: 8191,
        max_tokens: 0,
        sampling_params: None,
        headers: None,
        compat: None,
    });
    fallback.api = "embeddings".to_string();
    fallback
}

impl EmbeddingProvider for LlmEmbeddingProvider {
    fn compute(
        &self,
        resource_kind: &str,
        resource_id: &str,
        content: &str,
        content_hash: &str,
    ) -> ProcessOutcome {
        debug!(
            target: "opencot_host_core::llm_bridge",
            "compute {} {} content_hash={} bytes={}",
            resource_kind,
            resource_id,
            content_hash,
            content.len()
        );
        let request = EmbeddingRequest {
            model: self.model.clone(),
            input: EmbeddingInput::Single(content.to_string()),
            user: None,
        };
        match call_provider(&self.provider, request) {
            Ok(resp) => {
                if resp.data.is_empty() {
                    warn!(
                        target: "opencot_host_core::llm_bridge",
                        "provider returned no embeddings for {} {}",
                        resource_kind,
                        resource_id
                    );
                    return ProcessOutcome {
                        ok: false,
                        error_code: Some("EMPTY_RESPONSE".to_string()),
                        error_message: Some("provider returned zero vectors".to_string()),
                    };
                }
                info!(
                    target: "opencot_host_core::llm_bridge",
                    "embedded {} {} dim={}",
                    resource_kind,
                    resource_id,
                    resp.data[0].embedding.len()
                );
                ProcessOutcome {
                    ok: true,
                    error_code: None,
                    error_message: None,
                }
            }
            Err(e) => {
                warn!(
                    target: "opencot_host_core::llm_bridge",
                    "embed failed for {} {}: {}",
                    resource_kind,
                    resource_id,
                    e
                );
                ProcessOutcome {
                    ok: false,
                    error_code: Some("LLM_ERROR".to_string()),
                    error_message: Some(e.to_string()),
                }
            }
        }
    }
}

fn call_provider(
    provider: &Arc<dyn Provider>,
    request: EmbeddingRequest,
) -> Result<EmbeddingResponse, LlmError> {
    let provider = provider.clone();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| LlmError::Transport(e.to_string()))?;
    rt.block_on(async move { provider.embed(request) })
}

/// [`TaskAgent`] adapter. For now it just records the input and marks
/// the input consumed; a real agent implementation will land in
/// opencot-llm-rs and replace this. Kept here so the worker wiring
/// stays symmetric across both providers.
pub struct LlmTaskAgent;

impl TaskAgent for LlmTaskAgent {
    fn step(&self, task_id: &str, input_id: &str, content: &str) -> ProcessOutcome {
        info!(
            target: "opencot_host_core::llm_bridge",
            "LlmTaskAgent step task={} input={} bytes={}",
            task_id,
            input_id,
            content.len()
        );
        ProcessOutcome {
            ok: true,
            error_code: None,
            error_message: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_request_registry_cancels_and_removes_request() {
        let registry = LiveRequestRegistry::default();
        let token = registry.register("req-1").await;

        assert!(registry.cancel("req-1").await);
        assert!(token.is_cancelled());
        assert!(!registry.cancel("req-1").await);
    }

    #[tokio::test]
    async fn live_stream_reports_aborted_before_provider_is_started() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let params = json!({
            "requestId": "req-1",
            "model": {
                "id": "model",
                "name": "model",
                "api": "unknown-api",
                "provider": "test",
                "baseUrl": "",
                "reasoning": false,
                "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 1000,
                "maxTokens": 100
            },
            "messages": []
        });

        let result = stream_rpc_live(&params, cancel, |_frame| async { Ok(()) }).await;
        let error = result.expect_err("pre-cancelled stream should fail");
        assert_eq!(error["errorCode"], "ABORTED");
        assert_eq!(error["retryable"], false);
    }
}
