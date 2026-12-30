// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::HostState;
use opencot_agent_core::agent::types::{AgentRunSettings, LlmEvent, LlmRequest};
use opencot_agent_core::expert_catalog::{
    ExpertCatalog, ExpertExecutionInput, ExpertExecutionPort, ExpertToolGrant, ExpertToolPolicy,
    ExpertToolPolicyPort, ExpertTurnError, ExpertTurnOutcome, ExpertTurnPort, NativeExpertExecutor,
    PreparedExpert,
};
use opencot_agent_core::intent::{IntentRegistry, IntentRequest};
use opencot_agent_core::ports::LlmPort;
use opencot_protocol::{LaneId, RunId, SessionId};

// ---------------------------------------------------------------------------
// Expert execution methods
// ---------------------------------------------------------------------------
//
// These strings are pinned by `EXPERT_EXECUTION_METHODS` in
// `apps/desktop/src/main/services/crew-runner.ts`. They are written out here
// rather than imported because `opencot_protocol::commands` is owned by the
// protocol task and the desktop package has no dependency on this crate, so
// this list is the native half of one agreed spelling. Changing one without the
// other makes `createIpcExpertExecutionAdapter` 404 on every expert step.
//
// There is one entry that answers for an expert *layer*: the file is the only
// source, so "which installed package" and "what does this file say right now"
// are the same question. A layer with `enabled: false` answers `expert: null`,
// exactly like an id nobody declares.
const EXPERT_LAYER_RESOLVE_METHOD: &str = "expert.layer.resolve";
/// The write half of the same door: an expert is a file, so editing one is
/// writing it.
const EXPERT_LAYER_SAVE_METHOD: &str = "expert.layer.save";
const SKILL_LIST_METHOD: &str = "skill.list";
const SKILL_REGISTER_METHOD: &str = "skill.register";
const SKILL_UNREGISTER_METHOD: &str = "skill.unregister";

/// Host-side (installer / CLI) plugin registration. The gate lives on this
/// method and not on `plugin.package.register` — see `plugin_gateway::catalog`.
const PLUGIN_REGISTRY_REGISTER_METHOD: &str = "plugin.registry.register";
/// The cold read: this machine's own installs, excluding externally-managed rows.
const PLUGIN_CATALOG_LIST_METHOD: &str = "plugin.catalog.list";
/// Startup reconciliation only. Returns the full machine-wide rows, including
/// the private `integrity.digest` and `sourceDir` columns that `skill.list`
/// deliberately omits — a catalog read must stay a catalog read, but the
/// process that repairs the registry needs to know where each row points and
/// what bytes it was registered with.
const SKILL_RECONCILE_ROWS_METHOD: &str = "skill.reconcileRows";
const EXPERT_PREPARE_METHOD: &str = "expert.prepare";
const EXPERT_EXECUTE_METHOD: &str = "expert.execute";
const EXPERT_DISPOSE_METHOD: &str = "expert.dispose";

/// The three methods that need a live executor. They are async (the broker
/// registration and the LLM turn both are), so they cannot live in the sync
/// [`dispatch`] chain and are served by [`expert_execution_rpc_async`] from
/// `runtime::stdio` instead.
const ASYNC_EXPERT_METHODS: [&str; 3] =
    [EXPERT_PREPARE_METHOD, EXPERT_EXECUTE_METHOD, EXPERT_DISPOSE_METHOD];

pub fn dispatch(state: &mut HostState, request: Value) -> Result<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let protocol_version = request
        .get("protocolVersion")
        .and_then(Value::as_i64)
        .filter(|version| *version >= 1)
        .unwrap_or(1);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = request
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .map(Value::Object)
        .unwrap_or_else(|| json!({}));

    let hidden = !matches!(method, "session.trash" | "session.restore" | "session.purge")
        && params["sessionId"].as_str().is_some_and(|id|
            crate::session::lifecycle::retired(&state.runtime, id).unwrap_or(true));
    let result = (if hidden {
        Some(Err(json!({"code":-32004,"message":"Session unavailable in this workspace"})))
    } else {
        crate::session::service::route(state, method, &params)
    })
        .or_else(|| crate::conversation::service::route(state, method, &params))
        .or_else(|| crate::history::service::route(state, method, &params))
        .or_else(|| crate::memory::service::route(state, method, &params))
        .or_else(|| crate::knowledge::service::route(state, method, &params))
        .or_else(|| crate::subagent::route(state, method, &params))
        .or_else(|| crate::task::service::route(state, method, &params))
            .or_else(|| crate::tool::service::route(state, method, &params))
        .or_else(|| crate::jobs::service::route(state, method, &params))
        .or_else(|| crate::scheduler::route(state, method, &params))
        .or_else(|| crate::resource::route(state, method, &params))
        .or_else(|| crate::surface::route(state, method, &params))
        .or_else(|| crate::context::route(state, method, &params))
        .or_else(|| crate::seam::route(state, method, &params))
        .or_else(|| crate::extension::route(state, method, &params))
        .or_else(|| crate::hooks::route(state, method, &params))
        .or_else(|| crate::plugin_gateway::catalog::route(state, method, &params))
        .or_else(|| crate::agents::route(state, method, &params))
        .or_else(|| crate::subagent::a2a::route(state, method, &params))
        .or_else(|| expert_execution_rpc(state, method, &params))
        .or_else(|| crate::crew::route(state, method, &params))
        .or_else(|| crate::llm_bridge::route(method, &params))
        .or_else(|| provider_rpc(state, method, &params))
        .unwrap_or_else(|| match method {
            "app.health" => Ok(app_health(protocol_version)),
            "agent.event" => Ok(json!({"accepted": true})),
            _ => Err(json!({
                "code": -32601,
                "message": format!("method not found: {method}")
            })),
        });

    Ok(match result {
        Ok(value) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "protocolVersion": protocol_version,
            "result": value
        }),
        Err(error) => crate::error::response_error(&id, &error, protocol_version),
    })
}

