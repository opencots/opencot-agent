// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors to isolate local work calls.
// Modified 2026-12-21 by OpenCoT Agent contributors to gate Telegram tools.
// Modified 2026-12-21 by OpenCoT Agent contributors for read-only scheduled turns.

use async_trait::async_trait;
use opencot_agent_core::{
    agent::types::{
        ToolCallRequest, ToolDefinition as AgentToolDefinition, ToolResult as AgentToolResult,
        ToolScope,
    },
    error::{AgentError, AgentResult},
    ports::ToolPort,
};
use opencot_protocol::bridge::{
    ExternalToolCancel, ExternalToolInvoke, ExternalToolResult, ExternalToolResultStatus,
    TOOL_EXTERNAL_CANCEL_METHOD, TOOL_EXTERNAL_INVOKE_METHOD,
};
use opencot_protocol::{OperationId, ToolInvocationId};
use opencot_tool_broker::approval::ApprovalRecord;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolBroker, ToolInvocation, ToolResult as BrokerToolResult};
use opencot_tool_broker::{ToolError, ToolResult};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncWriteExt, BufWriter},
    sync::{oneshot, Mutex as AsyncMutex},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::agent::SharedHostState;
use crate::hooks::exec::PreToolDecision;
use crate::run::effects::{EffectLedger, EffectRequest, EffectStatus};

const HOST_SCOPE_KEY: &str = "__opencotHostScope";

/// Error text for a *declared write* tool whose outcome was lost. It must not
/// contain the substrings `error_policy::classify_message` maps to a retryable
/// code (`timed out`, `timeout`, `connection`, `network`, a 5xx...), because
/// that classifier is what the run loop consults before retrying; wording that
/// trips it would silently restore the double-execute risk this guards against.
const WRITE_OUTCOME_UNKNOWN: &str =
    "MCP tool is a write operation; outcome unknown, retrying may execute it twice";

/// A retry here could execute the same write twice, so a declared write tool
/// reports the unknown outcome as non-retryable. Anything else (`Some(true)`,
/// `None`) keeps the previous, retryable text untouched.
fn outcome_unknown_error(
    read_only_hint: Option<bool>,
    retryable_text: &str,
    write_detail: &str,
) -> ToolError {
    match read_only_hint {
        Some(false) => {
            ToolError::ExecutorUnavailable(format!("{WRITE_OUTCOME_UNKNOWN} ({write_detail})"))
        }
        _ => ToolError::ExecutorUnavailable(retryable_text.to_owned()),
    }
}

fn timeout_error(read_only_hint: Option<bool>) -> ToolError {
    outcome_unknown_error(
        read_only_hint,
        "external tool timed out; outcome unknown; retryable=true",
        "no response before the deadline",
    )
}

fn connection_closed_error(read_only_hint: Option<bool>) -> ToolError {
    outcome_unknown_error(
        read_only_hint,
        "external connection closed; outcome unknown; retryable=true",
        "the host bridge went away",
    )
}

pub struct BrokerToolPort {
    broker: Arc<ToolBroker>,
    state: Option<SharedHostState>,
}

impl std::fmt::Debug for BrokerToolPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrokerToolPort")
            .field("broker", &"<ToolBroker>")
            .field("state", &self.state.as_ref().map(|_| "<SharedHostState>"))
            .finish()
    }
}

pub type ExternalToolWriter = BufWriter<tokio::io::Stdout>;

type ExternalPending = oneshot::Sender<Result<BrokerToolResult, ToolError>>;

/// Sends external tool requests over the same JSONL stream as normal RPC.
/// Responses are claimed before the request dispatcher sees them, so an
/// in-flight plugin call never blocks stdin processing for other requests.
pub struct ExternalToolStdioExecutor {
    writer: Arc<AsyncMutex<ExternalToolWriter>>,
    pending: Arc<AsyncMutex<HashMap<String, ExternalPending>>>,
    process_epoch: String,
    connection_epoch: String,
    timeout: Duration,
}

