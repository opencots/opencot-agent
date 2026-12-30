// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::api::idle_watchdog::{idle_signal, IdleWatchdog};
use crate::api::thinking;
use crate::compat::{AbortSignal, Context};
use crate::error::LlmError;
use crate::types::{
    AssistantMessage, AssistantRole, Content, LlmRequest, Message, Model, PromptContent,
    StopReason, StreamEvent, Tool, Usage,
};
use crate::utils::sse::SseEvent;
use crate::utils::stream::{LlmStream, StreamController};
use reqwest::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

pub fn build_chat_completion_request(request: &LlmRequest) -> Result<Value, LlmError> {
    let messages = request
        .messages
        .iter()
        .map(message_to_json)
        .collect::<Result<Vec<_>, _>>()?;
    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(request.model.id.clone()));
    body.insert("messages".to_string(), Value::Array(messages));
    body.insert("stream".to_string(), Value::Bool(true));
    // Streaming responses omit usage unless it is asked for. Without this the
    // run's cost is unknowable — the provider sends text and nothing else —
    // and a UI that shows "input tokens" has nothing to show.
    body.insert(
        "stream_options".to_string(),
        json!({"include_usage": true}),
    );

    if let Some(temperature) = request.options.temperature {
        body.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(max_tokens) = request.options.max_tokens {
        body.insert("max_tokens".to_string(), json!(max_tokens));
        /*
         * MiniMax 的 OpenAI 兼容接口按 `max_completion_tokens` 决定回答预算：只发
         * `max_tokens` 时它按自己的默认值截断 —— 实测把 4096 发过去、服务端仍以
         * `finish_reason=length` 在 120 个输出 token（120 全是 reasoning）处停下，
         * 正文一个字节都没有。两个字段一起发是安全的：不认哪个的网关会忽略它，
         * 认的那个拿到的正是同一个数。
         */
        if request.model.provider.to_ascii_lowercase().starts_with("minimax") {
            body.insert("max_completion_tokens".to_string(), json!(max_tokens));
        }
    }
    if let Some(tools) = &request.tools {
        body.insert(
            "tools".to_string(),
            Value::Array(tools.iter().map(tool_to_json).collect()),
        );
    }
    if let Some(sampling) = &request.model.sampling_params {
        for (key, value) in sampling {
            body.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in thinking::thinking_fragment(&request.model, request.options.thinking_level) {
        body.insert(key, value);
    }
    // 诊断用：这一轮真正带上的是哪个思考字段（`thinking_fragment` 可能返回空片段 ——
    // 模型没被标成 reasoning 时它什么都不发，provider 就按自己的默认档位推理）。
    let thinking_keys = thinking::thinking_fragment(&request.model, request.options.thinking_level)
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    if let Some(metadata) = &request.options.metadata {
        for (key, value) in metadata {
            body.insert(key.clone(), value.clone());
        }
    }
    if let Ok(trace_file) = std::env::var("OPENCOT_LLM_TRACE_FILE") {
        if !trace_file.is_empty() {
            use std::io::Write as _;
            /*
             * 一条请求一行，带上**最后一条消息的开头**。
             *
             * 只有预算数字时，同一个会话里并发的两条请求（记忆改写 120 / 回答 4096）
             * 分不清谁是谁 —— 上一轮就是这样把"改写的 120 截断"误读成"回答被截断"。
             */
            let head = body
                .get("messages")
                .and_then(|messages| messages.as_array())
                .and_then(|messages| messages.last())
                .map(|last| {
                    let text = last.to_string();
                    text.chars().take(90).collect::<String>()
                })
                .unwrap_or_default();
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&trace_file)
            {
                let _ = writeln!(
                    file,
                    "body-budget max_tokens={:?} max_completion_tokens={:?} provider={} reasoning={} level={:?} thinking={} last={}",
                    body.get("max_tokens"),
                    body.get("max_completion_tokens"),
                    request.model.provider,
                    request.model.reasoning,
                    request.options.thinking_level,
                    if thinking_keys.is_empty() { "-" } else { thinking_keys.as_str() },
                    head,
                );
            }
        }
    }
    Ok(Value::Object(body))
}

fn message_to_json(message: &Message) -> Result<Value, LlmError> {
    match message {
        Message::System(message) => Ok(json!({
            "role": "system",
            "content": prompt_content_to_json(&message.content),
        })),
        Message::User(message) => Ok(json!({
            "role": "user",
            "content": prompt_content_to_json(&message.content),
        })),
        Message::Assistant(message) => {
            let mut object = Map::new();
            object.insert("role".to_string(), json!("assistant"));
            let content = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Text { text, .. } => Some(Value::String(text.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            // Tool calls are part of the assistant turn, not a separate message.
            // Dropping them here is what made every continued run fail with
            // "tool result's tool id not found": the `tool` message came next
            // with an id the provider had never been told about.
            let tool_calls = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolCall {
                        id,
                        name,
                        arguments,
                        ..
                    } => Some(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": serde_json::to_string(arguments)
                                .unwrap_or_else(|_| "{}".to_string()),
                        },
                    })),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if tool_calls.is_empty() {
                object.insert("content".to_string(), Value::Array(content));
            } else {
                object.insert("tool_calls".to_string(), Value::Array(tool_calls));
                // A turn that only called tools has no text. Strict
                // OpenAI-compatible endpoints reject an empty array there, so
                // the text is joined and sent as a string (null when empty).
                let text = content
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("");
                object.insert(
                    "content".to_string(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text)
                    },
                );
            }
            Ok(Value::Object(object))
        }
        Message::ToolResult(message) => Ok(json!({
            "role": "tool",
            "tool_call_id": message.tool_call_id,
            "content": content_to_json(&message.content),
        })),
    }
}