/// `app.health`.
///
/// The capability list keeps its historical flat string form — a caller that
/// diffs two hosts compares names, and the four structured blocks below are
/// *additional* detail, not a replacement. Each new block answers one question
/// the flat list cannot: which protocol the host speaks, and which versions of
/// the crew / expert-catalog / A2A surfaces it actually implemented.
fn app_health(protocol_version: i64) -> Value {
    json!({
        "ok": true,
        "runtime": "opencot",
        "host": "host-core",
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": protocol_version,
        "crew": {
            "supported": true,
            "orchestrations": ["sequential"],
            "unsupportedOrchestrations": ["parallel", "hierarchical"],
            "runAuthority": "host-core",
            "eventModel": "crew-run-event",
        },
        "expertCatalog": {
            "supported": true,
            "layerResolve": EXPERT_LAYER_RESOLVE_METHOD,
            "layerSave": EXPERT_LAYER_SAVE_METHOD,
            "prepare": EXPERT_PREPARE_METHOD,
            "execute": EXPERT_EXECUTE_METHOD,
            "dispose": EXPERT_DISPOSE_METHOD,
            "policyAuthority": "tool-broker",
            "coldRead": true,
        },
        "a2a": {
            "supported": true,
            "transport": "main",
            "stateAuthority": "host-core",
            "endpoints": ["a2a.endpoint.upsert", "a2a.endpoint.get", "a2a.endpoint.list", "a2a.endpoint.health"],
            "sessions": ["a2a.session.get", "a2a.session.list", "a2a.session.open"],
            "runs": ["a2a.run.record", "a2a.run.get", "a2a.state.replay"],
        },
        "skills": {
            "supported": true,
            "list": SKILL_LIST_METHOD,
            "register": SKILL_REGISTER_METHOD,
            "unregister": SKILL_UNREGISTER_METHOD,
            "stateAuthority": "host-core",
            // Skills carry a third root the experts surface does not have, so
            // the catalog is keyed by (scope, id): a workspace-local package
            // shares its id with the machine-wide one rather than replacing it.
            "scoped": true,
            "origins": ["builtin", "user", "workspace"],
            "coldRead": true,
        },
        "plugins": {
            "supported": true,
            "list": "plugin.package.list",
            "catalog": PLUGIN_CATALOG_LIST_METHOD,
            // Two registration entry points, and the split is the point: the
            // gated one is for the app (installer / CLI) and proves the
            // install directory sits inside a root the caller may manage; the
            // ungated one is what a plugin process calls about itself over
            // JSONL and therefore cannot carry a meaningful root list.
            "register": "plugin.package.register",
            "hostRegister": PLUGIN_REGISTRY_REGISTER_METHOD,
            "unregister": "plugin.package.remove",
            "stateAuthority": "host-core",
            // Not scoped: `plugin_packages.plugin_id` is UNIQUE, so a plugin id
            // has exactly one row and there is nothing for a scope key to key.
            "scoped": false,
            "origins": ["user", "bundled", "external"],
            "coldRead": true,
            // What makes the catalog trustworthy: the machine-wide answer
            // excludes rows whose lifecycle somebody else owns.
            "catalogExcludesExternal": true,
        },
        "capabilities": host_capabilities(),
    })
}

/// The flat capability list, kept out of the `app_health` literal on purpose.
///
/// It is the only unbounded part of the health payload, and `serde_json::json!`
/// expands recursively per array element — a long enough list inlines past the
/// macro's recursion limit and the crate stops compiling with an error that
/// points at `json_internal!` rather than at the list that grew too long.
fn host_capabilities() -> Value {
    json!([
            "workspace.open",
            "workspace.list",
            "agent.initialize",
            "session.snapshot",
            "conversation.sendMessage",
            "run.start",
            "run.cancel",
            "run.resume",
            "event.replay",
            "event.subscribe",
            "resource.list",
            "resource.open",
            "resource.reconcile",
            "document.read",
            "document.update",
            "document.reload",
            "document.write",
            "editor.open",
            "editor.close",
            "editor.list",
            "editor.get",
            "editor.updateViewState",
            "surface.create",
            "surface.get",
            "presentation.create",
            "presentation.list",
            "presentation.recover",
            "presentation.close",
            "context.resolve",
            "context.snapshot",
            "context.memory_refs.attach",
            "context.memory_refs.list",
            "plugin.memory.record_external",
            "seam.list",
            "seam.invoke",
            "extension.package.register",
            "extension.package.list",
            "extension.instance.create",
            "extension.instance.list",
            "extension.instance.delete",
            "extension.binding.create",
            "extension.binding.list",
            "extension.binding.update",
            "extension.binding.delete",
            // Hooks: the host reads the three hooks.json layers, reports trust,
            // and runs them (`crate::hooks::exec`). `hooks.plugins.register` is
            // the one writer of the in-memory plugin layer — the desktop sends
            // the hooks of enabled, trusted plugins after its own gate, so the
            // host never has to re-ask. The two `trust.*` methods are the only
            // writers of the trust record (a hash the host computed itself).
            "hooks.list",
            "hooks.trust.confirm",
            "hooks.trust.revoke",
            "hooks.plugins.register",
            // The one event-injection method: the desktop reports a background
            // process start/exit it owns (MCP child, terminal, extension host).
            // It accepts two notification events only — see
            // `hooks::exec::EMITTABLE_EVENTS`.
            "hooks.emit",
            "plugin.package.register",
            "plugin.package.list",
            "plugin.package.set_enabled",
            "plugin.package.remove",
            "plugin.connector.register",
            "plugin.connector.status",
            "plugin.connector.list",
            "plugin.tool.register",
            "plugin.tool.unregister",
            "plugin.tool.list",
            "plugin.permission.check",
            "plugin.event.append",
            "plugin.event.list",
            "provider.register",
            "provider.unregister",
            "provider.list",
            "provider.replace_all",
            "model.list",
            "model.upsert",
            "model.delete",
            "agent.list",
            "agent.get",
            "agent.create",
            "agent.update",
            "agent.delete",
            "agentSession.composition.get",
            "agentSession.composition.set",
            "agentSession.composition.lock",
            opencot_protocol::commands::AGENT_SESSION_MODEL_SET_METHOD,
            EXPERT_LAYER_RESOLVE_METHOD,
            EXPERT_LAYER_SAVE_METHOD,
            EXPERT_PREPARE_METHOD,
            EXPERT_EXECUTE_METHOD,
            EXPERT_DISPOSE_METHOD,
            SKILL_LIST_METHOD,
            SKILL_RECONCILE_ROWS_METHOD,
            SKILL_REGISTER_METHOD,
            SKILL_UNREGISTER_METHOD,
            "a2a.endpoint.upsert",
            "a2a.endpoint.get",
            "a2a.endpoint.list",
            "a2a.endpoint.health",
            "a2a.session.get",
            "a2a.session.list",
            "a2a.session.open",
            "a2a.run.record",
            "a2a.run.get",
            "a2a.state.replay",
            "crew.list",                    "crew.get",
            "crew.save",
            "crew.delete",
            "crew.validate",
            "crewRun.start",
            "crewRun.get",
            "crewRun.events",
            "crewRun.pause",
            "crewRun.resume",
            "crewRun.cancel",
    ])
}

/// Wrap an already-built result/error in the JSON-RPC envelope. Shared with the
/// async expert path in `runtime::stdio`, which cannot go through [`dispatch`].
pub fn success_response(id: Value, value: Value, protocol_version: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "protocolVersion": protocol_version,
        "result": value,
    })
}

pub fn error_response(id: Value, error: Value, protocol_version: i64) -> Value {
    crate::error::response_error(&id, &error, protocol_version)
}

/// Sync dispatch path for `provider.register` / `provider.unregister` /
/// `provider.list` / `provider.replace_all`. Pulls the registry from the
/// process-wide `OnceLock` so existing tests don't have to thread the
/// registry through every call.
/// Fill a fresh provider registry from the stored configuration.
///
/// The sync dispatch path has no handle on the async runtime's registry, and
/// constructing an empty one would make a `provider.register` on this path
/// invisible to the next `registry.snapshot` — a write that lands and changes
/// nothing. Reading the rows first is what makes the two agree.
fn reload_registry_from_disk(path: &std::path::Path) -> std::sync::Arc<crate::adapters::ProviderRegistry> {
    let registry = std::sync::Arc::new(crate::adapters::ProviderRegistry::new());
    let Ok(conn) = rusqlite::Connection::open(path) else {
        return registry;
    };
    let _ = crate::provider_gateway::restore_registry(&conn, &registry);
    registry
}

