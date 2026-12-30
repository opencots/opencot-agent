// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    agent::{
        config::AgentConfig,
        state::{RunState, RunStatus},
        types::{
            LlmEvent, LlmRequest, PendingAgentEvent, ToolCallRequest, ToolDefinition, ToolResult,
            ToolScope,
        },
    },
    background::summarizer::{BackgroundSummarizer, SummarizerConfig},
    context::{
        compaction::{fit_live_window, token_cost, CompactionMetadata},
        messages::AgentMessage,
    },
    error::{AgentError, AgentResult},
    ports::{EventSink, LlmPort, RunStore, ToolPort},
    runtime::checkpoint::RunCheckpoint,
    runtime::error_policy::{ErrorCode, ErrorPolicy},
    runtime::response_accumulator::{AssistantResponse, ResponseAccumulator},
};
use futures_util::StreamExt;
use opencot_protocol::{EventEnvelope, EventId, EventType, ResponseId, ToolInvocationId};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    Completed { messages: Vec<AgentMessage> },
    Cancelled,
    Failed,
    Suspended { status: RunStatus },
}

#[derive(Debug, Clone, Default)]
struct RecoveryState {
    response_id: Option<ResponseId>,
    generation: u64,
    partial_response: Option<AssistantResponse>,
    completed_tool_calls: Vec<ToolInvocationId>,
    context_messages: Option<Vec<AgentMessage>>,
    compaction: Option<CompactionMetadata>,
}

impl RecoveryState {
    fn from_checkpoint(checkpoint: Option<&RunCheckpoint>) -> Self {
        checkpoint
            .map(|checkpoint| Self {
                response_id: checkpoint.response_id.clone(),
                generation: checkpoint.generation,
                partial_response: checkpoint.partial_response.clone(),
                completed_tool_calls: checkpoint.completed_tool_calls.clone(),
                context_messages: checkpoint.context_messages.clone(),
                compaction: checkpoint.compaction.clone(),
            })
            .unwrap_or_default()
    }
}

/// Append a message to the transcript, and to the provider projection if one
/// exists.
///
/// `messages` is the full transcript; `recovery.context_messages` is the folded
/// view the provider is actually sent. Once a fold has happened the two stop
/// being the same list, and every message the conversation adds afterwards has
/// to reach **both**: the projection without this round's tool result is a
/// model answering blind, and a projection left frozen at the fold is what made
/// the runner re-summarise the entire transcript on every single round — a
/// provider call each time and a brand-new summary over the old one.
fn push_message(
    messages: &mut Vec<AgentMessage>,
    recovery: &mut RecoveryState,
    message: AgentMessage,
) {
    if let Some(projected) = recovery.context_messages.as_mut() {
        projected.push(message.clone());
    }
    messages.push(message);
}