impl ExternalToolStdioExecutor {
    pub fn new(writer: Arc<AsyncMutex<ExternalToolWriter>>) -> Self {
        Self {
            writer,
            pending: Arc::new(AsyncMutex::new(HashMap::new())),
            process_epoch: format!("process-{}", Uuid::new_v4()),
            connection_epoch: format!("connection-{}", Uuid::new_v4()),
            timeout: Duration::from_secs(30),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn process_epoch(&self) -> &str {
        &self.process_epoch
    }
    pub fn connection_epoch(&self) -> &str {
        &self.connection_epoch
    }

    /// Returns true for every response-shaped frame, including an unknown or
    /// late id. This fences it from the normal request router.
    pub async fn handle_response_frame(&self, frame: &Value) -> bool {
        if frame.get("method").is_some() || frame.get("id").is_none() {
            return false;
        }
        let has_result = frame.get("result").is_some();
        let has_error = frame.get("error").is_some();
        if has_result == has_error {
            return false;
        }
        let Some(key) = rpc_id_key(frame.get("id").unwrap()) else {
            return true;
        };
        let sender = self.pending.lock().await.remove(&key);
        let Some(sender) = sender else {
            return true;
        };
        let result = if let Some(error) = frame.get("error") {
            Err(ToolError::ExecutorUnavailable(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("external tool handler failed")
                    .to_owned(),
            ))
        } else {
            self.parse_result(frame.get("result").unwrap())
        };
        let _ = sender.send(result);
        true
    }

    fn parse_result(&self, value: &Value) -> Result<BrokerToolResult, ToolError> {
        let result: ExternalToolResult =
            serde_json::from_value(value.clone()).map_err(|error| {
                ToolError::InvalidArguments(format!("invalid external tool result: {error}"))
            })?;
        if result.process_epoch != self.process_epoch
            || result.connection_epoch != self.connection_epoch
        {
            return Err(ToolError::ExecutorUnavailable(
                "external tool response epoch is stale; outcome unknown; retryable=true".into(),
            ));
        }
        match result.status {
            ExternalToolResultStatus::Completed => Ok(BrokerToolResult {
                output: result.output.unwrap_or(Value::Null),
                operation_id: result.operation_id,
            }),
            ExternalToolResultStatus::Cancelled => Err(ToolError::Cancelled(result.invocation_id)),
            ExternalToolResultStatus::Failed => Err(ToolError::ExecutorUnavailable(
                result
                    .error
                    .map(|error| error.message)
                    .unwrap_or_else(|| "external tool failed".into()),
            )),
            ExternalToolResultStatus::Unknown => Err(ToolError::ExecutorUnavailable(
                "external tool outcome unknown; retryable=true".into(),
            )),
        }
    }

    async fn write_frame(&self, value: Value) -> Result<(), ToolError> {
        let line = serde_json::to_string(&value)
            .map_err(|error| ToolError::ExecutorUnavailable(error.to_string()))?;
        let mut writer = self.writer.lock().await;
        writer.write_all(line.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
        Ok(())
    }
}

#[async_trait]
impl opencot_tool_broker::ExternalToolExecutor for ExternalToolStdioExecutor {
    async fn invoke_external(
        &self,
        request: opencot_tool_broker::ExternalToolRequest,
    ) -> Result<BrokerToolResult, ToolError> {
        self.invoke_external_with_cancel(request, CancellationToken::new())
            .await
    }

    async fn invoke_external_with_cancel(
        &self,
        request: opencot_tool_broker::ExternalToolRequest,
        cancel: CancellationToken,
    ) -> Result<BrokerToolResult, ToolError> {
        let invocation = request.invocation;
        // Work tools can spend only a local execution turn. Even a guessed
        // name or a leaked session override cannot grant another run access.
        let local_work = invocation.tool_name.starts_with("work_")
            || matches!(
                invocation.tool_name.as_str(),
                "memory_read" | "memory_search" | "memory_history"
                    | "memory_write" | "memory_update" | "memory_forget"
            );
        if local_work
            && !invocation.run_id.as_ref().is_some_and(|id| id.as_str().starts_with("work-"))
        {
            return Err(ToolError::PermissionDenied {
                tool_name: invocation.tool_name.clone(), required: vec![],
            });
        }
        // Captured before `params` takes the definition fields it needs, so the
        // timeout/closed arms can tell a declared write tool from a read one.
        let read_only_hint = request.definition.read_only_hint;
        let request_id = format!("external-{}", Uuid::new_v4());
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(request_id.clone(), sender);
        let scope = invocation
            .scope
            .clone()
            .ok_or_else(|| ToolError::PermissionDenied {
                tool_name: invocation.tool_name.clone(),
                required: vec![],
            })?;
        let params = ExternalToolInvoke {
            tool_name: invocation.tool_name.clone(),
            invocation_id: invocation.invocation_id.clone(),
            operation_id: invocation.operation_id.clone(),
            run_id: invocation.run_id.clone(),
            plugin_id: request.definition.plugin_id,
            generation: request.definition.generation,
            mount_token: scope.mount_token.clone(),
            arguments: invocation.arguments,
            scope: opencot_protocol::bridge::ExternalToolScope {
                workspace_id: scope
                    .workspace_id
                    .ok_or_else(|| ToolError::PermissionDenied {
                        tool_name: invocation.tool_name.clone(),
                        required: vec![],
                    })?,
                session_id: scope
                    .session_id
                    .ok_or_else(|| ToolError::PermissionDenied {
                        tool_name: invocation.tool_name.clone(),
                        required: vec![],
                    })?,
                capabilities: scope
                    .permissions
                    .capabilities
                    .iter()
                    .map(|value| format!("{value:?}").to_lowercase())
                    .collect(),
            },
            process_epoch: self.process_epoch.clone(),
            connection_epoch: self.connection_epoch.clone(),
        };
        if let Err(error) = self
            .write_frame(json!({
                "jsonrpc": "2.0", "id": request_id, "method": TOOL_EXTERNAL_INVOKE_METHOD,
                "params": params,
            }))
            .await
        {
            self.pending.lock().await.remove(&request_id);
            return Err(error);
        }
        let timeout = tokio::time::sleep(if local_work {
            Duration::from_secs(125)
        } else {
            self.timeout
        });
        tokio::pin!(timeout);
        let response = tokio::select! {
            response = receiver => response.map_err(|_| connection_closed_error(read_only_hint))?,
            _ = cancel.cancelled() => {
                self.pending.lock().await.remove(&request_id);
                self.cancel_external(&invocation.invocation_id).await?;
                return Err(ToolError::Cancelled(invocation.invocation_id));
            }
            _ = &mut timeout => {
                self.pending.lock().await.remove(&request_id);
                return Err(timeout_error(read_only_hint));
            }
        };
        response
    }

    async fn cancel_external(&self, id: &ToolInvocationId) -> Result<(), ToolError> {
        self.write_frame(json!({
            "jsonrpc": "2.0", "method": TOOL_EXTERNAL_CANCEL_METHOD,
            "params": ExternalToolCancel {
                invocation_id: id.clone(),
                process_epoch: self.process_epoch.clone(),
                connection_epoch: self.connection_epoch.clone(),
            },
        }))
        .await
    }
}

fn rpc_id_key(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|id| id.to_string()))
}

/// Executes editor tools against the same Host Core state used by the RPC
/// resource/editor routes. The ToolBroker owns approval and cancellation;
/// this executor only performs the already-authorized operation.
pub struct EditorToolExecutor {
    state: SharedHostState,
}

impl EditorToolExecutor {
    pub fn new(state: SharedHostState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl ToolExecutor for EditorToolExecutor {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let tool_name = request.tool_name.clone();
        let method = match tool_name.as_str() {
            "editor.list" => "editor.list",
            "editor.read" => "editor.get",
            "editor.open" => "editor.open",
            "editor.write" | "editor.save" => "document.write",
            "editor.revert" => "document.reload",
            "editor.close" => "editor.close",
            other => return Err(ToolError::ToolNotFound(other.to_owned())),
        };
        let mut params = request.arguments;
        if matches!(tool_name.as_str(), "editor.write" | "editor.save") {
            params["documentId"] = resolve_document_id(&self.state, &params)?;
            params["content"] = params
                .get("content")
                .cloned()
                .ok_or_else(|| ToolError::InvalidArguments("content is required".into()))?;
        } else if matches!(method, "document.reload") {
            params["documentId"] = resolve_document_id(&self.state, &params)?;
        }
        let mut result = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ToolError::ExecutorUnavailable("host state is poisoned".into()))?;
            crate::resource::route(&mut state, method, &params)
                .ok_or_else(|| ToolError::ToolNotFound(method.to_owned()))?
                .map_err(|error| ToolError::InvalidArguments(error.to_string()))?
        };
        if tool_name == "editor.read" {
            let document_id = result
                .get("editor")
                .and_then(Value::as_object)
                .and_then(|editor| editor.get("documentId"))
                .cloned()
                .ok_or_else(|| ToolError::InvalidArguments("editor has no documentId".into()))?;
            let document = {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| ToolError::ExecutorUnavailable("host state is poisoned".into()))?;
                crate::resource::route(
                    &mut state,
                    "document.read",
                    &json!({ "documentId": document_id }),
                )
                .ok_or_else(|| ToolError::ToolNotFound("document.read".into()))?
                .map_err(|error| ToolError::InvalidArguments(error.to_string()))?
            };
            result = json!({
                "editor": result["editor"].clone(),
                "document": document.get("document").cloned().unwrap_or(document),
            });
        }
        Ok(ToolResult::json(result))
    }

    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn resolve_document_id(state: &SharedHostState, params: &Value) -> Result<Value, ToolError> {
    let editor_id = params
        .get("editorId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError::InvalidArguments("editorId is required".into()))?;
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError::InvalidArguments("workspaceId is required".into()))?;
    let mut state = state
        .lock()
        .map_err(|_| ToolError::ExecutorUnavailable("host state is poisoned".into()))?;
    let editor =
        crate::resource::route(&mut state, "editor.get", &json!({ "editorId": editor_id }))
            .ok_or_else(|| ToolError::ToolNotFound("editor.get".into()))?
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
    let editor = editor
        .get("editor")
        .and_then(Value::as_object)
        .ok_or_else(|| ToolError::InvalidArguments("editor.get returned no editor".into()))?;
    if editor.get("workspaceId").and_then(Value::as_str) != Some(workspace_id) {
        return Err(ToolError::PathDenied {
            path: editor_id.to_owned(),
        });
    }
    editor
        .get("documentId")
        .cloned()
        .ok_or_else(|| ToolError::InvalidArguments("editor has no documentId".into()))
}