/// `provider.*` / `model.*`.
///
/// Reads the connection the sync dispatch path already holds, so the gateway is
/// the *same* database the async runtime and the agent use. The previous
/// `OnceLock` registry could only be published by the async bootstrap, which
/// meant a caller on this path saw no providers at all unless that bootstrap
/// had run — and even then it saw an in-memory copy that died with the process.
fn provider_rpc(
    state: &mut crate::HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    // Durable import is reserved for the host's private inherited stdio
    // transport. In particular do not permit a generic RPC relay to opt in.
    let wants_persistence = |entry: &Value| entry.get("persistCredential") == Some(&Value::Bool(true));
    if (method == "provider.register" && wants_persistence(params))
        || (method == "provider.replace_all" && params.get("providers")
            .and_then(Value::as_array).is_some_and(|items| items.iter().any(wants_persistence)))
    {
        return Some(Err(json!({"code": -32602, "message": "protected import requires private stdio"})));
    }
    // Opened from the recorded path rather than reusing `state.runtime`:
    // `rusqlite::Connection` cannot be shared between owners, and the gateway
    // is constructed per call while `state.runtime` is borrowed by the caller
    // for the rest of the dispatch.
    let gateway = crate::provider_gateway::ProviderGateway::from_path(
        &state.runtime_path,
        // The live projection the L1 snapshot and the LLM adapter read. Not
        // the same object the async runtime owns, but a write here has to be
        // visible on this dispatch path too, so a fresh registry is filled from
        // the database before the call rather than left empty.
        reload_registry_from_disk(&state.runtime_path),
    )
    .ok()?;
    let outcome = match method {
        "provider.register" => gateway
            .register(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        "provider.unregister" => gateway
            .unregister(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        "provider.list" => gateway
            .list()
            .map_err(|error| json!({"code": -32000, "message": error})),
        "provider.replace_all" => gateway
            .replace_all(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        "model.list" => gateway
            .list_models(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        "model.upsert" => gateway
            .upsert_model(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        "model.delete" => gateway
            .delete_model(params)
            .map_err(|error| json!({"code": -32602, "message": error})),
        _ => return None,
    };
    Some(outcome)
}

// ---------------------------------------------------------------------------
// The bound expert runtime
// ---------------------------------------------------------------------------
//
// `expert.layer.resolve` is a pure read of the layers on disk, so it works in a
// bare `HostState`. `prepare` / `execute` / `dispose` need three more things a
// bare state cannot supply:
//
//   * a **catalog** over a connection of its own, so a running LLM turn never
//     holds the single `HostState` mutex and blocks the whole host;
//   * the process **intent registry**, which is what an expert's prompt is
//     actually built against;
//   * a **turn port**, which is the real model call.
//
// All three are bound exactly once, by the process bootstrap in
// `runtime::stdio`. Nothing here constructs a fallback: a host that forgot to
// bind refuses `expert.execute` by name instead of running an emulated turn.
pub struct ExpertRuntimePorts {
    /// Reads records (cold) and bodies (first execution). Owns its own
    /// `Arc<Mutex<Connection>>`, so it never contends with `HostState`.
    pub catalog: ExpertCatalog,
    /// Where an expert's prompt is built. The same registry `intent.invoke`
    /// routes through — a second prompt path is exactly what must not exist.
    pub registry: Arc<IntentRegistry>,
    /// Runs one prepared prompt.
    pub turns: Arc<dyn ExpertTurnPort>,
}

fn expert_ports() -> &'static OnceLock<ExpertRuntimePorts> {
    static PORTS: OnceLock<ExpertRuntimePorts> = OnceLock::new();
    &PORTS
}

/// The one broker port, published so the RPC layer can hand it a step scope.
///
/// The executor keeps its ports private, so the instance it was built with has
/// to be reachable from here as well. `bind_expert_runtime` is the only place
/// that constructs either, and it constructs them together — there is no window
/// in which the executor holds a different port than the one this returns.
fn expert_broker() -> &'static OnceLock<Arc<BrokerExpertToolPolicy>> {
    static BROKER: OnceLock<Arc<BrokerExpertToolPolicy>> = OnceLock::new();
    &BROKER
}

/// Bind the expert runtime. A second call is refused rather than silently
/// replacing the first: a process has one registry and one turn port, and
/// swapping either underneath a live execution would change what "the broker
/// granted" means.
pub fn bind_expert_runtime(ports: ExpertRuntimePorts) -> Result<(), ExpertRuntimePorts> {
    expert_ports().set(ports)?;
    // Unreachable in practice — the ports `set` above already succeeded, so
    // this slot is empty too.
    let _ = expert_broker().set(Arc::new(BrokerExpertToolPolicy::default()));
    Ok(())
}

/// The single executor, behind an async mutex.
///
/// `NativeExpertExecutor` needs `&mut self` and owns a monotonic sequence, so
/// one instance per process is the only way a context id is unique. Crew runs
/// are sequential, so serialising expert turns costs nothing the product needs
/// and buys an executor that cannot interleave two executions.
fn expert_executor() -> Option<&'static AsyncMutex<NativeExpertExecutor>> {
    static EXECUTOR: OnceLock<AsyncMutex<NativeExpertExecutor>> = OnceLock::new();
    let ports = expert_ports().get()?;
    let broker = expert_broker().get()?;
    Some(EXECUTOR.get_or_init(|| {
        AsyncMutex::new(NativeExpertExecutor::new(
            ports.catalog.clone(),
            ports.registry.clone(),
            broker.clone(),
            ports.turns.clone(),
        ))
    }))
}

// ---------------------------------------------------------------------------
// The broker port
// ---------------------------------------------------------------------------

/// Which crew step an execution belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ExpertScope {
    run_id: String,
    step_id: String,
    member_id: String,
}

/// The broker seam for expert executions.
///
/// Three properties, and each is a way the boundary could be crossed by
/// accident:
///
/// 1. **The renderer never names a tool.** The verdict comes from
///    [`crate::crew::policy::member_policy`], i.e. the four-layer intersection
///    `agent ∩ crew ∩ expert ∩ task` that Task 6 registered. The
///    `policy` argument is the *package's request*; it can only narrow the
///    broker's answer, never widen it.
/// 2. **No registered run, no tools.** A missing entry is a refusal, not a
///    default. "The broker has not resolved this member yet" and "the broker
///    allows everything" must never be the same answer.
/// 3. **The member is resolved by the host.** `member_id` comes from the
///    run's own durable step record, so a caller cannot ask a different
///    member's question by naming a different id.
#[derive(Debug, Default)]
struct BrokerExpertToolPolicy {
    scope: Mutex<Option<ExpertScope>>,
}

impl BrokerExpertToolPolicy {
    /// Publish the step the next `register` call belongs to. The caller holds
    /// the executor lock, so no other execution can be in `register` at the
    /// same time.
    fn bind_scope(&self, scope: ExpertScope) {
        let mut slot = self.scope.lock().expect("expert policy scope mutex");
        *slot = if scope.run_id.is_empty() {
            None
        } else {
            Some(scope)
        };
    }

    fn current_scope(&self) -> ExpertScope {
        self.scope
            .lock()
            .expect("expert policy scope mutex")
            .clone()
            .unwrap_or_default()
    }
}

#[async_trait]
impl ExpertToolPolicyPort for BrokerExpertToolPolicy {
    async fn register(
        &self,
        execution_id: &str,
        policy: &ExpertToolPolicy,
    ) -> Result<ExpertToolGrant, String> {
        let scope = self.current_scope();
        if scope.run_id.is_empty() || scope.member_id.is_empty() {
            return Err(format!(
                "expert-execution: {execution_id} has no crew step scope, so the broker cannot \
                 decide a tool policy for it"
            ));
        }
        let Some(crew_policy) = crate::crew::policy::member_policy(&scope.run_id, &scope.member_id)
        else {
            return Err(format!(
                "expert-execution: the broker has no policy registered for run {} / member {}, \
                 so {} is refused rather than run with an undecided policy",
                scope.run_id, scope.member_id, execution_id
            ));
        };
        // The declared `ask` set is approval-gated, so it survives the same
        // broker check but is reported separately rather than granted outright.
        let granted: Vec<String> = policy
            .allow
            .iter()
            .chain(policy.ask.iter())
            .filter(|name| !policy.deny.contains(*name))
            .filter(|name| crew_policy.allows(name))
            .cloned()
            .collect();
        let requires_approval: Vec<String> = policy
            .ask
            .iter()
            .filter(|name| crew_policy.allows(name))
            .cloned()
            .collect();
        Ok(ExpertToolGrant {
            execution_id: execution_id.to_owned(),
            allowed_tools: Some(granted),
            requires_approval,
        })
    }

    async fn revoke(&self, _execution_id: &str) -> Result<(), String> {
        // The grant lives on the `PreparedExpert`; dropping it in `dispose` is
        // the whole revocation. The broker's run binding is owned by the crew
        // runner and cleared when the run settles.
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The turn port
// ---------------------------------------------------------------------------

/// One model call, with the broker's grant applied to the tool list.
///
/// The filter is the *last* narrowing step, and it is a real one: whatever the
/// prompt carried, only names the broker granted reach the provider. A request
/// whose every tool was stripped is a refusal rather than a silent text-only
/// run, because "the model was given no tools" and "the model was told not to
/// use any" are different executions and must not look the same in the log.
pub struct LlmExpertTurnPort {
    llm: Arc<dyn LlmPort>,
}

impl std::fmt::Debug for LlmExpertTurnPort {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LlmExpertTurnPort")
            .field("llm", &self.llm)
            .finish_non_exhaustive()
    }
}

impl LlmExpertTurnPort {
    pub fn new(llm: Arc<dyn LlmPort>) -> Self {
        Self { llm }
    }
}

#[async_trait]
impl ExpertTurnPort for LlmExpertTurnPort {
    async fn run(
        &self,
        mut request: LlmRequest,
        grant: ExpertToolGrant,
        cancel: CancellationToken,
    ) -> Result<ExpertTurnOutcome, ExpertTurnError> {
        let asked: Vec<String> = request.tools.iter().map(|tool| tool.name.clone()).collect();
        match &grant.allowed_tools {
            // `None` means the broker declined to narrow; `Some(list)` is the
            // answer, and the prompt's list is filtered to it either way.
            Some(allowed) => {
                let denied: Vec<String> = asked
                    .iter()
                    .filter(|name| !allowed.contains(name))
                    .cloned()
                    .collect();
                if !asked.is_empty() && allowed.is_empty() {
                    return Err(ExpertTurnError::Failed(format!(
                        "the broker refused every tool this step asked for: {denied:?}"
                    )));
                }
                request
                    .tools
                    .retain(|tool| allowed.iter().any(|name| name == &tool.name));
            }
            None => {}
        }
        if cancel.is_cancelled() {
            return Err(ExpertTurnError::Cancelled);
        }
        let mut stream = self
            .llm
            .stream(request, cancel)
            .await
            .map_err(|error| ExpertTurnError::Failed(error.to_string()))?;
        let mut text = String::new();
        let mut tool_calls = 0u32;
        while let Some(event) = stream.next().await {
            match event.map_err(|error| ExpertTurnError::Failed(error.to_string()))? {
                LlmEvent::TextDelta { text: delta } => text.push_str(&delta),
                LlmEvent::ToolCall { .. } => tool_calls += 1,
                // A tool call is a *request*, not a completed turn: the loop
                // that would answer it is the agent loop, not this port, so the
                // turn reports what it was asked for and stops there rather than
                // inventing a tool result.
                LlmEvent::Completed | LlmEvent::ThinkingDelta { .. } | LlmEvent::Usage { .. } => {}
            }
        }
        Ok(ExpertTurnOutcome {
            text,
            tool_calls,
            is_terminal: true,
        })
    }
}

// ---------------------------------------------------------------------------
// Prepared contexts
// ---------------------------------------------------------------------------
//
// A prepared execution, keyed by the `contextId` `expert.prepare` returns. A
// `BTreeMap` in a `OnceLock`, not a table: a prepared context is a live object
// in this process, it holds a loaded package body, and it is released by
// `expert.dispose` or by the process exiting. Persisting it would create a
// handle that outlives the body it points at.
struct PreparedExpertContext {
    package_id: String,
    version: String,
    scope: ExpertScope,
    model_id: Option<String>,
    prepared: PreparedExpert,
}

fn prepared_experts() -> &'static AsyncMutex<BTreeMap<String, PreparedExpertContext>> {
    static PREPARED: OnceLock<AsyncMutex<BTreeMap<String, PreparedExpertContext>>> =
        OnceLock::new();
    PREPARED.get_or_init(|| AsyncMutex::new(BTreeMap::new()))
}

fn expert_execution_rpc(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    let outcome = match method {
        EXPERT_LAYER_RESOLVE_METHOD => expert_layer_resolve(params),
        EXPERT_LAYER_SAVE_METHOD => expert_layer_save(params),
        SKILL_REGISTER_METHOD => skill_register(state, params),
        SKILL_UNREGISTER_METHOD => skill_unregister(state, params),
        SKILL_LIST_METHOD => skill_list(state, params),
        SKILL_RECONCILE_ROWS_METHOD => skill_reconcile_rows(state),
        EXPERT_PREPARE_METHOD | EXPERT_EXECUTE_METHOD | EXPERT_DISPOSE_METHOD => {
            Err(async_required(method))
        }
        _ => return None,
    };
    Some(outcome)
}

/// The honest answer for an async expert method that reached the sync chain.
///
/// Only reachable if a caller bypasses `runtime::stdio`, which routes the three
/// methods to [`expert_execution_rpc_async`] before the sync fallback. It is
/// spelled as a named refusal rather than a `-32601 method not found`, because
/// the method *does* exist and claiming otherwise would send a caller looking
/// for a typo.
fn async_required(method: &str) -> Value {
    expert_error(
        -32001,
        "UNSUPPORTED_CAPABILITY",
        format!(
            "expert-execution: {method} needs the async host path, and this dispatcher has no \
             executor to run it on. It is not emulated locally."
        ),
    )
}

pub fn expert_error(code: i64, error_code: &str, message: impl std::fmt::Display) -> Value {
    json!({ "code": code, "errorCode": error_code, "message": message.to_string() })
}

/// `expert.layer.resolve` — the one way anything reads an expert layer.
///
/// Params: `{ workspaceRoot: string, id: string, builtinRoot?: string }`.
///
/// `workspaceRoot` rather than a workspace id, and `builtinRoot` as an explicit
/// argument, because host-core has no business guessing where the application
/// keeps its shipped packages — the caller already knows, and a guess here would
/// be a second source of truth for the same directory.
///
/// A workspace file shadows a builtin one with the same id; a workspace file
/// saying `enabled: false` answers `expert: null`, exactly like an id nobody
/// declares. A file that exists but cannot be parsed is a **refusal**, not an
/// empty answer: the caller asked about a real file and deserves to hear why.
fn expert_layer_resolve(params: &Value) -> Result<Value, Value> {
    let workspace_root = params
        .get("workspaceRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "workspaceRoot is required"))?;
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "id is required"))?;
    let builtin_root = params
        .get("builtinRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let root = std::path::Path::new(workspace_root);
    let builtin = builtin_root.map(std::path::Path::new);
    let expert = match crate::expert_layer::read_layer(root, builtin, id) {
        Some(Ok(layer)) => Some(json!({
            "id": layer.id,
            "source": layer.source.as_str(),
            "hash": layer.hash,
            "name": layer.parsed.front.name,
            "description": layer.parsed.front.description,
            "avatar": layer.parsed.front.avatar,
            "model": layer.parsed.front.model,
            "tools": layer.parsed.front.tools,
            "skills": skills_dto(&layer.parsed.front.skills),
            "enabled": layer.parsed.front.enabled,
            "body": layer.parsed.body,
        })),
        // `enabled: false` is a disable, not a broken file.
        Some(Err(error)) if error.key.as_deref() == Some("enabled") => None,
        Some(Err(error)) => {
            return Err(expert_error(-32602, "EXPERT_LAYER_INVALID", error.to_string()))
        }
        None => None,
    };
    Ok(json!({ "expert": expert }))
}

/// `skills:` on the wire: a string for the three spellings, an array for a list.
fn skills_dto(skills: &crate::expert_layer::ExpertSkills) -> Value {
    use crate::expert_layer::ExpertSkills;
    match skills {
        ExpertSkills::Follow => json!("follow"),
        ExpertSkills::Auto => json!("auto"),
        ExpertSkills::None => json!("none"),
        ExpertSkills::Pinned(list) => json!(list),
    }
}

/// `expert.layer.save` — write one layer, from the editor.
///
/// Params: `{ expertsRoot, id, name, description, model?, tools?, skills?,
/// enabled?, body }`.
///
/// `tools` is the three-state list: absent/`null` = no opinion (the key is not
/// written), `[]` = `tools: none`, a list = exactly those names. `skills` is
/// `follow` / `auto` / `none` / an array. The writer keeps the same distinction
/// the reader makes, because a writer that flattened `none` into "absent" would
/// silently widen an expert every time somebody saved it.
fn expert_layer_save(params: &Value) -> Result<Value, Value> {
    use crate::expert_layer::{self, ExpertFrontMatter, ExpertSkills, ParsedExpert};

    let root = params
        .get("expertsRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "expertsRoot is required"))?;
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "id is required"))?;
    // The id becomes a path segment: a value that is not already a safe directory
    // name is refused rather than sanitised, or the write lands somewhere else.
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        || id == "."
        || id == ".."
    {
        return Err(expert_error(
            -32602,
            "INVALID_ARGUMENT",
            format!("`{id}` is not a usable expert id"),
        ));
    }

    let text = |key: &str| -> String {
        params
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let allow = match params.get("tools") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>(),
        ),
        Some(_) => {
            return Err(expert_error(
                -32602,
                "INVALID_ARGUMENT",
                "tools must be null, an array of tool names, or absent",
            ))
        }
    };
    let skills = match params.get("skills") {
        None | Some(Value::Null) => ExpertSkills::Follow,
        Some(Value::String(value)) => match value.trim() {
            "follow" => ExpertSkills::Follow,
            "auto" => ExpertSkills::Auto,
            "none" => ExpertSkills::None,
            other => {
                return Err(expert_error(
                    -32602,
                    "INVALID_ARGUMENT",
                    format!("`{other}` is not a skills value; use follow, auto, none or an array"),
                ))
            }
        },
        Some(Value::Array(items)) => ExpertSkills::Pinned(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|skill| !skill.is_empty())
                .map(str::to_string)
                .collect(),
        ),
        Some(_) => {
            return Err(expert_error(
                -32602,
                "INVALID_ARGUMENT",
                "skills must be follow, auto, none or an array of skill ids",
            ))
        }
    };

    let name = text("name");
    let parsed = ParsedExpert {
        front: ExpertFrontMatter {
            // An empty name is not a name: the directory id is what the reader
            // falls back to, so writing the same fallback keeps the file and the
            // id in agreement instead of recording a blank.
            name: if name.is_empty() { id.to_string() } else { name },
            description: text("description"),
            avatar: Some(text("avatar")).filter(|avatar| !avatar.is_empty()),
            model: Some(text("model")).filter(|model| !model.is_empty()),
            tools: crate::tool_policy::AgentToolPolicy { allow },
            skills,
            enabled: params
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        },
        body: {
            let body = params
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // The reader normalises to exactly one trailing newline; a writer that
            // did not would make the hash of "the same text" depend on who typed
            // it last.
            format!("{}\n", body.trim_end_matches(['\r', '\n']))
        },
    };

    let experts_root = std::path::Path::new(root);
    expert_layer::write_document(experts_root, id, &parsed).map_err(|error| {
        expert_error(
            -32001,
            "STORAGE_ERROR",
            format!("cannot write expert {id}: {error}"),
        )
    })?;

    // Read back rather than recompute: the hash a caller records must be the hash
    // of the bytes that are now on disk.
    match expert_layer::read_layer(experts_root, Some(experts_root), id) {
        Some(Ok(layer)) => Ok(json!({ "id": layer.id, "hash": layer.hash })),
        Some(Err(error)) => Err(expert_error(-32602, "EXPERT_LAYER_INVALID", error.to_string())),
        None => Err(expert_error(
            -32001,
            "STORAGE_ERROR",
            format!("expert {id} was written but cannot be read back"),
        )),
    }
}