// The local owner host can end a work turn without submitting the refusal
// to a provider. Never interpret model arguments or free-form text as a
// decision. Only the broker's structured result can stop this run.
fn owner_receipt(run: &str, tool: &str, output: &serde_json::Value) -> Option<&'static str> {
    if !run.starts_with("work-")
        || !tool.starts_with("work_")
        || output["ok"] != false
        || output["ownerStop"] != true
    {
        return None;
    }
    match output["reason"].as_str()? {
        "denied" => Some("已拒绝本次操作。该步骤未执行，后续步骤已停止。"),
        "deferred" => Some("已暂存本次文件操作，尚未执行。可在 24 小时内重新核对。"),
        "expired" => Some("本次审批已过期，该步骤未执行。如需继续，请重新发起任务。"),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn owner_receipt_requires_a_work_run_and_explicit_host_result() {
    let denied = json!({"ok": false, "reason": "denied", "ownerStop": true});
    assert!(owner_receipt("work-example", "work_create", &denied).is_some());
    assert!(owner_receipt("other", "work_create", &denied).is_none());
    assert!(owner_receipt("work-example", "other", &denied).is_none());
    assert!(owner_receipt("work-example", "work_create", &json!({"reason": "denied"})).is_none());
    assert!(owner_receipt("work-example", "work_create", &json!({"ok": true, "data": denied})).is_none());
}

/// The threshold starts a fold. The hard ceiling decides whether we can send
/// the request. Neither applies when the host explicitly manages the context.
#[derive(Clone, Copy)]
struct WindowBudget {
    limit: usize,
    overhead: usize,
    trigger: usize,
}

impl WindowBudget {
    fn new(request: &LlmRequest, tools: &[ToolDefinition], fallback: usize) -> Self {
        let limit = request.settings.context_budget.map(|v| v as usize).unwrap_or(fallback);
        let ratio = request.settings.auto_compact_at.unwrap_or(0.9).clamp(0.1, 1.0);
        let tool_bytes = if tools.is_empty() || limit == 0 {
            0
        } else {
            serde_json::to_vec(tools).map(|b| b.len()).unwrap_or_default()
        };
        let system_bytes = request.settings.system_prompt.as_ref().map_or(0, String::len);
        let overhead = (system_bytes + tool_bytes).div_ceil(4);
        let trigger = ((limit as f64 * ratio) as usize).saturating_sub(overhead);
        Self { limit, overhead, trigger }
    }

    fn ceiling(self) -> usize {
        self.limit.saturating_sub(self.overhead)
    }
}

pub struct AgentRunner {
    llm: Arc<dyn LlmPort>,
    tools: Arc<dyn ToolPort>,
    store: Arc<dyn RunStore>,
    sink: Arc<dyn EventSink>,
    config: AgentConfig,
}

impl AgentRunner {
    pub fn new(
        llm: Arc<dyn LlmPort>,
        tools: Arc<dyn ToolPort>,
        store: Arc<dyn RunStore>,
        sink: Arc<dyn EventSink>,
        config: AgentConfig,
    ) -> Self {
        Self {
            llm,
            tools,
            store,
            sink,
            config,
        }
    }

    pub async fn run(
        &self,
        request: LlmRequest,
        cancel: CancellationToken,
    ) -> AgentResult<RunOutcome> {
        let snapshot = self.store.load(&request.run_id).await?;
        if snapshot.status.is_terminal() {
            return Err(AgentError::Message(format!(
                "run {} is already terminal",
                request.run_id
            )));
        }

        let checkpoint = snapshot.checkpoint.clone();
        let mut messages = checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.messages.clone())
            .unwrap_or_else(|| request.messages.clone());
        let mut pending_tool_calls = checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.pending_tool_calls.clone())
            .unwrap_or_default();
        let mut recovery = RecoveryState::from_checkpoint(checkpoint.as_ref());
        pending_tool_calls.retain(|call| {
            !recovery
                .completed_tool_calls
                .iter()
                .any(|completed| completed == &call.invocation_id)
        });
        let mut state = RunState::new(snapshot.status);
        let mut last_event_id = checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.last_event_id.clone());
        let mut delta_index = messages
            .iter()
            .filter(|message| matches!(message, AgentMessage::Assistant { .. }))
            .count();
        let mut empty_response_retries = 0usize;

        if cancel.is_cancelled() {
            return self
                .cancel(
                    &request,
                    &mut state,
                    &messages,
                    pending_tool_calls,
                    &recovery,
                    &mut last_event_id,
                )
                .await;
        }

        match snapshot.status {
            RunStatus::Interrupted => {
                state.transition_to(RunStatus::Running)?;
                self.store
                    .transition(&request.run_id, RunStatus::Running)
                    .await?;
                last_event_id = Some(
                    self.emit(&request, EventType::RunStarted, json!({"resumed": true}))
                        .await?
                        .event_id,
                );
            }
            RunStatus::Accepted => {
                self.emit(&request, EventType::RunAccepted, json!({}))
                    .await?;
                state.transition_to(RunStatus::Running)?;
                self.store
                    .transition(&request.run_id, RunStatus::Running)
                    .await?;
                last_event_id = Some(
                    self.emit(&request, EventType::RunStarted, json!({}))
                        .await?
                        .event_id,
                );
            }
            RunStatus::WaitingApproval | RunStatus::WaitingQuestion | RunStatus::WaitingTool => {
                state.transition_to(RunStatus::Running)?;
                self.store
                    .transition(&request.run_id, RunStatus::Running)
                    .await?;
            }
            RunStatus::Running => {}
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled => {
                return Err(AgentError::Message(format!(
                    "run {} is already terminal",
                    request.run_id
                )));
            }
        }

        // One round past the tool budget, with the tools removed.
        //
        // A model that calls tools on every round reaches `max_tool_rounds`
        // without ever writing anything, and the run then fails with no text in
        // it — the user sees a turn that produced nothing and a reason they
        // cannot act on. Taking the tools away for the last round forces the
        // model to say what it has: the answer, or an honest "this is where I got
        // stuck". Either beats silence.
        let tool_rounds = self.config.max_tool_rounds;
        let mut round = 0;
        'rounds: while round <= tool_rounds {
            if cancel.is_cancelled() {
                return self
                    .cancel(
                        &request,
                        &mut state,
                        &messages,
                        Vec::new(),
                        &recovery,
                        &mut last_event_id,
                    )
                    .await;
            }

            let answer_round = round == tool_rounds && pending_tool_calls.is_empty();
            let calls = if pending_tool_calls.is_empty() {
                // Only offer tools when the model can use them. None keeps
                // the historical behaviour (a caller that says nothing gets
                // tools); Some(false) comes from the provider's capability
                // record and must actually strip them from the request.
                let tools = if answer_round || request.settings.supports_tools == Some(false) {
                    Vec::new()
                } else {
                    self.tools
                        .list(&ToolScope {
                            session_id: Some(request.session_id.clone()),
                            run_id: Some(request.run_id.clone()),
                        })
                        .await?
                };
                let mut budget = WindowBudget::new(&request, &tools, self.config.max_context_tokens);
                let calibration = super::budget::Mode::current();
                let group = if calibration == super::budget::Mode::Off {
                    None
                } else {
                    self.llm.budget_group(request.model.as_deref())
                };
                let original_overhead = budget.overhead;
                let mut estimate = (calibration != super::budget::Mode::Off).then(|| {
                    // A resumed or already folded turn must be scored against its projection,
                    // never a full transcript containing images and tools we no longer send.
                    super::budget::Estimate::measure(
                        self.store.as_ref(), calibration, group, &request,
                        recovery.context_messages.as_deref().unwrap_or(&messages),
                        &tools, budget.limit,
                    )
                });
                if let Some(measurement) = &estimate {
                    let extra = measurement.extra_headroom();
                    budget.trigger = budget.trigger.saturating_sub(extra);
                    budget.overhead = budget.overhead.saturating_add(extra);
                }
                let folded = self
                    .compact_context(
                        &request,
                        &messages,
                        budget,
                        &mut recovery,
                        &mut last_event_id,
                        "context_budget",
                        &cancel,
                    )
                    .await?;
                if let Some(projection) = &folded {
                    if estimate.is_some() {
                        estimate = Some(super::budget::Estimate::measure(
                            self.store.as_ref(), calibration, group, &request,
                            projection, &tools, budget.limit,
                        ));
                    }
                }
                let provider_messages = folded
                    .or_else(|| recovery.context_messages.clone())
                    .unwrap_or_else(|| messages.clone());
                if cancel.is_cancelled() {
                    return self.cancel(
                        &request, &mut state, &messages, Vec::new(), &recovery, &mut last_event_id,
                    ).await;
                }
                if budget.limit > 0 && token_cost(&provider_messages).saturating_add(original_overhead) > budget.limit {
                    let error = AgentError::Message(format!(
                        "context window too small to preserve the current request and tool receipts \
                         (budget {}, system and tools ~{}). Shorten the input, reduce tools or increase the budget.",
                        budget.limit, original_overhead,
                    ));
                    self.fail(
                        &request, &mut state, &messages, Vec::new(), &recovery,
                        &mut last_event_id, error.to_string(),
                    ).await?;
                    return Err(error);
                }
                let llm_request = LlmRequest {
                    session_id: request.session_id.clone(),
                    lane_id: request.lane_id.clone(),
                    run_id: request.run_id.clone(),
                    messages: provider_messages,
                    tools,
                    model: request.model.clone(),
                    settings: request.settings.clone(),
                };
                // Measure before moving the exact folded request to the provider.
                // The newly generated answer must not count towards input tokens.
                let accounting = context_accounting(&llm_request, &llm_request.messages);
                if estimate.as_ref().is_some_and(|value| value.too_large()) {
                    let error = AgentError::Message(
                        "context window too small to preserve the current request and output reserve. Split the input into smaller messages.".into(),
                    );
                    self.fail(
                        &request, &mut state, &messages, Vec::new(), &recovery,
                        &mut last_event_id, error.to_string(),
                    ).await?;
                    return Err(error);
                }
                let mut stream = match self.llm.stream(llm_request, cancel.clone()).await {
                        Ok(stream) => stream,
                        Err(error) => {
                            if ErrorPolicy::default().classify(&error).code
                                == ErrorCode::ContextOverflow
                                && recovery.compaction.is_none()
                                && self
                                    .compact_context(
                                        &request,
                                        &messages,
                                        budget,
                                        &mut recovery,
                                        &mut last_event_id,
                                        "provider_context_overflow",
                                        &cancel,
                                    )
                                    .await?
                                    .is_some() || cancel.is_cancelled()
                            {
                                continue 'rounds;
                            }
                            self.fail(
                                &request,
                                &mut state,
                                &messages,
                                Vec::new(),
                                &recovery,
                                &mut last_event_id,
                                error.to_string(),
                            )
                            .await?;
                            return Err(error);
                        }
                    };

                let mut accumulator = ResponseAccumulator::default();
                let mut verified_debit = None;
                let mut calls = Vec::new();
                recovery.generation = recovery.generation.saturating_add(1);
                recovery.response_id = Some(ResponseId::new(format!(
                    "{}-response-{}",
                    request.run_id, recovery.generation
                )));
                recovery.partial_response = None;
                while let Some(item) = tokio::select! {
                    _ = cancel.cancelled() => {
                        return self
                            .cancel(
                                &request,
                                &mut state,
                                &messages,
                                calls,
                                &recovery,
                                &mut last_event_id,
                            )
                            .await;
                    }
                    item = stream.next() => item
                } {
                    let event = match item {
                        Ok(event) => event,
                        Err(error) => {
                            if ErrorPolicy::default().classify(&error).code
                                == ErrorCode::ContextOverflow
                                && recovery.compaction.is_none()
                                && calls.is_empty()
                                && recovery.partial_response.is_none()
                                && self
                                    .compact_context(
                                        &request,
                                        &messages,
                                        budget,
                                        &mut recovery,
                                        &mut last_event_id,
                                        "provider_context_overflow",
                                        &cancel,
                                    )
                                    .await?
                                    .is_some() || cancel.is_cancelled()
                            {
                                continue 'rounds;
                            }
                            self.fail(
                                &request,
                                &mut state,
                                &messages,
                                calls.clone(),
                                &recovery,
                                &mut last_event_id,
                                error.to_string(),
                            )
                            .await?;
                            return Err(error);
                        }
                    };

                    match event {
                        LlmEvent::TextDelta { ref text } => {
                            accumulator.apply(LlmEvent::TextDelta { text: text.clone() });
                            last_event_id = Some(
                                self.emit(
                                    &request,
                                    EventType::AssistantDelta,
                                    json!({
                                        "text": text,
                                        "deltaIndex": delta_index,
                                        "responseId": recovery.response_id,
                                        "generation": recovery.generation,
                                    }),
                                )
                                .await?
                                .event_id,
                            );
                            delta_index += 1;
                            recovery.partial_response = Some(accumulator.snapshot());
                            self.save_checkpoint(
                                &request,
                                RunStatus::Running,
                                &messages,
                                calls.clone(),
                                &recovery,
                                last_event_id.clone(),
                            )
                            .await?;
                        }
                        LlmEvent::ThinkingDelta { ref text } => {
                            accumulator.apply(LlmEvent::ThinkingDelta { text: text.clone() });
                            last_event_id = Some(
                                self.emit(
                                    &request,
                                    EventType::AssistantDelta,
                                    json!({
                                        "thinking": text,
                                        "deltaIndex": delta_index,
                                        "responseId": recovery.response_id,
                                        "generation": recovery.generation,
                                    }),
                                )
                                .await?
                                .event_id,
                            );
                            delta_index += 1;
                            recovery.partial_response = Some(accumulator.snapshot());
                            self.save_checkpoint(
                                &request,
                                RunStatus::Running,
                                &messages,
                                calls.clone(),
                                &recovery,
                                last_event_id.clone(),
                            )
                            .await?;
                        }
                        LlmEvent::Usage { usage, account_debit } => {
                            verified_debit = account_debit;
                            // Accounting only: it changes nothing about the turn,
                            // so it is folded into the accumulator and reported
                            // once the round finishes.
                            accumulator.apply(LlmEvent::Usage { usage, account_debit: None });
                        }
                        LlmEvent::ToolCall { request: mut call } => {
                            call.permission_mode = request.settings.permission_mode;
                            calls.push(call.clone());
                            accumulator.apply(LlmEvent::ToolCall { request: call });
                            recovery.partial_response = Some(accumulator.snapshot());
                            self.save_checkpoint(
                                &request,
                                RunStatus::Running,
                                &messages,
                                calls.clone(),
                                &recovery,
                                last_event_id.clone(),
                            )
                            .await?;
                        }
                        LlmEvent::Completed => break,
                    }
                }
                let response = accumulator.finish();
                recovery.partial_response = None;
                // Captured before the call list is taken out of the response.
                let usage = response.usage;
                let calls = response.tool_calls;
                // The answer round is sent without tools, so any call it names
                // is ignored rather than executed: recording it would leave an
                // assistant message whose calls have no results, and the next
                // turn's provider request would be rejected for it.
                let recorded_calls = if answer_round { Vec::new() } else { calls.clone() };
                let response_empty =
                    response.content.is_empty() && response.thinking.is_empty() && calls.is_empty();
                if response_empty && empty_response_retries < 1 {
                    empty_response_retries += 1;
                    continue;
                }
                if !response.content.is_empty()
                    || !response.thinking.is_empty()
                    || !recorded_calls.is_empty()
                {
                    push_message(
                        &mut messages,
                        &mut recovery,
                        AgentMessage::assistant_with_thinking_and_tool_calls(
                            response.content.clone(),
                            response.thinking.clone(),
                            recorded_calls.clone(),
                        ),
                    );
                    let mut payload = json!({
                        "text": response.content,
                        "thinking": response.thinking,
                        "toolCalls": recorded_calls,
                        // Why this round had no tools, when it did not.
                        "answerRound": answer_round,
                        "ignoredToolCalls": if answer_round { calls.len() } else { 0 },
                        "responseId": recovery.response_id,
                        "generation": recovery.generation,
                        // What the round cost, as the provider reported it.
                        "usage": {
                            "inputTokens": usage.input,
                            "outputTokens": usage.output,
                            "cacheReadTokens": usage.cache_read,
                            "cacheWriteTokens": usage.cache_write,
                            "reasoningTokens": usage.reasoning,
                            "totalTokens": usage.total,
                        },
                        // What the request was made of, measured in bytes.
                        // The system prompt's slices come from the host
                        // (they are only knowable before it is joined);
                        // tools and messages are measured here, where
                        // they are still separate values.
                        "context": accounting,
                        "budget": estimate.map(|measurement| measurement.finish(usage)),
                    });
                    if let Some(receipt) = verified_debit {
                        payload["accountDebit"] = receipt;
                    }
                    last_event_id = Some(
                        self.emit(
                            &request,
                            EventType::AssistantCompleted,
                            payload,
                        )
                        .await?
                        .event_id,
                    );
                }
                // Nothing came back on the round that had no tools to reach for.
                // Say *that*, instead of the bare "max turns exceeded" the user
                // cannot act on.
                if answer_round
                    && response.content.trim().is_empty()
                    && response.thinking.trim().is_empty()
                {
                    self.fail(
                        &request,
                        &mut state,
                        &messages,
                        Vec::new(),
                        &recovery,
                        &mut last_event_id,
                        format!(
                            "the model used all {tool_rounds} tool rounds without answering and \
                             returned no text once the tools were removed"
                        ),
                    )
                    .await?;
                    return Ok(RunOutcome::Failed);
                }
                recorded_calls
            } else {
                std::mem::take(&mut pending_tool_calls)
            };

            let calls = calls
                .into_iter()
                .filter(|call| {
                    !recovery
                        .completed_tool_calls
                        .iter()
                        .any(|completed| completed == &call.invocation_id)
                })
                .collect::<Vec<_>>();

            let calls = calls
                .into_iter()
                .map(|mut call| {
                    call.permission_mode = request.settings.permission_mode;
                    call
                })
                .collect::<Vec<_>>();
            if calls.is_empty() {
                return self.complete(&request, messages, &recovery).await;
            }

            state.transition_to(RunStatus::WaitingTool)?;
            self.store
                .transition(&request.run_id, RunStatus::WaitingTool)
                .await?;

            for (index, mut call) in calls.iter().cloned().enumerate() {
                call.permission_mode = request.settings.permission_mode;
                let remaining_calls = calls[index..].to_vec();
                if cancel.is_cancelled() {
                    return self
                        .cancel(
                            &request,
                            &mut state,
                            &messages,
                            remaining_calls,
                            &recovery,
                            &mut last_event_id,
                        )
                        .await;
                }

                let invocation_id = call.invocation_id.clone();
                let tool_name = call.tool_name.clone();
                last_event_id = Some(
                    self.emit(
                        &request,
                        EventType::ToolRequested,
                        json!({
                            "toolName": call.tool_name,
                            "invocationId": call.invocation_id,
                            // 参数要随事件走：它就是界面能说出"正在跑哪条命令"的唯一来源。
                            // 少了它，运行中的那一行只剩下工具名 + 秒数（实测界面显示成
                            // `run_in_terminal {}`），而一条慢命令正在干什么仍然不可见。
                            // 投影层（event_log/projection.rs）本来就在读 `arguments`。
                            "arguments": call.arguments
                        }),
                    )
                    .await?
                    .event_id,
                );
                self.save_checkpoint(
                    &request,
                    RunStatus::WaitingTool,
                    &messages,
                    remaining_calls.clone(),
                    &recovery,
                    last_event_id.clone(),
                )
                .await?;
                last_event_id = Some(
                    self.emit(
                        &request,
                        EventType::ToolStarted,
                        json!({"invocationId": invocation_id}),
                    )
                    .await?
                    .event_id,
                );
                self.save_checkpoint(
                    &request,
                    RunStatus::WaitingTool,
                    &messages,
                    remaining_calls.clone(),
                    &recovery,
                    last_event_id.clone(),
                )
                .await?;

                let result = match self.tools.invoke(call, cancel.clone()).await {
                    Ok(result) => result,
                    Err(AgentError::Cancelled) if cancel.is_cancelled() => {
                        return self
                            .cancel(
                                &request,
                                &mut state,
                                &messages,
                                remaining_calls,
                                &recovery,
                                &mut last_event_id,
                            )
                            .await;
                    }
                    Err(error) => ToolResult::error(invocation_id, error.to_string()),
                };
                let receipt = owner_receipt(request.run_id.as_str(), &tool_name, &result.output);
                if let Some((status, operation_id)) = result.pending_operation() {
                    let waiting_status = match status.as_str() {
                        "approval_required" => RunStatus::WaitingApproval,
                        "question_required" => RunStatus::WaitingQuestion,
                        _ => {
                            return Err(AgentError::Message(format!(
                                "unknown pending operation status: {status}"
                            )))
                        }
                    };
                    state.transition_to(waiting_status)?;
                    self.store
                        .transition(&request.run_id, waiting_status)
                        .await?;
                    let event_type = match waiting_status {
                        RunStatus::WaitingApproval => EventType::ApprovalRequested,
                        RunStatus::WaitingQuestion => EventType::QuestionRequested,
                        _ => unreachable!(),
                    };
                    last_event_id = Some(
                        self.emit(
                            &request,
                            event_type,
                            json!({
                                "operationId": operation_id,
                                "invocationId": result.invocation_id,
                                "output": result.output,
                            }),
                        )
                        .await?
                        .event_id,
                    );
                    self.save_checkpoint(
                        &request,
                        waiting_status,
                        &messages,
                        remaining_calls,
                        &recovery,
                        last_event_id.clone(),
                    )
                    .await?;
                    return Ok(RunOutcome::Suspended {
                        status: waiting_status,
                    });
                }
                last_event_id = Some(
                    self.emit(
                        &request,
                        EventType::ToolCompleted,
                        json!({
                            "invocationId": result.invocation_id,
                            "isError": result.is_error || receipt.is_some(),
                            "output": result.output
                        }),
                    )
                    .await?
                    .event_id,
                );
                let completed_invocation_id = result.invocation_id.clone();
                push_message(
                    &mut messages,
                    &mut recovery,
                    AgentMessage::tool_with_metadata(
                        result.invocation_id,
                        tool_name,
                        result.output,
                        result.is_error || receipt.is_some(),
                    ),
                );
                if !recovery
                    .completed_tool_calls
                    .iter()
                    .any(|id| id == &completed_invocation_id)
                {
                    recovery.completed_tool_calls.push(completed_invocation_id);
                }
                if let Some(text) = receipt {
                    // Close the entire tool batch. Pair the remaining calls for
                    // history, without invoking or scheduling any of them.
                    for skipped in &calls[index + 1..] {
                        let output = json!({"ok": false, "reason": "skipped_after_owner_stop"});
                        self.emit(
                            &request,
                            EventType::ToolCompleted,
                            json!({"invocationId": skipped.invocation_id, "isError": true,
                                   "skipped": true, "output": output}),
                        )
                        .await?;
                        push_message(
                            &mut messages,
                            &mut recovery,
                            AgentMessage::tool_with_metadata(
                                skipped.invocation_id.clone(),
                                skipped.tool_name.clone(),
                                output,
                                true,
                            ),
                        );
                        recovery.completed_tool_calls.push(skipped.invocation_id.clone());
                    }
                    state.transition_to(RunStatus::Running)?;
                    self.store.transition(&request.run_id, RunStatus::Running).await?;
                    push_message(&mut messages, &mut recovery, AgentMessage::assistant(text));
                    self.emit(
                        &request,
                        EventType::AssistantCompleted,
                        json!({"text": text, "thinking": "", "toolCalls": [],
                               "answerRound": true, "ownerReceipt": true,
                               "generation": recovery.generation}),
                    )
                    .await?;
                    return self.complete(&request, messages, &recovery).await;
                }
                self.save_checkpoint(
                    &request,
                    RunStatus::WaitingTool,
                    &messages,
                    calls[index + 1..].to_vec(),
                    &recovery,
                    last_event_id.clone(),
                )
                .await?;
            }

            state.transition_to(RunStatus::Running)?;
            self.store
                .transition(&request.run_id, RunStatus::Running)
                .await?;
            round += 1;
        }

        self.fail(
            &request,
            &mut state,
            &messages,
            Vec::new(),
            &recovery,
            &mut last_event_id,
            "max turns exceeded".to_string(),
        )
        .await?;
        Ok(RunOutcome::Failed)
    }

    async fn compact_context(
        &self,
        request: &LlmRequest,
        messages: &[AgentMessage],
        budget: WindowBudget,
        recovery: &mut RecoveryState,
        last_event_id: &mut Option<EventId>,
        reason: &str,
        cancel: &CancellationToken,
    ) -> AgentResult<Option<Vec<AgentMessage>>> {
        if budget.limit == 0 || cancel.is_cancelled() {
            return Ok(None);
        }
        // Work from the last valid projection. Falling back to the entire
        // transcript after a failed summary would resurrect every prior fold.
        let base = recovery.context_messages.as_deref().unwrap_or(messages);
        let used = token_cost(base);
        let forced = reason == "provider_context_overflow";
        if (!forced && used < budget.trigger)
            || !base.iter().any(|m| matches!(m, AgentMessage::Assistant { .. }))
        {
            return Ok(None);
        }
        let target = budget.trigger.saturating_sub(1).min(used.saturating_sub(1));
        // Preflight first. If the immutable task or schemas alone exceed the
        // window, a summarisation request can only spend tokens for no gain.
        let Some(fallback) = fit_live_window(base, target, budget.ceiling()) else {
            return Ok(None);
        };
        if token_cost(&fallback) >= used {
            return Ok(None);
        }
        let folded = self.summarise(request, base, budget, target, cancel).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let (compacted, summary, covered) = match folded {
            Some((projection, summary, count)) => (projection, Some(summary), count),
            None => (fallback, None, 0),
        };
        let metadata = CompactionMetadata {
            original_message_count: base.len(),
            compacted_message_count: compacted.len(),
            original_tokens: used,
            compacted_tokens: token_cost(&compacted),
            max_tokens: budget.limit,
            reason: reason.to_owned(),
            strategy: if summary.is_some() { "summary" } else { "trim" }.to_owned(),
            summary,
        };
        let mut payload = serde_json::to_value(&metadata)?;
        // Only an unmodified first projection can map a count back to the
        // session rows. Later folds may include live tool exchanges. Their
        // projections persist in the checkpoint, never in the history mark.
        if covered != 0 && recovery.context_messages.is_none() {
            payload["historyMessageCount"] = json!(covered);
        }
        if cancel.is_cancelled() {
            return Ok(None);
        }
        *last_event_id = Some(
            self.emit(request, EventType::ContextCompacted, payload).await?.event_id,
        );
        recovery.context_messages = Some(compacted.clone());
        recovery.compaction = Some(metadata);
        self.save_checkpoint(
            request,
            RunStatus::Running,
            messages,
            Vec::new(),
            recovery,
            last_event_id.clone(),
        )
        .await?;
        Ok(Some(compacted))
    }

    /// Summarise a complete prefix of exchanges, never the current task or a
    /// system instruction. A prior generated summary can itself be folded.
    async fn summarise(
        &self,
        request: &LlmRequest,
        messages: &[AgentMessage],
        budget: WindowBudget,
        target: usize,
        cancel: &CancellationToken,
    ) -> Option<(Vec<AgentMessage>, String, usize)> {
        const HEADER: &str = "# Conversation summary so far\n\n";
        let mut split = messages.len().saturating_sub(SummarizerConfig::default().keep_recent);
        while split > 0 && matches!(messages[split], AgentMessage::Tool { .. }) {
            split -= 1;
        }
        if split > 0 && matches!(messages[split], AgentMessage::Assistant { .. })
            && matches!(messages[split - 1], AgentMessage::User { .. })
        {
            split -= 1;
        }
        let task = messages.iter().rposition(|m| matches!(m, AgentMessage::User { .. }))?;
        let mut prefix = Vec::new();
        let mut projection = Vec::new();
        for (i, message) in messages[..split].iter().enumerate() {
            if i == task {
                continue;
            }
            if matches!(message, AgentMessage::System { content } if !content.starts_with(HEADER)) {
                projection.push(message.clone());
            } else {
                prefix.push(message.clone());
            }
        }
        if prefix.len() < 2 {
            return None;
        }
        let covered = if split <= task {
            prefix.iter().filter(|m| !matches!(m, AgentMessage::System { .. })).count()
        } else {
            0
        };
        let old_cost = token_cost(&prefix);
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                max_tokens: budget.limit,
                keep_recent: 0,
                ..SummarizerConfig::default()
            },
            self.llm.clone(),
        );
        let folded = summarizer
            .compact_within(
                prefix,
                cancel.clone(),
                &request.session_id,
                &request.lane_id,
                &request.run_id,
                request.model.as_deref(),
            )
            .await
            .ok()?;
        if cancel.is_cancelled() || token_cost(&folded) >= old_cost {
            return None;
        }
        let [AgentMessage::System { content }] = folded.as_slice() else {
            return None;
        };
        projection.push(folded[0].clone());
        if task < split {
            projection.push(messages[task].clone());
        }
        projection.extend_from_slice(&messages[split..]);
        let projection = fit_live_window(&projection, target, budget.ceiling())?;
        if token_cost(&projection) > target {
            return None;
        }
        Some((projection, content.clone(), covered))
    }

    async fn cancel(
        &self,
        request: &LlmRequest,
        state: &mut RunState,
        messages: &[AgentMessage],
        pending_tool_calls: Vec<ToolCallRequest>,
        recovery: &RecoveryState,
        last_event_id: &mut Option<EventId>,
    ) -> AgentResult<RunOutcome> {
        // Same ordering rule as `fail`: the terminal event has to be written
        // before the run is torn down, because a terminal run rejects further
        // events and the projection is what records the final status.
        *last_event_id = Some(
            self.emit(request, EventType::RunCancelled, json!({}))
                .await?
                .event_id,
        );
        if !state.status().is_terminal() {
            state.transition_to(RunStatus::Cancelled)?;
        }
        self.save_checkpoint(
            request,
            RunStatus::Cancelled,
            messages,
            pending_tool_calls,
            recovery,
            last_event_id.clone(),
        )
        .await?;
        Ok(RunOutcome::Cancelled)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail(
        &self,
        request: &LlmRequest,
        state: &mut RunState,
        messages: &[AgentMessage],
        pending_tool_calls: Vec<ToolCallRequest>,
        recovery: &RecoveryState,
        last_event_id: &mut Option<EventId>,
        error: String,
    ) -> AgentResult<()> {
        // The event comes **first**, and the store transition after it.
        //
        // This order is load-bearing: emitting an event for a run the store
        // already considers terminal is rejected outright (`RUN_TERMINAL`), and
        // the projection attached to the event log is itself what moves
        // `runs.status` to `failed`. Marking the run failed first therefore
        // swallowed the very event that says it failed — the pane was left
        // waiting for a terminal signal that could never be written.
        *last_event_id = Some(
            self.emit(request, EventType::RunFailed, json!({"error": error}))
                .await?
                .event_id,
        );
        if !state.status().is_terminal() {
            state.transition_to(RunStatus::Failed)?;
        }
        self.save_checkpoint(
            request,
            RunStatus::Failed,
            messages,
            pending_tool_calls,
            recovery,
            last_event_id.clone(),
        )
        .await?;
        Ok(())
    }

    async fn complete(
        &self,
        request: &LlmRequest,
        messages: Vec<AgentMessage>,
        recovery: &RecoveryState,
    ) -> AgentResult<RunOutcome> {
        let event = self.emit(request, EventType::RunCompleted, json!({})).await?;
        self.save_checkpoint(
            request,
            RunStatus::Completed,
            &messages,
            Vec::new(),
            recovery,
            Some(event.event_id),
        )
        .await?;
        Ok(RunOutcome::Completed { messages })
    }

    async fn save_checkpoint(
        &self,
        request: &LlmRequest,
        status: RunStatus,
        messages: &[AgentMessage],
        pending_tool_calls: Vec<ToolCallRequest>,
        recovery: &RecoveryState,
        last_event_id: Option<EventId>,
    ) -> AgentResult<()> {
        self.store
            .save_checkpoint(RunCheckpoint {
                run_id: request.run_id.clone(),
                status,
                messages: messages.to_vec(),
                pending_tool_calls,
                last_event_id,
                response_id: recovery.response_id.clone(),
                generation: recovery.generation,
                partial_response: recovery.partial_response.clone(),
                completed_tool_calls: recovery.completed_tool_calls.clone(),
                context_messages: recovery.context_messages.clone(),
                compaction: recovery.compaction.clone(),
            })
            .await
    }

    async fn emit(
        &self,
        request: &LlmRequest,
        event_type: EventType,
        payload: serde_json::Value,
    ) -> AgentResult<EventEnvelope> {
        self.sink
            .emit(PendingAgentEvent {
                session_id: request.session_id.clone(),
                run_id: request.run_id.clone(),
                lane_id: request.lane_id.clone(),
                operation_id: None,
                event_type,
                payload,
                occurred_at_ms: 0,
            })
            .await
    }
}

