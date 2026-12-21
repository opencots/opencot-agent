// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Integration-style tests for `ToolCallingLoop`. They exercise the
//! full build_prompt → stream → invoke → loop → return flow with stub
//! LlmPort + ToolPort implementations.

use super::*;
use crate::agent::types::{LlmEvent, ToolCallRequest, ToolDefinition, ToolResult, ToolScope};
use crate::error::AgentError;
use crate::intent::{
    IntentContext, IntentExpert, IntentPolicy, IntentRequest, IntentResult, IntentTurnResult,
    LoopKind,
};
use crate::ports::{LlmPort, LlmStream, ToolPort};
use async_trait::async_trait;
use futures_util::stream::iter;
use opencot_protocol::{LaneId, PermissionMode, RunId, SessionId, ToolInvocationId};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

fn run_ctx() -> LoopContext {
    LoopContext {
        session_id: SessionId::new("s1"),
        lane_id: LaneId::new("l1"),
        run_id: RunId::new("r1"),
        cancel: CancellationToken::new(),
        model: None,
    }
}

#[derive(Debug)]
struct ScriptedLlm {
    scripted: Mutex<Vec<Vec<LlmEvent>>>,
}

impl ScriptedLlm {
    fn new(script: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            scripted: Mutex::new(script),
        }
    }
}

#[async_trait]
impl LlmPort for ScriptedLlm {
    async fn stream(
        &self,
        _request: crate::agent::types::LlmRequest,
        _cancel: CancellationToken,
    ) -> Result<LlmStream, AgentError> {
        let next = {
            let mut guard = self.scripted.lock().unwrap();
            if guard.is_empty() {
                vec![LlmEvent::Completed]
            } else {
                guard.remove(0)
            }
        };
        let stream: LlmStream = Box::pin(iter(next.into_iter().map(Ok)));
        Ok(stream)
    }
}

#[derive(Debug)]
struct StubToolPort {
    tools: Vec<ToolDefinition>,
    invocations: Mutex<Vec<(String, Value)>>,
    output: Value,
}

impl StubToolPort {
    fn new(tools: Vec<ToolDefinition>, output: Value) -> Self {
        Self {
            tools,
            invocations: Mutex::new(Vec::new()),
            output,
        }
    }
}

#[async_trait]
impl ToolPort for StubToolPort {
    async fn list(&self, _scope: &ToolScope) -> Result<Vec<ToolDefinition>, AgentError> {
        Ok(self.tools.clone())
    }
    async fn invoke(
        &self,
        request: ToolCallRequest,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        self.invocations
            .lock()
            .unwrap()
            .push((request.tool_name.clone(), request.arguments.clone()));
        Ok(ToolResult {
            invocation_id: request.invocation_id,
            output: self.output.clone(),
            is_error: false,
        })
    }
    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), AgentError> {
        Ok(())
    }
}

#[derive(Debug)]
struct StubIntent {
    id: String,
    description: String,
    loop_kind: LoopKind,
    allow: Vec<String>,
    deny: Vec<String>,
    signal: Option<&'static str>,
}

#[async_trait]
impl IntentExpert for StubIntent {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.id
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn system_prompt(&self) -> &str {
        "<stub-system>"
    }
    fn allowed_tools(&self) -> &[String] {
        &self.allow
    }
    fn policy(&self) -> IntentPolicy {
        let mut policy = IntentPolicy::default();
        policy.denied_tools = self.deny.clone();
        policy
    }
    fn loop_kind(&self) -> LoopKind {
        self.loop_kind
    }
    async fn build_prompt(
        &self,
        mut base: LlmRequest,
        request: &IntentRequest,
        _ctx: &IntentContext,
    ) -> IntentResult<LlmRequest> {
        base.messages.insert(
            0,
            AgentMessage::System {
                content: format!("<{}-system>", self.id),
            },
        );
        if let Some(turn) = request.current_turn.as_ref() {
            base.messages.push(AgentMessage::user(turn.clone()));
        }
        Ok(base)
    }
    fn is_complete(&self, result: &IntentTurnResult) -> bool {
        match self.signal {
            Some(name) => result.termination_signal.as_deref() == Some(name),
            None => result.is_terminal,
        }
    }
}