pub(crate) fn rpc_allowed_roots(params: &Value) -> Result<Vec<std::path::PathBuf>, Value> {
    let raw = params
        .get("allowedRoots")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            expert_error(
                -32602,
                "INVALID_ARGUMENT",
                "allowedRoots is required: a package cannot be registered against an \
                 unverified source directory",
            )
        })?;
    let mut roots = Vec::with_capacity(raw.len());
    for item in raw {
        let Some(value) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        // A root that does not exist yet is simply not a match candidate; the
        // caller may have a user root it has not created. Failing here would
        // make a fresh install order-dependent.
        if let Ok(canonical) = std::path::Path::new(value).canonicalize() {
            roots.push(canonical);
        }
    }
    Ok(roots)
}

/// Fail closed: an unverifiable path is a refusal, not a pass. If the directory
/// is gone we cannot prove containment, and a record pointing at a path outside
/// the managed roots is exactly the thing this gate exists to stop.
///
/// `label` names the field being checked (`sourceDir`, `installPath`) so the
/// error says which claim could not be verified. Shared with the plugin
/// registry — the containment rule is the same one, and having two copies is
/// how they drift.
pub(crate) fn require_source_dir_inside_roots(
    source_dir: &str,
    roots: &[std::path::PathBuf],
) -> Result<(), Value> {
    require_path_inside_roots("sourceDir", source_dir, roots)
}