fn prompt_content_to_json(content: &PromptContent) -> Value {
    match content {
        PromptContent::Text(text) => Value::String(text.clone()),
        PromptContent::Blocks(blocks) => content_to_json(blocks),
    }
}

fn content_to_json(content: &[Content]) -> Value {
    if content.len() == 1 {
        if let Content::Text { text, .. } = &content[0] {
            return Value::String(text.clone());
        }
    }
    Value::Array(
        content
            .iter()
            .filter_map(|block| match block {
                Content::Text { text, .. } => Some(json!({"type":"text","text":text})),
                Content::Image { data, mime_type } => Some(json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{mime_type};base64,{data}")},
                })),
                _ => None,
            })
            .collect(),
    )
}

fn tool_to_json(tool: &Tool) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.parameters,
        }
    })
}

/// 开标签:MiniMax / DeepSeek 系推理模型把思考文本内联在
/// `choices[0].delta.content` 里,用这对标签包起来,没有独立的 reasoning 字段。
const THINK_OPEN: &str = "<think>";
/// 闭标签。见 [`THINK_OPEN`]。
const THINK_CLOSE: &str = "</think>";

/// 标签扫描的三个阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkPhase {
    /// 还没遇到开标签 —— 之前的内容都是正文。
    Before,
    /// 正在思考段内,等闭标签。
    Inside,
    /// 闭标签已过,后面全是正文。
    After,
}

/// 把内联 think 标签还原成结构化事件的扫描器。
///
/// **只在 [`OpenAiStreamState::think`] 为 `Some` 时参与**,也就是
/// `model.reasoning == true` 的模型;其余模型走原来的直通路径,一个字节都不变。
///
/// 三个必须处理的坑,都在这里:
/// 1. **标签会跨 delta 边界**。闭标签完全可能被切成两段分到两个 chunk,
///    所以没判定完的尾部要留在 [`ThinkSplitter::carry`] 里,下一片来了再拼上。
///    假设标签完整落在单个 delta 里会随机漏判,表现为偶发的"推理漏进正文"。
/// 2. **只有首个开标签才切**。正文里合法出现的字面标签不应再次切换状态,
///    所以 `After` 是终态,不再回到 `Before`。
/// 3. **流结束要 flush**。`[DONE]` 之前若还有 carry 没判完,那部分字会被丢掉,
///    所以收尾处必须调 [`ThinkSplitter::flush`] 按当前阶段补发。
#[derive(Debug, Clone)]
struct ThinkSplitter {
    phase: ThinkPhase,
    /// 跨 delta 边界没能判定的尾部。
    carry: String,
}

impl ThinkSplitter {
    fn new() -> Self {
        Self {
            phase: ThinkPhase::Before,
            carry: String::new(),
        }
    }

    /// `buf` 尾部最多有多长、还可能是"正在找的标签"的前缀。
    ///
    /// 命中的必然是纯 ASCII 的一段,所以 `buf.len() - n` 一定落在字符边界上,
    /// 下游按这个长度切片不会 panic。
    fn hold_back(buf: &str, needle: &str) -> usize {
        let max = needle.len().saturating_sub(1).min(buf.len());
        let bytes = buf.as_bytes();
        (1..=max)
            .rev()
            .find(|&n| {
                buf.is_char_boundary(buf.len() - n)
                    && needle.as_bytes().starts_with(&bytes[buf.len() - n..])
            })
            .unwrap_or(0)
    }

