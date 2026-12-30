// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `delegate` — hand a piece of work to an expert, from inside a conversation.
//!
//! The expert packages are installed and the executor that runs them lives in
//! the main process, so this tool is a thin relay: it says what to run, and the
//! answer comes back as the tool result. That keeps the subagent roster in one
//! place instead of teaching this crate about personas and package layouts.
//!
//! Why a native tool rather than a plugin tool: a plugin registration carries a
//! trust level and a mount token, and routing our own capability through that
//! machinery would make it look like something the user installed and could
//! revoke — it is not.

use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolError, ToolInvocation, ToolResult};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const REQUEST_PREFIX: &str = "delegate-";

/// A delegation runs a whole sub-conversation, so the ceiling is generous.
/// Longer than this and the useful part of the turn has already passed.
const DELEGATE_TIMEOUT: Duration = Duration::from_secs(300);

pub type DelegateWriter = tokio::io::BufWriter<tokio::io::Stdout>;

pub const DELEGATE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "expert": {
            "type": "string",
            "description": "Id of the expert to run. Omit it to get the list of installed experts."
        },
        "task": {
            "type": "string",
            "description": "What the expert should do, in one or two sentences. It runs with fresh context and no memory of this conversation."
        }
    },
    "additionalProperties": false
}"#;

pub struct DelegateTool {
    writer: Arc<Mutex<DelegateWriter>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, ToolError>>>>>,
}

impl std::fmt::Debug for DelegateTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("DelegateTool").finish_non_exhaustive()
    }
}

impl DelegateTool {
    pub fn new(writer: Arc<Mutex<DelegateWriter>>) -> Self {
        Self {
            writer,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Claim a reply addressed to this tool.
    ///
    /// Returns false for every other frame so the dispatcher can offer it to the
    /// other responders in turn — the same ordering rule the memory provider
    /// learned the hard way.
    pub async fn handle_response_frame(&self, frame: &Value) -> bool {
        if frame.get("method").is_some() {
            return false;
        }
        let Some(id) = frame.get("id").and_then(Value::as_str) else {
            return false;
        };
        if !id.starts_with(REQUEST_PREFIX) {
            return false;
        }
        let sender = self.pending.lock().await.remove(id);
        let Some(sender) = sender else { return true };
        let outcome = match (frame.get("error"), frame.get("result")) {
            (Some(error), _) => Err(ToolError::ExecutorUnavailable(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("delegation failed")
                    .to_owned(),
            )),
            (None, Some(result)) => Ok(result.clone()),
            (None, None) => Err(ToolError::ExecutorUnavailable(
                "delegation response carried neither result nor error".into(),
            )),
        };
        let _ = sender.send(outcome);
        true
    }
}

#[async_trait]
impl ToolExecutor for DelegateTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let expert = request
            .arguments
            .get("expert")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let task = request
            .arguments
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        // No expert is a *question*, not an error: the model has no way to know
        // what is installed, so asking is how it finds out. An error would make
        // it guess instead.
        if expert.is_empty() {
            return self.relay(json!({ "list": true }), &request, cancel).await;
        }
        if task.is_empty() {
            return Err(ToolError::InvalidArguments(
                "task is required when delegating to an expert".into(),
            ));
        }
        self.relay(
            json!({
                "expert": expert,
                "task": task,
                // The expert works on the directory this tool call belongs to,
                // not on wherever the host process happens to be.
                "workspaceRoot": request.scope.as_ref().and_then(|scope| scope.workspace_root.clone()),
                // The conversation this delegation belongs to. Without it the
                // child session cannot be filed under a parent, and a delegated
                // run is invisible to the transcript it happened for.
                "sessionId": request.scope.as_ref().and_then(|scope| scope.session_id.clone()),
            }),
            &request,
            cancel,
        )
        .await
    }

    async fn cancel(&self, _invocation_id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

impl DelegateTool {
    async fn relay(
        &self,
        mut params: Value,
        request: &ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id.clone()));
        }
        let request_id = format!("{REQUEST_PREFIX}{}", Uuid::new_v4());
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .await
            .insert(request_id.clone(), sender);
        // Both discovery and execution belong to a specific live parent.
        // Only the broker supplies this scope, never the model arguments.
        let scope = request.scope.as_ref();
        params["workspaceId"] = json!(scope.and_then(|s| s.workspace_id.as_deref()));
        params["sessionId"] = json!(scope.and_then(|s| s.session_id.as_deref()));
        params["runId"] = json!(request.run_id);
        params["invocationId"] = json!(request.invocation_id);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "delegate.invoke",
            "params": params,
        });
        let line = serde_json::to_string(&frame)
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        {
            let mut writer = self.writer.lock().await;
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|error| ToolError::ExecutorUnavailable(error.to_string()))?;
            writer
                .write_all(b"\n")
                .await
                .map_err(|error| ToolError::ExecutorUnavailable(error.to_string()))?;
            writer
                .flush()
                .await
                .map_err(|error| ToolError::ExecutorUnavailable(error.to_string()))?;
        }
        let waited = tokio::select! {
            outcome = receiver => outcome,
            _ = tokio::time::sleep(DELEGATE_TIMEOUT) => {
                self.pending.lock().await.remove(&request_id);
                return Err(ToolError::ExecutorUnavailable(
                    "delegation did not answer in time".into(),
                ));
            }
            _ = cancel.cancelled() => {
                self.pending.lock().await.remove(&request_id);
                return Err(ToolError::Cancelled(request.invocation_id.clone()));
            }
        };
        let payload = waited.map_err(|_| {
            ToolError::ExecutorUnavailable("delegation was abandoned".into())
        })??;
        Ok(ToolResult::json(payload))
    }
}