pub(crate) fn require_path_inside_roots(
    label: &str,
    value: &str,
    roots: &[std::path::PathBuf],
) -> Result<(), Value> {
    let candidate = std::path::Path::new(value);
    let canonical = candidate.canonicalize().map_err(|error| {
        expert_error(
            -32001,
            "SOURCE_DIR_UNRESOLVABLE",
            format!("{label} {value} cannot be resolved: {error}"),
        )
    })?;
    if roots.iter().any(|root| canonical.starts_with(root)) {
        return Ok(());
    }
    Err(expert_error(
        -32001,
        "SOURCE_DIR_OUTSIDE_ROOTS",
        format!("{label} {value} is not inside any root the caller is allowed to manage"),
    ))
}

// ---------------------------------------------------------------------------
// Skill registration
// ---------------------------------------------------------------------------
//
// The same shape as the expert pair, with one addition: a record carries the
// `scopeKey` that says which workspace it belongs to, and the host checks that
// a `workspace` row's key is one the caller actually declared as a root. Without
// that, a caller could file a workspace row under an arbitrary key and a later
// reader would attribute it to a project that never had it.

/// `skill.register` — insert or replace one package record.
///
/// Params: `{ record: SkillPackageRecord, allowedRoots: string[] }`.
fn skill_register(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let raw = params
        .get("record")
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "record is required"))?;
    let record: opencot_protocol::skills::SkillPackageRecord =
        serde_json::from_value(raw.clone()).map_err(|error| {
            expert_error(
                -32602,
                "INVALID_ARGUMENT",
                format!("record is not a valid skill package record: {error}"),
            )
        })?;
    record.validate().map_err(|error| {
        expert_error(
            -32602,
            "INVALID_ARGUMENT",
            format!("skill record {} is invalid: {error}", record.id),
        )
    })?;

    let roots = rpc_allowed_roots(params)?;
    if let Some(source_dir) = record
        .source_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        require_source_dir_inside_roots(source_dir, &roots)?;
    }

    // A workspace row must name a workspace the caller declared. `scope_key` is
    // the workspace root, and the caller has to have passed that root as an
    // allowed root — so the two cannot disagree about what workspace this is.
    //
    // Both sides are canonicalized before the comparison, exactly as for
    // `source_dir`. Comparing the raw string against canonicalized roots would
    // never match on Windows, where `canonicalize` expands 8.3 short names and
    // temp directories are handed out in short form — every workspace
    // registration would be refused for a path that is in fact fine.
    if record.origin == opencot_protocol::skills::SkillOrigin::Workspace {
        let declared = std::path::Path::new(record.scope_key.trim())
            .canonicalize()
            .map_err(|error| {
                expert_error(
                    -32001,
                    "SOURCE_DIR_UNRESOLVABLE",
                    format!("scopeKey {:?} cannot be resolved: {error}", record.scope_key),
                )
            })?;
        if !roots.iter().any(|root| root == &declared) {
            return Err(expert_error(
                -32602,
                "INVALID_ARGUMENT",
                format!(
                    "scopeKey {:?} was not among the roots the caller declared as manageable",
                    record.scope_key
                ),
            ));
        }
    }

    let now = crate::now_ms_public();
    let outcome = crate::skill_store::upsert_record_guarded(&mut state.runtime, &record, now)
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?;
    Ok(json!({
        "outcome": outcome.as_str(),
        "entry": opencot_protocol::skills::SkillCatalogEntry::from_record(&record),
    }))
}

