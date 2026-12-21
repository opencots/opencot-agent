// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    agent::types::{
        LlmEvent, LlmRequest, RunSnapshot, ToolCallRequest, ToolDefinition, ToolResult, ToolScope,
    },
    error::{AgentError, AgentResult},
    runtime::checkpoint::RunCheckpoint,
};
use async_trait::async_trait;
use futures_core::Stream;
use opencot_protocol::{
    EventEnvelope, IntentInvocation, IntentResult, InvocationId, OperationId, RunId,
    ToolInvocationId,
};
use serde_json::Value;
use std::pin::Pin;
use tokio_util::sync::CancellationToken;

pub type LlmStream = Pin<Box<dyn Stream<Item = Result<LlmEvent, AgentError>> + Send>>;

#[async_trait]
pub trait LlmPort: Send + Sync + std::fmt::Debug {
    async fn stream(
        &self,
        request: LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmStream, AgentError>;
}

#[async_trait]
pub trait ToolPort: Send + Sync + std::fmt::Debug {
    async fn list(&self, scope: &ToolScope) -> Result<Vec<ToolDefinition>, AgentError>;
    async fn invoke(
        &self,
        request: ToolCallRequest,
        cancel: CancellationToken,
    ) -> Result<ToolResult, AgentError>;
    async fn cancel(&self, invocation_id: &ToolInvocationId) -> Result<(), AgentError>;

    async fn approve(
        &self,
        _operation_id: OperationId,
        _approved: bool,
    ) -> AgentResult<crate::agent::types::ToolResult> {
        Err(AgentError::Message("tool approval is not supported".into()))
    }

    async fn pending_operation(&self, _operation_id: &OperationId) -> AgentResult<Option<Value>> {
        Ok(None)
    }

    async fn restore_operation(&self, _record: Value) -> AgentResult<()> {
        Ok(())
    }
}

/// Plugin-process bridge for `IntentSource::Plugin` contributions.
///
/// `IntentDispatcher::invoke` routes every `IntentSource::Plugin`
/// contribution through this trait. The Task 8 host implementation
/// multiplexes a single plugin child process across concurrent
/// invocations via `SandboxRunner`; Task 5 ships the trait shape and
/// stub tests only — the broker's real implementation lands in
/// Task 8.
#[async_trait]
pub trait IntentPluginPort: Send + Sync + std::fmt::Debug {
    /// Run a single intent invocation. The dispatcher forwards the
    /// caller's `CancellationToken` so the plugin can observe the
    /// cancel without owning the lifecycle.
    async fn invoke_intent(
        &self,
        invocation: IntentInvocation,
        cancel: CancellationToken,
    ) -> Result<IntentResult, AgentError>;

    /// Cancel an in-flight invocation by id. The dispatcher calls
    /// this from [`crate::intent::dispatcher::IntentDispatcher::cancel`];
    /// the plugin process is expected to drop the in-flight
    /// correlation channel and emit a `Cancelled` response frame.
    async fn cancel_intent(&self, invocation_id: &InvocationId) -> Result<(), AgentError>;
}

#[async_trait]
pub trait RunStore: Send + Sync {
    async fn load(&self, run_id: &RunId) -> Result<RunSnapshot, AgentError>;
    async fn save_checkpoint(&self, checkpoint: RunCheckpoint) -> Result<(), AgentError>;
    async fn transition(
        &self,
        run_id: &RunId,
        next: crate::agent::state::RunStatus,
    ) -> Result<(), AgentError>;
}

#[async_trait]
pub trait EventSink: Send + Sync {
    async fn emit(
        &self,
        event: crate::agent::types::PendingAgentEvent,
    ) -> Result<EventEnvelope, AgentError>;
}