    /// 喂入一个 delta,吐出若干 `(是否思考段, 文本)` 片段。
    fn feed(&mut self, text: &str) -> Vec<(bool, String)> {
        if self.carry.is_empty() {
            self.carry.push_str(text);
        } else {
            self.carry.push_str(text);
        }
        let mut out = Vec::new();
        loop {
            if self.phase == ThinkPhase::After {
                if !self.carry.is_empty() {
                    out.push((false, std::mem::take(&mut self.carry)));
                }
                break;
            }
            let needle = match self.phase {
                ThinkPhase::Before => THINK_OPEN,
                ThinkPhase::Inside => THINK_CLOSE,
                ThinkPhase::After => unreachable!("handled above"),
            };
            match self.carry.find(needle) {
                Some(idx) => {
                    let is_thinking = self.phase == ThinkPhase::Inside;
                    if idx > 0 {
                        out.push((is_thinking, self.carry[..idx].to_string()));
                    }
                    self.carry = self.carry[idx + needle.len()..].to_string();
                    self.phase = if is_thinking {
                        ThinkPhase::After
                    } else {
                        ThinkPhase::Inside
                    };
                }
                None => {
                    let split = self.carry.len() - Self::hold_back(&self.carry, needle);
                    if split > 0 {
                        let is_thinking = self.phase == ThinkPhase::Inside;
                        out.push((is_thinking, self.carry[..split].to_string()));
                        self.carry = self.carry[split..].to_string();
                    }
                    break;
                }
            }
        }
        out
    }

    /// 流结束时把没判定的尾巴按当前阶段补发,否则那部分字会永远丢掉。
    fn flush(&mut self) -> Vec<(bool, String)> {
        if self.carry.is_empty() {
            return Vec::new();
        }
        let rest = std::mem::take(&mut self.carry);
        vec![(self.phase == ThinkPhase::Inside, rest)]
    }
}

pub struct OpenAiStreamState {
    pub message: AssistantMessage,
    started: bool,
    text_started: bool,
    text_ended: bool,
    thinking_started: bool,
    thinking_ended: bool,
    /// `Some` 才启用内联 think 标签切分,见 [`ThinkSplitter`]。
    think: Option<ThinkSplitter>,
    /// 收到 `finish_reason` 时**先不发** `Done`,把收尾留给 `[DONE]` / 连接关闭。
    ///
    /// OpenAI 兼容端点把 usage 放在 `finish_reason` **之后**的独立分片里。
    /// 在 `finish_reason` 就合上流,等于每次都报 0 token —— 用量面板永远空着。
    /// 直接调解析器的调用方(测试、离线回放)保持原行为:它们没有"流尾部"。
    pub defer_done: bool,
    /// 流式工具调用,按 `index` 累积。
    ///
    /// OpenAI 兼容端点把一次工具调用拆到多个 chunk:`id` 和 `function.name`
    /// 通常只在首片出现,`function.arguments` 是一段跨 chunk 拼接的 JSON
    /// 字符串,直到 `finish_reason: "tool_calls"` 才拼完。不按 `index` 累积就
    /// 只能丢掉整个调用 —— 而那正好是「模型想查工作目录」这类问题的唯一
    /// 回答方式:正文为空、调用被丢,run 以「完成但什么都没产出」结束。
    tool_calls: BTreeMap<usize, ToolCallStream>,
}

/// 一次工具调用的累积态。`slot` 是它在 `message.content` 里的位置。
struct ToolCallStream {
    id: String,
    name: String,
    slot: usize,
    arguments: String,
}

impl OpenAiStreamState {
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
            text_started: false,
            text_ended: false,
            thinking_started: false,
            thinking_ended: false,
            // 只有声明了 reasoning 的模型才切内联 think 标签。宿主侧
            // (`opencot-host-core` 的 `build_port_from_registry`)按 vendor_key
            // 打开它,所以对 OpenAI / Anthropic 这些本身就不发该标签的端点,
            // 解析路径与改动前逐字节相同。
            think: model.reasoning.then(ThinkSplitter::new),
            tool_calls: BTreeMap::new(),
            defer_done: false,
        }
    }
}

/// 取**最后一个**匹配块的文本。
///
/// 收尾时用它,不能用 `content.first()`:思考段先入列时第一个块是
/// `Content::Thinking`,取第一个拿到的正文会是空的。
fn block_text(message: &AssistantMessage, pick: impl Fn(&Content) -> Option<&str>) -> String {
    message
        .content
        .iter()
        .rev()
        .find_map(|block| pick(block))
        .unwrap_or_default()
        .to_string()
}