/// `skill.unregister` — drop one row.
///
/// Params: `{ id: string, scopeKey?: string }`. `scopeKey` defaults to the
/// machine-wide scope, which is the only thing an uninstall ever removes: a
/// workspace copy belongs to a project, and the project deletes it.
fn skill_unregister(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = expert_field(params, "id")?;
    let scope_key = params
        .get("scopeKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let skill_id = opencot_protocol::ids::SkillId::new(&id);
    let origin = crate::skill_store::get_record_origin(&state.runtime, &scope_key, &skill_id)
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?;
    if origin == Some(opencot_protocol::skills::SkillOrigin::Builtin) {
        return Err(expert_error(
            -32001,
            "BUILTIN_PACKAGE",
            format!(
                "skill {id} is bundled with the application; it disappears with an app \
                 upgrade and cannot be unregistered at runtime"
            ),
        ));
    }
    let removed = crate::skill_store::remove_record(&state.runtime, &scope_key, &skill_id)
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?;
    Ok(json!({ "id": id, "scopeKey": scope_key, "removed": removed }))
}

/// `skill.list` — the cold read. Metadata only, no body.
fn skill_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let entries = match params.get("scopeKey").and_then(Value::as_str) {
        // An explicit key, including an empty one, is that scope's view.
        Some(scope_key) => crate::skill_store::list_entries_in_scope(
            &state.runtime,
            scope_key.trim(),
        )
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?,
        // No key: the machine-wide catalog, which is the authoritative set.
        None => crate::skill_store::list_catalog_entries(&state.runtime)
            .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?,
    };
    Ok(json!({ "skills": entries }))
}

/// `skill.reconcileRows` — the machine-wide rows in full, for the main
/// process's startup reconciliation.
///
/// No params, and no scope: workspace rows belong to their projects and the
/// main process never resolves a workspace, so there is nothing here it could
/// reconcile them against. Each row carries `integrity.digest` and `sourceDir`,
/// which is the whole reason this is not `skill.list`.
fn skill_reconcile_rows(state: &mut HostState) -> Result<Value, Value> {
    let rows = crate::skill_store::list_records_in_scope(&state.runtime, "")
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?;
    Ok(json!({ "skills": rows }))
}

// ---------------------------------------------------------------------------
// The async half: prepare / execute / dispose
// ---------------------------------------------------------------------------

/// Serve `expert.prepare` / `expert.execute` / `expert.dispose`.
///
/// Returns `None` for every other method so `runtime::stdio` can fall through
/// to the normal chain.
pub async fn expert_execution_rpc_async(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    if !ASYNC_EXPERT_METHODS.contains(&method) {
        return None;
    }
    let outcome = match method {
        EXPERT_PREPARE_METHOD => expert_prepare(state, params).await,
        EXPERT_EXECUTE_METHOD => expert_execute(params).await,
        EXPERT_DISPOSE_METHOD => expert_dispose(params).await,
        _ => return None,
    };
    Some(outcome)
}

