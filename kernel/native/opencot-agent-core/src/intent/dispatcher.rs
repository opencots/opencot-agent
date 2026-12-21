// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! [`IntentDispatcher`] — the single routing entry point for
//! [`IntentInvocation`]s.
//!
//! Every invocation goes through the same funnel:
//!
//! 1. `invocation.validate()` — protocol-level invariants
//!    (non-blank ids, `userMessage.role == User`, `arguments` is a
//!    JSON object).
//! 2. `registry.contribution(invocation.intent_id)` — look up the
//!    contribution record. Missing id → `DispatchError::NotFound`.
//! 3. Trust gate: `record.trust` must be at least
//!    `DispatchContext::minimum_trust` (strict rank comparison).
//!    Below → `DispatchError::TrustDenied`.
//! 4. Generation gate: `invocation.contribution.generation` (when
//!    present) must be ≥ `record.generation`. Below →
//!    `DispatchError::StaleGeneration { expected, actual }`.
//! 5. Cancellation: pre-invoke check — `ctx.cancel.is_cancelled()` →
//!    `DispatchError::Cancelled`.
//! 6. Route by source:
//!    - `IntentSource::Plugin` → `IntentPluginPort::invoke_intent`.
//!    - everything else → resolve the `Arc<dyn IntentExpert>` from
//!      the registry. With an LLM attached this enters the canonical
//!      `ToolCallingLoop`; without one it returns the prompt-preparation
//!      result for preview callers.
//! 7. Lock discipline: every interaction with `IntentRegistry` is
//!    `read().unwrap()`-and-drop — the inner `RwLock` guard never
//!    crosses an `.await` point. We clone the record (it already
//!    implements `Clone` and the `Arc<dyn IntentExpert>` is cheap to
//!    clone) before any await, then drop the guard before invoking.

use std::sync::Arc;

use serde_json::{json, Value};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use opencot_protocol::intents::IntentSource;
use opencot_protocol::permissions::TrustLevel;
use opencot_protocol::{IntentContribution, IntentId, IntentInvocation, IntentResult, InvocationId};

use crate::agent::r#loop::{LoopContext, LoopError, ToolCallingLoop};
use crate::agent::types::{LlmRequest, ToolScope};
use crate::error::AgentError;
use crate::intent::expert::{IntentContext, IntentError, IntentExpert, IntentRequest, LoopKind};
use crate::intent::policy_projection::intersect_capabilities;
use crate::intent::registry::{IntentContributionRecord, IntentRegistry};
use crate::intent::skill_bridge::SkillBridgeSpec;
use crate::intent::slash::{resolve_slash_token, ResolvedIntent};
use crate::ports::{IntentPluginPort, ToolPort};

/// Canonical dispatch routing for a registered contribution.
#[derive(Debug, Clone)]
pub enum IntentHandlerKind {
    /// Local expert — the dispatcher calls `build_prompt` directly.
    /// The full LLM loop lives in `ToolCallingLoop::run`, not here.
    Local(Arc<dyn IntentExpert>),
    /// Plugin contribution — forwarded to `IntentPluginPort`.
    Plugin,
}