/// 把一段内容推进 `state`,并发出对应的 Start/Delta 事件。
///
/// **追加目标是「末块类型相同就接着写,否则新开一块」**,不是 `first_mut()`
/// 也不是无脑 `last_mut()`:
///  - 写 `first_mut()`:思考段先入列时第一个块是 `Content::Thinking`,
///    正文会被追加进思考块(或反过来),推理直接漏进答案。
///  - 无脑 `last_mut()`:`前言<think>…</think>后语` 这种前后都有正文的情况,
///    "后语"会续写进思考块,`content` 顺序也错了。
///  - 用 `rposition` 找最后一个同类块:同样错,只是把前后正文并成一块,
///    `content` 变成 `[Text("prepost"), Thinking("mid")]`。
fn emit_content_piece(
    state: &mut OpenAiStreamState,
    output: &mut Vec<StreamEvent>,
    is_thinking: bool,
    piece: &str,
) {
    if piece.is_empty() {
        return;
    }
    if is_thinking {
        let index = match state.message.content.last() {
            Some(Content::Thinking { .. }) => state.message.content.len() - 1,
            _ => {
                state.message.content.push(Content::Thinking {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                });
                state.thinking_started = true;
                let index = state.message.content.len() - 1;
                output.push(StreamEvent::ThinkingStart {
                    content_index: index,
                    partial: state.message.clone(),
                });
                index
            }
        };
        if let Some(Content::Thinking { thinking, .. }) = state.message.content.get_mut(index) {
            thinking.push_str(piece);
        }
        output.push(StreamEvent::ThinkingDelta {
            content_index: index,
            delta: piece.to_string(),
            partial: state.message.clone(),
        });
    } else {
        let index = match state.message.content.last() {
            Some(Content::Text { .. }) => state.message.content.len() - 1,
            _ => {
                state.message.content.push(Content::Text {
                    text: String::new(),
                    text_signature: None,
                });
                state.text_started = true;
                let index = state.message.content.len() - 1;
                output.push(StreamEvent::TextStart {
                    content_index: index,
                    partial: state.message.clone(),
                });
                index
            }
        };
        if let Some(Content::Text { text, .. }) = state.message.content.get_mut(index) {
            text.push_str(piece);
        }
        output.push(StreamEvent::TextDelta {
            content_index: index,
            delta: piece.to_string(),
            partial: state.message.clone(),
        });
    }
}

/// 推进一片流式工具调用,首片时在 `message.content` 里占位并发出 Start。
///
/// 占位（而不是等拼完再入列）是为了让 `partial` 里始终带着「已有一个调用在
/// 进行中」的事实:下游按 `content` 的增量渲染时,看不到占位就等于看不到调用。
fn push_tool_call_fragment(
    state: &mut OpenAiStreamState,
    output: &mut Vec<StreamEvent>,
    index: usize,
    id: Option<&str>,
    name: Option<&str>,
    arguments: Option<&str>,
) {
    if !state.tool_calls.contains_key(&index) {
        let id = id
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("tool-call-{index}"));
        state.message.content.push(Content::ToolCall {
            id: id.clone(),
            name: name.unwrap_or_default().to_string(),
            arguments: BTreeMap::new(),
            thought_signature: None,
            namespace: None,
        });
        let slot = state.message.content.len() - 1;
        state.tool_calls.insert(
            index,
            ToolCallStream {
                id,
                name: name.unwrap_or_default().to_string(),
                slot,
                arguments: String::new(),
            },
        );
        output.push(StreamEvent::ToolCallStart {
            content_index: slot,
            partial: state.message.clone(),
        });
    }
    let Some(entry) = state.tool_calls.get_mut(&index) else {
        return;
    };
    // 有的端点把 `name` 也拆到后续片里;首片为空时补上,否则调用没有名字。
    if entry.name.is_empty() {
        if let Some(name) = name.filter(|value| !value.is_empty()) {
            entry.name = name.to_string();
        }
    }
    let fragment = arguments.unwrap_or_default();
    if fragment.is_empty() {
        return;
    }
    entry.arguments.push_str(fragment);
    let (slot, partial) = (entry.slot, state.message.clone());
    output.push(StreamEvent::ToolCallDelta {
        content_index: slot,
        delta: fragment.to_string(),
        partial,
    });
}