fn build_loop(
    llm: Arc<dyn LlmPort>,
    tool: Arc<dyn ToolPort>,
    registry: Arc<IntentRegistry>,
) -> ToolCallingLoop {
    ToolCallingLoop::new(llm, tool, registry)
}

fn registry_with(intent: Arc<dyn IntentExpert>) -> Arc<IntentRegistry> {
    let reg = IntentRegistry::new();
    reg.register(intent).unwrap();
    Arc::new(reg)
}

#[tokio::test]
async fn single_turn_ask_intent_returns_final_text() {
    let intent: Arc<dyn IntentExpert> = Arc::new(StubIntent {
        id: "ask".into(),
        description: "ask".into(),
        loop_kind: LoopKind::Ask,
        allow: Vec::new(),
        deny: Vec::new(),
        signal: None,
    });
    let llm = Arc::new(ScriptedLlm::new(vec![vec![
        LlmEvent::TextDelta {
            text: "hello world".into(),
        },
        LlmEvent::Completed,
    ]]));
    let tool = Arc::new(StubToolPort::new(vec![], Value::Null));
    let loop_ = build_loop(llm, tool, registry_with(intent));

    let outcome = loop_
        .run(
            "ask",
            IntentRequest {
                inputs: json!({}),
                current_turn: Some("hi".into()),
            },
            run_ctx(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "hello world");
    assert_eq!(outcome.iterations, 1);
    assert_eq!(outcome.tool_calls.len(), 0);
}

#[tokio::test]
async fn agent_intent_runs_tool_call_and_loops_back() {
    let intent: Arc<dyn IntentExpert> = Arc::new(StubIntent {
        id: "agent".into(),
        description: "agent".into(),
        loop_kind: LoopKind::Agent,
        allow: vec!["read_file".into()],
        deny: Vec::new(),
        signal: None,
    });
    // Round 1: emit a tool call. Round 2: emit final text.
    let llm = Arc::new(ScriptedLlm::new(vec![
        vec![
            LlmEvent::ToolCall {
                request: ToolCallRequest {
                    invocation_id: ToolInvocationId::new("loop-r1-1"),
                    tool_name: "read_file".into(),
                    arguments: json!({"path": "a.txt"}),
                    permission_mode: PermissionMode::Inherit,
                },
            },
            LlmEvent::Completed,
        ],
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Completed,
        ],
    ]));
    let tools = vec![ToolDefinition {
        name: "read_file".into(),
        description: "read".into(),
        input_schema: json!({}),
    }];
    let tool = Arc::new(StubToolPort::new(tools, json!({"content": "file body"})));
    let loop_ = build_loop(llm, tool, registry_with(intent));

    let outcome = loop_
        .run(
            "agent",
            IntentRequest {
                inputs: json!({}),
                current_turn: Some("read a.txt".into()),
            },
            run_ctx(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "done");
    assert_eq!(outcome.iterations, 2);
    assert_eq!(outcome.tool_calls.len(), 1);
    assert_eq!(outcome.tool_calls[0].tool_name, "read_file");
    assert_eq!(outcome.tool_calls[0].is_error, false);
}

#[tokio::test]
async fn single_turn_intent_rejects_tool_call() {
    let intent: Arc<dyn IntentExpert> = Arc::new(StubIntent {
        id: "ask".into(),
        description: "ask".into(),
        loop_kind: LoopKind::Ask,
        allow: Vec::new(),
        deny: Vec::new(),
        signal: None,
    });
    let llm = Arc::new(ScriptedLlm::new(vec![vec![
        LlmEvent::ToolCall {
            request: ToolCallRequest {
                invocation_id: ToolInvocationId::new(""),
                tool_name: "read_file".into(),
                arguments: json!({}),
                permission_mode: PermissionMode::Inherit,
            },
        },
        LlmEvent::Completed,
    ]]));
    let tool = Arc::new(StubToolPort::new(vec![], Value::Null));
    let loop_ = build_loop(llm, tool, registry_with(intent));

    let err = loop_
        .run(
            "ask",
            IntentRequest {
                inputs: json!({}),
                current_turn: Some("?".into()),
            },
            run_ctx(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, LoopError::ToolCallOnSingleTurn { .. }));
}

#[tokio::test]
async fn unknown_intent_is_reported() {
    let llm = Arc::new(ScriptedLlm::new(vec![]));
    let tool = Arc::new(StubToolPort::new(vec![], Value::Null));
    let loop_ = build_loop(llm, tool, Arc::new(IntentRegistry::new()));
    let err = loop_
        .run(
            "missing",
            IntentRequest {
                inputs: json!({}),
                current_turn: None,
            },
            run_ctx(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, LoopError::UnknownIntent(_)));
}

#[tokio::test]
async fn denylist_blocks_a_tool_call_defence_in_depth() {
    let intent: Arc<dyn IntentExpert> = Arc::new(StubIntent {
        id: "agent".into(),
        description: "agent".into(),
        loop_kind: LoopKind::Agent,
        allow: vec!["read_file".into(), "run_in_terminal".into()],
        deny: vec!["run_in_terminal".into()],
        signal: None,
    });
    let llm = Arc::new(ScriptedLlm::new(vec![
        vec![
            LlmEvent::ToolCall {
                request: ToolCallRequest {
                    invocation_id: ToolInvocationId::new("loop-r1-1"),
                    tool_name: "run_in_terminal".into(),
                    arguments: json!({"command": "rm -rf /"}),
                    permission_mode: PermissionMode::Inherit,
                },
            },
            LlmEvent::Completed,
        ],
        vec![
            LlmEvent::TextDelta {
                text: "blocked".into(),
            },
            LlmEvent::Completed,
        ],
    ]));
    let tools = vec![ToolDefinition {
        name: "run_in_terminal".into(),
        description: "exec".into(),
        input_schema: json!({}),
    }];
    let tool = Arc::new(StubToolPort::new(tools, Value::Null));
    let loop_ = build_loop(llm, tool, registry_with(intent));

    let outcome = loop_
        .run(
            "agent",
            IntentRequest {
                inputs: json!({}),
                current_turn: Some("?".into()),
            },
            run_ctx(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.tool_calls.len(), 1);
    assert!(outcome.tool_calls[0].is_error);
    assert_eq!(outcome.final_text, "blocked");
}

#[tokio::test]
async fn cancellation_short_circuits_the_loop() {
    let intent: Arc<dyn IntentExpert> = Arc::new(StubIntent {
        id: "agent".into(),
        description: "agent".into(),
        loop_kind: LoopKind::Agent,
        allow: Vec::new(),
        deny: Vec::new(),
        signal: None,
    });
    let llm: Arc<dyn LlmPort> = Arc::new(BlockingLlm);
    let tool = Arc::new(StubToolPort::new(vec![], Value::Null));
    let loop_ = build_loop(llm, tool, registry_with(intent));

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let ctx = LoopContext {
        cancel: cancel_clone,
        ..run_ctx()
    };
    let task = tokio::spawn(async move {
        loop_
            .run(
                "agent",
                IntentRequest {
                    inputs: json!({}),
                    current_turn: Some("?".into()),
                },
                ctx,
            )
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    cancel.cancel();
    let err = task.await.unwrap().unwrap_err();
    assert!(matches!(err, LoopError::Cancelled | LoopError::Llm(_)));
}

#[derive(Debug)]
struct BlockingLlm;

#[async_trait]
impl LlmPort for BlockingLlm {
    async fn stream(
        &self,
        _request: crate::agent::types::LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmStream, AgentError> {
        cancel.cancelled().await;
        Err(AgentError::Cancelled)
    }
}