/// Everything a hook payload needs about the run being executed, resolved once
/// per tool call.
///
/// `None` when the run row, its workspace, or the workspace root cannot be
/// read. That is "there is nowhere to look for hooks", not "no opinion": with no
/// layers there is nothing to consult, and refusing every tool because a row is
/// unreadable would turn a database problem into a dead agent.
#[derive(Debug, Clone)]
struct RunHookContext {
    paths: crate::hooks::HookPaths,
    run_id: String,
    session_id: String,
    workspace_id: String,
}

fn run_hook_context(state: &SharedHostState, run_id: &str) -> Option<RunHookContext> {
    let state = state.lock().ok()?;
    let record = crate::run::repository::RunStore::get(
        &state.runtime,
        &opencot_protocol::RunId::new(run_id),
    )
    .ok()??;
    let workspace_id = record.workspace_id.clone()?;
    let paths = crate::hooks::paths_for(&state, workspace_id.as_str())?;
    Some(RunHookContext {
        paths,
        run_id: run_id.to_owned(),
        session_id: record.session_id.as_str().to_owned(),
        workspace_id,
    })
}

/// Ask hooks may only pause a run when a matching lease is still live.
fn approver_attached(state: &SharedHostState, context: &RunHookContext) -> bool {
    state.lock().is_ok_and(|state| {
        state.approval_leases.available(&context.workspace_id, &context.session_id)
    })
}

/// Consult `PreToolUse` off the async worker: it spawns child processes.
async fn consult_gate(
    context: &RunHookContext,
    tool_name: &str,
    arguments: &Value,
) -> crate::hooks::exec::PreToolDecision {
    let paths = context.paths.clone();
    let payload = json!({
        "session_id": context.session_id,
        "workspace_id": context.workspace_id,
        "run_id": context.run_id,
        "tool_name": tool_name,
        "tool_input": arguments,
    });
    let workspace = context.workspace_id.clone();
    let name = tool_name.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::hooks::exec::consult_pre_tool(&paths, &name, &payload, Some(workspace.as_str()))
    })
    .await
    // The closure is panic-free by construction (no unwrap on external data);
    // an `Allow` here is the same answer as "no hook configured".
    .unwrap_or(crate::hooks::exec::PreToolDecision::Allow)
}

/// A refusal is a **tool result**, not a failed run: the model reads it and can
/// change course, the same way a person's denial is delivered (see
/// [`ToolPort::approve`]).
fn denied_tool_result(invocation_id: ToolInvocationId, message: String) -> AgentToolResult {
    AgentToolResult {
        invocation_id,
        output: json!({
            "denied": true,
            "approved": false,
            "source": "PreToolUse",
            "message": message,
        }),
        is_error: true,
    }
}

/// Fire `SubagentStart` / `SubagentStop` for one delegation.
///
/// Notification only, and detached: the delegation is a long tool call, and a
/// hook with a 30 s timeout must not become its latency.
fn fire_subagent_event(
    context: &RunHookContext,
    event: &'static str,
    arguments: &Value,
    status: Option<&str>,
) {
    crate::hooks::exec::fire_and_forget(
        context.paths.clone(),
        event,
        json!({
            "session_id": context.session_id,
            "workspace_id": context.workspace_id,
            "run_id": context.run_id,
            "expert": arguments.get("expert").and_then(Value::as_str),
            "task": arguments.get("task").and_then(Value::as_str),
            "status": status,
        }),
        Some(context.workspace_id.clone()),
    );
}

/// Arguments larger than this are sent as a preview instead of themselves.
const POST_TOOL_ARGUMENT_LIMIT: usize = 4 * 1024;

/// Arguments as a `PostToolUse` hook should see them.
///
/// A `write` call can carry a whole file; shipping it verbatim to a hook that
/// only wanted to know *what* was written would make every big edit cost its
/// size again in a pipe. Past the limit the arguments become
/// `{ "truncated": true, "preview": "…" }`, which is honest about being partial
/// instead of silently dropping keys.
fn bounded_arguments(arguments: &Value) -> Value {
    let encoded = arguments.to_string();
    if encoded.chars().count() <= POST_TOOL_ARGUMENT_LIMIT {
        return arguments.clone();
    }
    let preview: String = encoded.chars().take(POST_TOOL_ARGUMENT_LIMIT).collect();
    json!({"truncated": true, "preview": preview})
}

/// Fire `PostToolUse` for one tool call that has finished.
///
/// Notification only: it is detached (see
/// [`crate::hooks::exec::fire_post_tool_use`]), so neither a slow hook nor a
/// broken one can change the result this call returns or fail the run. The
/// `systemAppend` it produces is stashed for the *next* turn by the executor.
fn fire_post_tool_use(
    context: &RunHookContext,
    tool_name: &str,
    arguments: &Value,
    is_error: bool,
    duration_ms: u64,
) {
    crate::hooks::exec::fire_post_tool_use(
        context.paths.clone(),
        context.session_id.clone(),
        tool_name.to_owned(),
        json!({
            "session_id": context.session_id,
            "workspace_id": context.workspace_id,
            "run_id": context.run_id,
            "tool_name": tool_name,
            "arguments": bounded_arguments(arguments),
            "is_error": is_error,
            // The desktop's older payload spelling, kept because scripts written
            // against it read `ok` and would otherwise see nothing.
            "ok": !is_error,
            "duration_ms": duration_ms,
        }),
        Some(context.workspace_id.clone()),
    );
}