/// `finish_reason` 到达时把累积的调用定稿成 `Content::ToolCall` 并发出 End。
fn finish_tool_calls(state: &mut OpenAiStreamState, output: &mut Vec<StreamEvent>) {
    let pending = std::mem::take(&mut state.tool_calls);
    for (_index, call) in pending {
        let arguments = crate::tools::validation::stream_partial_json(&call.arguments)
            .and_then(|value| {
                value.as_object().map(|object| {
                    object
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect::<BTreeMap<_, _>>()
                })
            })
            .unwrap_or_default();
        let block = Content::ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments,
            thought_signature: None,
            namespace: None,
        };
        if let Some(slot) = state.message.content.get_mut(call.slot) {
            *slot = block.clone();
        }
        output.push(StreamEvent::ToolCallEnd {
            content_index: call.slot,
            tool_call: block,
            partial: state.message.clone(),
        });
    }
}

/// 把 OpenAI 形状的 `usage` 折进 `AssistantMessage`。
///
/// 字段名是 OpenAI 的（`prompt_tokens` / `completion_tokens`），缓存命中在
/// `prompt_tokens_details.cached_tokens`；Anthropic 风格的端点不从这里来。
/// 缺的字段保持原值：usage 可能分多片到达，后到的片只补它自己有的部分。
pub(super) fn apply_stream_usage(usage: &mut Usage, raw: &Value) {
    let number = |name: &str| raw.get(name).and_then(Value::as_u64);
    let nested = |parent: &str, name: &str| {
        raw.get(parent)
            .and_then(|value| value.get(name))
            .and_then(Value::as_u64)
    };
    if let Some(prompt) = number("prompt_tokens").or_else(|| number("input_tokens")) {
        usage.input = prompt;
    }
    if let Some(completion) = number("completion_tokens").or_else(|| number("output_tokens")) {
        usage.output = completion;
    }
    if let Some(total) = number("total_tokens") {
        usage.total_tokens = total;
    }
    if let Some(cached) = nested("prompt_tokens_details", "cached_tokens")
        .or_else(|| nested("input_tokens_details", "cached_tokens"))
        .or_else(|| number("prompt_cache_hit_tokens"))
    {
        usage.cache_read = cached;
    }
    if let Some(written) = nested("prompt_tokens_details", "cache_write_tokens")
        .or_else(|| nested("input_tokens_details", "cache_write_tokens"))
        .or_else(|| number("cache_creation_input_tokens"))
        .or_else(|| number("cache_write_input_tokens"))
    {
        usage.cache_write = written;
    }
    if let Some(reasoning) = nested("completion_tokens_details", "reasoning_tokens")
        .or_else(|| nested("output_tokens_details", "reasoning_tokens"))
    {
        usage.reasoning = Some(reasoning);
    }
    // 有的端点把缓存命中直接放在顶层。
    if usage.cache_read == 0 {
        if let Some(cached) = number("cache_read_input_tokens").or_else(|| number("cached_tokens")) {
            usage.cache_read = cached;
        }
    }
    if usage.total_tokens == 0 {
        usage.total_tokens = usage.input.saturating_add(usage.output);
    }
}