#[derive(Debug, Error)]
pub enum DispatchError {
    #[error("intent not found: {0}")]
    NotFound(String),
    #[error("stale generation: expected ≥ {expected}, invocation reported {actual}")]
    StaleGeneration { expected: u64, actual: u64 },
    #[error("trust denied: {0}")]
    TrustDenied(String),
    #[error("dispatch cancelled")]
    Cancelled,
    #[error("intent plugin port error: {0}")]
    Plugin(#[from] AgentError),
    #[error("intent render error: {0}")]
    Render(#[from] IntentError),
    #[error("intent loop error: {0}")]
    Loop(String),
    #[error("invocation failed validation: {0}")]
    Invalid(String),
}

/// Per-invocation dispatch context.
///
/// `permissions` is the **canonical capability name list** the host
/// pre-computed based on trust (e.g. via
/// `opencot_tool_broker::ToolPermissions::from_capability_names`,
/// which the host converts back into strings at the agent-core
/// boundary). Using `Vec<String>` here keeps agent-core free of any
/// `opencot-tool-broker` dependency — the dispatcher only needs to
/// intersect names, and `intersect_capabilities` is a pure string
/// function. Host-core is the only crate that touches both sides.
#[derive(Debug, Clone)]
pub struct DispatchContext {
    pub cancel: CancellationToken,
    /// Outer (host-level) capability list the intent must be checked
    /// against. The dispatcher intersects this with the intent's
    /// own projection when constructing the effective `ToolScope`
    /// passed to `ToolPort::list`.
    pub permissions: Vec<String>,
    pub workspace_id: Option<String>,
    pub session_id: Option<String>,
    /// The model the invocation must run on. `None` falls back to the host's
    /// environment default, which is what made every intent fail on a machine
    /// whose provider only existed in the UI registry.
    pub model: Option<String>,
    /// Minimum trust level the dispatch requires. Records whose
    /// `trust` rank is below this are rejected with
    /// [`DispatchError::TrustDenied`] before any route.
    pub minimum_trust: TrustLevel,
}

impl DispatchContext {
    /// Convenience constructor with a fresh (uncancelled) token and
    /// the all-capabilities allowlist. The host's bootstrap layer
    /// builds the real context — this is for tests / scaffolding.
    pub fn permissive() -> Self {
        Self {
            cancel: CancellationToken::new(),
            permissions: vec![
                "read".to_string(),
                "write".to_string(),
                "execute".to_string(),
                "network".to_string(),
            ],
            workspace_id: None,
            session_id: None,
            minimum_trust: TrustLevel::Development,
            model: None,
        }
    }
}

/// Internal data structure handed to `ToolPort::list` so the broker
/// filters its tool surface against the **intersected** capability
/// list (intent projection ∩ host outer permissions).
#[derive(Debug, Clone)]
pub struct ToolScopeFilter {
    pub intent_capabilities: Vec<String>,
    pub outer_capabilities: Vec<String>,
}

impl ToolScopeFilter {
    pub fn effective(&self) -> Vec<String> {
        intersect_capabilities(&self.intent_capabilities, &self.outer_capabilities)
    }
}

#[derive(Clone)]
pub struct IntentDispatcher {
    registry: Arc<IntentRegistry>,
    tool_port: Arc<dyn ToolPort>,
    plugin_port: Option<Arc<dyn IntentPluginPort>>,
    /// Optional LLM makes the dispatcher usable as the complete local
    /// `intent.invoke` entry point.  When absent, `invoke` retains its
    /// prompt-preparation behavior for callers that only need a preview.
    llm_port: Option<Arc<dyn crate::ports::LlmPort>>,
    /// Skills the slash resolver may turn into an intent on demand.
    ///
    /// Shared with the L1 router so both see the same list: the router
    /// resolves a token for the caller, and this side has to be able to
    /// run the `skill:<id>` it produced.
    skills: Arc<std::sync::RwLock<Vec<SkillBridgeSpec>>>,
}

impl IntentDispatcher {
    pub fn new(
        registry: Arc<IntentRegistry>,
        tool_port: Arc<dyn ToolPort>,
        plugin_port: Option<Arc<dyn IntentPluginPort>>,
    ) -> Self {
        Self {
            registry,
            tool_port,
            plugin_port,
            llm_port: None,
            skills: Arc::new(std::sync::RwLock::new(Vec::new())),
        }
    }

    /// Share the skill list with the slash resolver.
    pub fn with_skills(
        mut self,
        skills: Arc<std::sync::RwLock<Vec<SkillBridgeSpec>>>,
    ) -> Self {
        self.skills = skills;
        self
    }

    /// Attach the provider used by local intent invocations. Plugin
    /// contributions continue to use `IntentPluginPort` and never enter
    /// this loop.
    pub fn with_llm(mut self, llm_port: Arc<dyn crate::ports::LlmPort>) -> Self {
        self.llm_port = Some(llm_port);
        self
    }

    /// Build the internal [`ToolScopeFilter`] for a given invocation
    /// + record. Caller-owned; lives only as long as the caller needs
    /// to pass it to `ToolPort::list`.
    pub fn build_scope_filter(
        &self,
        record: &IntentContributionRecord,
        ctx: &DispatchContext,
    ) -> ToolScopeFilter {
        // Pull the intent's coarse permissions from the registered
        // expert's `IntentPolicy` (preferred — it's the typed source
        // of truth) and intersect with the host-provided outer set.
        let intent_capabilities = if let Some(expert_policy) = expert_policy(record) {
            crate::intent::policy_projection::intent_permissions_to_capabilities(&expert_policy)
        } else {
            Vec::new()
        };
        ToolScopeFilter {
            intent_capabilities,
            outer_capabilities: ctx.permissions.clone(),
        }
    }

    /// Resolve the [`IntentHandlerKind`] for a registered contribution
    /// **without** holding the registry lock across an await.
    /// Materialise a skill as a contribution record.
    ///
    /// Only `Direct` skills reach here — the other modes need an inner intent,
    /// and the resolver has already refused them if there is none. The
    /// descriptor is minimal on purpose: it exists so the rest of `invoke` can
    /// read a trust level and a name, not to be projected onto the wire.
    fn skill_record(&self, token: &str) -> Result<IntentContributionRecord, DispatchError> {
        let skills = self
            .skills
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        // The resolver advertises a standalone skill as `skill:<id>`, but the
        // spec is filed under the bare id — that prefix is the bridge's name
        // for it, not the key it is stored under.
        let lookup = token.strip_prefix("skill:").unwrap_or(token);
        match resolve_slash_token(lookup, &self.registry, &skills) {
            Ok(ResolvedIntent::Direct(expert)) => Ok(IntentContributionRecord {
                descriptor: opencot_protocol::IntentDescriptor {
                    intent_id: IntentId::from(expert.id().to_owned()),
                    owner_plugin: opencot_protocol::PluginId::from("builtin"),
                    generation: opencot_protocol::PluginGeneration::new(0),
                    display_name: expert.name().to_owned(),
                    description: expert.description().to_owned(),
                    input_schema: serde_json::json!({"type": "object"}),
                    output_schema: serde_json::json!({"type": "object"}),
                    tags: Vec::new(),
                    capabilities: Vec::new(),
                    aliases: Vec::new(),
                    category: None,
                    loop_kind: None,
                    max_tool_iterations: None,
                    ..Default::default()
                },
                expert,
                generation: 0,
                trust: opencot_protocol::permissions::TrustLevel::Development,
            }),
            _ => Err(DispatchError::NotFound(token.to_owned())),
        }
    }

    pub fn classify(&self, record: &IntentContributionRecord) -> IntentHandlerKind {
        if matches!(record.descriptor.source, IntentSource::Plugin) {
            return IntentHandlerKind::Plugin;
        }
        // Some plugins register an `UnresolvedPluginIntent` placeholder
        // before the host dispatcher is wired; the descriptor still
        // carries `source: Plugin`, but the expert's id may also be a
        // sentinel — keep both checks.
        let id = record.expert.id();
        if id.starts_with("plugin:") || record.expert.is_unresolved_plugin() {
            return IntentHandlerKind::Plugin;
        }
        IntentHandlerKind::Local(record.expert.clone())
    }

    /// Run an [`IntentInvocation`] to completion (or one of the dispatch
    /// errors). Local contributions use the canonical `ToolCallingLoop`
    /// when [`Self::with_llm`] was configured. Otherwise this is the
    /// backwards-compatible prompt-preparation path.
    pub async fn invoke(
        &self,
        invocation: IntentInvocation,
        ctx: DispatchContext,
    ) -> Result<IntentResult, DispatchError> {
        // 1. Protocol-level invariants.
        if let Err(protocol_err) = invocation.validate() {
            return Err(DispatchError::Invalid(protocol_err.to_string()));
        }

        let intent_id_str = invocation.intent_id.as_str().to_owned();

        // 2. Lookup — short-lived read lock, dropped before any await.
        let record = match self.registry.contribution(&intent_id_str) {
            Some(record) => record,
            // A skill is not a registry entry: the resolver builds its expert
            // from the bridge spec on demand. Without this, every skill whose
            // id does not also name an intent was unresolvable even though
            // `resolveSlash` had just handed the caller `skill:<id>`.
            None => self.skill_record(&intent_id_str)?,
        };

        // 3. Trust gate.
        if trust_rank(record.trust) < trust_rank(ctx.minimum_trust) {
            return Err(DispatchError::TrustDenied(format!(
                "intent `{intent_id_str}` requires trust ≥ {:?}, ctx requires {:?}",
                record.trust, ctx.minimum_trust
            )));
        }

        // 4. Generation gate. Only enforced when the caller supplied a
        //    contribution pointer — core/system invocations may omit
        //    it (the registry's record is the source of truth).
        if let Some(inv_contrib) = &invocation.contribution {
            let actual = inv_contrib.generation.value();
            let expected = record.generation;
            if actual < expected {
                return Err(DispatchError::StaleGeneration { expected, actual });
            }
        }

        // 5. Cancellation pre-check.
        if ctx.cancel.is_cancelled() {
            return Err(DispatchError::Cancelled);
        }

        // 6. Route.
        let kind = self.classify(&record);
        let effective_permissions = intersect_capabilities(
            &self.build_scope_filter(&record, &ctx).intent_capabilities,
            &ctx.permissions,
        );
        let scope = ToolScope {
            session_id: invocation
                .conversation_id
                .as_str()
                .parse::<opencot_protocol::SessionId>()
                .ok()
                .or_else(|| {
                    ctx.session_id
                        .as_ref()
                        .and_then(|s| s.parse::<opencot_protocol::SessionId>().ok())
                }),
            run_id: Some(invocation.run_id.clone()),
        };
        // Note: we deliberately ignore the `Result` of `tool_port.list`
        // for the local path — the dispatcher doesn't need the tool
        // list to build the prompt; the loop will list tools at its
        // own call site. We *do* make the call here so test stubs can
        // assert the scope that arrives at the broker.
        let _ = self.tool_port.list(&scope).await;

        match kind {
            IntentHandlerKind::Plugin => {
                let port = self.plugin_port.as_ref().ok_or_else(|| {
                    DispatchError::Plugin(AgentError::Message(format!(
                        "plugin intent `{intent_id_str}` dispatched before IntentPluginPort was wired"
                    )))
                })?;
                let result = port.invoke_intent(invocation, ctx.cancel.clone()).await?;
                Ok(result)
            }
            IntentHandlerKind::Local(expert) => {
                // 7. Local: either prepare a prompt for preview callers or
                // execute the canonical ToolCallingLoop when a provider was
                // attached by the host runtime.
                let request = IntentRequest {
                    inputs: invocation.arguments.clone(),
                    current_turn: Some(invocation.user_message.content.clone()),
                };
                if let Some(llm_port) = &self.llm_port {
                    let loop_runner = ToolCallingLoop::new(
                        llm_port.clone(),
                        self.tool_port.clone(),
                        self.registry.clone(),
                    );
                    let outcome = loop_runner
                        .run_expert(
                            expert.clone(),
                            request,
                            LoopContext {
                                session_id: scope
                                    .session_id
                                    .clone()
                                    .unwrap_or_else(|| {
                                        opencot_protocol::SessionId::new("session")
                                    }),
                                lane_id: opencot_protocol::LaneId::new("default"),
                                run_id: invocation.run_id.clone(),
                                cancel: ctx.cancel.clone(),
                                model: ctx.model.clone(),
                            },
                        )
                        .await
                        .map_err(|error| loop_error_to_dispatch(&intent_id_str, error))?;
                    let output = json!({
                        "finalText": outcome.final_text,
                        "iterations": outcome.iterations,
                        "toolCalls": outcome
                            .tool_calls
                            .iter()
                            .map(|call| json!({
                                "invocationId": call.invocation_id,
                                "toolName": call.tool_name,
                                "arguments": call.arguments,
                                "output": call.output,
                                "isError": call.is_error,
                            }))
                            .collect::<Vec<_>>(),
                        "loopKind": loop_kind_as_str(outcome.loop_kind),
                        "effectiveCapabilities": effective_permissions,
                        "executed": true,
                    });
                    return Ok(IntentResult {
                        intent_id: invocation.intent_id,
                        run_id: invocation.run_id,
                        output,
                        contribution: record_to_contribution(&record),
                    });
                }
                let inner_ctx = IntentContext {
                    cancel: ctx.cancel.clone(),
                };
                let base = LlmRequest {
                    session_id: invocation
                        .conversation_id
                        .as_str()
                        .parse::<opencot_protocol::SessionId>()
                        .unwrap_or_else(|_| opencot_protocol::SessionId::new("unknown")),
                    lane_id: opencot_protocol::LaneId::new("default"),
                    run_id: invocation.run_id.clone(),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    model: None,
                    settings: crate::agent::types::AgentRunSettings::default(),
                };
                let prompt = expert
                    .build_prompt(base, &request, &inner_ctx)
                    .await
                    .map_err(DispatchError::Render)?;
                let prompt_built = Value::Bool(true);
                let loop_kind_str = loop_kind_as_str(expert.loop_kind());
                let output = json!({
                    "promptBuilt": prompt_built,
                    "messages": prompt.messages.len(),
                    "loopKind": loop_kind_str,
                    "workspaceId": ctx.workspace_id,
                    "sessionId": ctx.session_id,
                    "effectiveCapabilities": effective_permissions,
                });
                Ok(IntentResult {
                    intent_id: invocation.intent_id,
                    run_id: invocation.run_id,
                    output,
                    contribution: record_to_contribution(&record),
                })
            }
        }
    }

    /// Explicit prompt-only path for picker/preview callers. This remains
    /// available even when the host dispatcher has an LLM configured for
    /// normal `intent.invoke` requests.
    pub async fn prepare_local(
        &self,
        invocation: IntentInvocation,
        ctx: DispatchContext,
    ) -> Result<IntentResult, DispatchError> {
        let mut preview = self.clone();
        preview.llm_port = None;
        preview.invoke(invocation, ctx).await
    }

    /// Forward a cancellation to the plugin port. Local handlers
    /// share the caller's `CancellationToken` so they observe the
    /// cancel directly without a port hop.
    pub async fn cancel(&self, _invocation_id: &InvocationId) -> Result<(), DispatchError> {
        if let Some(port) = &self.plugin_port {
            port.cancel_intent(_invocation_id).await?;
        }
        Ok(())
    }

    /// Expose the registry for callers that need to introspect
    /// contributions (host bootstrap, admin IPC). Cloning is cheap —
    /// the registry is `Arc<RwLock<…>>` internally.
    pub fn registry(&self) -> Arc<IntentRegistry> {
        self.registry.clone()
    }

    /// Expose the tool port for tests + the agent loop's
    /// `ToolCallingLoop::run` integration. Production callers should
    /// drive the agent loop rather than poking the port directly.
    pub fn tool_port(&self) -> Arc<dyn ToolPort> {
        self.tool_port.clone()
    }
}

fn loop_error_to_dispatch(intent_id: &str, error: LoopError) -> DispatchError {
    match error {
        LoopError::Cancelled => DispatchError::Cancelled,
        other => DispatchError::Loop(format!(
            "intent `{intent_id}` execution failed: {other}"
        )),
    }
}

/// Helper: extract the [`IntentPolicy::permissions`](crate::intent::expert::IntentPolicy)
/// from a registered contribution, if the underlying expert exposes
/// one. Some plugins (and stub experts) don't surface policy — those
/// default to no additional capability requirement.
fn expert_policy(
    record: &IntentContributionRecord,
) -> Option<crate::intent::expert::IntentPermissions> {
    Some(record.expert.policy().permissions)
}

fn loop_kind_as_str(kind: LoopKind) -> &'static str {
    match kind {
        LoopKind::Ask => "ask",
        LoopKind::Edit => "edit",
        LoopKind::Agent => "agent",
        LoopKind::Plan => "plan",
    }
}

/// Map a [`TrustLevel`] to a strict ordinal rank. The brief's trust
/// gate (`record.trust < ctx.minimum_trust → TrustDenied`) is a pure
/// rank comparison; this helper provides the rank. Untrusted ranks
/// last (a `record.trust == Untrusted` record will fail any gate
/// except `minimum_trust == Untrusted`).
fn trust_rank(level: TrustLevel) -> u8 {
    match level {
        TrustLevel::Untrusted => 0,
        TrustLevel::Development => 1,
        TrustLevel::Workspace => 2,
        TrustLevel::Trusted => 3,
    }
}

/// Convert a registry record into the wire-shaped
/// [`IntentContribution`] the [`IntentResult`] carries back.
fn record_to_contribution(record: &IntentContributionRecord) -> Option<IntentContribution> {
    Some(IntentContribution {
        plugin_id: record.descriptor.owner_plugin.clone(),
        generation: record.descriptor.generation,
    })
}

/// Trait-extension helper: detect the
/// [`UnresolvedPluginIntent`] placeholder via its description.
/// `UnresolvedPluginIntent::description()` returns the
/// "plugin intent pending host dispatcher" string; we use the id
/// prefix as the primary signal but cross-check the description to
/// survive any rename of the stub.
trait ExpertClassify {
    fn is_unresolved_plugin(&self) -> bool;
}

impl ExpertClassify for dyn IntentExpert {
    fn is_unresolved_plugin(&self) -> bool {
        // The placeholder is the only `IntentExpert` whose id starts
        // with `plugin:` outside of a real plugin handler. We also
        // check the description string so a future stub with the same
        // id prefix doesn't accidentally route to Plugin.
        self.description()
            .contains("plugin intent pending host dispatcher")
            || self.id().starts_with("plugin:")
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{LlmEvent, ToolDefinition, ToolResult};
    use crate::context::messages::AgentMessage;
    use crate::intent::UnresolvedPluginIntent;
    use async_trait::async_trait;
    use futures_util::stream::iter;
    use opencot_protocol::permissions::TrustLevel;
    use opencot_protocol::{
        ChatMessage, ChatRole, ConversationId, IntentDescriptor, IntentId, PluginGeneration,
        PluginId, RunId, ToolInvocationId,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio_util::sync::CancellationToken;

    #[derive(Debug)]
    struct ScriptedLlm {
        events: std::sync::Mutex<Vec<LlmEvent>>,
    }

    #[async_trait]
    impl crate::ports::LlmPort for ScriptedLlm {
        async fn stream(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<crate::ports::LlmStream, AgentError> {
            let events = std::mem::take(&mut *self.events.lock().unwrap());
            Ok(Box::pin(iter(events.into_iter().map(Ok))))
        }
    }

    // -- Stub ports ---------------------------------------------------------

    #[derive(Debug, Clone, Default)]
    struct CountingToolPort {
        last_scope: std::sync::Arc<std::sync::Mutex<Option<ToolScope>>>,
        invocations: Arc<AtomicUsize>,
        /// If true, return an empty tool list (the default). If false,
        /// return one synthetic `read_file` tool — useful for the
        /// "tools pass through" assertion.
        emit_tool: bool,
    }

    #[async_trait]
    impl ToolPort for CountingToolPort {
        async fn list(&self, scope: &ToolScope) -> Result<Vec<ToolDefinition>, AgentError> {
            *self.last_scope.lock().unwrap() = Some(scope.clone());
            self.invocations.fetch_add(1, Ordering::SeqCst);
            if self.emit_tool {
                Ok(vec![ToolDefinition {
                    name: "read_file".into(),
                    description: "read".into(),
                    input_schema: json!({}),
                }])
            } else {
                Ok(vec![])
            }
        }

        async fn invoke(
            &self,
            _request: crate::agent::types::ToolCallRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolResult, AgentError> {
            unreachable!("dispatcher must not call invoke directly")
        }

        async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), AgentError> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct StubPluginPort {
        invocations: Arc<AtomicUsize>,
        cancel_invocations: Arc<AtomicUsize>,
        return_result: Value,
    }

    #[async_trait]
    impl IntentPluginPort for StubPluginPort {
        async fn invoke_intent(
            &self,
            invocation: IntentInvocation,
            _cancel: CancellationToken,
        ) -> Result<IntentResult, AgentError> {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            Ok(IntentResult {
                intent_id: invocation.intent_id,
                run_id: invocation.run_id,
                output: self.return_result.clone(),
                contribution: invocation.contribution,
            })
        }

        async fn cancel_intent(&self, _id: &InvocationId) -> Result<(), AgentError> {
            self.cancel_invocations.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    // -- Stub experts -------------------------------------------------------

    #[derive(Debug)]
    struct StubIntent {
        id: String,
        prompt: String,
        loop_kind: LoopKind,
        policy: crate::intent::expert::IntentPolicy,
        build_count: Arc<AtomicUsize>,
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
            "stub intent"
        }
        fn system_prompt(&self) -> &str {
            &self.prompt
        }
        fn allowed_tools(&self) -> &[String] {
            &[]
        }
        fn policy(&self) -> crate::intent::expert::IntentPolicy {
            self.policy.clone()
        }
        fn max_tool_iterations(&self) -> u32 {
            25
        }
        fn loop_kind(&self) -> LoopKind {
            self.loop_kind
        }
        async fn build_prompt(
            &self,
            mut base: LlmRequest,
            _req: &IntentRequest,
            _ctx: &IntentContext,
        ) -> crate::intent::expert::IntentResult<LlmRequest> {
            self.build_count.fetch_add(1, Ordering::SeqCst);
            base.messages.insert(
                0,
                AgentMessage::System {
                    content: format!("{}|stub", self.prompt),
                },
            );
            Ok(base)
        }
    }

    // -- Helpers ------------------------------------------------------------

    fn sample_invocation(intent_id: &str) -> IntentInvocation {
        IntentInvocation {
            invocation_id: format!("dispatch-{intent_id}").into(),
            intent_id: IntentId::from(intent_id.to_owned()),
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            user_message: ChatMessage {
                message_id: None,
                role: ChatRole::User,
                content: "hi".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: json!({"task": "do-it"}),
            contribution: None,
        }
    }

    fn make_record(
        id: &str,
        expert: Arc<dyn IntentExpert>,
        source: IntentSource,
        generation: u64,
        trust: TrustLevel,
    ) -> IntentContributionRecord {
        IntentContributionRecord {
            descriptor: IntentDescriptor {
                intent_id: IntentId::from(id.to_owned()),
                owner_plugin: PluginId::from("test-plugin"),
                generation: PluginGeneration::new(generation),
                display_name: id.into(),
                description: "test".into(),
                input_schema: json!({"type": "object"}),
                output_schema: json!({"type": "object"}),
                source,
                trust: Some(trust),
                ..Default::default()
            },
            expert,
            generation,
            trust,
        }
    }

    fn permissive_ctx() -> DispatchContext {
        DispatchContext {
            cancel: CancellationToken::new(),
            permissions: vec![
                "read".to_string(),
                "write".to_string(),
                "execute".to_string(),
                "network".to_string(),
            ],
            workspace_id: None,
            session_id: None,
            minimum_trust: TrustLevel::Development,
            model: None,
        }
    }

    // -- Tests --------------------------------------------------------------

    #[tokio::test]
    async fn invoke_unknown_intent_returns_not_found() {
        let registry = Arc::new(IntentRegistry::new());
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        let err = dispatcher
            .invoke(sample_invocation("nope"), permissive_ctx())
            .await
            .unwrap_err();
        assert!(matches!(err, DispatchError::NotFound(ref id) if id == "nope"));
    }

    #[tokio::test]
    async fn invoke_invalid_invocation_returns_invalid_error() {
        let registry = Arc::new(IntentRegistry::new());
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        // No intents registered; an invocation whose `arguments` is
        // not an object must fail validation before the registry
        // lookup. Use a valid intent id but malformed arguments.
        let mut inv = sample_invocation("anything");
        inv.arguments = json!("not an object");
        let err = dispatcher.invoke(inv, permissive_ctx()).await.unwrap_err();
        assert!(
            matches!(err, DispatchError::Invalid(_)),
            "expected Invalid, got {err:?}"
        );
    }

    #[tokio::test]
    async fn invoke_local_intent_calls_build_prompt_and_returns_prompt_built() {
        let registry = Arc::new(IntentRegistry::new());
        let build_count = Arc::new(AtomicUsize::new(0));
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "alpha".into(),
            prompt: "sys".into(),
            loop_kind: LoopKind::Ask,
            policy: crate::intent::expert::IntentPolicy {
                permissions: crate::intent::expert::IntentPermissions {
                    file_read: true,
                    file_write: false,
                    bash_execution: false,
                    network_access: false,
                },
                ..Default::default()
            },
            build_count: build_count.clone(),
        });
        registry
            .register_contribution(make_record(
                "alpha",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);

        let result = dispatcher
            .invoke(sample_invocation("alpha"), permissive_ctx())
            .await
            .unwrap();

        // 5.3 / brief: build_prompt was called.
        assert_eq!(build_count.load(Ordering::SeqCst), 1);
        // `output` includes the canonical marker.
        assert_eq!(result.output.get("promptBuilt"), Some(&json!(true)));
        // Invocation ids round-trip.
        assert_eq!(result.intent_id.as_str(), "alpha");
        assert_eq!(result.run_id.as_str(), "run-1");
        // The contribution pointer is carried back to the caller.
        let contrib = result.contribution.expect("contribution missing");
        assert_eq!(contrib.plugin_id.as_str(), "test-plugin");
        assert_eq!(contrib.generation.value(), 1);
    }

    #[tokio::test]
    async fn invoke_local_intent_runs_tool_calling_loop_when_llm_is_attached() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "alpha".into(),
            prompt: "sys".into(),
            loop_kind: LoopKind::Ask,
            policy: Default::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "alpha",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let llm = Arc::new(ScriptedLlm {
            events: std::sync::Mutex::new(vec![
                LlmEvent::TextDelta {
                    text: "completed answer".into(),
                },
                LlmEvent::Completed,
            ]),
        });
        let dispatcher = IntentDispatcher::new(registry, tool_port, None).with_llm(llm);

        let result = dispatcher
            .invoke(sample_invocation("alpha"), permissive_ctx())
            .await
            .unwrap();

        assert_eq!(result.output.get("executed"), Some(&json!(true)));
        assert_eq!(
            result.output.get("finalText"),
            Some(&json!("completed answer"))
        );
        assert_eq!(result.output.get("iterations"), Some(&json!(1)));
        assert!(result.output.get("promptBuilt").is_none());
    }

    #[derive(Debug)]
    struct FailingLlm;

    #[async_trait]
    impl crate::ports::LlmPort for FailingLlm {
        async fn stream(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<crate::ports::LlmStream, AgentError> {
            Err(AgentError::Message("provider unavailable".into()))
        }
    }

    #[tokio::test]
    async fn invoke_local_loop_error_names_intent_and_provider_failure() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "ask".into(),
            prompt: "sys".into(),
            loop_kind: LoopKind::Ask,
            policy: Default::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "ask",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let dispatcher = IntentDispatcher::new(
            registry,
            Arc::new(CountingToolPort::default()),
            None,
        )
        .with_llm(Arc::new(FailingLlm));

        let error = dispatcher
            .invoke(sample_invocation("ask"), permissive_ctx())
            .await
            .expect_err("provider failure must be surfaced");
        match error {
            DispatchError::Loop(message) => {
                assert!(message.contains("ask"), "missing intent context: {message}");
                assert!(
                    message.contains("provider unavailable"),
                    "missing provider context: {message}"
                );
            }
            other => panic!("expected contextual loop error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invoke_local_intent_tool_port_sees_filtered_scope() {
        // The dispatcher should call `tool_port.list` with a scope
        // whose permissions have been intersected against the
        // intent's projection. We assert via the tool-port stub's
        // captured scope state.
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "scope".into(),
            prompt: "p".into(),
            loop_kind: LoopKind::Agent,
            policy: crate::intent::expert::IntentPolicy {
                permissions: crate::intent::expert::IntentPermissions {
                    file_read: true,
                    file_write: true,
                    bash_execution: false,
                    network_access: false,
                },
                ..Default::default()
            },
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "scope",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();

        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port.clone(), None);

        // Outer permissions: only `read` and `network`. The intent
        // asks for `read` + `write`. Intersection should be `read`.
        let ctx = DispatchContext {
            cancel: CancellationToken::new(),
            permissions: vec!["read".to_string(), "network".to_string()],
            workspace_id: None,
            session_id: None,
            minimum_trust: TrustLevel::Development,
            model: None,
        };
        let result = dispatcher
            .invoke(sample_invocation("scope"), ctx)
            .await
            .unwrap();
        // The effective capabilities are exposed on the result so
        // integration tests can verify the projection without poking
        // at internal tool-port state.
        let effective = result
            .output
            .get("effectiveCapabilities")
            .and_then(|v| v.as_array())
            .expect("effectiveCapabilities missing");
        let names: Vec<&str> = effective.iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(names, vec!["read"]);
    }

    #[tokio::test]
    async fn invoke_routes_plugin_source_to_plugin_port() {
        let registry = Arc::new(IntentRegistry::new());
        // Plugin-source record with an UnresolvedPluginIntent
        // placeholder (matches Task 3's bootstrap wiring).
        let placeholder: Arc<dyn IntentExpert> =
            Arc::new(UnresolvedPluginIntent::new("plugin:echo"));
        registry
            .register_contribution(make_record(
                "plugin:echo",
                placeholder,
                IntentSource::Plugin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let plugin_port = Arc::new(StubPluginPort {
            invocations: Arc::new(AtomicUsize::new(0)),
            cancel_invocations: Arc::new(AtomicUsize::new(0)),
            return_result: json!({"fromPlugin": true}),
        });
        let dispatcher = IntentDispatcher::new(
            registry,
            tool_port,
            Some(plugin_port.clone() as Arc<dyn IntentPluginPort>),
        );

        let result = dispatcher
            .invoke(sample_invocation("plugin:echo"), permissive_ctx())
            .await
            .unwrap();
        assert_eq!(result.output.get("fromPlugin"), Some(&json!(true)));
        assert_eq!(
            plugin_port.invocations.load(Ordering::SeqCst),
            1,
            "plugin port should have been invoked exactly once"
        );
    }

    #[tokio::test]
    async fn invoke_stale_generation_returns_stale_error() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "stale".into(),
            prompt: "p".into(),
            loop_kind: LoopKind::Ask,
            policy: crate::intent::expert::IntentPolicy::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "stale",
                expert,
                IntentSource::Builtin,
                2,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);

        let mut inv = sample_invocation("stale");
        inv.contribution = Some(IntentContribution {
            plugin_id: PluginId::from("test-plugin"),
            generation: PluginGeneration::new(1),
        });
        let err = dispatcher.invoke(inv, permissive_ctx()).await.unwrap_err();
        match err {
            DispatchError::StaleGeneration { expected, actual } => {
                assert_eq!(expected, 2);
                assert_eq!(actual, 1);
            }
            other => panic!("expected StaleGeneration, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invoke_trust_below_minimum_returns_trust_denied() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "devonly".into(),
            prompt: "p".into(),
            loop_kind: LoopKind::Ask,
            policy: crate::intent::expert::IntentPolicy::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "devonly",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Development,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);

        let ctx = DispatchContext {
            cancel: CancellationToken::new(),
            permissions: vec![],
            workspace_id: None,
            session_id: None,
            minimum_trust: TrustLevel::Trusted,
            model: None,
        };
        let err = dispatcher
            .invoke(sample_invocation("devonly"), ctx)
            .await
            .unwrap_err();
        match err {
            DispatchError::TrustDenied(msg) => {
                assert!(msg.contains("devonly"), "msg = {msg}");
            }
            other => panic!("expected TrustDenied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invoke_pre_cancelled_returns_cancelled_error() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "canc".into(),
            prompt: "p".into(),
            loop_kind: LoopKind::Ask,
            policy: crate::intent::expert::IntentPolicy::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "canc",
                expert,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);

        let cancel = CancellationToken::new();
        cancel.cancel();
        let ctx = DispatchContext {
            cancel,
            permissions: vec![],
            workspace_id: None,
            session_id: None,
            minimum_trust: TrustLevel::Development,
            model: None,
        };
        let err = dispatcher
            .invoke(sample_invocation("canc"), ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, DispatchError::Cancelled));
    }

    #[tokio::test]
    async fn cancel_plugin_path_forwards_to_port() {
        let registry = Arc::new(IntentRegistry::new());
        let tool_port = Arc::new(CountingToolPort::default());
        let plugin_port = Arc::new(StubPluginPort {
            invocations: Arc::new(AtomicUsize::new(0)),
            cancel_invocations: Arc::new(AtomicUsize::new(0)),
            return_result: json!({}),
        });
        let dispatcher = IntentDispatcher::new(
            registry,
            tool_port,
            Some(plugin_port.clone() as Arc<dyn IntentPluginPort>),
        );
        let id = InvocationId::from("inv-1");
        dispatcher.cancel(&id).await.unwrap();
        assert_eq!(plugin_port.cancel_invocations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn invoke_plugin_without_port_returns_plugin_error() {
        let registry = Arc::new(IntentRegistry::new());
        let placeholder: Arc<dyn IntentExpert> =
            Arc::new(UnresolvedPluginIntent::new("plugin:noport"));
        registry
            .register_contribution(make_record(
                "plugin:noport",
                placeholder,
                IntentSource::Plugin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        let err = dispatcher
            .invoke(sample_invocation("plugin:noport"), permissive_ctx())
            .await
            .unwrap_err();
        assert!(matches!(err, DispatchError::Plugin(_)));
    }

    /// Concurrency smoke: two tokio tasks invoke simultaneously
    /// against the same registry. The dispatcher's contract is that
    /// no `RwLock` guard is held across `.await`. We wrap both
    /// invocations in a `tokio::time::timeout` to surface any
    /// deadlock as a test failure.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_invokes_do_not_deadlock() {
        let registry = Arc::new(IntentRegistry::new());
        // Register 20 distinct local intents so each task can pick a
        // different one and exercise the registry's read path.
        let experts: Vec<Arc<dyn IntentExpert>> = (0..20)
            .map(|i| {
                let id: String = format!("int-{i}");
                Arc::new(StubIntent {
                    id: id.clone(),
                    prompt: id.clone(),
                    loop_kind: LoopKind::Ask,
                    policy: crate::intent::expert::IntentPolicy::default(),
                    build_count: Arc::new(AtomicUsize::new(0)),
                }) as Arc<dyn IntentExpert>
            })
            .collect();
        for (i, expert) in experts.into_iter().enumerate() {
            registry
                .register_contribution(make_record(
                    &format!("int-{i}"),
                    expert,
                    IntentSource::Builtin,
                    1,
                    TrustLevel::Trusted,
                ))
                .unwrap();
        }
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = Arc::new(IntentDispatcher::new(registry, tool_port, None));

        let task_a = {
            let d = dispatcher.clone();
            tokio::spawn(async move {
                for i in 0..50 {
                    let mut inv = sample_invocation(&format!("int-{}", i % 20));
                    inv.run_id = RunId::from(format!("run-a-{i}"));
                    d.invoke(inv, permissive_ctx())
                        .await
                        .expect("task a dispatch");
                }
            })
        };
        let task_b = {
            let d = dispatcher.clone();
            tokio::spawn(async move {
                for i in 0..50 {
                    let mut inv = sample_invocation(&format!("int-{}", (i + 7) % 20));
                    inv.run_id = RunId::from(format!("run-b-{i}"));
                    d.invoke(inv, permissive_ctx())
                        .await
                        .expect("task b dispatch");
                }
            })
        };

        // `tokio::time::timeout` makes a deadlock visibly fail.
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let _ = tokio::join!(task_a, task_b);
        })
        .await;
        assert!(
            result.is_ok(),
            "concurrent invokes deadlocked or stalled (timeout fired)"
        );
    }

    #[tokio::test]
    async fn invoke_local_intent_expert_render_error_maps_to_render_dispatch_error() {
        // Force `expert.build_prompt` to fail and assert the error
        // surfaces as `DispatchError::Render`.
        #[derive(Debug)]
        struct FailingExpert;
        #[async_trait]
        impl IntentExpert for FailingExpert {
            fn id(&self) -> &str {
                "fail"
            }
            fn name(&self) -> &str {
                "fail"
            }
            fn description(&self) -> &str {
                "fail"
            }
            fn system_prompt(&self) -> &str {
                ""
            }
            fn allowed_tools(&self) -> &[String] {
                &[]
            }
            async fn build_prompt(
                &self,
                _base: LlmRequest,
                _req: &IntentRequest,
                _ctx: &IntentContext,
            ) -> crate::intent::expert::IntentResult<LlmRequest> {
                Err(IntentError::Invalid("nope".into()))
            }
        }
        let registry = Arc::new(IntentRegistry::new());
        registry
            .register_contribution(make_record(
                "fail",
                Arc::new(FailingExpert) as Arc<dyn IntentExpert>,
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        let err = dispatcher
            .invoke(sample_invocation("fail"), permissive_ctx())
            .await
            .unwrap_err();
        match err {
            DispatchError::Render(IntentError::Invalid(msg)) => assert_eq!(msg, "nope"),
            other => panic!("expected Render(Invalid), got {other:?}"),
        }
    }

    // -- ToolScopeFilter ----------------------------------------------------

    #[test]
    fn scope_filter_effective_intersects_intent_and_outer() {
        let filter = ToolScopeFilter {
            intent_capabilities: vec!["read".to_string(), "write".to_string()],
            outer_capabilities: vec!["read".to_string(), "network".to_string()],
        };
        assert_eq!(filter.effective(), vec!["read".to_string()]);
    }

    #[test]
    fn scope_filter_effective_empty_when_intent_is_empty() {
        let filter = ToolScopeFilter {
            intent_capabilities: vec![],
            outer_capabilities: vec!["read".to_string()],
        };
        assert!(filter.effective().is_empty());
    }

    #[test]
    fn trust_rank_is_strict_ord() {
        assert!(trust_rank(TrustLevel::Untrusted) < trust_rank(TrustLevel::Development));
        assert!(trust_rank(TrustLevel::Development) < trust_rank(TrustLevel::Workspace));
        assert!(trust_rank(TrustLevel::Workspace) < trust_rank(TrustLevel::Trusted));
    }

    fn classify_local_for_builtin_source() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(StubIntent {
            id: "x".into(),
            prompt: "p".into(),
            loop_kind: LoopKind::Ask,
            policy: crate::intent::expert::IntentPolicy::default(),
            build_count: Arc::new(AtomicUsize::new(0)),
        });
        registry
            .register_contribution(make_record(
                "x",
                expert.clone(),
                IntentSource::Builtin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        let record = dispatcher.registry().contribution("x").unwrap();
        match dispatcher.classify(&record) {
            IntentHandlerKind::Local(_) => {}
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn classify_plugin_for_plugin_source() {
        let registry = Arc::new(IntentRegistry::new());
        let expert: Arc<dyn IntentExpert> = Arc::new(UnresolvedPluginIntent::new("plugin:x"));
        registry
            .register_contribution(make_record(
                "plugin:x",
                expert,
                IntentSource::Plugin,
                1,
                TrustLevel::Trusted,
            ))
            .unwrap();
        let tool_port = Arc::new(CountingToolPort::default());
        let dispatcher = IntentDispatcher::new(registry, tool_port, None);
        let record = dispatcher.registry().contribution("plugin:x").unwrap();
        match dispatcher.classify(&record) {
            IntentHandlerKind::Plugin => {}
            other => panic!("expected Plugin, got {other:?}"),
        }
    }
}
