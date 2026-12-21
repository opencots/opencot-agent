// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! ReAct-style tool-calling loop.
//!
//! `ToolCallingLoop::run(intent_id, request, ctx)` does:
//!
//! 1. Resolve the intent via [`IntentRegistry`].
//! 2. Build the initial [`LlmRequest`] (session / lane / run ids +
//!    filtered tool list) and hand it to
//!    [`crate::intent::IntentExpert::build_prompt`] for system /
//!    user-message splicing.
//! 3. Dispatch the loop. After each turn, build an
//!    [`IntentTurnResult`] and consult
//!    [`crate::intent::IntentExpert::is_complete`] to decide whether
//!    to break.
//! 4. Bound iterations by
//!    `min(intent.max_tool_iterations(), self.max_iterations)`.
//!
//! The loop is bounded by `max_iterations` (default 25). Exceeding it
//! returns `LoopError::MaxIterationsExceeded`. Cancellation surfaces as
//! `LoopError::Cancelled`.

pub mod outcome;
pub mod tool_filter;

#[cfg(test)]
mod tests;

pub use outcome::{LoopContext, LoopError, LoopOutcome, ToolCallRecord};

use crate::agent::stream::next_event;
use crate::agent::types::{
    AgentRunSettings, LlmEvent, LlmRequest, ToolCallRequest, ToolDefinition, ToolScope,
};
use crate::context::messages::AgentMessage;
use crate::intent::{IntentExpert, IntentRegistry, IntentRequest, IntentTurnResult, LoopKind};
use crate::ports::{LlmPort, ToolPort};
use opencot_protocol::ToolInvocationId;
use serde_json::Value;
use std::sync::Arc;

const DEFAULT_MAX_ITERATIONS: u32 = 25;

pub struct ToolCallingLoop {
    pub max_iterations: u32,
    pub llm_port: Arc<dyn LlmPort>,
    pub tool_port: Arc<dyn ToolPort>,
    pub intent_registry: Arc<IntentRegistry>,
}

impl ToolCallingLoop {
    pub fn new(
        llm_port: Arc<dyn LlmPort>,
        tool_port: Arc<dyn ToolPort>,
        intent_registry: Arc<IntentRegistry>,
    ) -> Self {
        Self {
            max_iterations: DEFAULT_MAX_ITERATIONS,
            llm_port,
            tool_port,
            intent_registry,
        }
    }

    pub fn with_max_iterations(mut self, max: u32) -> Self {
        self.max_iterations = max.max(1);
        self
    }

    /// Run the loop to completion (or until an error). The returned
    /// [`LoopOutcome`] carries the final text, the iteration count, and
    /// every tool call that ran.
    pub async fn run(
        &self,
        intent_id: &str,
        request: IntentRequest,
        ctx: LoopContext,
    ) -> Result<LoopOutcome, LoopError> {
        let expert = self
            .intent_registry
            .resolve(intent_id)
            .ok_or_else(|| LoopError::UnknownIntent(intent_id.into()))?;
        self.run_expert(expert, request, ctx).await
    }