/// Byte accounting for the request the model is about to receive.
///
/// Bytes rather than tokens: the only authoritative token count is the
/// provider's own `usage.input`, so the UI scales these slices onto it. The sum
/// stays true and only the split between slices is an estimate.
///
/// The system prompt's slices come from the host, because the prompt has
/// already been joined into one string by the time it reaches here and its
/// boundaries are gone. Tools and messages are measured on the spot — they are
/// still separate values at this point.
/// How many tool names one event carries. An install with every MCP server
/// connected can offer hundreds; the event is for diagnosis, not for replay.
const MAX_REPORTED_TOOL_NAMES: usize = 200;

fn context_accounting(request: &LlmRequest, messages: &[AgentMessage]) -> serde_json::Value {
    let system_bytes = request
        .settings
        .system_prompt
        .as_deref()
        .map(|prompt| u64::try_from(prompt.len()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let tools_bytes = serde_json::to_vec(&request.tools)
        .map(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let messages_bytes = serde_json::to_vec(messages)
        .map(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    // The names, not just the bytes. "The model never used the terminal" has two
    // very different causes — it was not offered, or it was offered and passed
    // over — and a byte count cannot tell them apart.
    let tool_names: Vec<&str> = request
        .tools
        .iter()
        .take(MAX_REPORTED_TOOL_NAMES)
        .map(|tool| tool.name.as_str())
        .collect();
    json!({
        "segments": request.settings.context_segments,
        "systemBytes": system_bytes,
        "toolsBytes": tools_bytes,
        "messagesBytes": messages_bytes,
        "tools": tool_names,
        "toolsTruncated": request.tools.len() > MAX_REPORTED_TOOL_NAMES,
    })
}