pub fn parse_chat_completion_event(
    state: &mut OpenAiStreamState,
    event: &SseEvent,
) -> Result<Vec<StreamEvent>, LlmError> {
    if event.is_done() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(&event.data)
        .map_err(|error| LlmError::Serialization(error.to_string()))?;
    // Usage arrives on its own chunk (choices empty) when
    // `stream_options.include_usage` is set, and occasionally on the final
    // choice. Read it wherever it appears, before the choice handling below
    // bails out on an empty `choices` array.
    if let Some(raw_usage) = value.get("usage").filter(|usage| !usage.is_null()) {
        apply_stream_usage(&mut state.message.usage, raw_usage);
    }
    let was_started = state.started;
    if !state.started {
        state.started = true;
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            state.message.response_id = Some(id.to_string());
        }
    }

    let mut output = Vec::new();
    if !state.started {
        return Ok(output);
    }
    if output.is_empty() && state.message.response_id.is_none() {
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            state.message.response_id = Some(id.to_string());
        }
    }

    if !was_started {
        output.push(StreamEvent::Start {
            partial: state.message.clone(),
        });
    }

    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    if let Some(delta) = choice.and_then(|choice| choice.get("delta")) {
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            match state.think.as_mut() {
                // 声明了 reasoning 的模型:切出内联 think 标签。
                Some(splitter) => {
                    for (is_thinking, piece) in splitter.feed(text) {
                        emit_content_piece(state, &mut output, is_thinking, &piece);
                    }
                }
                None => emit_content_piece(state, &mut output, false, text),
            }
        }
        // 工具调用与正文在同一条 `delta` 里并行到达,不是二选一:一个 chunk
        // 可以既带 content 又带 tool_calls。只读 content 就是今天「模型选择
        // 调工具时整轮输出消失」的原因。
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let function = call.get("function");
                push_tool_call_fragment(
                    state,
                    &mut output,
                    index,
                    call.get("id").and_then(Value::as_str),
                    function.and_then(|value| value.get("name")).and_then(Value::as_str),
                    function
                        .and_then(|value| value.get("arguments"))
                        .and_then(Value::as_str),
                );
            }
        }
        // 少数端点走 `function_call`（单调用、无 index）。同一个累积器,index 0。
        if let Some(call) = delta.get("function_call") {
            push_tool_call_fragment(
                state,
                &mut output,
                0,
                call.get("id").and_then(Value::as_str),
                call.get("name").and_then(Value::as_str),
                call.get("arguments").and_then(Value::as_str),
            );
        }
    }

    if let Some(finish_reason) = choice
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
    {
        let reason = match finish_reason {
            "length" => StopReason::Length,
            "tool_calls" | "function_call" => StopReason::ToolUse,
            "error" => StopReason::Error,
            _ => StopReason::Stop,
        };
        state.message.raw_stop_reason = Some(finish_reason.to_string());
        // 收尾:工具调用必须在 `Done` 之前定稿,否则 `Done` 携带的 message 里
        // 只有占位块、没有参数,runner 侧等于「调用了一个没有参数的函数」。
        finish_tool_calls(state, &mut output);
        // 收尾:把还没判定的尾部按当前阶段补发。没有这一步,最后一个 delta
        // 末尾那几字符会随 carry 一起被丢掉。
        if let Some(splitter) = state.think.as_mut() {
            for (is_thinking, piece) in splitter.flush() {
                emit_content_piece(state, &mut output, is_thinking, &piece);
            }
        }
        if state.thinking_started && !state.thinking_ended {
            state.thinking_ended = true;
            output.push(StreamEvent::ThinkingEnd {
                content_index: state.message.content.len().saturating_sub(1),
                content: block_text(&state.message, |c| match c {
                    Content::Thinking { thinking, .. } => Some(thinking.as_str()),
                    _ => None,
                }),
                partial: state.message.clone(),
            });
        }
        if state.text_started && !state.text_ended {
            state.text_ended = true;
            // 不能再用 `content.first()`:思考段会先入列,第一个块可能是
            // `Content::Thinking`,取到的正文会是空的。
            output.push(StreamEvent::TextEnd {
                content_index: state.message.content.len().saturating_sub(1),
                content: block_text(&state.message, Content::text),
                partial: state.message.clone(),
            });
        }
        state.message.stop_reason = reason.clone();
        if matches!(reason, StopReason::Error | StopReason::Aborted) {
            output.push(StreamEvent::Error {
                reason,
                error: state.message.clone(),
            });
        } else if !state.defer_done {
            output.push(StreamEvent::Done {
                reason,
                message: state.message.clone(),
            });
        }
    }
    Ok(output)
}

// ---------------------------------------------------------------------------
// Real HTTP streaming executor
// ---------------------------------------------------------------------------

/// Default connect/read timeout used by the executor when the caller
/// does not supply one.
pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(60);

/// Resolve the URL for the `/v1/chat/completions` endpoint, taking the
/// provider-defined `base_url` into account.
pub fn chat_completion_url(model: &Model) -> Result<String, LlmError> {
    if model.base_url.is_empty() {
        return Err(LlmError::InvalidRequest(format!(
            "model '{}' has no base_url configured",
            model.id
        )));
    }
    let base = model.base_url.trim_end_matches('/');
    Ok(format!("{base}/chat/completions"))
}

/// Build the standard header set for an OpenAI-compatible request:
/// `Authorization: Bearer <key>` (unless `key` is empty), `Content-Type`,
/// plus any per-model overrides from `model.headers`.
pub fn build_headers(
    api_key: Option<&str>,
    model: &Model,
) -> Result<BTreeMap<String, String>, LlmError> {
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        headers.insert("authorization".into(), format!("Bearer {key}"));
    }
    if let Some(extra) = &model.headers {
        for (name, value) in extra {
            headers.insert(name.clone(), value.clone());
        }
    }
    Ok(headers)
}

/// Construct a single-use `reqwest::Client` for stream execution.
/// Using a fresh client per call keeps cancellation / timeout simple
/// and avoids sharing state between providers.
fn build_http_client(timeout: Duration, account: bool) -> Result<reqwest::Client, LlmError> {
    let mut builder = reqwest::Client::builder();
    if account {
        builder = builder.no_proxy().redirect(reqwest::redirect::Policy::none());
    }
    builder
        .connect_timeout(timeout)
        .build()
        .map_err(|error| LlmError::Transport(error.to_string()))
}