    /// Run an expert the caller already resolved.
    ///
    /// A skill is not a registry entry: the dispatcher builds its expert from
    /// the bridge spec, and `intent_id` there is `skill:<id>`, which the
    /// registry has never heard of. Looking it up a second time is what made
    /// every standalone skill fail with "not registered" after succeeding all
    /// the way through resolution.
    pub async fn run_expert(
        &self,
        expert: Arc<dyn IntentExpert>,
        request: IntentRequest,
        ctx: LoopContext,
    ) -> Result<LoopOutcome, LoopError> {

        // 1. Resolve the available tool list once — filtered by the
        //    intent's allow policy. The list does not change between
        //    turns.
        let scope = ToolScope {
            session_id: Some(ctx.session_id.clone()),
            run_id: Some(ctx.run_id.clone()),
        };
        let all_tools = self
            .tool_port
            .list(&scope)
            .await
            .map_err(LoopError::ToolPort)?;

        // intent.allowed_tools() ∩ tool_port.list(). Empty allowed_tools
        // is treated as "no restriction"; the agent filter keeps every
        // broker tool.
        let policy = expert.policy();
        let allowlist = {
            let allowed = expert.allowed_tools();
            (!allowed.is_empty()).then(|| allowed.to_vec())
        };
        let filtered =
            tool_filter::apply_policy(&all_tools, &allowlist, &Some(policy.denied_tools.clone()));

        // Plan mode never gets tools (it's just a planning conversation).
        let loop_kind = expert.loop_kind();
        let filtered: Vec<ToolDefinition> = if matches!(loop_kind, LoopKind::Plan) {
            Vec::new()
        } else {
            filtered
        };

        // 2. Construct the base LlmRequest the expert will splice into.
        //    The expert decides where the system / user messages land;
        //    we just supply the run ids + tool list.
        let intent_ctx = crate::intent::IntentContext {
            cancel: ctx.cancel.clone(),
        };
        let base = LlmRequest {
            session_id: ctx.session_id.clone(),
            lane_id: ctx.lane_id.clone(),
            run_id: ctx.run_id.clone(),
            messages: Vec::new(),
            tools: filtered.clone(),
            model: ctx.model.clone(),
            settings: AgentRunSettings::default(),
        };

        // 3. Delegate to the intent for prompt construction.
        let mut request = expert
            .build_prompt(base, &request, &intent_ctx)
            .await
            .map_err(LoopError::Render)?;
        // Track whether the expert produced an initial assistant /
        // user message we should keep on the next iteration.
        let mut messages = std::mem::take(&mut request.messages);

        // 4. Bounded iteration: min(intent.max_tool_iterations(),
        //    self.max_iterations).
        let expert_max = expert.max_tool_iterations();
        let cap = self.max_iterations.min(expert_max.max(1));

        let mut tool_call_records: Vec<ToolCallRecord> = Vec::new();
        let mut next_invocation_id: u32 = 0;
        let mut final_text = String::new();
        let mut iterations: u32 = 0;

        for iteration in 0..cap {
            iterations = iteration + 1;

            let llm_request = LlmRequest {
                session_id: ctx.session_id.clone(),
                lane_id: ctx.lane_id.clone(),
                run_id: ctx.run_id.clone(),
                messages: messages.clone(),
                tools: filtered.clone(),
                model: ctx.model.clone(),
                settings: AgentRunSettings::default(),
            };

            let mut stream = self
                .llm_port
                .stream(llm_request, ctx.cancel.clone())
                .await
                .map_err(LoopError::Llm)?;

            // Accumulate text + tool calls from the stream.
            let mut collected_text = String::new();
            let mut collected_tool_calls: Vec<ToolCallRequest> = Vec::new();
            loop {
                match next_event(&mut stream, &ctx.cancel)
                    .await
                    .map_err(LoopError::Llm)?
                {
                    Some(LlmEvent::TextDelta { text }) => {
                        collected_text.push_str(&text);
                    }
                    Some(LlmEvent::ThinkingDelta { text }) => {
                        // Drop thinking for now; future work surfaces it.
                        let _ = text;
                    }
                    Some(LlmEvent::ToolCall { request: tc }) => {
                        collected_tool_calls.push(tc);
                    }
                    // Usage is accounting, not content: this loop only cares
                    // about assembling a turn, and the cost is reported by the
                    // runner's own event stream.
                    Some(LlmEvent::Usage { .. }) => {}
                    Some(LlmEvent::Completed) | None => break,
                }
            }

            final_text = collected_text.clone();

            // Build per-turn result and ask the intent whether we're done.
            let turn_result = IntentTurnResult {
                is_terminal: collected_tool_calls.is_empty(),
                text: collected_text.clone(),
                tool_calls: collected_tool_calls.len() as u32,
                termination_signal: None,
            };

            // If the model emitted no tool calls, the intent gets the
            // first say — and per the new contract `is_complete` defaults
            // to `is_terminal` so the loop exits on a plain answer.
            if turn_result.is_terminal {
                if !collected_text.is_empty() {
                    messages.push(AgentMessage::assistant(collected_text.clone()));
                }
                if expert.is_complete(&turn_result) {
                    break;
                }
                // A custom termination signal may intentionally keep the
                // loop open even when this turn had no tool calls.  There
                // is nothing to dispatch in that case; continue until the
                // configured iteration cap rather than indexing an empty
                // call list below.
                if collected_tool_calls.is_empty() {
                    continue;
                }
                // Otherwise the intent insists on another iteration
                // (e.g. custom termination signal). Fall through to the
                // bottom of the loop and continue.
            }

            // Multi-turn only — refuse tool calls on Ask / Edit / Plan
            // intents and surface a hard error so callers can decide.
            if !loop_kind.is_multi_turn() {
                return Err(LoopError::ToolCallOnSingleTurn {
                    intent_id: expert.id().to_owned(),
                    tool_name: collected_tool_calls[0].tool_name.clone(),
                });
            }

            // Custom termination signal check on the current turn.
            if expert.is_complete(&turn_result) {
                if !collected_text.is_empty() {
                    messages.push(AgentMessage::assistant(collected_text.clone()));
                }
                break;
            }

            // Persist the assistant turn (text + tool calls) so the
            // model can see its own reasoning on the next iteration.
            messages.push(AgentMessage::assistant_with_tool_calls(
                collected_text,
                collected_tool_calls.clone(),
            ));

            // Dispatch each tool call sequentially. Parallelism is the
            // broker's job; serial keeps the conversation linear.
            for mut tc in collected_tool_calls {
                if tc.invocation_id.as_str().is_empty() {
                    next_invocation_id += 1;
                    tc.invocation_id = ToolInvocationId::new(format!(
                        "loop-{}-{next_invocation_id}",
                        ctx.run_id.as_str()
                    ));
                }
                let tool_name = tc.tool_name.clone();
                let invocation_id = tc.invocation_id.clone();
                let arguments = tc.arguments.clone();

                // Apply allow / deny policy one more time as defence in
                // depth — the model could in theory attempt a tool that
                // snuck into `filtered`.
                let policy = expert.policy();
                let allowlist = {
                    let allowed = expert.allowed_tools();
                    (!allowed.is_empty()).then(|| allowed.to_vec())
                };
                if !tool_filter::is_allowed(
                    &tool_name,
                    &allowlist,
                    &Some(policy.denied_tools.clone()),
                ) {
                    let blocked = serde_json::json!({
                        "error": format!(
                            "tool `{tool_name}` is not permitted by intent `{}`",
                            expert.id()
                        ),
                    });
                    messages.push(AgentMessage::tool_with_metadata(
                        invocation_id.clone(),
                        tool_name.clone(),
                        blocked,
                        true,
                    ));
                    tool_call_records.push(ToolCallRecord {
                        invocation_id,
                        tool_name,
                        arguments,
                        output: Value::Null,
                        is_error: true,
                    });
                    continue;
                }

                let result = self.tool_port.invoke(tc, ctx.cancel.clone()).await;

                match result {
                    Ok(tr) => {
                        messages.push(AgentMessage::tool_with_metadata(
                            tr.invocation_id.clone(),
                            tool_name.clone(),
                            tr.output.clone(),
                            tr.is_error,
                        ));
                        tool_call_records.push(ToolCallRecord {
                            invocation_id: tr.invocation_id,
                            tool_name,
                            arguments,
                            output: tr.output,
                            is_error: tr.is_error,
                        });
                    }
                    Err(error) => {
                        let err = serde_json::json!({
                            "error": error.to_string(),
                        });
                        messages.push(AgentMessage::tool_with_metadata(
                            invocation_id.clone(),
                            tool_name.clone(),
                            err.clone(),
                            true,
                        ));
                        tool_call_records.push(ToolCallRecord {
                            invocation_id,
                            tool_name,
                            arguments,
                            output: err,
                            is_error: true,
                        });
                    }
                }
            }
        }

        Ok(LoopOutcome {
            final_text,
            iterations,
            tool_calls: tool_call_records,
            loop_kind,
        })
    }
}