/// Read the run/step/member/model an execution belongs to, out of the run's own
/// durable record.
///
/// The caller supplies only `runId` / `stepId`. The member and the model come
/// from the pinned snapshot, so a caller cannot point an execution at another
/// member's tools or another member's model by naming a different id.
fn read_execution_scope(
    state: &HostState,
    run_id: &str,
    step_id: &str,
) -> Result<(String, Option<String>), Value> {
    let run = opencot_protocol::ids::CrewRunId::new(run_id);
    let run = crate::crew::repository::load_run(&state.runtime, &run)
        .map_err(|error| expert_error(-32001, "STORAGE_ERROR", error))?
        .ok_or_else(|| {
            expert_error(
                -32004,
                "CREW_RUN_UNKNOWN",
                format!("no crew run {run_id} to execute an expert step against"),
            )
        })?;
    let step = run
        .steps
        .iter()
        .find(|step| step.id.as_str() == step_id)
        .ok_or_else(|| {
            expert_error(
                -32004,
                "CREW_STEP_UNKNOWN",
                format!("crew run {run_id} has no step {step_id}"),
            )
        })?;
    let model_id = run
        .configuration_snapshot
        .model_ids
        .get(&step.member_id)
        .cloned();
    Ok((step.member_id.clone(), model_id))
}

/// `expert.prepare` — read the layer, pin it, load the body once, build the
/// bridge, and register the execution with the broker.
///
/// Params: `{ workspaceRoot: string, id: string, builtinRoot?: string,
/// runId?: string, stepId?: string }`.
///
/// There is no `version` argument: a layer has no version number to name. The
/// pin is the layer's own content hash, carried on the record the layer
/// produces, and it is the same value this handler reports back as `version`.
async fn expert_prepare(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_root = params
        .get("workspaceRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", "workspaceRoot is required"))?
        .to_string();
    let package_id = expert_field(params, "id")?;
    let builtin_root = params
        .get("builtinRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let run_id = expert_field(params, "runId").unwrap_or_else(|_| "unbound".to_string());
    let step_id = expert_field(params, "stepId").unwrap_or_else(|_| "unbound".to_string());
    let (member_id, model_id) = read_execution_scope(state, &run_id, &step_id)?;
    let scope = ExpertScope {
        run_id,
        step_id,
        member_id,
    };

    // The layer is the only source: one record, derived from the file, then the
    // same drift rules the registry used to apply.
    let record = crate::expert_runtime::record_from_layer(
        std::path::Path::new(&workspace_root),
        builtin_root.as_deref().map(std::path::Path::new),
        &package_id,
    )
    .map_err(|error| expert_error(-32004, "EXPERT_UNRESOLVED", error))?;
    let id = opencot_protocol::ids::ExpertId::new(&package_id);
    // The pin is the record's own version, so `resolve_records` compares like
    // with like. A `Mismatched` here would mean the layer disagreed with
    // itself, which is a defect rather than a drifted install.
    let pinned = record.version.clone();
    let version = record.version.as_str().to_owned();
    let snapshot = match opencot_agent_core::expert_catalog::resolve_records(
        &[record],
        &id,
        &pinned,
        None,
    ) {
        Ok(opencot_agent_core::expert_catalog::ExpertResolution::Resolved(snapshot)) => snapshot,
        Ok(other) => {
            return Err(expert_error(
                -32004,
                "EXPERT_UNRESOLVED",
                format!("{package_id}@{version} did not resolve: {other:?}"),
            ))
        }
        Err(error) => {
            return Err(expert_error(
                -32004,
                "EXPERT_UNRESOLVED",
                format!("{package_id}@{version} did not resolve: {error}"),
            ))
        }
    };
    let loaded_skill_ids: Vec<String> = snapshot
        .skill_refs()
        .iter()
        .map(|skill| skill.skill_id.clone())
        .collect();
    let digest = snapshot.digest();
    let declared = snapshot.tool_policy().clone();

    let Some(executor) = expert_executor() else {
        return Err(expert_error(
            -32001,
            "UNSUPPORTED_CAPABILITY",
            format!(
                "expert-execution: no expert runtime is bound in this process, so {package_id}@{version} \
                 is not prepared and not emulated locally"
            ),
        ));
    };
    // The scope is filled while the executor lock is held and cleared before it
    // is released, so the broker's `register` can never read a scope that
    // belongs to a different step.
    let Some(policy) = expert_broker().get().cloned() else {
        return Err(expert_error(
            -32001,
            "UNSUPPORTED_CAPABILITY",
            "expert-execution: no broker policy port is bound in this process",
        ));
    };
    let mut guard = executor.lock().await;
    policy.bind_scope(scope.clone());
    let prepared = match guard.prepare(snapshot.clone()).await {
        Ok(prepared) => prepared,
        Err(error) => {
            policy.bind_scope(ExpertScope::default());
            return Err(expert_error(-32001, "EXPERT_EXECUTION_FAILED", error));
        }
    };
    policy.bind_scope(ExpertScope::default());

    let context_id = prepared
        .context_id()
        .ok_or_else(|| {
            expert_error(
                -32001,
                "EXPERT_EXECUTION_FAILED",
                "expert.prepare produced no execution context",
            )
        })?
        .to_owned();
    let grant = prepared.grant().cloned().unwrap_or_default();
    let allowed_tools = grant.allowed_tools.clone().unwrap_or_default();
    let refused_tools = refused_by_broker(&declared, &allowed_tools);

    prepared_experts()
        .lock()
        .await
        .insert(
            context_id.clone(),
            PreparedExpertContext {
                package_id: package_id.clone(),
                version: version.clone(),
                scope,
                model_id,
                prepared,
            },
        );

    Ok(json!({
        "contextId": context_id,
        "packageId": package_id,
        "version": version,
        "loadedSkillIds": loaded_skill_ids,
        "digest": digest,
        "allowedTools": allowed_tools,
        "requiresApproval": grant.requires_approval,
        "refusedTools": refused_tools,
    }))
}