// The OpenCoT gateway rejects a busy account before submitting this
// generation to the model. Other 409s, broken connections and partial
// streams are ambiguous and must never be replayed here.
fn account_busy(body: &str) -> bool {
    body.len() <= 512
        && serde_json::from_str::<Value>(body).is_ok_and(|v| {
            v == json!({"error": {"code": 409, "message": "busy or inactive"}})
        })
}

async fn send_account_request(
    request: reqwest::RequestBuilder,
    account: bool,
    budget: Duration,
) -> Result<Result<reqwest::Response, (reqwest::StatusCode, String)>, reqwest::Error> {
    let start = tokio::time::Instant::now();
    let mut attempts = [250, 500, 1000, 2000, 3000, 4000, 4000, 4000, 4000].into_iter();
    let mut next = request;
    loop {
        let backup = if account { next.try_clone() } else { None };
        let response = next.send().await?;
        let status = response.status();
        if status.is_success() {
            return Ok(Ok(response));
        }
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("<failed to read body: {error}>"));
        if status == reqwest::StatusCode::CONFLICT && account_busy(&body) {
            if let (Some(retry), Some(delay)) = (backup, attempts.next()) {
                let wait = Duration::from_millis(delay);
                if start.elapsed() + wait < budget {
                    tokio::time::sleep(wait).await;
                    next = retry;
                    continue;
                }
            }
        }
        return Ok(Err((status, body)));
    }
}

