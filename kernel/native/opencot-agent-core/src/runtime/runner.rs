// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    agent::{
        config::AgentConfig,
        state::{RunState, RunStatus},
        types::{LlmEvent, LlmRequest, PendingAgentEvent, ToolCallRequest, ToolResult, ToolScope},
    },
    background::summarizer::{BackgroundSummarizer, SummarizerConfig},
    context::{
        compaction::{
            compact_messages, compact_with_metadata, drop_orphan_tool_results,
            estimate_message_tokens, CompactionMetadata,
        },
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
        'rounds: for round in 0..=tool_rounds {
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
                let provider_messages = if let Some(compacted) = self
                    .compact_context(
                        &request,
                        &messages,
                        Vec::new(),
                        &mut recovery,
                        &mut last_event_id,
                        "context_budget",
                        &cancel,
                    )
                    .await?
                {
                    compacted
                } else {
                    recovery.context_messages = None;
                    recovery.compaction = None;
                    messages.clone()
                };
                let llm_request = LlmRequest {
                    session_id: request.session_id.clone(),
                    lane_id: request.lane_id.clone(),
                    run_id: request.run_id.clone(),
                    messages: provider_messages,
                    tools,
                    model: request.model.clone(),
                    settings: request.settings.clone(),
                };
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
                                        Vec::new(),
                                        &mut recovery,
                                        &mut last_event_id,
                                        "provider_context_overflow",
                                        &cancel,
                                    )
                                    .await?
                                    .is_some()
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
                                && self
                                    .compact_context(
                                        &request,
                                        &messages,
                                        calls.clone(),
                                        &mut recovery,
                                        &mut last_event_id,
                                        "provider_context_overflow",
                                        &cancel,
                                    )
                                    .await?
                                    .is_some()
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
                        LlmEvent::Usage { usage } => {
                            // Accounting only: it changes nothing about the turn,
                            // so it is folded into the accumulator and reported
                            // once the round finishes.
                            accumulator.apply(LlmEvent::Usage { usage });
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
                    last_event_id = Some(
                        self.emit(
                            &request,
                            EventType::AssistantCompleted,
                            json!({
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
                                "context": context_accounting(&request, &messages),
                            }),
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
        pending_tool_calls: Vec<ToolCallRequest>,
        recovery: &mut RecoveryState,
        last_event_id: &mut Option<EventId>,
        reason: &str,
        cancel: &CancellationToken,
    ) -> AgentResult<Option<Vec<AgentMessage>>> {
        // The session budget wins over the runner's configured ceiling: it is
        // the number the user set (ContextBudgetPicker) and the one the model
        // list justifies.   disables automatic compaction for callers that
        // manage context themselves (see AgentConfig::max_context_tokens).
        let limit = request
            .settings
            .context_budget
            .map(|budget| budget as usize)
            .unwrap_or(self.config.max_context_tokens);
        if limit == 0 {
            return Ok(None);
        }
        // 预算超限与“到阈值了”是两件事：上限说这一轮最多发多少，阈值说用到多少
        // 就该折。只有主动触发（`context_budget`）受阈值约束 —— provider 报溢出
        // 时已经没有余地可讲，那一次必须折。
        let ratio = request.settings.auto_compact_at.unwrap_or(0.9).clamp(0.1, 1.0);
        let trigger_at = ((limit as f64) * ratio) as usize;
        // What will actually be sent is the projection once one exists, and the
        // transcript only until then. Measuring the transcript every round is
        // what made a folded run re-summarise the whole history on each round:
        // the transcript never shrinks, so it was always over the trigger, and
        // every round paid for a fresh summary over the previous one.
        let base = recovery
            .context_messages
            .clone()
            .unwrap_or_else(|| messages.to_vec());
        let used: usize = base.iter().map(estimate_message_tokens).sum();
        let forced = reason != "context_budget";
        if !forced && used < trigger_at {
            // Nothing to fold. When a projection exists it is what gets sent —
            // the caller would otherwise fall back to the full transcript and
            // undo every fold that came before.
            return Ok(recovery.context_messages.clone());
        }
        // A fold needs a conversation to fold.
        //
        // The budget is measured over the whole request, and the *fixed* part of
        // it — system prompt, persona, recalled memory, tool schemas — can already
        // exceed a small window on the very first exchange. Summarising that does
        // not shrink history (there is none yet); it rewrites the instructions,
        // and the pane then shows "Context trimmed · 18.2k → 2.3k" for a first
        // message, which reads as the app mangling the prompt for no reason.
        //
        // An assistant message is the signal that there is a real exchange behind
        // this request. Before that, a budget overrun is an overhead problem to
        // surface, not something to solve by folding the instructions.
        let has_exchange = base
            .iter()
            .any(|message| matches!(message, AgentMessage::Assistant { .. }));
        if !forced && !has_exchange {
            return Ok(recovery.context_messages.clone());
        }
        // Summarise first, trim only if that fails.
        //
        // Trimming is what this used to do, and it is the wrong default: it
        // keeps the newest messages and silently drops what the conversation
        // established — a file that was read, a decision that was made. The
        // summariser keeps those as prose and bounds the growth anyway. It costs
        // one provider call, which is the trade this feature is for; when that
        // call fails there is still a working fallback, so a provider hiccup
        // degrades compaction instead of breaking the turn.
        let (compacted, mut metadata) = if let Some((compacted, summary)) =
            self.summarise(request, &base, limit, cancel).await
        {
            let tokens_after: usize = compacted.iter().map(estimate_message_tokens).sum();
            let tokens_before: usize = base.iter().map(estimate_message_tokens).sum();
            let compacted_count = compacted.len();
            (
                compacted,
                CompactionMetadata {
                    original_message_count: base.len(),
                    compacted_message_count: compacted_count,
                    original_tokens: tokens_before,
                    compacted_tokens: tokens_after,
                    max_tokens: limit,
                    reason: reason.to_owned(),
                    strategy: "summary".to_owned(),
                    summary: Some(summary),
                },
            )
        } else {
            let Some((compacted, metadata)) = compact_with_metadata(&base, limit, reason) else {
                return Ok(None);
            };
            (compacted, metadata)
        };
        // A fold cuts at a message boundary, and that boundary can land between
        // an assistant message carrying `tool_calls` and the `tool` results that
        // answer it. Keeping the results without the call makes the next request
        // invalid — the provider answers "tool result … without a matching
        // assistant tool call" and the turn dies — so the orphans go, and the
        // counts below describe what is actually sent.
        let compacted = drop_orphan_tool_results(compacted);
        // A fold that keeps the newest messages verbatim can still land over the
        // budget: six messages is a count, not a size, and one `read` of a large
        // file outweighs everything the summary saved. Left there, the next round
        // is over the trigger again and folds again — forever, paying a provider
        // call each time. Trim the tail down to the trigger instead, so what
        // comes back is a projection that actually fits.
        let compacted = if compacted
            .iter()
            .map(estimate_message_tokens)
            .sum::<usize>()
            > trigger_at
        {
            drop_orphan_tool_results(compact_messages(&compacted, trigger_at))
        } else {
            compacted
        };
        metadata.compacted_message_count = compacted.len();
        metadata.compacted_tokens = compacted.iter().map(estimate_message_tokens).sum();
        recovery.context_messages = Some(compacted.clone());
        recovery.compaction = Some(metadata.clone());
        *last_event_id = Some(
            self.emit(
                request,
                EventType::ContextCompacted,
                serde_json::to_value(&metadata)?,
            )
            .await?
            .event_id,
        );
        self.save_checkpoint(
            request,
            RunStatus::Running,
            messages,
            pending_tool_calls,
            recovery,
            last_event_id.clone(),
        )
        .await?;
        Ok(Some(compacted))
    }

    /// Fold the oldest messages into a summary, or `None` to fall back to trim.
    ///
    /// Failure is deliberately not propagated: a compaction that cannot
    /// summarise must still make the request fit. Losing the details is bad;
    /// failing the whole turn over it is worse.
    async fn summarise(
        &self,
        request: &LlmRequest,
        messages: &[AgentMessage],
        limit: usize,
        cancel: &CancellationToken,
    ) -> Option<(Vec<AgentMessage>, String)> {
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                max_tokens: limit,
                ..SummarizerConfig::default()
            },
            self.llm.clone(),
        );
        let compacted = summarizer
            .compact_within(
                messages.to_vec(),
                cancel.clone(),
                &request.session_id,
                &request.lane_id,
                &request.run_id,
                request.model.as_deref(),
            )
            .await
            .ok()?;
        let summary = compacted.iter().find_map(|message| match message {
            AgentMessage::System { content } => Some(content.clone()),
            _ => None,
        })?;
        Some((compacted, summary))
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