/// `expert.execute` — the real thing.
///
/// The chain is: take the prepared context, build the base request out of the
/// run's own pinned snapshot, and hand both to [`NativeExpertExecutor`], which
/// builds the prompt through the existing expert bridge and runs the turn
/// through the broker-granted tool list.
///
/// The response reports the broker's own answer — which tools it granted and
/// which of the package's declared tools it refused — so a denial is visible in
/// the run's log instead of being inferred from a suspiciously short output.
async fn expert_execute(params: &Value) -> Result<Value, Value> {
    let context_id = expert_field(params, "contextId")?;
    let input = expert_field(params, "input").unwrap_or_default();
    // The desktop adapter forwards an `AbortSignal` as an already-aborted flag:
    // a signal cannot cross the IPC boundary, and inventing a "keep going"
    // default for a cancelled step is the failure this guards against.
    let cancelled = params
        .get("cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let Some(executor) = expert_executor() else {
        return Err(expert_error(
            -32001,
            "UNSUPPORTED_CAPABILITY",
            format!(
                "expert-execution: no expert runtime is bound in this process, so {context_id} is \
                 not run and not emulated locally"
            ),
        ));
    };

    // The context leaves the map before the turn starts. A failure therefore
    // cannot leave a half-executed context behind that a retry would silently
    // reuse, and `dispose` in the caller's `finally` becomes a no-op.
    let mut context = prepared_experts()
        .lock()
        .await
        .remove(&context_id)
        .ok_or_else(|| {
            expert_error(
                -32004,
                "EXPERT_CONTEXT_UNKNOWN",
                format!("no prepared expert execution for {context_id}"),
            )
        })?;

    let package_id = context.package_id.clone();
    let version = context.version.clone();
    let execution_input = ExpertExecutionInput {
        base: LlmRequest {
            session_id: SessionId::new(format!("crew-{}", context.scope.run_id)),
            lane_id: LaneId::new(format!("crew-step-{}", context.scope.step_id)),
            run_id: RunId::new(context.scope.run_id.clone()),
            messages: Vec::new(),
            // The prompt is built by the bridge; the tools it may use come from
            // the broker grant, which the turn port applies to whatever list
            // reaches it. An empty list here is "not narrowed yet", not
            // "nothing is allowed" — the turn port owns that distinction.
            tools: Vec::new(),
            model: context.model_id.clone(),
            settings: AgentRunSettings::default(),
        },
        request: IntentRequest {
            inputs: json!({ "input": input }),
            current_turn: Some(input),
        },
    };
    let token = CancellationToken::new();
    if cancelled {
        token.cancel();
    }

    let mut guard = executor.lock().await;
    let outcome = guard
        .execute(&mut context.prepared, &execution_input, token)
        .await;
    let declared = context
        .prepared
        .snapshot()
        .map(|snapshot| snapshot.tool_policy().clone())
        .unwrap_or_default();
    let allowed_tools = context
        .prepared
        .grant()
        .and_then(|grant| grant.allowed_tools.clone())
        .unwrap_or_default();
    let requires_approval = context
        .prepared
        .grant()
        .map(|grant| grant.requires_approval.clone())
        .unwrap_or_default();
    drop(guard);

    match outcome {
        Ok(result) => {
            let refused_tools = refused_by_broker(&declared, &allowed_tools);
            Ok(json!({
                "status": "completed",
                "output": result.output,
                "toolCalls": result.tool_calls,
                "contextId": result.context_id,
                "packageId": package_id,
                "version": version,
                "allowedTools": allowed_tools,
                "requiresApproval": requires_approval,
                "refusedTools": refused_tools,
            }))
        }
        Err(opencot_agent_core::expert_catalog::ExpertExecutionError::Cancelled) => Ok(json!({
            "status": "cancelled",
            "packageId": package_id,
            "version": version,
        })),
        // A tool the broker refused is a *permission* outcome, not a crash, and
        // the desktop adapter maps it to `failed` with the reason attached. It
        // is reported as an error so a run cannot record a successful step whose
        // tools were all denied.
        Err(error) => Err(expert_error(-32001, "EXPERT_EXECUTION_FAILED", error)),
    }
}

/// Which of the package's declared tools the broker did not grant.
fn refused_by_broker(declared: &ExpertToolPolicy, allowed: &[String]) -> Vec<String> {
    declared
        .allow
        .iter()
        .chain(declared.ask.iter())
        .filter(|name| !declared.deny.contains(*name))
        .filter(|name| !allowed.contains(name))
        .cloned()
        .collect()
}

/// `expert.dispose` — release a prepared context. Idempotent: disposing an
/// unknown context is a no-op, because a `finally` block must not be able to
/// turn a step's own failure into a second one.
async fn expert_dispose(params: &Value) -> Result<Value, Value> {
    let context_id = expert_field(params, "contextId")?;
    let Some(context) = prepared_experts().lock().await.remove(&context_id) else {
        return Ok(json!({ "disposed": false }));
    };
    let Some(executor) = expert_executor() else {
        // Nothing to release: the process holds no executor, so the context
        // cannot have been prepared by this one either.
        return Ok(json!({ "disposed": false }));
    };
    let mut prepared = context.prepared;
    let mut guard = executor.lock().await;
    guard
        .dispose(&mut prepared)
        .await
        .map_err(|error| expert_error(-32001, "EXPERT_DISPOSE_FAILED", error))?;
    Ok(json!({ "disposed": true }))
}

fn expert_field(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| expert_error(-32602, "INVALID_ARGUMENT", format!("{key} is required")))
}

#[cfg(test)]
mod registry_rehydration_tests {
    use super::*;
    use crate::provider_gateway::ProviderGateway;

    /// A rehydrated registry has to carry models, not just the provider row.
    ///
    /// `provider_to_json` describes `llm_providers` alone, so building the
    /// projection from it alone yields a registry whose records have no models
    /// — and the first send after a restart fails with `registered provider has
    /// no model id` while the database looks perfectly healthy. The failure is
    /// invisible from the storage side, which is why it needs its own test.
    #[test]
    fn rehydrating_from_disk_restores_each_providers_models() {
        let directory = tempfile::tempdir().expect("tempdir");
        let runtime_path = directory.path().join("host.sqlite");
        {
            let state = HostState::open(&runtime_path).expect("open host");
            let gateway = ProviderGateway::from_path(
                &state.runtime_path,
                Arc::new(crate::adapters::ProviderRegistry::new()),
            )
            .expect("gateway");
            gateway
                .register(&json!({
                    "id": "minimax",
                    "vendorKey": "minimax",
                    "baseUrl": "https://api.minimaxi.com/v1",
                    "apiStyle": "chat_completions",
                    "apiKey": "sk-test",
                    "models": [
                        { "modelId": "MiniMax-M3", "contextWindow": 1000000 },
                        { "modelId": "MiniMax-M2.7" }
                    ],
                }))
                .expect("register");
        }

        let registry = reload_registry_from_disk(&runtime_path);
        let record = registry
            .lookup("minimax")
            .expect("provider rehydrated from disk");
        assert_eq!(
            record.models,
            // `list_models` is `ORDER BY model_id ASC`, so the order is the
            // table's, not the order the payload listed them in.
            vec!["MiniMax-M2.7", "MiniMax-M3"],
            "a rehydrated provider must keep its models or every run fails on \
             `registered provider has no model id`"
        );
    }

    /// The projection is what the LLM adapter reads, and it hands the stored
    /// `apiStyle` straight to llm-rs's protocol table — so a value the desktop
    /// store wrote must survive the disk round trip rather than being dropped
    /// and defaulted.
    #[test]
    fn rehydration_preserves_the_configured_api_style() {
        let directory = tempfile::tempdir().expect("tempdir");
        let runtime_path = directory.path().join("host.sqlite");
        {
            let state = HostState::open(&runtime_path).expect("open host");
            let gateway = ProviderGateway::from_path(
                &state.runtime_path,
                Arc::new(crate::adapters::ProviderRegistry::new()),
            )
            .expect("gateway");
            gateway
                .register(&json!({
                    "id": "p-style",
                    "vendorKey": "minimax",
                    "baseUrl": "https://api.minimaxi.com/v1",
                    "apiStyle": "chat_completions",
                    "authKind": "none",
                    "models": ["m1"],
                }))
                .expect("register");
        }

        let registry = reload_registry_from_disk(&runtime_path);
        let record = registry.lookup("p-style").expect("provider rehydrated");
        assert_eq!(
            record.api_style.as_deref(),
            Some("chat_completions"),
            "the stored style must survive; silently defaulting hides which \
             protocol the user actually configured"
        );
    }
}