#[cfg(test)]
mod account_contention {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // A second request gets 200. If non-eligible conflicts are retried the
    // test will observe success instead of the original rejection.
    async fn exercise(account: bool, body: &'static str, budget: Duration) -> bool {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            let mut requests = 0;
            while std::time::Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut packet = [0; 4096];
                let mut used = 0;
                while !packet[..used].ends_with(b"fixture") {
                    let n = stream.read(&mut packet[used..]).unwrap();
                    if n == 0 {
                        return requests;
                    }
                    used += n;
                }
                requests += 1;
                let (status, payload) = if requests == 1 {
                    ("409 Conflict", body)
                } else {
                    ("200 OK", "done")
                };
                write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
                if requests == 2 {
                    break;
                }
            }
            requests
        });
        let client = build_http_client(Duration::from_secs(3), true).unwrap();
        let response = send_account_request(client.post(&url).body("fixture"), account, budget)
            .await
            .unwrap();
        // Wake the listener on paths that deliberately sent no retry.
        if response.is_err() {
            let address = reqwest::Url::parse(&url).unwrap();
            drop(std::net::TcpStream::connect(("127.0.0.1", address.port().unwrap())).unwrap());
        }
        let count = server.join().unwrap();
        match response {
            Ok(r) => {
                assert_eq!(r.status(), 200);
                assert_eq!(count, 2);
                true
            }
            Err((code, message)) => {
                assert_eq!(code, 409);
                assert_eq!(message, body);
                assert_eq!(count, 1);
                false
            }
        }
    }

    #[tokio::test]
    async fn retries_only_the_account_preflight_conflict_with_time_remaining() {
        let busy = r#"{"error":{"code":409,"message":"busy or inactive"}}"#;
        let budget = Duration::from_secs(3);
        assert!(exercise(true, busy, budget).await);
        assert!(!exercise(false, busy, budget).await);
        assert!(!exercise(true, busy, Duration::ZERO).await);
        assert!(!exercise(true, r#"{"error":{"code":409,"message":"other"}}"#, budget).await);
    }
}

/// Drive an OpenAI-compatible chat completion stream against `model`.
///
/// * `api_key` is forwarded as `Authorization: Bearer <key>`.
/// * `extra_headers` are merged on top of the model headers and the
///   `Authorization` line. Header names are normalised to lowercase.
/// * `signal` aborts the underlying HTTP call as soon as it fires.
/// * `timeout` bounds the total time spent waiting on the response.
///
/// Returns an [`LlmStream`] immediately; events are pushed
/// asynchronously on a tokio task. The returned stream's terminal
/// event is `StreamEvent::Done` on success, `StreamEvent::Error` on
/// transport / protocol failure (and on cancel).
pub fn stream_chat_completion(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    let url = chat_completion_url(model)?;
    let payload = build_chat_completion_request(&request)?;
    let mut headers = build_headers(api_key, model)?;
    for (name, value) in extra_headers {
        headers.insert(name.clone(), value.clone());
    }

    let (controller, stream) = StreamController::channel();
    let timeout = timeout.unwrap_or(DEFAULT_HTTP_TIMEOUT);
    let account = model.provider.as_str() == "opencot-account";
    let retry_busy = account && url == "https://dev.opencot.ai/v1/chat/completions";
    let client = build_http_client(timeout, account)?;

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
    // composed = caller ∪ watchdog; either aborts the underlying HTTP call.
    let composed = idle_signal(Some(cancel.clone()), &watchdog);
    let model_for_task = model.clone();
    let controller_for_task = controller;

    tokio::spawn(async move {
        if cancel.is_cancelled() {
            let message = AssistantMessage {
                role: AssistantRole::Assistant,
                content: Vec::new(),
                api: model_for_task.api.clone(),
                provider: model_for_task.provider.clone(),
                model: model_for_task.id.clone(),
                response_model: None,
                response_id: None,
                provider_thinking_level: None,
                diagnostics: None,
                usage: Default::default(),
                stop_reason: StopReason::Aborted,
                deferred: None,
                error_message: Some("aborted before send".to_string()),
                raw_stop_reason: None,
                end_turn: None,
                timestamp: 0,
            };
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
            outcome = send_account_request(http_request, retry_busy, timeout) => match outcome {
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

        let response = match response {
            Ok(response) => response,
            Err((status, body)) => {
                /*
                 * 失败也要留痕。
                 *
                 * 只记 `done` 的 trace 在排查"某个模型永远没有回复"时是瞎的：流没结束就
                 * 不会有 `done`，于是 trace 里只剩一串 request —— 看不到是 4xx、超时还是
                 * 连接断了。这一行就是那条缺失的证据。
                 */
                if let Ok(trace_file) = std::env::var("OPENCOT_LLM_TRACE_FILE") {
                    if !trace_file.is_empty() {
                        use std::io::Write as _;
                        if let Ok(mut file) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&trace_file)
                        {
                            let head: String = body.chars().take(200).collect();
                            let _ = writeln!(
                                file,
                                "stream-error status={} model={} body={}",
                                status.as_u16(),
                                model_for_task.id,
                                head.replace('\n', " "),
                            );
                        }
                    }
                }
                let mut message = empty_message(&model_for_task);
                message.error_message = Some(format!("HTTP {}: {}", status.as_u16(), body));
                controller_for_task.finish(StreamEvent::Error {
                    reason: StopReason::Error,
                    error: message,
                });
                return;
            }
        };

        let mut state = OpenAiStreamState::new(&model_for_task);
        // The HTTP path has somewhere to put the tail of the stream, so it
        // waits for `[DONE]` (or the closed connection) before closing out.
        // That is the only way to see the usage chunk, which OpenAI-compatible
        // endpoints send *after* the chunk carrying `finish_reason` — closing
        // on `finish_reason` would report every run as costing zero.
        state.defer_done = true;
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
                        // Drain complete SSE events from the buffer.
                        loop {
                            let (events, rest) = take_sse_events(&buffer);
                            if events.is_empty() {
                                break;
                            }
                            buffer = rest;
                            for event in events {
                                if event.is_done() {
                                    // [DONE] marker: close out the stream.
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
                                match parse_chat_completion_event(&mut state, &event) {
                                    Ok(events) => {
                                        for event in events {
                                            let is_terminal = matches!(
                                                event,
                                                StreamEvent::Done { .. } | StreamEvent::Error { .. }
                                            );
                                            if is_terminal {
                                                controller_for_task.finish(event);
                                                return;
                                            } else {
                                                let _ = controller_for_task.push(event);
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        let mut message = state.message.clone();
                                        message.stop_reason = StopReason::Error;
                                        message.error_message =
                                            Some(format!("SSE parse error: {error}"));
                                        controller_for_task.finish(StreamEvent::Error {
                                            reason: StopReason::Error,
                                            error: message,
                                        });
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(error)) => {
                        let mut message = state.message.clone();
                        message.stop_reason = StopReason::Error;
                        message.error_message =
                            Some(format!("stream read error: {error}"));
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
                        // Server closed the connection. If we never saw a
                        // terminal event, synthesise Done.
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

/// Build an empty assistant message stamped with the model's identity.
/// Used for transport errors that happen before any chunk arrives.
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

/// Split a raw SSE buffer into complete events plus the leftover that
/// hasn't terminated with a blank line yet. SSE events are separated
/// by a blank line (`\n\n`; line-end `CRLF` is normalised first).
fn take_sse_events(buffer: &str) -> (Vec<SseEvent>, String) {
    // Normalise line terminators: SSE over the wire uses CRLF, but we
    // accept either. Strip trailing \r so `\r\n\r\n` collapses to
    // `\n\n` for splitting.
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
