// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    approval::{Approval, ApprovalClaim, ApprovalRecord},
    definition::ToolDefinition,
    error::ToolError,
    execution::{native::NativeExecutor, ExternalToolExecutor, ToolExecutor},
    invocation::{
        ExternalToolRequest, InvocationScope, ToolDefinitionRef, ToolInvocation, ToolResult,
    },
    policy::{ToolPermissions, ToolPolicy},
    progress,
    registry::{PluginRegistry, ToolRegistry},
    schema::SchemaValidator,
    security::ToolInvocationCounter,
    telemetry::{edit_type_for, Telemetry, ToolTelemetryRecord},
};
use opencot_protocol::tools::{ToolRequest, ToolResult as ProtocolToolResult, ToolResultStatus};
use opencot_protocol::{OperationId, PermissionMode, PluginGeneration, PluginId, ToolInvocationId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

enum ActiveExecutor {
    Tool(Arc<dyn ToolExecutor>),
    External(Arc<dyn ExternalToolExecutor>),
}

struct ActiveInvocation {
    cancel: CancellationToken,
    executor: ActiveExecutor,
}

#[derive(Clone)]
pub struct ToolBroker {
    registry: ToolRegistry,
    pub plugins: PluginRegistry,
    policy: ToolPolicy,
    executor: Arc<dyn ToolExecutor>,
    native_executor: Arc<NativeExecutor>,
    external_executor: Option<Arc<dyn ExternalToolExecutor>>,
    active: Arc<Mutex<HashMap<ToolInvocationId, ActiveInvocation>>>,
    approval: Approval,
    approval_ttl: Duration,
    schema: SchemaValidator,
    counter: ToolInvocationCounter,
    telemetry: Telemetry,
    progress_sink: Arc<dyn ProgressSink>,
}

/// Receiver for [`crate::progress`] parts emitted by the broker around
/// every dispatch. Production hosts wire this to their event bus; the
/// default [`NoopProgressSink`] drops everything.
pub trait ProgressSink: Send + Sync {
    fn emit(&self, part: opencot_protocol::progress::ProgressPart);
}

#[derive(Default, Clone)]
pub struct NoopProgressSink;

impl ProgressSink for NoopProgressSink {
    fn emit(&self, _: opencot_protocol::progress::ProgressPart) {}
}

impl Default for ToolBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolBroker {
    /// Invoke a v2 request. Descriptor confirmation requirements remain
    /// mandatory under AutoApprove and Assisted; legacy entry points retain
    /// their existing permission-mode overrides.
    pub async fn invoke_protocol(
        &self,
        request: ToolRequest,
    ) -> Result<ProtocolToolResult, ToolError> {
        let invocation = ToolInvocation::try_from_request(request)?;
        let invocation_id = invocation.invocation_id.clone();
        let started = Instant::now();
        let result = self
            .invoke_inner(
                invocation,
                InvocationScope::native(),
                CancellationToken::new(),
                true,
                false,
            )
            .await;
        let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        Ok(match result {
            Ok(result) => result.to_protocol(invocation_id, duration_ms),
            Err(error) => {
                let (status, operation_id) = match &error {
                    ToolError::ToolNotFound(_) => (ToolResultStatus::ToolNotFound, None),
                    ToolError::InvalidArguments(_)
                    | ToolError::PluginGenerationStale { .. }
                    | ToolError::PluginGenerationRequired { .. }
                    | ToolError::PluginGenerationUnknown { .. }
                    | ToolError::PluginGenerationStopped { .. }
                    | ToolError::SchemaRejected { .. }
                    | ToolError::FileAlreadyExists { .. } => {
                        (ToolResultStatus::InvalidArguments, None)
                    }
                    ToolError::MaxInvocationsExceeded { .. } => {
                        (ToolResultStatus::RateLimited, None)
                    }
                    ToolError::PermissionDenied { .. } | ToolError::PathDenied { .. } => {
                        (ToolResultStatus::UserDenied, None)
                    }
                    ToolError::ApprovalDenied { operation_id } => {
                        (ToolResultStatus::UserDenied, Some(operation_id.clone()))
                    }
                    ToolError::ApprovalRequired { operation_id } => (
                        ToolResultStatus::ApprovalRequired,
                        Some(operation_id.clone()),
                    ),
                    ToolError::Cancelled(_) => (ToolResultStatus::Cancelled, None),
                    ToolError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                        (ToolResultStatus::Timeout, None)
                    }
                    ToolError::DuplicateTool(_)
                    | ToolError::OutputLimit { .. }
                    | ToolError::ExecutorUnavailable(_)
                    | ToolError::Io(_)
                    | ToolError::Json(_) => (ToolResultStatus::InternalError, None),
                };
                ProtocolToolResult {
                    invocation_id,
                    status,
                    output: None,
                    operation_id,
                    error_message: Some(error.to_string()),
                    duration_ms,
                }
            }
        })
    }

    pub fn new() -> Self {
        let plugins = PluginRegistry::default();
        Self {
            registry: plugins.registry(),
            plugins,
            policy: ToolPolicy,
            executor: Arc::new(NativeExecutor::new()),
            native_executor: Arc::new(NativeExecutor::new()),
            external_executor: None,
            active: Arc::new(Mutex::new(HashMap::new())),
            approval: Approval::default(),
            approval_ttl: Duration::from_secs(5 * 60),
            schema: SchemaValidator::new(),
            counter: ToolInvocationCounter::new(),
            telemetry: Telemetry::noop(),
            progress_sink: Arc::new(NoopProgressSink),
        }
    }

    pub fn with_executor(executor: Arc<dyn ToolExecutor>) -> Self {
        Self {
            executor,
            ..Self::new()
        }
    }

    pub fn with_external_executor(mut self, executor: Arc<dyn ExternalToolExecutor>) -> Self {
        self.external_executor = Some(executor);
        self
    }

    pub fn with_approval_ttl(mut self, ttl: Duration) -> Self {
        self.approval_ttl = ttl;
        self
    }

    pub fn with_progress_sink(mut self, sink: Arc<dyn ProgressSink>) -> Self {
        self.progress_sink = sink;
        self
    }

    pub fn with_telemetry(mut self, telemetry: Telemetry) -> Self {
        self.telemetry = telemetry;
        self
    }

    pub fn with_schema_validator(mut self, validator: SchemaValidator) -> Self {
        self.schema = validator;
        self
    }

    pub fn counter(&self) -> &ToolInvocationCounter {
        &self.counter
    }

    pub fn schema(&self) -> &SchemaValidator {
        &self.schema
    }

    pub fn approval(&self, operation_id: &OperationId) -> Option<ApprovalRecord> {
        self.approval.get(operation_id)
    }

    pub fn approval_snapshot(&self) -> Vec<ApprovalRecord> {
        self.approval.snapshot()
    }

    pub fn restore_approvals(
        &self,
        records: impl IntoIterator<Item = ApprovalRecord>,
    ) -> Result<(), ToolError> {
        self.approval
            .restore(records)
            .map_err(ToolError::InvalidArguments)
    }

    pub fn expire_approvals(&self, now_ms: i64) -> Vec<ApprovalRecord> {
        self.approval.expire(now_ms)
    }

    pub fn register_executor(&self, tool_name: impl Into<String>, executor: Arc<dyn ToolExecutor>) {
        self.native_executor.register(tool_name, executor);
    }

    pub fn register(&self, definition: ToolDefinition) -> Result<(), ToolError> {
        if definition.plugin_id.is_some() || definition.generation.is_some() {
            return self.plugins.register_definition(definition);
        }
        self.registry.register(definition)
    }

    pub fn register_batch(&self, definitions: Vec<ToolDefinition>) -> Result<(), ToolError> {
        let plugin = definitions
            .first()
            .and_then(|definition| definition.plugin_id.clone());
        if definitions
            .iter()
            .any(|definition| definition.plugin_id != plugin)
        {
            return Err(ToolError::InvalidArguments(
                "a registration batch must contain one scope".into(),
            ));
        }
        if let Some(plugin_id) = plugin {
            let generation = definitions
                .first()
                .and_then(|definition| definition.generation)
                .ok_or_else(|| {
                    ToolError::InvalidArguments("plugin generation is required".into())
                })?;
            return self.register_plugin(plugin_id, generation, definitions);
        }
        self.registry.register_batch(definitions)
    }

    pub fn register_plugin(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
        definitions: Vec<ToolDefinition>,
    ) -> Result<(), ToolError> {
        self.plugins.register(plugin_id, generation, definitions)
    }

    pub fn unregister(&self, tool_name: &str) -> Option<ToolDefinition> {
        let removed = self.registry.unregister(tool_name);
        if removed.is_some() {
            self.approval.deny_tool(tool_name);
        }
        removed
    }

    pub fn unregister_plugin(
        &self,
        plugin_id: &PluginId,
        generation: PluginGeneration,
    ) -> Result<Vec<ToolDefinition>, ToolError> {
        let removed = self.plugins.unregister(plugin_id, generation)?;
        self.approval.deny_plugin_generation(plugin_id, generation);
        Ok(removed)
    }

    /// Remove one plugin-owned definition while leaving sibling plugin tools
    /// and generations intact.
    pub fn unregister_plugin_tool(&self, tool_name: &str) -> Option<ToolDefinition> {
        let removed = self.plugins.registry().unregister(tool_name);
        if removed.is_some() {
            self.approval.deny_tool(tool_name);
        }
        removed
    }

    pub fn list(&self) -> Vec<ToolDefinition> {
        self.registry.list()
    }

    /// Look up a single tool definition by name.
    pub fn get(&self, name: &str) -> Option<ToolDefinition> {
        self.registry.get(name)
    }

    pub async fn invoke(&self, request: ToolInvocation) -> Result<ToolResult, ToolError> {
        self.invoke_with_scope_and_cancel(
            request,
            InvocationScope::native(),
            CancellationToken::new(),
        )
        .await
    }

    pub async fn invoke_with_scope(
        &self,
        request: ToolInvocation,
        scope: InvocationScope,
    ) -> Result<ToolResult, ToolError> {
        self.invoke_with_scope_and_cancel(request, scope, CancellationToken::new())
            .await
    }

    pub async fn invoke_with_cancel(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        self.invoke_with_scope_and_cancel(request, InvocationScope::native(), cancel)
            .await
    }

    pub async fn invoke_with_scope_and_cancel(
        &self,
        request: ToolInvocation,
        scope: InvocationScope,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        self.invoke_inner(request, scope, cancel, false, false)
            .await
    }

    /// Invoke, but stop at a pending approval no matter what the tool declares.
    ///
    /// This is the `ask` half of `PreToolUse`: a hook decided this call needs a
    /// person, and the decision has to travel the **existing** approval path so
    /// the desktop's approve/deny pane and `answer_approval` keep working. The
    /// tool's own `requires_approval` cannot express that — it is a property of
    /// the tool, and the hook's answer is about *this* call.
    pub async fn invoke_requiring_approval(
        &self,
        request: ToolInvocation,
        scope: InvocationScope,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        self.invoke_inner(request, scope, cancel, false, true)
            .await
    }

    async fn invoke_inner(
        &self,
        mut request: ToolInvocation,
        scope: InvocationScope,
        cancel: CancellationToken,
        require_descriptor_confirmation: bool,
        force_approval: bool,
    ) -> Result<ToolResult, ToolError> {
        request.scope = Some(scope.clone());
        let definition = self.resolve_definition(&request, &scope)?;
        // 1. ToolProposed progress — emit before validation so the host
        // can show "attempted invocation" even when arguments are
        // malformed. Best-effort: failures don't block dispatch.
        if let Ok(part) = progress::tool_proposed(&request) {
            self.progress_sink.emit(part);
        }
        // 2. JSON Schema validation — fail closed on malformed args.
        if let Err(failure) = self
            .schema
            .validate(&definition.input_schema, &request.arguments)
        {
            return Err(failure.into_error(definition.name.clone()));
        }
        // 3. Per-run invocation counter.
        if let Some(max) = definition.max_invocations_per_run {
            let run_id = request.run_id.clone().ok_or_else(|| {
                ToolError::InvalidArguments(
                    "max_invocations_per_run requires the caller to supply a run id".into(),
                )
            })?;
            self.counter
                .check_and_increment(&run_id, &definition.name, max)?;
        }
        // 4. Plan-mode hardening: only Read tools may execute under Plan.
        if request.permission_mode == PermissionMode::Plan
            && definition.capability != crate::definition::ToolCapability::Read
        {
            return Err(ToolError::PermissionDenied {
                tool_name: definition.name.clone(),
                required: definition.requirements().capabilities,
            });
        }
        // A call the tool can already tell is impossible is refused here, before a
        // person is asked to approve it: one intention must not cost two
        // interruptions. The executor still re-checks at dispatch, because an
        // approval answers "yes, do it", not "nothing changed since".
        if !definition.external {
            let executor = self
                .native_executor
                .get(&definition.name)
                .unwrap_or_else(|| self.executor.clone());
            executor.precheck(&request)?;
        }
        // Three separate reasons to ask, and the whitelist only touches one.
        //
        // `require_descriptor_confirmation` is the tool's own declaration that
        // it must be confirmed — a property of the tool, not of this user's
        // tolerance. A session whitelist answers "stop asking me about this
        // one", which is about the mode-driven prompt below, so it is applied
        // there and nowhere else. `force_approval` is the `PreToolUse` hook's
        // `ask`: a decision about *this call*, which no per-tool property and no
        // session whitelist can express — so neither may override it.
        let gated_by_mode = match request.permission_mode {
            PermissionMode::Auto => false,
            PermissionMode::AcceptEdits
                if definition.capability == crate::definition::ToolCapability::Write =>
            {
                false
            }
            _ => definition.requires_approval,
        };
        let approval_required = force_approval
            || (require_descriptor_confirmation && definition.requires_approval)
            || (gated_by_mode && !scope.permits_tool_without_asking(&definition.name));
        if approval_required {
            let id = request
                .operation_id
                .clone()
                .unwrap_or_else(|| OperationId::new(format!("approval-{}", request.invocation_id)));
            let now = now_ms();
            let expires_at_ms = now.saturating_add(self.approval_ttl.as_millis() as i64);
            let record = self
                .approval
                .insert_with_metadata(
                    id.clone(),
                    request,
                    definition.plugin_id.clone(),
                    definition.generation,
                    now,
                    expires_at_ms,
                )
                .map_err(ToolError::InvalidArguments)?;
            if record.decision != crate::approval::ApprovalDecision::Pending {
                return Err(ToolError::ApprovalDenied { operation_id: id });
            }
            return Ok(ToolResult {
                output: serde_json::json!({
                    "status":"approval_required",
                    "operationId": id,
                    "approval": record.event_payload(),
                }),
                operation_id: Some(id),
            });
        }
        // 5. Dispatch + telemetry. Snapshot the request before moving
        // it into `dispatch` so we still have the IDs / arguments
        // available for telemetry + progress emission afterwards.
        let invocation_id = request.invocation_id.clone();
        let tool_name = definition.name.clone();
        let is_external = definition.external;
        let run_id = request.run_id.clone();
        let args_size_bytes = serde_json::to_vec(&request.arguments)
            .map(|v| v.len())
            .unwrap_or(0);
        let path_count = crate::telemetry::count_paths(&request.arguments);
        let started = Instant::now();
        if let Ok(part) = progress::tool_executing(&request) {
            self.progress_sink.emit(part);
        }
        let result = self.dispatch(definition, request, cancel).await;
        let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        let mut synthetic =
            ToolInvocation::new(invocation_id, tool_name.clone(), serde_json::Value::Null);
        if let Some(rid) = run_id.clone() {
            synthetic = synthetic.with_run_id(rid);
        }
        match &result {
            Ok(value) => {
                if let Ok(part) =
                    progress::tool_completed(&synthetic, value.output.clone(), duration_ms)
                {
                    self.progress_sink.emit(part);
                }
                self.telemetry.record(ToolTelemetryRecord {
                    tool: tool_name.clone(),
                    run_id: run_id.clone(),
                    parent_run_id: None,
                    success: true,
                    duration_ms,
                    args_size_bytes,
                    path_count,
                    edit_type: edit_type_for(&tool_name),
                    is_external,
                });
            }
            Err(error) => {
                if let Ok(part) = progress::tool_failed(&synthetic, error.to_string()) {
                    self.progress_sink.emit(part);
                }
                self.telemetry.record(ToolTelemetryRecord {
                    tool: tool_name.clone(),
                    run_id: run_id.clone(),
                    parent_run_id: None,
                    success: false,
                    duration_ms,
                    args_size_bytes,
                    path_count,
                    edit_type: edit_type_for(&tool_name),
                    is_external,
                });
            }
        }
        result
    }

    pub async fn approve(
        &self,
        operation_id: OperationId,
        approved: bool,
    ) -> Result<Result<ToolResult, ToolError>, ToolError> {
        self.approval.expire(now_ms());
        let record = self
            .approval
            .get(&operation_id)
            .ok_or_else(|| ToolError::ApprovalDenied {
                operation_id: operation_id.clone(),
            })?;
        if record.decision != crate::approval::ApprovalDecision::Pending {
            return Ok(Err(ToolError::ApprovalDenied { operation_id }));
        }
        if !approved {
            let claim = self
                .approval
                .claim(&operation_id, false, now_ms())
                .map_err(ToolError::InvalidArguments)?;
            debug_assert!(matches!(claim, ApprovalClaim::Decided));
            return Ok(Err(ToolError::ApprovalDenied { operation_id }));
        }
        let scope = record
            .request
            .scope
            .clone()
            .unwrap_or_else(InvocationScope::native);
        let definition = match self.resolve_definition(&record.request, &scope) {
            Ok(definition) => definition,
            Err(error) => {
                self.approval
                    .decide(&operation_id, crate::approval::ApprovalDecision::Denied);
                return Err(error);
            }
        };
        let claim = self
            .approval
            .claim(&operation_id, approved, now_ms())
            .map_err(ToolError::InvalidArguments)?;
        match claim {
            ApprovalClaim::Decided => Ok(Err(ToolError::ApprovalDenied { operation_id })),
            ApprovalClaim::Execute(request) => {
                /*
                 * A coordinate click is approved *for one point*. Record that
                 * point before executing so `computer_click` can prove this very
                 * call was the one a person approved, and consume the record so a
                 * second click at the same pixels needs a second approval.
                 *
                 * Element clicks record nothing: the element id already names the
                 * target, and it goes stale with its snapshot.
                 */
                if definition.name == crate::tools::computer::TOOL_CLICK {
                    crate::tools::computer::note_approval(&request.arguments);
                }
                Ok(self
                    .dispatch(definition, *request, CancellationToken::new())
                    .await)
            }
        }
    }

    pub async fn cancel(&self, id: &ToolInvocationId) -> Result<(), ToolError> {
        let active = self.active.lock().unwrap().get(id).map(|entry| {
            let executor = match &entry.executor {
                ActiveExecutor::Tool(executor) => ActiveExecutor::Tool(executor.clone()),
                ActiveExecutor::External(executor) => ActiveExecutor::External(executor.clone()),
            };
            (entry.cancel.clone(), executor)
        });
        let Some((cancel, executor)) = active else {
            return Ok(());
        };
        cancel.cancel();
        match executor {
            ActiveExecutor::Tool(executor) => executor.cancel(id).await,
            ActiveExecutor::External(executor) => executor.cancel_external(id).await,
        }
    }

    fn resolve_definition(
        &self,
        request: &ToolInvocation,
        scope: &InvocationScope,
    ) -> Result<ToolDefinition, ToolError> {
        let definition = self
            .registry
            .get(&request.tool_name)
            .or_else(|| self.plugins.registry().get(&request.tool_name))
            .ok_or_else(|| ToolError::ToolNotFound(request.tool_name.clone()))?;
        if let Some(plugin_id) = &definition.plugin_id {
            let actual =
                request
                    .plugin_generation
                    .ok_or_else(|| ToolError::PluginGenerationRequired {
                        plugin_id: plugin_id.clone(),
                    })?;
            self.plugins.check_generation(plugin_id, actual)?;
            if definition.generation != Some(actual) {
                return Err(ToolError::PluginGenerationStale {
                    plugin_id: plugin_id.clone(),
                    expected: definition.generation.unwrap_or(actual),
                    actual,
                });
            }
        } else if request.plugin_generation.is_some() {
            return Err(ToolError::InvalidArguments(
                "native tools cannot carry a plugin generation".into(),
            ));
        }
        if !self.policy.allows_in_scope(&definition, scope) {
            return Err(ToolError::PermissionDenied {
                tool_name: definition.name.clone(),
                required: definition.requirements().capabilities,
            });
        }
        Ok(definition)
    }

    async fn dispatch(
        &self,
        definition: ToolDefinition,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let dispatch_cancel = cancel.child_token();
        let target = if definition.external {
            let executor = self.external_executor.as_ref().ok_or_else(|| {
                ToolError::ExecutorUnavailable("external executor not configured".into())
            })?;
            ActiveExecutor::External(executor.clone())
        } else {
            ActiveExecutor::Tool(
                self.native_executor
                    .get(&definition.name)
                    .unwrap_or_else(|| self.executor.clone()),
            )
        };
        let invocation_id = request.invocation_id.clone();
        let definition_ref = ToolDefinitionRef {
            name: definition.name,
            plugin_id: definition.plugin_id,
            generation: definition.generation,
            read_only_hint: definition.read_only_hint,
        };
        self.active.lock().unwrap().insert(
            invocation_id.clone(),
            ActiveInvocation {
                cancel: dispatch_cancel.clone(),
                executor: match &target {
                    ActiveExecutor::Tool(executor) => ActiveExecutor::Tool(executor.clone()),
                    ActiveExecutor::External(executor) => {
                        ActiveExecutor::External(executor.clone())
                    }
                },
            },
        );
        let result = match target {
            ActiveExecutor::Tool(executor) => executor.invoke(request, dispatch_cancel).await,
            ActiveExecutor::External(executor) => {
                executor
                    .invoke_external_with_cancel(
                        ExternalToolRequest {
                            definition: definition_ref,
                            invocation: request,
                        },
                        dispatch_cancel,
                    )
                    .await
            }
        };
        self.active.lock().unwrap().remove(&invocation_id);
        result
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[allow(dead_code)]
fn _permissions(_: ToolPermissions) {}