/// Fire `PostToolUse` for a call that ran after an approval was answered.
///
/// The tool name and arguments come from the approval record: by the time the
/// answer lands, the original `ToolCallRequest` is gone. A record with no run,
/// or a run whose workspace cannot be resolved, is simply not notified — the
/// hook layers live per workspace.
fn fire_approved_post_tool_use(
    state: &Option<SharedHostState>,
    record: Option<&ApprovalRecord>,
    is_error: bool,
    duration_ms: u64,
) {
    let (Some(state), Some(record)) = (state.as_ref(), record) else {
        return;
    };
    let Some(run_id) = record.run_id.as_ref().map(|id| id.as_str()) else {
        return;
    };
    let Some(context) = run_hook_context(state, run_id) else {
        return;
    };
    fire_post_tool_use(
        &context,
        &record.tool_name,
        &record.request.arguments,
        is_error,
        duration_ms,
    );
}

fn split_host_scope(mut arguments: Value) -> (Option<String>, Value) {
    let run_id = arguments
        .as_object_mut()
        .and_then(|object| object.remove(HOST_SCOPE_KEY))
        .and_then(|value| {
            value
                .get("runId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    (run_id, arguments)
}

fn host_scope(
    state: &SharedHostState,
    run_id: &str,
    scope: opencot_tool_broker::InvocationScope,
) -> AgentResult<opencot_tool_broker::InvocationScope> {
    let state = state.lock().map_err(|_| lock_error())?;
    let record = crate::run::repository::RunStore::get(
        &state.runtime,
        &opencot_protocol::RunId::new(run_id),
    )
    .map_err(db_error)?
    .ok_or_else(|| AgentError::Message(format!("run not found: {run_id}")))?;
    let workspace_id = record
        .workspace_id
        .ok_or_else(|| AgentError::Message(format!("run {run_id} has no workspace scope")))?;
    // The directory the tools resolve against. Read from the workspace row
    // rather than trusting the process: host-core is spawned once, so its own
    // working directory is wherever Electron happened to start — the wrong
    // answer for every workspace but that one.
    let workspace_root = state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id=?1",
            [workspace_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .ok();
    // The tools this session already agreed to run without asking. Read here
    // rather than carried on the run: the user can add one mid-conversation,
    // and an approval that keeps asking until the next run would look broken.
    let allowed_tools =
        crate::session::run_settings::SessionSettings::load(&state.runtime, record.session_id.as_str())
            .map(|settings| settings.allowed_tools())
            .unwrap_or_default();
    Ok(scope
        .with_host_scope(workspace_id, record.session_id.as_str(), run_id)
        .with_workspace_root(workspace_root.as_deref())
        .with_allowed_tools(allowed_tools))
}

/// The normalized MCP policy persisted with a run, re-derived from stored
/// metadata rather than anything the caller re-sends. `None` means the run
/// never selected a connector, which is a closed door rather than an open one.
fn run_mcp_policy(
    state: &SharedHostState,
    run_id: &str,
) -> AgentResult<Option<opencot_protocol::commands::McpRunPolicy>> {
    let state = state.lock().map_err(|_| lock_error())?;
    let metadata = crate::run::repository::RunStore::request_metadata(
        &state.runtime,
        &opencot_protocol::RunId::new(run_id),
    )
    .map_err(db_error)?;
    // A malformed stored policy degrades to "no MCP access" rather than an
    // error, so a corrupt history row cannot wedge a resumed run.
    Ok(opencot_protocol::commands::mcp_policy_from_metadata(metadata.as_ref())
        .unwrap_or(None)
        .filter(|policy| !policy.is_empty()))
}

/// The plugin policy persisted with a run, re-derived from stored metadata.
///
/// Unlike the MCP policy, an absent or empty value means **every enabled
/// plugin**, not none: plugins were never gated per run before this field
/// existed, so defaulting a run that says nothing to "no plugin tools" would
/// quietly disable tools that worked yesterday. Only an explicit `selected`
/// policy narrows.
fn run_plugin_policy(
    state: &SharedHostState,
    run_id: &str,
) -> AgentResult<opencot_protocol::commands::PluginRunPolicy> {
    let state = state.lock().map_err(|_| lock_error())?;
    let metadata = crate::run::repository::RunStore::request_metadata(
        &state.runtime,
        &opencot_protocol::RunId::new(run_id),
    )
    .map_err(db_error)?;
    // A malformed policy degrades to "no narrowing" for the same reason: a
    // corrupt row must not wedge a resumed run by hiding its tools.
    Ok(opencot_protocol::commands::plugin_policy_from_metadata(metadata.as_ref())
        .unwrap_or(None)
        .unwrap_or_default())
}

/// Reject a plugin tool this run was never allowed to use.
///
/// Enforced at the port like the MCP gate, so hiding a tool from the list is not
/// the only defence — a tool named by the model is still refused.
fn ensure_plugin_tool_permitted(
    state: &SharedHostState,
    run_id: &str,
    definition: &opencot_tool_broker::ToolDefinition,
) -> AgentResult<()> {
    let policy = run_plugin_policy(state, run_id)?;
    if policy.permits(definition.plugin_id.as_ref().map(|id| id.as_str())) {
        return Ok(());
    }
    Err(AgentError::Message(format!(
        "PLUGIN_TOOL_NOT_SELECTED: run {run_id} may not use tool {} from plugin {}",
        definition.name,
        definition
            .plugin_id
            .as_ref()
            .map(|id| id.as_str())
            .unwrap_or_default()
    )))
}

/// Resolve the effective MCP policy for a run. An empty policy permits no
/// connector tool at all, which is the fail-closed default for a run that
/// either stored no policy or stored one that no longer resolves.
fn effective_mcp_policy(
    state: &SharedHostState,
    run_id: &str,
) -> AgentResult<opencot_protocol::commands::McpRunPolicy> {
    Ok(run_mcp_policy(state, run_id)?.unwrap_or_default())
}

/// Reject a connector tool that this run was never allowed to use. Enforced at
/// the port, not in the renderer, so a hidden tool cannot be called by name.
fn ensure_mcp_tool_permitted(
    state: &SharedHostState,
    run_id: &str,
    definition: &opencot_tool_broker::ToolDefinition,
) -> AgentResult<()> {
    let Some(connector_id) = definition.connector_id.as_deref() else {
        // Native/core and non-connector plugin tools are never restricted by
        // the MCP policy.
        return Ok(());
    };
    let policy = effective_mcp_policy(state, run_id)?;
    if policy.permits(Some(connector_id), definition.name.as_str()) {
        return Ok(());
    }
    Err(AgentError::Message(format!(
        "MCP_TOOL_NOT_SELECTED: run {run_id} may not use tool {} from connector {connector_id}",
        definition.name
    )))
}

/// The tool policy this run is under: the agent's `tools:` list from its file,
/// narrowed by whatever this conversation switched off.
///
/// Read per call rather than cached, for the same reason the MCP policy is:
/// the file is the artifact a person edits, and a cached copy would make an
/// edit look like it did nothing until the next restart.
fn effective_tool_policy(
    state: &SharedHostState,
    run_id: &str,
) -> AgentResult<crate::tool_policy::EffectiveToolPolicy> {
    let state = state.lock().map_err(|_| lock_error())?;
    let Some(record) = crate::run::repository::RunStore::get(&state.runtime, &opencot_protocol::RunId::new(run_id))
        .map_err(db_error)?
    else {
        return Ok(crate::tool_policy::EffectiveToolPolicy::default());
    };
    let overrides = crate::tool_policy::session_overrides(&state.runtime, record.session_id.as_str())
        .map_err(|error| AgentError::Message(format!("read tool overrides: {error:#}")))?;
    // The agent is whatever the session pinned, not whatever the file says
    // today: a pin that moved would make the same conversation answer with
    // different abilities between two turns.
    let stored = crate::session::composition::load(&state.runtime, record.session_id.as_str()).ok();
    // The pin wins. A session that recorded the list it started with must not be
    // re-pointed by an edit to `AGENT.md` — that is the difference between a
    // version and a setting.
    let pinned = stored
        .as_ref()
        .filter(|stored| stored.snapshot.is_pinned())
        .and_then(|stored| stored.tool_policy.clone());
    let agent = match pinned {
        Some(policy) => policy,
        None => {
            let agent_id = stored
                .as_ref()
                .filter(|stored| stored.snapshot.is_pinned())
                .and_then(|stored| stored.snapshot.agent_id.as_ref().map(|id| id.as_str().to_owned()));
            let root = record.workspace_id.as_deref().and_then(|workspace_id| {
                state
                    .runtime
                    .query_row(
                        "SELECT root_path FROM workspaces WHERE id=?1",
                        [workspace_id],
                        |row| row.get::<_, String>(0),
                    )
                    .ok()
                    .map(std::path::PathBuf::from)
            });
            match (agent_id.as_deref(), root.as_deref()) {
                // No pin recorded: a session that predates the column reads the
                // file, which is what it was actually running with.
                (Some(agent_id), Some(root)) => crate::agents::read_tool_policy(root, agent_id),
                // No agent, no opinion — a plain chat has always had every tool.
                _ => crate::tool_policy::AgentToolPolicy::unfiltered(),
            }
        }
    };
    Ok(crate::tool_policy::EffectiveToolPolicy {
        agent,
        overrides,
        note: None,
    })
}

/// Reject a tool the run's agent never allowed.
///
/// Enforced at the port like the MCP and plugin gates: hiding a tool from the
/// list is not the only defence, and a name guessed by the model is refused
/// before any side effect.
fn ensure_tool_policy_permits(
    state: &SharedHostState,
    run_id: &str,
    tool_name: &str,
) -> AgentResult<()> {
    let policy = effective_tool_policy(state, run_id)?;
    if policy.allows(tool_name) {
        return Ok(());
    }
    Err(AgentError::Message(format!(
        "TOOL_NOT_SELECTED: run {run_id} may not use tool {tool_name} ({})",
        policy
            .reason(tool_name)
            .unwrap_or_else(|| "not available".to_owned())
    )))
}

impl BrokerToolPort {
    pub fn new(broker: Arc<ToolBroker>) -> Self {
        Self {
            broker,
            state: None,
        }
    }

    pub fn new_with_state(broker: Arc<ToolBroker>, state: SharedHostState) -> Self {
        Self {
            broker,
            state: Some(state),
        }
    }
}

/// Never let the model, a guessed tool name, or session settings widen the
/// supervisor's grant. The run ID is stamped by DurableToolPort.
fn managed_tools(state: &SharedHostState, run_id: &str) -> AgentResult<Option<Vec<String>>> {
    if !crate::runtime::authority::managed() {
        return Ok(None);
    }
    let state = state.lock().map_err(|_| lock_error())?;
    let names = crate::runtime::authority::permitted(&state.runtime, run_id)
        .map_err(|_| AgentError::Message("Agent tool authorization unavailable".into()))?;
    Ok(Some(names))
}

fn require_managed_tool(
    state: Option<&SharedHostState>, run_id: Option<&str>, tool_name: &str,
) -> AgentResult<()> {
    if !crate::runtime::authority::managed() {
        return Ok(());
    }
    if let (Some(state), Some(run)) = (state, run_id) {
        if managed_tools(state, run)?.is_some_and(|names| names.iter().any(|name| name == tool_name)) {
            return Ok(());
        }
    }
    Err(AgentError::Message("Agent tool outside run grant".into()))
}

#[async_trait]
impl ToolPort for BrokerToolPort {
    async fn list(&self, scope: &ToolScope) -> AgentResult<Vec<AgentToolDefinition>> {
        let definitions = self.broker.list();
        // Both gates are per-run capabilities. Without a run there is no policy
        // to evaluate, so connector tools stay hidden rather than leaking every
        // registered connector into every agent; plugin tools stay visible
        // because "no run" has never meant "no plugins", and hiding them would
        // disable tools that worked before this policy existed.
        let filtered: Vec<opencot_tool_broker::ToolDefinition> =
            match (self.state.as_ref(), scope.run_id.as_ref()) {
                (Some(state), Some(run_id)) => {
                    let policy = effective_mcp_policy(state, run_id.as_str())?;
                    let plugins = run_plugin_policy(state, run_id.as_str())?;
                    let tools = effective_tool_policy(state, run_id.as_str())?;
                    let names = managed_tools(state, run_id.as_str())?;
                    let kept: Vec<opencot_tool_broker::ToolDefinition> = definitions
                        .into_iter()
                        .filter(|tool| {
                            policy.permits(tool.connector_id.as_deref(), tool.name.as_str())
                                && plugins.permits(tool.plugin_id.as_ref().map(|id| id.as_str()))
                                && tools.allows(tool.name.as_str())
                                && names.as_ref().is_none_or(|items| {
                                    tool.plugin_id.is_none() && tool.connector_id.is_none() && items.contains(&tool.name)
                                })
                        })
                        .collect();
                    let _ = run_id;
                    kept
                }
                _ => definitions
                    .into_iter()
                    .filter(|tool| !tool.is_connector_tool())
                    .collect(),
            };
        Ok(filtered
            .into_iter()
            .map(|tool| AgentToolDefinition {
                name: tool.name,
                description: tool.description,
                input_schema: tool.input_schema,
            })
            .collect())
    }

    async fn invoke(
        &self,
        request: ToolCallRequest,
        cancel: CancellationToken,
    ) -> AgentResult<AgentToolResult> {
        let invocation_id = request.invocation_id.clone();
        let (host_run_id, arguments) = split_host_scope(request.arguments);
        require_managed_tool(self.state.as_ref(), host_run_id.as_deref(), &request.tool_name)?;
        let definition = self
            .broker
            .get(&request.tool_name)
            .ok_or_else(|| AgentError::Message(format!("tool not found: {}", request.tool_name)))?;
        if crate::runtime::authority::managed() && (definition.plugin_id.is_some() || definition.connector_id.is_some()) {
            return Err(AgentError::Message("Unscoped plugin tool".into()));
        }
        // Authorize before any side effect: a tool the run was never shown
        // cannot be called by guessing its name.
        if let (Some(state), Some(run_id)) = (&self.state, host_run_id.as_deref()) {
            ensure_mcp_tool_permitted(state, run_id, &definition)?;
            ensure_plugin_tool_permitted(state, run_id, &definition)?;
            ensure_tool_policy_permits(state, run_id, definition.name.as_str())?;
        } else if definition.is_connector_tool() {
            return Err(AgentError::Message(format!(
                "MCP_TOOL_NOT_SELECTED: tool {} requires a run-scoped MCP policy",
                definition.name
            )));
        }
        /*
         * `PreToolUse`: the one hook that runs **before** the tool does.
         *
         * It sits after the policy gates on purpose — a hook may narrow or
         * rewrite a call the run was already allowed to make, but it must not
         * be able to conjure a tool the run was never shown (that is what the
         * three `ensure_*` calls above are for).
         *
         * The four states land here, and nowhere later:
         *   allow  -> the call proceeds untouched
         *   deny   -> a failed tool result the model reads; the run continues
         *   ask    -> the broker's existing approval path, or a deny when there
         *             is nobody to ask (see `approver_attached`)
         *   modify -> the arguments are replaced; the broker's schema check is
         *             still the last word, so a rewrite cannot smuggle
         *             malformed input past validation
         */
        let mut arguments = arguments;
        if host_run_id.as_deref().is_some_and(|id| id.starts_with("scheduled-"))
            && (definition.plugin_id.is_some()
                || definition.external
                || !matches!(
                    definition.name.as_str(),
                    "read" | "read_file" | "list_dir" | "grep_search" | "file_search"
                ))
        {
            return Ok(denied_tool_result(
                invocation_id,
                "Scheduled jobs can only read the workspace".to_owned(),
            ));
        }
        let remote = host_run_id
            .as_deref()
            .is_some_and(|id| id.starts_with("telegram-"));
        if remote
            && (definition.plugin_id.is_some()
                || definition.external
                || !matches!(
                    definition.name.as_str(),
                    "read" | "read_file" | "list_dir" | "grep_search" | "file_search" | "create_file"
                ))
        {
            return Ok(denied_tool_result(
                invocation_id,
                "Tool unavailable in private chat".to_owned(),
            ));
        }
        let mut force_approval = remote && definition.name == "create_file";
        let mut hook_context: Option<RunHookContext> = None;
        if let (Some(state), Some(run_id)) = (&self.state, host_run_id.as_deref()) {
            if let Some(context) = run_hook_context(state, run_id) {
                let gate = consult_gate(&context, &definition.name, &arguments).await;
                match gate {
                    PreToolDecision::Allow => {}
                    PreToolDecision::Deny { reason } => {
                        return Ok(denied_tool_result(invocation_id, reason));
                    }
                    PreToolDecision::Ask {
                        reason,
                        arguments: modified,
                    } => {
                        if let Some(modified) = modified {
                            arguments = modified;
                        }
                        if approver_attached(state, &context) {
                            // The desktop is attached and can show the pane;
                            // `force_approval` sends this call down the same
                            // record-and-answer path every other approval uses.
                            force_approval = true;
                        } else {
                            // Headless: no approval surface is registered, so an
                            // `ask` must never read as permission. Fail closed
                            // and say exactly why, so the model can tell the
                            // difference between "a person said no" and "there
                            // was nobody to ask".
                            let detail = reason
                                .map(|reason| format!("（{reason}）"))
                                .unwrap_or_default();
                            return Ok(denied_tool_result(
                                invocation_id,
                                format!(
                                    "ask 被降级为 deny：没有可询问的审批者{detail}。\
                                     这个 hook 要求人工确认，但宿主当前是 headless / 无人确认状态。"
                                ),
                            ));
                        }
                    }
                    PreToolDecision::Modify {
                        arguments: modified,
                        ..
                    } => {
                        arguments = modified;
                    }
                }
                hook_context = Some(context);
            }
        }
        // Only `delegate` needs the arguments again after the invocation takes
        // them: its payload says which expert and task the subagent run is for.
        let delegate_arguments =
            (definition.name == "delegate").then(|| arguments.clone());
        // `PostToolUse` reports what ran, and by then the invocation owns the
        // arguments. Cloned only when a hook layer was resolvable at all, so a
        // session with no `hooks.json` pays nothing for this.
        let post_tool_arguments = hook_context.as_ref().map(|_| arguments.clone());
        let mut invocation =
            ToolInvocation::new(request.invocation_id, request.tool_name, arguments);
        invocation = invocation.with_permission_mode(request.permission_mode);
        if remote && force_approval {
            // Providers may reuse a tool-call ID across turns. Never use that
            // provider-controlled ID as the durable permission record key.
            invocation = invocation.with_operation_id(OperationId::new(format!(
                "telegram-approval-{}", uuid::Uuid::new_v4()
            )));
        }
        if let Some(generation) = definition.generation {
            invocation = invocation.with_plugin_generation(generation);
        }
        let plugin_scope = definition
            .plugin_id
            .clone()
            .map(|plugin| {
                let scope = opencot_tool_broker::InvocationScope::for_plugin(
                    plugin,
                    opencot_tool_broker::ToolPermissions::for_capability(definition.capability),
                );
                // 连接器工具必须带上注册时的 mount token：插件桥用它选出"哪个进程
                // 来回答"。少了它，MCP 工具在 agent run 里永远是
                // `plugin identity is required`（工具看得见、授权也过了，就是dispath
                // 没地方去）。
                match definition.mount_token.as_deref() {
                    Some(token) => scope.with_mount_token(token),
                    None => scope,
                }
            })
            .unwrap_or_else(opencot_tool_broker::InvocationScope::native);
        // PreToolUse may have awaited the operator or a hook process.
        require_managed_tool(self.state.as_ref(), host_run_id.as_deref(), &definition.name)?;
        let scope = if let (Some(state), Some(run_id)) = (&self.state, host_run_id.as_deref()) {
            host_scope(state, run_id, plugin_scope)?
        } else {
            plugin_scope
        };
        let invocation = if let Some(run_id) = host_run_id {
            invocation
                .with_run_id(opencot_protocol::RunId::new(run_id))
                .with_scope(scope.clone())
        } else {
            invocation.with_scope(scope.clone())
        };
        /*
         * `delegate` is this host's subagent boundary: the tool hands a whole
         * sub-conversation to an expert and waits for it. `SubagentStart` /
         * `SubagentStop` are notifications only — nothing in this batch lets a
         * hook ask the delegation to continue, and claiming otherwise would be
         * a `Stop` semantics that does not exist. Detached, like every other
         * notification: a slow hook must not add its latency to the delegation.
         */
        let is_delegate = delegate_arguments.is_some() && hook_context.is_some();
        if is_delegate {
            if let (Some(context), Some(arguments)) =
                (hook_context.as_ref(), delegate_arguments.as_ref())
            {
                fire_subagent_event(context, "subagent.started", arguments, None);
            }
        }
        let dispatch_started = std::time::Instant::now();
        let dispatch = if force_approval {
            self.broker
                .invoke_requiring_approval(invocation, scope, cancel)
                .await
        } else {
            self.broker
                .invoke_with_scope_and_cancel(invocation, scope, cancel)
                .await
        };
        let dispatch_ms = dispatch_started.elapsed().as_millis() as u64;
        /*
         * `PostToolUse`: the notification that runs **after** the tool did.
         *
         * Symmetric with the `PreToolUse` consult above and at the same place —
         * the port, so every tool the agent can call passes through it. Three
         * cases, and only the first is "the tool ran":
         *
         *   Ok(result), no operation -> it ran; report it
         *   Ok(result), operationId -> it parked at an approval and has *not*
         *                              run; `approve` reports it when it does
         *   Err(_)                   -> it ran and failed; report that too
         *
         * Nothing here can change what the model gets: the notification is
         * detached and a broken hook only writes `lastRun`.
         */
        if let (Some(context), Some(arguments)) =
            (hook_context.as_ref(), post_tool_arguments.as_ref())
        {
            match &dispatch {
                Ok(result) if result.operation_id.is_none() => {
                    fire_post_tool_use(context, &definition.name, arguments, false, dispatch_ms);
                }
                Ok(_) => {}
                Err(_) => {
                    fire_post_tool_use(context, &definition.name, arguments, true, dispatch_ms);
                }
            }
        }
        if is_delegate {
            if let (Some(context), Some(arguments)) =
                (hook_context.as_ref(), delegate_arguments.as_ref())
            {
                let status = match &dispatch {
                    Ok(result) if result.operation_id.is_some() => "waiting_approval",
                    Ok(_) => "ok",
                    Err(_) => "failed",
                };
                fire_subagent_event(context, "subagent.stopped", arguments, Some(status));
            }
        }
        let result = dispatch.map_err(map_tool_error)?;
        Ok(AgentToolResult {
            invocation_id,
            output: broker_output(result),
            is_error: false,
        })
    }

    async fn cancel(&self, invocation_id: &ToolInvocationId) -> AgentResult<()> {
        self.broker
            .cancel(invocation_id)
            .await
            .map_err(map_tool_error)
    }

    async fn approve(
        &self,
        operation_id: OperationId,
        approved: bool,
    ) -> AgentResult<AgentToolResult> {
        /*
         * 拒绝**不是**错误，是一条 tool result。
         *
         * broker 的 `approve(id, false)` 返回 `Ok(Err(ApprovalDenied))`。这里以前把内层
         * Err 也映射成 `AgentError`，后果是一连串：`answer_approval` 整体失败 → 宿主把
         * 那条 pending 记录 `restore_pending` 打回 pending → run 永远停在
         * `waiting_approval`。用户看到的是"点了拒绝没反应"，而模型那边也永远收不到
         * "工具被拒绝"这个结果，没法接着说一句。
         *
         * 现在把拒绝变成一条 `is_error = true` 的 tool result：run 照常往下走，模型看到
         * 明确的拒绝说明，记录由 `finish_pending_operation` 落成 `denied`。
         */
        // Read before answering: the broker consumes the record, and it is the
        // only place `PostToolUse` can learn which tool this was and with what
        // arguments (`invoke` returned before anything ran).
        let record = self.broker.approval(&operation_id);
        let approve_started = std::time::Instant::now();
        let outcome = self
            .broker
            .approve(operation_id, approved)
            .await
            .map_err(map_tool_error)?;
        let approve_ms = approve_started.elapsed().as_millis() as u64;
        match outcome {
            Ok(result) => {
                // The tool really ran, possibly long after `invoke` returned.
                fire_approved_post_tool_use(&self.state, record.as_ref(), false, approve_ms);
                Ok(AgentToolResult {
                    invocation_id: ToolInvocationId::new("approval-result"),
                    output: broker_output(result),
                    is_error: false,
                })
            }
            Err(ToolError::ApprovalDenied { .. }) => Ok(AgentToolResult {
                invocation_id: ToolInvocationId::new("approval-result"),
                output: serde_json::json!({
                    "denied": true,
                    "approved": false,
                    "message": "用户拒绝了这个工具调用。不要重复同一个调用；如果仍需继续，请先用文字说明你打算做什么并征求同意。",
                }),
                is_error: true,
            }),
            Err(error) => {
                // It ran and failed: still a `PostToolUse`, with `is_error` set.
                fire_approved_post_tool_use(&self.state, record.as_ref(), true, approve_ms);
                Err(map_tool_error(error))
            }
        }
    }

    async fn pending_operation(&self, operation_id: &OperationId) -> AgentResult<Option<Value>> {
        Ok(self
            .broker
            .approval(operation_id)
            .map(serde_json::to_value)
            .transpose()?)
    }

    async fn restore_operation(&self, record: Value) -> AgentResult<()> {
        let record: ApprovalRecord = serde_json::from_value(record)?;
        self.broker
            .restore_approvals([record])
            .map_err(|error| AgentError::Message(error.to_string()))
    }
}

pub struct DurableToolPort {
    state: SharedHostState,
    inner: Arc<dyn ToolPort>,
    run_id: String,
}

impl std::fmt::Debug for DurableToolPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableToolPort")
            .field("state", &"<SharedHostState>")
            .field("inner", &"<dyn ToolPort>")
            .field("run_id", &self.run_id)
            .finish()
    }
}

impl DurableToolPort {
    pub fn new(
        state: SharedHostState,
        inner: Arc<dyn ToolPort>,
        run_id: impl Into<String>,
    ) -> Self {
        Self {
            state,
            inner,
            run_id: run_id.into(),
        }
    }
}

#[async_trait]
impl ToolPort for DurableToolPort {
    async fn list(&self, scope: &ToolScope) -> AgentResult<Vec<AgentToolDefinition>> {
        self.inner.list(scope).await
    }

    async fn invoke(
        &self,
        request: ToolCallRequest,
        cancel: CancellationToken,
    ) -> AgentResult<AgentToolResult> {
        let idempotency_key = format!("{}:{}", self.run_id, request.invocation_id.as_str());
        let request_json = serde_json::json!({
            "toolName": request.tool_name.clone(),
            "arguments": request.arguments.clone(),
        });
        let (record, inserted) = {
            let mut state = self.state.lock().map_err(|_| lock_error())?;
            EffectLedger::begin_with_claim(
                &mut state.runtime,
                EffectRequest::new(
                    self.run_id.clone(),
                    request.invocation_id.as_str(),
                    "tool",
                    idempotency_key.clone(),
                    request_json.clone(),
                ),
            )
            .map_err(db_error)?
        };
        if record.request_json != request_json {
            return Err(AgentError::Message(format!(
                "tool effect idempotency key reused with different request: {idempotency_key}"
            )));
        }
        if !inserted {
            return match record.status {
                EffectStatus::Completed => record
                    .result_json
                    .ok_or_else(|| {
                        AgentError::Message(format!(
                            "completed tool effect has no result: {idempotency_key}"
                        ))
                    })
                    .and_then(|result| serde_json::from_value(result).map_err(Into::into)),
                EffectStatus::Failed => Err(AgentError::Message(format!(
                    "tool effect previously failed: {idempotency_key}"
                ))),
                EffectStatus::Pending
                | EffectStatus::Running
                | EffectStatus::Recoverable
                | EffectStatus::ManualIntervention => Err(AgentError::Message(format!(
                    "tool effect is already in progress: {idempotency_key}"
                ))),
            };
        }

        let mut scoped_request = request.clone();
        if let Value::Object(arguments) = &mut scoped_request.arguments {
            arguments.insert(HOST_SCOPE_KEY.into(), json!({"runId": self.run_id}));
        }
        let result = match self.inner.invoke(scoped_request, cancel).await {
            Ok(result) => {
                let encoded = serde_json::to_value(&result)?;
                let mut state = self.state.lock().map_err(|_| lock_error())?;
                EffectLedger::complete(&mut state.runtime, &idempotency_key, encoded)
                    .map_err(db_error)?;
                Ok(result)
            }
            Err(error) => {
                let mut state = self.state.lock().map_err(|_| lock_error())?;
                EffectLedger::fail(
                    &mut state.runtime,
                    &idempotency_key,
                    serde_json::json!({"error": error.to_string()}),
                )
                .map_err(db_error)?;
                Err(error)
            }
        };
        result
    }

    async fn cancel(&self, invocation_id: &ToolInvocationId) -> AgentResult<()> {
        self.inner.cancel(invocation_id).await
    }

    async fn approve(
        &self,
        operation_id: OperationId,
        approved: bool,
    ) -> AgentResult<AgentToolResult> {
        self.inner.approve(operation_id, approved).await
    }

    async fn pending_operation(&self, operation_id: &OperationId) -> AgentResult<Option<Value>> {
        self.inner.pending_operation(operation_id).await
    }

    async fn restore_operation(&self, record: Value) -> AgentResult<()> {
        self.inner.restore_operation(record).await
    }
}

fn lock_error() -> AgentError {
    AgentError::Message("host state lock poisoned".into())
}

fn db_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::Message(error.to_string())
}

fn broker_output(result: BrokerToolResult) -> serde_json::Value {
    match result.operation_id {
        Some(operation_id) => serde_json::json!({
            "status": "approval_required",
            "operationId": operation_id,
            "output": result.output,
        }),
        None => result.output,
    }
}

fn map_tool_error(error: opencot_tool_broker::ToolError) -> AgentError {
    match error {
        opencot_tool_broker::ToolError::Cancelled(_) => AgentError::Cancelled,
        other => AgentError::Message(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dispatch, HostState};
    use opencot_agent_core::runtime::error_policy::ErrorPolicy;
    use serde_json::json;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    /// The retry decision the run loop actually makes for a tool error.
    fn is_retryable(error: &ToolError) -> bool {
        ErrorPolicy::default()
            .classify(&AgentError::Message(error.to_string()))
            .retryable
    }

    #[test]
    fn declared_write_tool_timeout_is_not_retryable() {
        for error in [
            timeout_error(Some(false)),
            connection_closed_error(Some(false)),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("outcome unknown"),
                "write-tool failure must keep the outcome-unknown meaning: {message}"
            );
            assert!(
                !is_retryable(&error),
                "a write tool whose outcome is unknown must never be retried: {message}"
            );
        }
    }

    #[test]
    fn read_only_and_undeclared_tool_timeouts_stay_retryable() {
        for hint in [Some(true), None] {
            for error in [timeout_error(hint), connection_closed_error(hint)] {
                assert!(
                    is_retryable(&error),
                    "hint {hint:?} must keep the previous retryable behaviour: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn editor_executor_reads_and_writes_workspace_scoped_documents() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.ts"), "const answer = 41;\n").unwrap();
        let mut state = HostState::open(directory.path().join("runtime.sqlite")).unwrap();
        dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "workspace.open",
                "params": {"workspaceId": "workspace-1", "rootPath": root}
            }),
        )
        .unwrap();
        let resources = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resource.list",
                "params": {"workspaceId": "workspace-1"}
            }),
        )
        .unwrap();
        let resource = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "resource.open",
                "params": {
                    "workspaceId": "workspace-1",
                    "uri": resources["result"]["resources"][0]["uri"]
                }
            }),
        )
        .unwrap();
        let editor = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "editor.open",
                "params": {
                    "workspaceId": "workspace-1",
                    "resourceId": resource["result"]["resource"]["id"]
                }
            }),
        )
        .unwrap();
        let editor_id = editor["result"]["editor"]["id"].as_str().unwrap();
        let shared = Arc::new(Mutex::new(state));
        let executor = EditorToolExecutor::new(shared);
        let read = executor
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("call-read"),
                    "editor.read",
                    json!({"workspaceId":"workspace-1","editorId":editor_id}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(read.output["document"]["content"], "const answer = 41;\n");
        executor
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("call-write"),
                    "editor.write",
                    json!({
                        "workspaceId":"workspace-1",
                        "editorId":editor_id,
                        "expectedVersion":1,
                        "content":"const answer = 42;\n"
                    }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("main.ts")).unwrap(),
            "const answer = 42;\n"
        );
    }
}
