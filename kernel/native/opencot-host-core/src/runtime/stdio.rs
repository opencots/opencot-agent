// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors for local work and scoped replies.
// Modified 2026-12-21 by OpenCoT Agent contributors for Telegram owner routing.
// Modified 2026-12-21 by OpenCoT Agent contributors for standalone scheduled turns.
// Modified 2026-12-21 by OpenCoT Agent contributors for channel isolation.

use anyhow::{anyhow, Context, Result};
use futures_util::stream::{FuturesUnordered, StreamExt};
use opencot_agent_core::{
    agent::config::AgentConfig,
    intent::{DispatchContext, IntentDispatcher},
    ports::{IntentPluginPort, ToolPort},
};
use opencot_protocol::{
    commands::{
        AgentInitialize, ApprovalAnswer, EventReplay, EventSubscribe, EventUnsubscribe,
        IntentCancelRequest, IntentCancelResponse, QuestionAnswer, RunCancel, RunResume, RunStart,
        SessionActionRequest, ToolCancel, ToolInvoke, ToolList, INTENT_CANCEL_METHOD,
        INTENT_INVOKE_METHOD,
    },
    events::EventEnvelope,
    ids::RunId,
    IntentInvocation, IntentResult,
};
use opencot_tool_broker::plugins::sandbox::LoadedSandboxPlugin;
use opencot_tool_broker::{
    GetNotebookSummaryTool, GetTerminalOutputTool, IgnorePatternSet, ReadNotebookCellOutputTool,
    ReadTool, RunInTerminalTool, RunTestsTool, SearchWorkspaceSymbolsTool, ToolBroker,
    ToolCapability, ToolDefinition, ViewImageTool,
};
use serde_json::{json, Value};
use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, Mutex as AsyncMutex},
};
use tokio_util::sync::CancellationToken;

use crate::adapters::tools::ExternalToolStdioExecutor;
use crate::{
    adapters::{
        BrokerToolPort, EditorToolExecutor, ProviderRegistry, ProviderRuntime, SharedHostState,
    },
    agent_gateway::AgentGateway,
    event_log::replay::ReplayPage,
    provider_gateway::ProviderGateway,
    recovery::RecoveryCoordinator,
    runtime::{
        host::{EventSubscription, HostRuntime},
        l1_router::{L1Outcome, L1Router},
        subscriptions::{SubscriptionMode, SubscriptionRegistry},
    },
    HostState,
};

type StdoutWriter = tokio::io::BufWriter<tokio::io::Stdout>;

// The expert runtime is bound here, so the binding and the things it binds live
// in one file — and this re-export is what makes them reachable from outside
// the crate, because `rpc` is a private module. A caller that wants to run an
// expert (a test, or a future embedding host) goes through exactly the same
// three items stdio does.
pub use crate::rpc::router::{
    bind_expert_runtime, expert_execution_rpc_async, ExpertRuntimePorts, LlmExpertTurnPort,
};

pub fn run_async_stdio() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("create host-core async runtime")?
        .block_on(run_async_stdio_inner())
}

async fn run_async_stdio_inner() -> Result<()> {
    let state: SharedHostState = Arc::new(Mutex::new(open_state_from_env()?));
    let writer = Arc::new(AsyncMutex::new(tokio::io::BufWriter::new(
        tokio::io::stdout(),
    )));
    let external_executor = Arc::new(ExternalToolStdioExecutor::new(writer.clone()));
    // Memory providers are owned by the main process (OpenViking is an HTTP
    // service over there), so recall has to reach across the same stream the
    // external tool executor uses. Registered unconditionally: whether the
    // provider is configured is the main process's answer to give, and a
    // provider that reports itself disabled is skipped rather than treated as
    // a failure.
    let memory_provider = Arc::new(crate::memory::external::ExternalMemoryProvider::new(
        writer.clone(),
    ));
    // Delegation is the same shape: a frame out, a frame back, claimed by
    // prefix. It owns its own pending map so one stalled delegation cannot
    // starve a memory call.
    let delegate_tool = Arc::new(crate::delegate::DelegateTool::new(writer.clone()));
    // Camera / microphone: this process cannot open a device, so the same stream
    // carries `camera/capture` back to the desktop, whose renderer does the real
    // capture. Its own pending map again — one slow recording must not delay a
    // frame that is already in flight.
    let camera_bridge = Arc::new(crate::adapters::camera::DesktopCameraBridge::new(
        writer.clone(),
    ));
    {
        let mut guard = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
        let registry = guard.memory_registry();
        registry
            .register(
                crate::memory::registry::MemoryDescriptor {
                    id: "openviking".to_string(),
                    provider: "openviking".to_string(),
                    capabilities: vec![
                        crate::memory::registry::MemoryCapability::Search,
                        crate::memory::registry::MemoryCapability::Store,
                        crate::memory::registry::MemoryCapability::Health,
                    ],
                    trust: opencot_protocol::permissions::TrustLevel::Development,
                    generation: opencot_protocol::PluginGeneration::new(1),
                    active: true,
                },
                Arc::new(crate::memory::external::RemoteMemoryBridge::new(
                    "openviking",
                    memory_provider.clone(),
                )),
            )
            .map_err(|error| anyhow!("register the openviking memory provider: {error}"))?;
    }
    let (runtime_value, broker, provider_registry) =
        build_default_runtime(
            state,
            external_executor.clone(),
            delegate_tool.clone(),
            camera_bridge.clone(),
        )?;
    let runtime = Arc::new(runtime_value);
    let plugin_runners = if let Some(plugin_dir) = env::var_os("OPENCOT_PLUGINS_DIR") {
        opencot_tool_broker::plugins::sandbox::load_sandbox_plugins_from_dir(
            &PathBuf::from(plugin_dir),
            &broker,
            None,
        )
        .await
        .map_err(|error| anyhow!(error.to_string()))?
    } else {
        Vec::new()
    };
    let registry_service = Arc::new(crate::l1::registry::RegistryService::new(
        runtime.state(),
        broker.clone(),
        provider_registry.clone(),
    ));

    // --- Task 3: bootstrap + hot-reload the intent registry ---------
    //
    // `IntentRegistry` (agent-core) is the single source of truth for
    // `Arc<dyn IntentExpert>`. `RegistryService` is a pure projection
    // of descriptors. The bootstrap pipeline populates both; the
    // watcher keeps them in lockstep.
    let opencot_home = env::var_os("OPENCOT_HOME")
        .or_else(|| env::var_os("ZYLOS_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let project_root = env::var_os("OPENCOT_PROJECT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let intent_roots = opencot_agent_core::intent::IntentRoots {
        workspace: Some(project_root.join(".opencot").join("intents")),
        user: Some(opencot_home.join(".opencot").join("intents")),
        extra: Vec::new(),
    };
    // Snapshot the plugin descriptors *before* we move `plugin_runners`
    // into the wrapping step — bootstrap needs them for the L1
    // projection but the dispatcher's plugin-port needs the live
    // `Arc<SandboxRunner>` each `LoadedSandboxPlugin` carries.
    let plugin_intent_descriptors: Vec<opencot_protocol::IntentDescriptor> = plugin_runners
        .iter()
        .flat_map(|plugin| plugin.intents.iter().cloned())
        .collect();
    let intent_registry = crate::runtime::intent_bootstrap::build_intent_registry(
        intent_roots.clone(),
        plugin_intent_descriptors,
        registry_service.clone(),
    )
    .await?;
    // The prompt builder reads the shipped intents from here when an agent
    // follows the workspace default: they are Rust constants, so there is no
    // file to read them from, and a `Follow` agent should get the same manifest
    // a card would.
    runtime.attach_intent_registry(intent_registry.clone());

    // --- Task 8: Plugin gate — wrap every loaded plugin runner into
    // a PluginIntentHandler, register it in the process registry, and
    // construct the IntentDispatcher that routes plugin contributions
    // through the router.
    let process_registry =
        std::sync::Arc::new(crate::plugin_gateway::process_registry::PluginProcessRegistry::new());
    for plugin in plugin_runners.into_iter() {
        wrap_plugin(plugin, process_registry.clone());
    }
    let tool_port_for_dispatcher: Arc<dyn ToolPort> = Arc::new(BrokerToolPort::new_with_state(
        broker.clone(),
        runtime.state(),
    ));
    let router = Arc::new(crate::plugin_gateway::router::PluginIntentRouter::new(
        process_registry.clone(),
    ));
    // One skill list, two readers: the L1 router resolves a slash token with it
    // and the dispatcher runs the `skill:<id>` that comes back. Two copies
    // would drift the moment either side refreshed.
    let skill_specs: Arc<std::sync::RwLock<Vec<opencot_agent_core::intent::SkillBridgeSpec>>> =
        Arc::new(std::sync::RwLock::new(Vec::new()));
    let intent_dispatcher = Arc::new(
        IntentDispatcher::new(
            intent_registry.clone(),
            tool_port_for_dispatcher,
            Some(router.clone() as Arc<dyn IntentPluginPort>),
        )
        // Local `intent.invoke` is a real agent run on the same provider as
        // ordinary host runs. Plugin intents still route through the plugin
        // port above and never enter this loop.
        .with_llm(runtime.llm_port())
        .with_skills(skill_specs.clone()),
    );

    // --- Task 8: bind the expert executor ---------------------------------
    //
    // `expert.prepare` / `execute` / `dispose` run the *same* prompt path
    // `intent.invoke` uses — the intent registry above and the runtime's LLM
    // port — so there is exactly one place a persona becomes a prompt.
    //
    // The catalog reads layers off disk and holds no connection: the body a
    // turn needs is the `EXPERT.md` its own snapshot names, so a long turn
    // never holds a database lock and there is no second copy of the record to
    // drift from the file.
    let expert_catalog = opencot_agent_core::expert_catalog::ExpertCatalog::new(Arc::new(
        crate::expert_runtime::LayerExpertSource,
    ));
    if let Err(_already_bound) = crate::rpc::router::bind_expert_runtime(
        crate::rpc::router::ExpertRuntimePorts {
            catalog: expert_catalog,
            registry: intent_registry.clone(),
            turns: Arc::new(crate::rpc::router::LlmExpertTurnPort::new(runtime.llm_port())),
        },
    ) {
        // Only reachable when a test bound a runtime first, in which case the
        // already-bound one keeps serving. Reported, never swapped underneath a
        // live execution.
        eprintln!("host-core: an expert runtime is already bound; keeping the first one");
    }

    // Reconcile any plugin intent effects left pending by a prior host
    // process. Each `intent_invoke` effect record carries the plugin
    // id + generation + trust the dispatcher needs to validate the
    // record against the freshly loaded plugin processes; failures
    // flip the record to `failed` and emit a typed event so the run
    // loop can surface the cancel to the user.
    if let Err(error) = reconcile_plugin_intent_effects(
        &runtime,
        &process_registry,
        opencot_protocol::TrustPolicy::default(),
    ) {
        eprintln!("host-core: plugin intent effect reconciliation failed: {error}");
    }

    // Spawn the watcher; on every report re-project the descriptors
    // onto the L1 `RegistryService`. The watcher terminates when
    // `shutdown_token` fires (same lifetime as the host stdin reader).
    let shutdown_token = CancellationToken::new();
    let watcher_registry = intent_registry.clone();
    let watcher_service = registry_service.clone();
    let watcher_roots = intent_roots.clone();
    let watcher_token = shutdown_token.clone();
    let _watcher_handle = tokio::spawn(async move {
        let registry_for_projection = watcher_registry.clone();
        opencot_agent_core::intent::IntentWatcher::run(
            watcher_roots,
            watcher_registry,
            watcher_token,
            move |_report| {
                let service = watcher_service.clone();
                let registry = registry_for_projection.clone();
                // Re-project: clear-and-reupsert. Cheap because the
                // descriptor set is small. Cheap-and-correct beats
                // clever diffing here.
                if let Err(error) =
                    crate::runtime::intent_bootstrap::project_descriptors(service, &registry)
                {
                    eprintln!("intent watcher projection error: {error}");
                }
            },
        )
        .await;
    });
    // --- end Task 3 bootstrap ---------------------------------------

    let l1_router = Arc::new(L1Router::new(
        registry_service,
        crate::event_log::progress::ProgressStore,
        runtime.clone(),
        intent_registry.clone(),
        skill_specs,
        crate::runtime::intent_admin::IntentRootsView {
            roots: intent_roots.clone(),
            workspace_root: intent_roots
                .workspace
                .clone()
                .unwrap_or_else(|| opencot_home.join(".opencot").join("intents")),
            user_root: intent_roots
                .user
                .clone()
                .unwrap_or_else(|| opencot_home.join(".opencot").join("intents")),
        },
    ));
    let gateway = Arc::new(AgentGateway::new(runtime.clone()));
    // The provider gateway reads and writes the *same* database the agent
    // uses, so a `provider.register` here is visible to a run started from any
    // other process — the point of moving configuration out of the frontend.
    //
    // It is built from the database *path* rather than from the live
    // `Connection`, because `rusqlite::Connection` cannot be shared between
    // owners and the runtime holds the only handle. A second connection to the
    // same file is safe: every provider write is a short transaction and
    // SQLite serialises them.
    let provider_gateway = Arc::new({
        let path = runtime_db_path_from_env();
        // Rehydrate the in-memory registry the adapter consults, so a run
        // started right after boot resolves the same providers the RPC writes.
        {
            let conn = rusqlite::Connection::open(&path)?;
            crate::provider_gateway::restore_registry(&conn, &provider_registry)?;
        }
        ProviderGateway::from_path(&path, provider_registry.clone())
            .map_err(|error| anyhow!("{error}"))?
    });
    let plugin_gateway = Arc::new(crate::plugin_gateway::PluginGateway::new(
        broker,
        opencot_protocol::TrustPolicy::default(),
    ));
    let subscriptions = SubscriptionRegistry::default();
    let live_requests = crate::llm_bridge::LiveRequestRegistry::default();
    let (incoming_tx, mut incoming_rx) = mpsc::channel::<Value>(256);
    let reader_token = shutdown_token.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        loop {
            tokio::select! {
                _ = reader_token.cancelled() => break,
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(value) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if incoming_tx.send(value).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut requests = FuturesUnordered::new();
    loop {
        tokio::select! {
            request = incoming_rx.recv() => {
                let Some(request) = request else { break };
                // Order matters. The external tool executor claims *every*
                // response-shaped frame, including ids it never sent — that is
                // deliberate there, to fence late replies away from the request
                // router. So the memory provider has to be offered the stream
                // first, or its replies are swallowed before it sees them.
                if delegate_tool.handle_response_frame(&request).await { continue; }
                if memory_provider.handle_response_frame(&request).await { continue; }
                // 必须在 external_executor **之前**：它会认领任何回包形状的帧，
                // 包括认不出的 id（见 adapters/camera.rs 的模块注释）。
                // Both handlers consume unknown response IDs. Route external
                // replies by the prefix allocated by ExternalToolStdioExecutor.
                if request.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("external-"))
                    && external_executor.handle_response_frame(&request).await { continue; }
                if camera_bridge.handle_response_frame(&request).await { continue; }
                if external_executor.handle_response_frame(&request).await { continue; }
                let runtime = runtime.clone();
                let l1_router = l1_router.clone();
                let gateway = gateway.clone();
                let plugin_gateway = plugin_gateway.clone();
                let provider_gateway = provider_gateway.clone();
                let writer = writer.clone();
                let subscriptions = subscriptions.clone();
                let live_requests = live_requests.clone();
                let intent_dispatcher = intent_dispatcher.clone();
                requests.push(async move {
                    if let Some(response) = handle_request(runtime, l1_router, gateway, plugin_gateway, provider_gateway, writer.clone(), subscriptions, live_requests, intent_dispatcher, request).await {
                        let _ = write_json(&writer, &response).await;
                    }
                });
            }
            _ = requests.next(), if !requests.is_empty() => {}
        }
    }
    while requests.next().await.is_some() {}
    subscriptions.cancel_all().await;
    live_requests.cancel_all().await;
    // Cancel the watcher + stdin reader so they unwind cleanly.
    shutdown_token.cancel();
    Ok(())
}

// Internal JSON-RPC dispatcher: bundles the full set of collaborators
// (runtime, gateways, writer, subscription registries) plus the incoming
// request. Splitting these into a context struct is a future refactor —
// today every caller already owns the same set, so threading them through
// is cheaper than maintaining a parallel struct.
#[allow(clippy::too_many_arguments)]
async fn handle_request(
    runtime: Arc<HostRuntime>,
    l1_router: Arc<L1Router>,
    gateway: Arc<AgentGateway>,
    plugin_gateway: Arc<crate::plugin_gateway::PluginGateway>,
    provider_gateway: Arc<ProviderGateway>,
    writer: Arc<AsyncMutex<StdoutWriter>>,
    subscriptions: SubscriptionRegistry,
    live_requests: crate::llm_bridge::LiveRequestRegistry,
    intent_dispatcher: Arc<IntentDispatcher>,
    request: Value,
) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    if super::authority::managed() && matches!(method.as_str(),
        "approval.attach" | "approval.heartbeat" | "approval.detach" | "approval.answer"
        | "session.action" | "permission.decide" | "conversation.sendMessage" | "tool.invoke"
        | "question.answer" | "run.resume")
    {
        return Some(crate::error::response_error(
            &id, &json!({"rpcCode":-32014,"errorCode":"PERMISSION_DENIED",
            "message":"use the authenticated Agent supervisor","retryable":false}),1,
        ));
    }
    if method == "permission.decide" {
        let state = runtime.state();
        let allowed = state.lock().is_ok_and(|state| {
            params["operationId"].as_str().is_some_and(|target| {
                super::approval::authorize(&state, &params, target).is_ok()
            })
        });
        if !allowed {
            return Some(crate::error::response_error(
                &id, &json!({"rpcCode":-32014,"errorCode":"PERMISSION_DENIED",
                "message":"approval terminal unavailable or outside scope","retryable":false}), 1,
            ));
        }
    }
    if let Some(result) = l1_router.route(&method, params.clone()).await {
        return match result {
            Ok(L1Outcome::Value(value)) => Some(success_response(id, value)),
            Ok(L1Outcome::ProgressSubscription(mut subscription)) => {
                let cancel = subscriptions
                    .replace(
                        &subscription.response.subscription_id,
                        SubscriptionMode::Progress {
                            run_id: subscription.run_id.clone(),
                        },
                    )
                    .await;
                // The initial replay response must be flushed before any live
                // notification, including the tail of a replay over 1000 parts.
                let response =
                    success_response(id, serde_json::to_value(&subscription.response).ok()?);
                if write_json(&writer, &response).await.is_err() {
                    cancel.cancel();
                    return None;
                }
                tokio::spawn(async move {
                    while let Ok(Some(notification)) = subscription.next_notification(&cancel).await
                    {
                        let mut output = writer.lock().await;
                        if cancel.is_cancelled() {
                            break;
                        }
                        if write_json_to(&mut output, &notification).await.is_err() {
                            break;
                        }
                    }
                });
                None
            }
            Err(error) => {
                let rpc_code = match error.code {
                    opencot_protocol::ProtocolErrorCode::InvalidRequest => -32602,
                    opencot_protocol::ProtocolErrorCode::NotFound
                    | opencot_protocol::ProtocolErrorCode::RunNotFound => -32004,
                    opencot_protocol::ProtocolErrorCode::OperationNotPending
                    | opencot_protocol::ProtocolErrorCode::InvalidState => -32008,
                    _ => -32000,
                };
                Some(crate::error::response_error(
                    &id,
                    &json!({
                        "rpcCode": rpc_code, "errorCode": error.code.as_str(),
                        "message": error.message, "retryable": error.retryable,
                    }),
                    1,
                ))
            }
        };
    }
    if method == "conversation.sendMessage" {
        let input = match serde_json::from_value::<
            opencot_protocol::commands::ConversationSendMessage,
        >(params)
        {
            Ok(input) => input,
            Err(error) => {
                return Some(crate::error::response_error(
                    &id,
                    &json!({
                        "rpcCode": -32602,
                        "errorCode": "INVALID_PARAMS",
                        "message": format!("invalid conversation.sendMessage params: {error}"),
                        "retryable": false,
                    }),
                    1,
                ))
            }
        };
        return Some(match runtime.send_conversation_message(input).await {
            Ok(value) => success_response(
                id,
                serde_json::to_value(value)
                    .unwrap_or_else(|error| json!({"error": error.to_string()})),
            ),
            Err(error) => crate::error::response_error(
                &id,
                &json!({
                    "rpcCode": -32000,
                    "errorCode": "CONVERSATION_SEND_FAILED",
                    "message": error.to_string(),
                    "retryable": false,
                }),
                1,
            ),
        });
    }
    if method.starts_with("conversation.") {
        return Some(match runtime.conversation_rpc(&method, &params) {
            Ok(value) => success_response(id, value),
            Err(error) => crate::error::response_error(
                &id,
                &json!({
                    "rpcCode": -32000,
                    "errorCode": "CONVERSATION_ERROR",
                    "message": error.to_string(),
                    "retryable": false,
                }),
                1,
            ),
        });
    }
    if method == "llm.stream" {
        return Some(match crate::llm_bridge::stream_rpc_async(&params).await {
            Ok(value) => success_response(id, value),
            Err(error) => crate::error::response_error(&id, &error, 1),
        });
    }
    if method == "llm.stream.cancel" {
        let request_id = params
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let cancelled = live_requests.cancel(request_id).await;
        return Some(success_response(
            id,
            json!({"requestId": request_id, "cancelled": cancelled}),
        ));
    }
    if method == "llm.stream.live" {
        let live_params = params.clone();
        let live_writer = writer.clone();
        let request_id = live_params
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let live_cancel = live_requests.register(&request_id).await;
        let live_registry = live_requests.clone();
        tokio::spawn(async move {
            let result = crate::llm_bridge::stream_rpc_live(&live_params, live_cancel, |frame| {
                let writer = live_writer.clone();
                async move {
                    write_json(&writer, &frame)
                        .await
                        .map_err(|error| json!({"code":-32010,"message":error.to_string()}))
                }
            })
            .await;
            live_registry.remove(&request_id).await;
            if let Err(error) = result {
                let _ = write_json(&live_writer, &json!({
                    "jsonrpc": "2.0",
                    "method": "llm.failed",
                    "params": {"requestId": live_params.get("requestId").cloned().unwrap_or(Value::Null), "error": error}
                })).await;
            }
        });
        return Some(success_response(
            id,
            json!({
                "accepted": true,
                "requestId": params.get("requestId").cloned().unwrap_or(Value::Null)
            }),
        ));
    }
    // Knowledge search may call the configured decision model, so it runs on
    // the async path. Fast mode still works when no model is configured.
    if method == "knowledge.search" || method == "knowledge.settings.test" {
        let runtime_path = match runtime.state().lock() {
            Ok(state) => state.runtime_path.clone(),
            Err(_) => {
                return Some(crate::error::response_error(
                    &id,
                    &json!({
                        "rpcCode": -32000,
                        "errorCode": "INTERNAL",
                        "message": "host state poisoned",
                        "retryable": false,
                    }),
                    1,
                ))
            }
        };
        let db_path = crate::knowledge::store::db_path(&runtime_path);
        let result = if method == "knowledge.search" {
            crate::knowledge::service::search_async(db_path, &params).await
        } else {
            crate::knowledge::service::test_decision_async(&db_path, &params).await
        };
        return Some(match result {
            Ok(value) => success_response(id, value),
            Err(error) => crate::error::response_error(&id, &error, 1),
        });
    }
    // "Run now" needs the host ports to start a real run; the sync CRUD route
    // only holds the database. Served here before the synchronous chain.
    if method == "job.run" {
        let job_id = match params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(id) => id.to_owned(),
            None => {
                return Some(crate::error::response_error(
                    &id,
                    &json!({
                        "rpcCode": -32602,
                        "errorCode": "INVALID_PARAMS",
                        "message": "id is required",
                        "retryable": false,
                    }),
                    1,
                ))
            }
        };
        return Some(match runtime.run_job_now(&job_id).await {
            Ok(value) => success_response(id, value),
            Err(error) => crate::error::response_error(
                &id,
                &json!({
                    "rpcCode": -32000,
                    "errorCode": "JOB_RUN_FAILED",
                    "message": error.to_string(),
                    "retryable": false,
                }),
                1,
            ),
        });
    }
    // `expert.prepare` / `execute` / `dispose` need a live executor, and the
    // executor is async — so they are served here, *before* the sync chain,
    // instead of falling into it where the only honest answer would be "no
    // executor is bound". `state` is released before the await, so a running
    // turn never blocks the rest of the host.
    if matches!(
        method.as_str(),
        "expert.prepare" | "expert.execute" | "expert.dispose"
    ) {
        let state_handle = runtime.state();
        let mut state = match state_handle.lock() {
            Ok(state) => state,
            Err(_) => {
                return Some(crate::error::response_error(
                    &id,
                    &json!({
                        "rpcCode": -32000,
                        "errorCode": "INTERNAL",
                        "message": "host state poisoned",
                        "retryable": false,
                    }),
                    1,
                ))
            }
        };
        let outcome =
            crate::rpc::router::expert_execution_rpc_async(&mut state, &method, &params)
                .await
                .expect("the expert method set is matched above");
        drop(state);
        return Some(match outcome {
            Ok(value) => crate::rpc::router::success_response(id, value, 1),
            Err(detail) => crate::rpc::router::error_response(id, detail, 1),
        });
    }
    let result = process_request(
        runtime,
        gateway,
        plugin_gateway,
        provider_gateway,
        writer,
        subscriptions,
        intent_dispatcher,
        request,
        &method,
        params,
    )
    .await;

    Some(match result {
        Ok(value) => success_response(id, value),
        Err(error) => {
            let detail = crate::agent_gateway::errors::rpc_value(&error).unwrap_or_else(|| {
                json!({
                    "rpcCode": -32000,
                    "errorCode": "INTERNAL",
                    "message": error.to_string(),
                    "retryable": false,
                })
            });
            crate::error::response_error(&id, &detail, 1)
        }
    })
}

fn success_response(id: Value, value: Value) -> Value {
    let is_existing_response = value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && value.get("id").is_some()
        && (value.get("result").is_some() || value.get("error").is_some());
    if is_existing_response {
        value
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "protocolVersion": 1,
            "result": value,
        })
    }
}

// Same justification as `handle_request`: this is the internal post-routing
// handler. It mirrors the full collaborator set + already-extracted method /
// params from the JSON-RPC envelope.
#[allow(clippy::too_many_arguments)]
async fn process_request(
    runtime: Arc<HostRuntime>,
    gateway: Arc<AgentGateway>,
    plugin_gateway: Arc<crate::plugin_gateway::PluginGateway>,
    provider_gateway: Arc<ProviderGateway>,
    writer: Arc<AsyncMutex<StdoutWriter>>,
    subscriptions: SubscriptionRegistry,
    intent_dispatcher: Arc<IntentDispatcher>,
    request: Value,
    method: &str,
    params: Value,
) -> Result<Value> {
    match method {
        "plugin.package.register"
        | "plugin.package.list"
        | "plugin.package.set_enabled"
        | "plugin.package.remove"
        | "plugin.permission.check"
        | "plugin.event.append"
        | "plugin.event.list" => {
            let state = runtime.state();
            let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            let plugin_id = params
                .get("pluginId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let result = crate::plugin_gateway::catalog::route(&mut state, method, &params)
                .ok_or_else(|| anyhow!("plugin catalog method not found"))?
                .map_err(|error| {
                    anyhow!(
                        "{}",
                        error["message"].as_str().unwrap_or("plugin catalog error")
                    )
                });
            drop(state);
            if result.is_ok() {
                if let Some(plugin_id) = plugin_id {
                    if method == "plugin.package.remove" {
                        plugin_gateway.revoke_plugin(&plugin_id)?;
                    } else if matches!(
                        method,
                        "plugin.package.register" | "plugin.package.set_enabled"
                    ) {
                        plugin_gateway.reconcile_catalog_package(&runtime.state(), &plugin_id)?;
                    }
                }
            }
            result
        }
        "plugin.tool.register" => {
            let input = serde_json::from_value(params.clone())
                .map_err(|error| anyhow!("invalid plugin.tool.register params: {error}"))?;
            plugin_gateway.register_persisted_tool(&runtime.state(), input)
        }
        "plugin.connector.register" => {
            let input = serde_json::from_value(params.clone())
                .map_err(|error| anyhow!("invalid plugin.connector.register params: {error}"))?;
            let result = plugin_gateway.register_connector(input)?;
            let state = runtime.state();
            let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            crate::plugin_gateway::catalog::connector_upsert(&mut state, &params)?;
            Ok(result)
        }
        "plugin.connector.status" => {
            let connector_id = params
                .get("connectorId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("connectorId is required"))?;
            let status = params
                .get("status")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("status is required"))?;
            let generation = params
                .get("generation")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("generation is required"))?;
            let mount_token = params
                .get("mountToken")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("mountToken is required"))?;
            let gateway_result = plugin_gateway.connector_status(
                connector_id,
                status,
                generation,
                mount_token,
                params
                    .get("lastError")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            );
            let state = runtime.state();
            let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            match gateway_result {
                Ok(result) => {
                    crate::plugin_gateway::catalog::connector_status(&mut state, &params)?;
                    Ok(result)
                }
                Err(error) if error.to_string().contains("connector not found") => {
                    crate::plugin_gateway::catalog::connector_status(&mut state, &params)
                }
                Err(error) => Err(error),
            }
        }
        "plugin.connector.list" | "plugin.tool.list" => {
            let state = runtime.state();
            let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            crate::plugin_gateway::catalog::route(&mut state, method, &params)
                .ok_or_else(|| anyhow!("plugin contribution method not found"))?
                .map_err(|error| {
                    anyhow!(
                        "{}",
                        error["message"]
                            .as_str()
                            .unwrap_or("plugin contribution error")
                    )
                })
        }
        "plugin.tool.unregister" => {
            let plugin_id = params
                .get("pluginId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("pluginId is required"))?;
            let generation = params
                .get("generation")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("generation is required"))?;
            let mount_token = params
                .get("mountToken")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("mountToken is required"))?;
            if let Some(tool_name) = params.get("toolName").and_then(Value::as_str) {
                let result = plugin_gateway.unregister_tool(
                    plugin_id,
                    params.get("connectorId").and_then(Value::as_str),
                    generation,
                    mount_token,
                    tool_name,
                )?;
                let state = runtime.state();
                let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
                crate::plugin_gateway::catalog::tool_delete(&mut state, &params)?;
                Ok(result)
            } else {
                let result = plugin_gateway.unregister(plugin_id, generation, mount_token)?;
                let state = runtime.state();
                let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
                crate::plugin_gateway::catalog::tool_delete_plugin(&mut state, plugin_id)?;
                Ok(result)
            }
        }
        "provider.register" => provider_gateway
            .register(&params)
            .map_err(|error| anyhow!("{error}")),
        "provider.unregister" => provider_gateway
            .unregister(&params)
            .map_err(|error| anyhow!("{error}")),
        "provider.list" => provider_gateway.list().map_err(|error| anyhow!("{error}")),
        "provider.replace_all" => provider_gateway
            .replace_all(&params)
            .map_err(|error| anyhow!("{error}")),
        "model.list" => provider_gateway
            .list_models(&params)
            .map_err(|error| anyhow!("{error}")),
        "model.upsert" => provider_gateway
            .upsert_model(&params)
            .map_err(|error| anyhow!("{error}")),
        "model.delete" => provider_gateway
            .delete_model(&params)
            .map_err(|error| anyhow!("{error}")),
        "agent.initialize" => {
            let input: AgentInitialize = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid agent.initialize params: {error}"))?;
            Ok(serde_json::to_value(gateway.initialize(input)?)?)
        }
        "session.recovery" => {
            let handle = runtime.state();
            let state = handle.lock().map_err(|_| anyhow!("host state poisoned"))?;
            crate::agent_gateway::recovery::read_scoped(&state.runtime, &params)
        }
        "session.snapshot" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("sessionId is required"))?
                .to_owned();
            let workspace_id = params.get("workspaceId").and_then(Value::as_str);
            Ok(serde_json::to_value(gateway.session_snapshot(
                opencot_protocol::SessionId::new(session_id),
                workspace_id,
            )?)?)
        }
        "session.action" => {
            let input: SessionActionRequest = serde_json::from_value(params.clone())
                .map_err(|error| anyhow!("invalid session.action params: {error}"))?;
            Ok(serde_json::to_value(gateway.dispatch_terminal_action(input, &params).await?)?)
        }
        "session.clearContextMark" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("sessionId is required"))?;
            Ok(serde_json::json!({ "ok": runtime.clear_context_mark(session_id)? }))
        }
        "session.contextMark" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("sessionId is required"))?;
            Ok(runtime.context_mark(session_id)?)
        }
        "session.compact" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("sessionId is required"))?;
            let session_id = opencot_protocol::SessionId::new(session_id);
            let workspace_id = params.get("workspaceId").and_then(Value::as_str);
            // Same gate as every other session action: a caller may only compact
            // a session whose workspace it named.
            crate::agent_gateway::authorization::session(&runtime, &session_id, workspace_id)?;
            Ok(runtime.compact_session(&session_id).await?)
        }
        "session.rotate" => session_rotate(&runtime, &params).await,
        "approval.attach" | "approval.heartbeat" | "approval.detach" => {
            let state = runtime.state();
            let mut state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            state.approval_leases.route(method, &params)
        }
        "approval.answer" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("sessionId is required"))?
                .to_owned();
            let workspace_id = params
                .get("workspaceId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let input: ApprovalAnswer = serde_json::from_value(params.clone())
                .map_err(|error| anyhow!("invalid approval.answer params: {error}"))?;
            Ok(serde_json::to_value(
                gateway
                    .approval_answer(
                        &params,
                        opencot_protocol::SessionId::new(session_id),
                        workspace_id,
                        input,
                    )
                    .await?,
            )?)
        }
        "question.answer" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("sessionId is required"))?
                .to_owned();
            let workspace_id = params
                .get("workspaceId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let input: QuestionAnswer = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid question.answer params: {error}"))?;
            Ok(serde_json::to_value(
                gateway
                    .question_answer(
                        opencot_protocol::SessionId::new(session_id),
                        workspace_id,
                        input,
                    )
                    .await?,
            )?)
        }
        "schedule.next" | "schedule.start" => super::scheduled::route(&runtime, method, params).await,
        "channel.inspect" | "channel.start" => super::telegram::channel(&runtime, method, params).await,
        "telegram.inspect" | "telegram.start" | "telegram.pending" | "telegram.decide" => {
            super::telegram::route(&runtime, method, params).await
        }
        "computer.infer" => tokio::time::timeout(
            std::time::Duration::from_secs(65),
            runtime.computer_infer(params),
        ).await.map_err(|_| anyhow!("Computer inference timed out"))?,
        "work.start" => super::work::start(&runtime, params).await,
        "run.start" => {
            let grant = super::authority::admit(method, &params)?;
            let input: RunStart = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid run.start params: {error}"))?;
            let id = opencot_protocol::RunId::new(format!("run-{}", uuid::Uuid::new_v4()));
            let record = runtime.start_scoped_run(input, id, grant).await?;
            Ok(serde_json::to_value(record)?)
        }
        "run.cancel" => {
            let input: RunCancel = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid run.cancel params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            Ok(json!({
                "accepted": runtime.cancel_run(&input.run_id)?,
                "runId": input.run_id,
            }))
        }
        "run.resume" => {
            let input: RunResume = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid run.resume params: {error}"))?;
            let record = runtime.resume_run(input).await?;
            Ok(serde_json::to_value(record)?)
        }
        "run.status" => {
            let run_id = params
                .get("runId")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("runId is required"))
                .map(RunId::new)?;
            Ok(serde_json::to_value(runtime.status(&run_id)?)?)
        }
        "event.replay" => {
            let input: EventReplay = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid event.replay params: {error}"))?;
            Ok(serde_json::to_value(gateway.replay(input)?)?)
        }
        "event.subscribe" => {
            let input: EventSubscribe = serde_json::from_value(params.clone())
                .map_err(|error| anyhow!("invalid event.subscribe params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            let subscription = gateway.subscribe(input.clone())?;
            let replayed_through = subscription.replay.next_cursor;
            let subscription_id = params
                .get("subscriptionId")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let cancel = subscriptions
                .replace(
                    subscription_id,
                    SubscriptionMode::Event {
                        session_id: input.session_id.clone(),
                    },
                )
                .await;
            spawn_subscription(runtime, writer, input, subscription, cancel);
            Ok(
                json!({"subscribed": true, "subscriptionId": subscription_id, "replayedThrough": replayed_through}),
            )
        }
        "event.unsubscribe" => {
            let input: EventUnsubscribe = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid event.unsubscribe params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            subscriptions.cancel(&input.subscription_id).await;
            Ok(json!({"unsubscribed": true, "subscriptionId": input.subscription_id}))
        }
        "tool.list" => {
            let input: ToolList = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid tool.list params: {error}"))?;
            let scope = opencot_agent_core::agent::types::ToolScope {
                session_id: input.session_id,
                run_id: input.run_id,
            };
            Ok(serde_json::to_value(runtime.list_tools(&scope).await?)?)
        }
        "tool.invoke" => {
            let input: ToolInvoke = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid tool.invoke params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            let result = runtime
                .invoke_tool(
                    input.run_id,
                    opencot_agent_core::agent::types::ToolCallRequest {
                        invocation_id: input.invocation_id,
                        tool_name: input.tool_name,
                        arguments: input.arguments,
                        permission_mode: opencot_protocol::PermissionMode::Inherit,
                    },
                    CancellationToken::new(),
                )
                .await?;
            Ok(serde_json::to_value(result)?)
        }
        "tool.cancel" => {
            let input: ToolCancel = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid tool.cancel params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            runtime.cancel_tool(&input.invocation_id).await?;
            Ok(json!({"cancelled": true}))
        }
        INTENT_INVOKE_METHOD => {
            // Host context that the invocation protocol has no field for.
            // `IntentInvocation` carries a conversation id but not the
            // workspace, so an intent's tools would resolve against whatever
            // directory the host process started in — the same bug native
            // tools had before the scope carried a root. Read before the
            // deserialiser consumes `params`; unknown fields are ignored there,
            // which is why these can ride alongside the envelope.
            let intent_workspace_id = params
                .get("workspaceId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let intent_session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            // Which model to run on. Without this the loop asked the provider
            // factory for an adapter with no model name at all, which resolves
            // to the environment default (`openai` / `gpt-4o-mini`) — a
            // provider a desktop user has never configured, so every intent
            // died with MISSING_CREDENTIAL.
            let intent_model_id = params
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let input: IntentInvocation = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid intent.invoke params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            let ctx = DispatchContext {
                cancel: CancellationToken::new(),
                permissions: vec![
                    "read".to_string(),
                    "write".to_string(),
                    "execute".to_string(),
                    "network".to_string(),
                ],
                workspace_id: intent_workspace_id,
                session_id: intent_session_id,
                model: intent_model_id,
                // Plugins loaded from `OPENCOT_PLUGINS_DIR` ship with
                // no declared trust — the broker's `intent_descriptors`
                // defaults their `trust` to `Untrusted`. Match that
                // default here so plugin intents don't get spuriously
                // rejected by the trust gate.
                minimum_trust: opencot_protocol::permissions::TrustLevel::Untrusted,
            };
            // Snapshot the values we need for the failure path before
            // moving `input` into the dispatcher.
            let plugin_id_for_fail = opencot_protocol::PluginId::from(
                input
                    .contribution
                    .as_ref()
                    .map(|c| c.plugin_id.as_str())
                    .unwrap_or("builtin")
                    .to_string(),
            );
            let plugin_id_for_writer = plugin_id_for_fail.clone();
            // Persist the dispatch as a `intent_invoke` effect record so
            // the next host restart can validate pending invocations
            // against process / trust / generation / scope gates. We
            // write before invoking the dispatcher — the ledger entry
            // becomes the "claim" the dispatcher's caller owns. On
            // success we'll upgrade it to `completed`; on failure the
            // row stays `running` and reconciliation will fail-closed
            // for it on the next boot.
            let effect_idempotency_key = {
                let state_handle = runtime.state();
                let mut state = state_handle
                    .lock()
                    .map_err(|_| anyhow!("host state poisoned"))?;
                let key = crate::recovery::record_intent_invoke_effect(
                    &mut state.runtime,
                    &input,
                    plugin_id_for_writer.as_str(),
                    input.contribution.as_ref(),
                    ctx.workspace_id.as_deref().unwrap_or("session"),
                    ctx.minimum_trust,
                )
                .map_err(|error| anyhow!("failed to record intent_invoke effect: {error}"))?;
                key
            };
            let result: IntentResult =
                intent_dispatcher
                    .invoke(input, ctx)
                    .await
                    .map_err(|error| {
                        let wire = intent_error_to_wire(error);
                        // Best-effort: mark the recorded effect as failed so
                        // recovery on the next boot sees `status='failed'`
                        // and skips re-flipping the row.
                        let key_for_fail = effect_idempotency_key.clone();
                        if let Ok(mut state) = runtime.state().lock() {
                            let _ = crate::recovery::fail_intent_invoke_effect(
                                &mut state.runtime,
                                &key_for_fail,
                                "dispatch_failed",
                                &wire,
                                &plugin_id_for_fail,
                                &key_for_fail,
                            );
                        }
                        anyhow!(wire)
                    })?;
            // Upgrade the effect row to `completed` with the result blob.
            let state_handle = runtime.state();
            let mut state = state_handle
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?;
            let _ = crate::recovery::complete_intent_invoke_effect(
                &mut state.runtime,
                &effect_idempotency_key,
                serde_json::to_value(&result)?,
            );
            drop(state);
            Ok(serde_json::to_value(result)?)
        }
        INTENT_CANCEL_METHOD => {
            let input: IntentCancelRequest = serde_json::from_value(params)
                .map_err(|error| anyhow!("invalid intent.cancel params: {error}"))?;
            input
                .validate()
                .map_err(|error| anyhow!(error.to_string()))?;
            intent_dispatcher
                .cancel(&input.invocation_id)
                .await
                .map_err(|error| anyhow!(intent_error_to_wire(error)))?;
            Ok(serde_json::to_value(IntentCancelResponse {
                cancelled: true,
            })?)
        }
        _ => {
            let method = request
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // External memory providers are async and everything below this
            // line is synchronous. A read pays the round trip up front and
            // parks the answer for `memory.recall`; a write is dispatched first
            // and mirrored afterwards, so a provider that is slow or down can
            // never hold up the turn being captured.
            if method == "memory.recall" {
                prefetch_external_recall(&runtime, &request).await;
            }
            let mirror = (method == "memory.capture").then(|| request.clone());
            let state_handle = runtime.state();
            let mut state = state_handle
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?;
            let result = crate::dispatch(&mut state, request);
            drop(state);
            if let Some(capture) = mirror {
                if captured_anything(&result) {
                    mirror_capture_to_providers(&runtime, &capture).await;
                }
            }
            result
        }
    }
}

/// `session.rotate` — hand a long conversation over to a fresh session.
///
/// Params: `{ sessionId: string, workspaceId?: string, keepTail?: number }`.
/// Result: `{ ok: true, checkpoint: {...}, session: {...}, handoffMessageId }`,
/// or `{ ok: false, reason: "nothing_to_rotate" }` for a session with no
/// messages.
///
/// A function rather than an arm body, and `pub` rather than private, for the
/// same reason `expert_execution_rpc_async` is: the method needs the async host
/// path (the brief is a provider call), so a test that wants to drive the real
/// door has to be able to call this door — re-implementing the parse and the
/// workspace gate in a test would test the copy, not the host.
pub async fn session_rotate(runtime: &Arc<HostRuntime>, params: &Value) -> Result<Value> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("sessionId is required"))?;
    let workspace_id = params.get("workspaceId").and_then(Value::as_str);
    let keep_tail = match params.get("keepTail") {
        None | Some(Value::Null) => 0usize,
        Some(value) => usize::try_from(
            value
                .as_u64()
                .ok_or_else(|| anyhow!("keepTail must be a non-negative integer"))?,
        )?,
    };
    let session_id = opencot_protocol::SessionId::new(session_id);
    // The same gate as every other session action: a caller may only rotate a
    // session in the workspace it named.
    crate::agent_gateway::authorization::session(runtime, &session_id, workspace_id)?;
    runtime.rotate_session(&session_id, keep_tail).await
}

/// Ask the external memory providers before the synchronous recall path runs.
///
/// Best effort in the strongest sense: a provider that is down contributes an
/// entry to `degraded` and nothing else. Recall runs on the send path, so the
/// failure mode has to be "fewer sources", never "no turn".
async fn prefetch_external_recall(runtime: &Arc<HostRuntime>, request: &Value) {
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if query.is_empty() {
        return;
    }
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 50) as usize;
    let registry = match runtime.state().lock() {
        Ok(guard) => guard.memory_registry(),
        Err(_) => return,
    };
    if registry.list().is_empty() {
        return;
    }
    let (scope_type, scope_id) = match workspace_id.as_deref() {
        Some(id) => (Some("workspace".to_string()), Some(id.to_string())),
        None => (Some("agent".to_string()), None),
    };
    let recalls = crate::memory::external::recall_all(
        registry,
        query.clone(),
        limit,
        scope_type,
        scope_id,
        CancellationToken::new(),
    )
    .await;
    let (hits, degraded) = crate::memory::external::build_external_hits(
        &recalls,
        crate::memory::recall::EXTERNAL_WEIGHT,
        limit,
    );
    if hits.is_empty() && degraded.is_empty() {
        return;
    }
    if let Ok(mut state) = runtime.state().lock() {
        state.pending_external_recall = Some(crate::memory::external::PendingExternalRecall {
            query,
            workspace_id,
            hits,
            degraded,
        });
    }
}

/// Render a captured turn as the transcript a provider extracts from.
///
/// Only the two voices a memory can be about, same rule the local engine
/// applies — tool calls are procedure, not fact, and handing a provider a
/// transcript full of shell output invites it to remember commands as
/// knowledge. Returns `None` when nothing survives, so the caller skips the
/// write rather than sending an empty extraction.
fn capture_transcript(messages: &[Value]) -> Option<String> {
    let mut transcript = String::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role != "user" && role != "assistant" {
            continue;
        }
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if content.is_empty() {
            continue;
        }
        transcript.push_str(role);
        transcript.push_str(": ");
        transcript.push_str(content);
        transcript.push_str("\n\n");
    }
    if transcript.trim().is_empty() {
        return None;
    }
    Some(transcript)
}

/// Did `memory.capture` actually store anything?
///
/// A duplicate turn reports `captured: 0`, and mirroring it would write the
/// same transcript to the provider again — the very duplication the merge path
/// then has to clean up.
fn captured_anything(result: &Result<Value>) -> bool {
    // `dispatch` answers with the whole JSON-RPC frame, so the count is one
    // level down. Reading it from the top found nothing and silently disabled
    // every mirror write — the capture succeeded, the provider was never told.
    result
        .as_ref()
        .ok()
        .and_then(|frame| frame.get("result"))
        .and_then(|value| value.get("captured"))
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0)
}

/// Hand a captured turn to every provider that can store.
///
/// The provider owns its own distillation — OpenViking extracts from a
/// transcript, it does not accept our extracted facts — so what crosses over is
/// the turn itself, in the same shape the local engine just recorded. Both
/// sides then distil independently and the merge happens at recall, where
/// duplicates are suppressed.
async fn mirror_capture_to_providers(runtime: &Arc<HostRuntime>, request: &Value) {
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let messages = match params.get("messages").and_then(Value::as_array) {
        Some(messages) if !messages.is_empty() => messages.clone(),
        _ => return,
    };
    let Some(transcript) = capture_transcript(&messages) else {
        return;
    };
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            params
                .get("namespace")
                .and_then(Value::as_str)
                .unwrap_or("opencot")
                .to_owned()
        });
    let registry = match runtime.state().lock() {
        Ok(guard) => guard.memory_registry(),
        Err(_) => return,
    };
    let (scope_type, scope_id) = match workspace_id.as_deref() {
        Some(id) => (Some("workspace".to_string()), Some(id.to_string())),
        None => (Some("agent".to_string()), None),
    };
    for entry in registry.list() {
        if !entry
            .descriptor
            .capabilities
            .contains(&crate::memory::registry::MemoryCapability::Store)
        {
            continue;
        }
        let bridge = Arc::clone(&entry.bridge);
        let provider = entry.descriptor.provider.clone();
        let store = crate::memory::registry::MemoryStoreRequest {
            content: transcript.clone(),
            scope_type: scope_type.clone(),
            // The provider keys its extraction on the session; without one it
            // has nothing to merge the turn into.
            scope_id: scope_id.clone().or_else(|| Some(session_id.clone())),
        };
        // Not awaited: the turn is already saved locally, and a provider that
        // is down has to cost nothing here. Its failures are visible on the
        // next recall as `degraded`.
        tokio::spawn(async move {
            if let Err(error) = bridge
                .store(store, tokio_util::sync::CancellationToken::new())
                .await
            {
                eprintln!("[host-core] memory provider {provider} store failed: {error}");
            }
        });
    }
}

fn spawn_subscription(
    runtime: Arc<HostRuntime>,
    writer: Arc<AsyncMutex<StdoutWriter>>,
    input: EventSubscribe,
    subscription: EventSubscription,
    cancel: CancellationToken,
) {
    let mut receiver = subscription.receiver;
    tokio::spawn(async move {
        let mut cursor = input.after_seq as u64;
        if send_replay_pages(
            &runtime,
            &writer,
            &input,
            subscription.replay,
            &mut cursor,
            &cancel,
        )
        .await
        .is_err()
        {
            return;
        }

        loop {
            let received = tokio::select! {
                _ = cancel.cancelled() => return,
                received = receiver.recv() => received,
            };
            match received {
                Ok(event) if event_matches_subscription(&event, &input, cursor) => {
                    cursor = event.session_seq;
                    if cancel.is_cancelled() {
                        return;
                    }
                    if write_json(
                        &writer,
                        &crate::adapters::protocol::event_notification(event),
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let page = match runtime.replay(EventReplay {
                        session_id: input.session_id.clone(),
                        run_id: input.run_id.clone(),
                        after_seq: i64::try_from(cursor).unwrap_or(i64::MAX),
                        limit: 1_000,
                    }) {
                        Ok(page) => page,
                        Err(_) => return,
                    };
                    if send_replay_pages(&runtime, &writer, &input, page, &mut cursor, &cancel)
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

async fn send_replay_pages(
    runtime: &HostRuntime,
    writer: &Arc<AsyncMutex<StdoutWriter>>,
    input: &EventSubscribe,
    mut page: ReplayPage,
    cursor: &mut u64,
    cancel: &CancellationToken,
) -> Result<()> {
    loop {
        for event in page.events {
            if event_matches_subscription(&event, input, *cursor) {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                *cursor = event.session_seq;
                write_json(
                    writer,
                    &crate::adapters::protocol::event_notification(event),
                )
                .await?;
            }
        }
        if !page.has_more {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Ok(());
        }
        page = runtime.replay(EventReplay {
            session_id: input.session_id.clone(),
            run_id: input.run_id.clone(),
            after_seq: i64::try_from(*cursor).context("subscription cursor exceeds i64")?,
            limit: 1_000,
        })?;
    }
}

fn event_matches_subscription(event: &EventEnvelope, input: &EventSubscribe, cursor: u64) -> bool {
    event.session_id == input.session_id
        && event.session_seq > cursor
        && input
            .run_id
            .as_ref()
            .is_none_or(|run_id| run_id == &event.run_id)
}

async fn write_json(writer: &Arc<AsyncMutex<StdoutWriter>>, value: &Value) -> Result<()> {
    let mut writer = writer.lock().await;
    write_json_to(&mut writer, value).await
}

async fn write_json_to(writer: &mut StdoutWriter, value: &Value) -> Result<()> {
    let line = serde_json::to_string(value)?;
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

/// Wrap a [`LoadedSandboxPlugin`] into a [`PluginIntentHandler`] and
/// register it in the process registry. The handler keeps the
/// subprocess runner alive for the lifetime of the registration.
fn wrap_plugin(
    plugin: LoadedSandboxPlugin,
    registry: std::sync::Arc<crate::plugin_gateway::process_registry::PluginProcessRegistry>,
) -> std::sync::Arc<crate::plugin_gateway::intent_handler::PluginIntentHandler> {
    use opencot_protocol::intents::IntentSource;
    use opencot_protocol::PluginGeneration;
    use std::sync::Arc;

    let plugin_id = plugin
        .intents
        .first()
        .map(|descriptor| descriptor.owner_plugin.clone())
        .unwrap_or_else(|| opencot_protocol::PluginId::from(plugin.name.clone()));
    let generation = plugin
        .intents
        .first()
        .map(|descriptor| descriptor.generation)
        .unwrap_or_else(|| PluginGeneration::new(0));
    let descriptors: Vec<_> = plugin
        .intents
        .into_iter()
        .map(|mut descriptor| {
            // Make sure every descriptor carries the Plugin source so
            // the dispatcher routes through the plugin port.
            if matches!(descriptor.source, IntentSource::Builtin) {
                descriptor.source = IntentSource::Plugin;
            }
            descriptor
        })
        .collect();
    let handler = Arc::new(
        crate::plugin_gateway::intent_handler::PluginIntentHandler::new(
            plugin_id.clone(),
            plugin.runner.clone(),
            descriptors.clone(),
            registry.clone(),
        ),
    );
    registry.register_handler(plugin_id, generation, descriptors, handler.clone());
    handler
}

/// Walk the effect ledger's pending `intent_invoke` records and
/// reconcile each against the freshly-loaded plugin registry. Records
/// whose plugin process is missing, whose trust no longer satisfies
/// the host policy, or whose generation is stale are marked `failed`
/// with a typed error payload; otherwise they're left in their
/// pending state (a future invocation from the run loop will complete
/// them).
fn reconcile_plugin_intent_effects(
    runtime: &Arc<HostRuntime>,
    process_registry: &std::sync::Arc<
        crate::plugin_gateway::process_registry::PluginProcessRegistry,
    >,
    policy: opencot_protocol::TrustPolicy,
) -> anyhow::Result<()> {
    use std::collections::HashMap;
    let alive_plugins: Vec<String> = process_registry
        .plugins()
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    let plugin_generations: HashMap<String, u64> = process_registry
        .plugins()
        .into_iter()
        .filter_map(|id| {
            process_registry
                .handler_generation(&id)
                .map(|gen| (id.to_string(), gen.value()))
        })
        .collect();
    let state_handle = runtime.state();
    let mut state = state_handle
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    crate::recovery::reconcile_pending_intent_invoke(
        &mut state.runtime,
        &alive_plugins,
        policy.tool_minimum_trust,
        &plugin_generations,
    )?;
    Ok(())
}
/// into a wire-shaped error string. The dispatcher's variants aren't
/// directly serializable (they're an agent-core internal enum); the
/// `Display` impl carries the same semantic content as a typed error
/// on the wire side.
fn intent_error_to_wire(error: opencot_agent_core::intent::DispatchError) -> String {
    use opencot_agent_core::intent::DispatchError;
    match error {
        DispatchError::NotFound(intent) => {
            format!("INTENT_NOT_FOUND: intent `{intent}` is not registered")
        }
        DispatchError::StaleGeneration { expected, actual } => format!(
            "GENERATION_STALE: invocation reported generation {actual}, registry expects {expected}"
        ),
        DispatchError::TrustDenied(message) => format!("PERMISSION_DENIED: {message}"),
        DispatchError::Cancelled => "ABORTED: invocation cancelled".to_string(),
        DispatchError::Plugin(error) => error.to_string(),
        DispatchError::Render(error) => format!("INTENT_RENDER_FAILED: {error}"),
        DispatchError::Loop(error) => format!("INTENT_RUN_FAILED: {error}"),
        DispatchError::Invalid(message) => format!("INVALID_REQUEST: {message}"),
    }
}

fn open_state_from_env() -> Result<HostState> {
    let memory_db_path = env::var_os("OPENCOT_MEMORY_DB")
        .map(PathBuf::from)
        .or_else(|| env::var_os("ZYLOS_MEMORY_DB").map(PathBuf::from))
        .unwrap_or_else(|| {
            opencot_home_from_env()
                .join("memory")
                .join("memory.sqlite")
        });
    let mut state = HostState::open_split(runtime_db_path_from_env(), memory_db_path)?;
    RecoveryCoordinator::recover(&mut state)?;
    Ok(state)
}

fn opencot_home_from_env() -> PathBuf {
    env::var_os("OPENCOT_HOME")
        .or_else(|| env::var_os("ZYLOS_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The runtime database path, factored out because the expert catalog needs a
/// second connection to the *same* file and must not re-derive the precedence.
pub fn runtime_db_path_from_env() -> PathBuf {
    env::var_os("OPENCOT_RUNTIME_DB")
        .map(PathBuf::from)
        .or_else(|| env::var_os("ZYLOS_RUNTIME_DB").map(PathBuf::from))
        .unwrap_or_else(|| {
            opencot_home_from_env()
                .join("host")
                .join("runtime.sqlite")
        })
}

fn build_default_runtime(
    state: SharedHostState,
    external_executor: Arc<ExternalToolStdioExecutor>,
    delegate_tool: Arc<crate::delegate::DelegateTool>,
    camera_bridge: Arc<crate::adapters::camera::DesktopCameraBridge>,
) -> Result<(HostRuntime, Arc<ToolBroker>, Arc<ProviderRegistry>)> {
    let provider_registry = Arc::new(ProviderRegistry::new());
    let provider_runtime =
        ProviderRuntime::from_environment().with_registry(provider_registry.clone());

    let broker = Arc::new(ToolBroker::new().with_external_executor(external_executor.clone()));
    super::work::register(&broker, external_executor)?;
    // The catalog RPC names every tool with its group, and the grouping lives on
    // these definitions — `plugin_tools` only knows the connector half.
    if let Ok(state) = state.lock() {
        let _ = state.tool_broker.set(broker.clone());
    }
    // No approval gate: an expert runs with the tools its package declares, and
    // every one the executor can offer is read-only. Asking here would train
    // people to click through the one prompt that matters.
    broker
        .register(
            ToolDefinition::native(
                "delegate",
                "Hand a piece of work to an installed expert. Call with no `expert` to list them.",
                serde_json::from_str(crate::delegate::DELEGATE_SCHEMA)
                    .map_err(|error| anyhow!(error.to_string()))?,
                ToolCapability::Read,
            )
            .requires_approval(false),
        )
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor("delegate", delegate_tool);
    let root = env::var_os("OPENCOT_PROJECT_ROOT")
        .map(PathBuf::from)
        .unwrap_or(env::current_dir()?);
    let read = ReadTool::new(&root, 1_048_576).map_err(|error| anyhow!(error.to_string()))?;
    broker
        .register(ToolDefinition::native(
            "read",
            "Read a UTF-8 file. `path` is resolved against the workspace root; \
             relative paths outside it are rejected.",
            json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            }),
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor("read", Arc::new(read));

    // Phase 1 core tools. Each registers definition + executor in a
    // single block. Tools that need IgnorePatternSet load it lazily
    // once and share it across the search-style executors.
    let ignore = Arc::new(IgnorePatternSet::load(&root)?);

    // Register the workspace tools that are compiled into the broker but not
    // installed by the desktop's stdio bootstrap. The host also gates calls
    // at invocation time, including when a model guesses an unlisted tool.
    {
        use opencot_tool_broker::{tools::*, ToolExecutor};
        let register = |name: &str, description: &str, schema: &str,
                        capability: ToolCapability, tool: Arc<dyn ToolExecutor>| -> Result<()> {
            broker.register(ToolDefinition::native(name, description,
                serde_json::from_str(schema)?, capability)
                .requires_approval(capability == ToolCapability::Write))
                .map_err(|e| anyhow!(e.to_string()))?;
            broker.register_executor(name, tool);
            Ok(())
        };
        register("list_dir", "List workspace entries.", LIST_DIR_SCHEMA, ToolCapability::Read,
            Arc::new(ListDirTool::new(&root, ignore.clone())?))?;
        register("file_search", "Find files in the workspace.", FILE_SEARCH_SCHEMA, ToolCapability::Read,
            Arc::new(FileSearchTool::new(&root, ignore.clone())?))?;
        register("grep_search", "Search text in workspace files.", GREP_SEARCH_SCHEMA, ToolCapability::Read,
            Arc::new(GrepSearchTool::new(&root, ignore.clone())?))?;
        if env::var_os("OPENCOT_TELEGRAM_BINDING").is_some() {
            register("create_file", "Propose a new workspace file for owner approval. Use a relative path.",
                CREATE_FILE_SCHEMA, ToolCapability::Write,
                Arc::new(CreateFileTool::new(&root, ignore.clone(), 16_384)?))?;
        }
    }

    broker
        .register(ToolDefinition::native(
            "view_image",
            "Read an image file and return a base64 data URL with mime type.",
            serde_json::from_str(opencot_tool_broker::VIEW_IMAGE_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "view_image",
        Arc::new(ViewImageTool::new(&root).map_err(|error| anyhow!(error.to_string()))?),
    );

    /*
     * 摄像头 / 麦克风。三个都注册成 `Read`：它们不改工作区里的任何既有文件
     * （`mic_record` 只往 `.opencot/media/` 新增一个文件，和截图落盘一个性质）。
     *
     * 不设 `requires_approval(true)`：一次抓拍是可逆的、有指示灯、且 agent 自己的
     * `AGENT.md` 里可以写 `permission: ask`。每次弹一次卡只会训练人闭眼点允许。
     */
    for (name, description, schema) in [
        (
            "camera_devices",
            "List this machine's cameras and microphones (deviceId, kind, label).",
            opencot_tool_broker::CAMERA_DEVICES_SCHEMA,
        ),
        (
            "camera_snapshot",
            "Capture one still frame from a camera and return it as an image data URL. \
             This is a single photo, not a live view; omit deviceId for the system default.",
            opencot_tool_broker::CAMERA_SNAPSHOT_SCHEMA,
        ),
        (
            "mic_record",
            "Record a short microphone clip (200–60000 ms) and save it under the workspace's \
             .opencot/media/. Returns the path, duration and a 0–1 peak level; the audio \
             content itself cannot be heard by the model.",
            opencot_tool_broker::MIC_RECORD_SCHEMA,
        ),
    ] {
        broker
            .register(ToolDefinition::native(
                name,
                description,
                serde_json::from_str(schema).map_err(|error| anyhow!(error.to_string()))?,
                ToolCapability::Read,
            ))
            .map_err(|error| anyhow!(error.to_string()))?;
    }
    let camera: Arc<dyn opencot_tool_broker::CameraBridge> = camera_bridge;
    broker.register_executor(
        "camera_devices",
        Arc::new(opencot_tool_broker::CameraDevicesTool::new(camera.clone())),
    );
    broker.register_executor(
        "camera_snapshot",
        Arc::new(opencot_tool_broker::CameraSnapshotTool::new(camera.clone())),
    );
    broker.register_executor(
        "mic_record",
        Arc::new(
            opencot_tool_broker::MicRecordTool::new(&root, camera)
                .map_err(|error| anyhow!(error.to_string()))?,
        ),
    );

    /*
     * 串口。I/O 在 PowerShell 的 System.IO.Ports 里（不引 native crate），
     * 所以三个工具共用一个 `PowerShellSerial`。
     *
     * `serial_read` 是 Read：只是听。`serial_write` 是 Execute 且**需要审批** ——
     * 往串口写字节可能让外设真的动起来（电机、继电器），这和"读一段"不是同一类动作，
     * 也是这个仓库里 `permission: ask` 要表达的那件事。
     */
    for (name, description, schema, capability, approval) in [
        (
            "serial_ports",
            "List the COM ports this machine actually has. Empty means nothing is plugged in.",
            opencot_tool_broker::SERIAL_PORTS_SCHEMA,
            ToolCapability::Read,
            false,
        ),
        (
            "serial_read",
            "Open a serial port, read raw bytes for durationMs (default 1000, max 10000), then close it. \
             Returns hex and a printable-ASCII rendering; framing is the caller's business.",
            opencot_tool_broker::SERIAL_READ_SCHEMA,
            ToolCapability::Read,
            false,
        ),
        (
            "serial_write",
            "Open a serial port for exactly one write (text + optional newline, or hex), then close it. \
             There is no session: read and write are separate calls.",
            opencot_tool_broker::SERIAL_WRITE_SCHEMA,
            ToolCapability::Execute,
            true,
        ),
    ] {
        let definition = ToolDefinition::native(
            name,
            description,
            serde_json::from_str(schema).map_err(|error| anyhow!(error.to_string()))?,
            capability,
        );
        broker
            .register(if approval {
                definition.requires_approval(true)
            } else {
                definition
            })
            .map_err(|error| anyhow!(error.to_string()))?;
    }
    let serial: Arc<dyn opencot_tool_broker::SerialTransport> =
        Arc::new(opencot_tool_broker::PowerShellSerial::default());
    broker.register_executor(
        "serial_ports",
        Arc::new(opencot_tool_broker::SerialPortsTool::new(serial.clone())),
    );
    broker.register_executor(
        "serial_read",
        Arc::new(opencot_tool_broker::SerialReadTool::new(serial.clone())),
    );
    broker.register_executor(
        "serial_write",
        Arc::new(opencot_tool_broker::SerialWriteTool::new(serial.clone())),
    );

    // Skill bodies live outside the project root, so `read` cannot reach them
    // and an agent on `skills: auto` could see the catalog but not use it. The
    // executor resolves an id through `skill_packages` instead of guessing a
    // root: one id can exist in the workspace, the user root, a plugin and the
    // app bundle at once, and the table is what records which copies exist.
    broker
        .register(ToolDefinition::native(
            "skill_load",
            "Read one installed skill's SKILL.md by id. Use it when a skill is listed but its instructions are not.",
            serde_json::from_str(opencot_tool_broker::SKILL_LOAD_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "skill_load",
        Arc::new(crate::skill_load::SkillLoadTool::new(
            // Cloned here rather than locked per call: the executor opens its own
            // read-only connection, so it must not need `HostState`'s lock while a
            // turn is running. The guard is dropped at the end of this statement
            // and this function is synchronous, so no lock is held across an await.
            state
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?
                .runtime_path
                .clone(),
        )),
    );

    // The other half of the same trade: the prompt carries the skill count and
    // this tool's name instead of thirty id/description lines on every request,
    // and a turn that wants the list pays for it once.
    broker
        .register(ToolDefinition::native(
            "skill_list",
            "List the installed skills (id, name, one-line description, tags). Use it to find \
             the id to pass to skill_load; an unfiltered call returns the whole catalog.",
            serde_json::from_str(crate::skill_list::SKILL_LIST_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "skill_list",
        Arc::new(crate::skill_list::SkillListTool::new(
            state
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?
                .runtime_path
                .clone(),
        )),
    );

    broker
        .register(ToolDefinition::native(
            "intent_load",
            "Read one mounted intent's instructions by id. Use it when an intent is listed but its body is not.",
            json!({
                "type": "object",
                "properties": {
                    "intentId": {
                        "type": "string",
                        "description": "The intent id as listed under Mounted intents."
                    }
                },
                "required": ["intentId"],
            }),
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    // The card is resolved from the run's session pin, not from a per-run
    // registration: the invocation carries the run id, and the pin is durable on
    // the session, so a process-wide executor still answers for the right card.
    // Registering one executor per run would be state to install, leak and clean
    // up in exchange for the same answer.
    broker.register_executor(
        "intent_load",
        Arc::new(crate::intent_load::IntentLoadTool::new(
            state
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?
                .runtime_path
                .clone(),
        )),
    );

    // The model this conversation runs on, when the agent was given a choice.
    //
    // `ToolCapability::Execute` rather than `Read`: the call changes which model
    // the next turn runs on, which is state outside this invocation — the same
    // line the browser's click/fill tools sit on. The schema takes a free
    // string because the valid set is per agent and per session; the prompt
    // lists it (`prompt_context::render_models`) and the executor checks it, so
    // an id outside the list is refused with the set named rather than silently
    // accepted.
    broker
        .register(ToolDefinition::native(
            crate::model_switch::TOOL_NAME,
            "Move this conversation onto another model the agent is allowed to use. \
             Takes effect from the next message: the answer you are writing now still \
             comes from the current model.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "model": {
                        "type": "string",
                        "description": "A model id exactly as listed under Model choice."
                    }
                },
                "required": ["model"],
            }),
            ToolCapability::Execute,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        crate::model_switch::TOOL_NAME,
        Arc::new(crate::model_switch::SwitchModelTool::new(
            state
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?
                .runtime_path
                .clone(),
        )),
    );
    broker
        .register(ToolDefinition::native(
            "search_workspace_symbols",
            "Heuristic symbol search (function/class/trait/struct/enum/method) over the workspace.",
            serde_json::from_str(opencot_tool_broker::SEARCH_WORKSPACE_SYMBOLS_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "search_workspace_symbols",
        Arc::new(
            SearchWorkspaceSymbolsTool::new(&root, ignore.clone())
                .map_err(|error| anyhow!(error.to_string()))?,
        ),
    );

    // The description names the shell on purpose: without it a model reaches for
    // `ls`, `pwd`, `grep -E` and `2>/dev/null`, gets "not recognized as an
    // internal or external command" back, and spends the whole tool-round budget
    // guessing which dialect it is talking to.
    let shell = if cfg!(windows) { "cmd.exe" } else { "sh" };
    let shell_hint = if cfg!(windows) {
        "Builtins are dir/type/findstr/where; chain commands with `&&`; environment variables are \
         %VAR%; output is UTF-8; findstr cannot match non-ASCII text, so use \
         `powershell -NoProfile -Command \"Select-String ...\"` for that"
            .to_string()
    } else {
        "Chain commands with `&&`; environment variables are $VAR".to_string()
    };
    broker
        .register(
            ToolDefinition::native(
                "run_in_terminal",
                format!(
                    "Run one {shell} command with the workspace root as the working \
                     directory ({shell_hint}). Returns exit code, stdout and stderr; \
                     long output is truncated. For finding code use grep_search or \
                     search_workspace_symbols, not a recursive directory walk: \
                     Get-ChildItem -Recurse / find / grep -r walk node_modules and build \
                     outputs (a Rust target/ is hundreds of thousands of files), and a \
                     filter applied afterwards does not make the walk cheaper — measured \
                     once at over four minutes with the whole turn parked on it."
                ),
                serde_json::from_str(opencot_tool_broker::RUN_IN_TERMINAL_SCHEMA)
                    .map_err(|error| anyhow!(error.to_string()))?,
                ToolCapability::Execute,
            )
            .requires_approval(true),
        )
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "run_in_terminal",
        Arc::new(
            RunInTerminalTool::with_default_policy(&root)
                .map_err(|error| anyhow!(error.to_string()))?,
        ),
    );

    broker
        .register(ToolDefinition::native(
            "get_terminal_output",
            "Tail a log file inside the workspace root (last N bytes / lines).",
            serde_json::from_str(opencot_tool_broker::GET_TERMINAL_OUTPUT_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "get_terminal_output",
        Arc::new(GetTerminalOutputTool::new(&root).map_err(|error| anyhow!(error.to_string()))?),
    );

    broker
        .register(
            ToolDefinition::native(
                "run_tests",
                "Detect the project's test runner (jest/pytest/cargo/go) and dispatch.",
                serde_json::from_str(opencot_tool_broker::RUN_TESTS_SCHEMA)
                    .map_err(|error| anyhow!(error.to_string()))?,
                ToolCapability::Execute,
            )
            .requires_approval(true),
        )
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "run_tests",
        Arc::new(RunTestsTool::new(&root).map_err(|error| anyhow!(error.to_string()))?),
    );

    broker
        .register(ToolDefinition::native(
            "get_notebook_summary",
            "Return a per-cell index of an .ipynb file.",
            serde_json::from_str(opencot_tool_broker::GET_NOTEBOOK_SUMMARY_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "get_notebook_summary",
        Arc::new(GetNotebookSummaryTool::new(&root).map_err(|error| anyhow!(error.to_string()))?),
    );

    broker
        .register(ToolDefinition::native(
            "read_notebook_cell_output",
            "Return the source + outputs of a single cell in an .ipynb file.",
            serde_json::from_str(opencot_tool_broker::READ_NOTEBOOK_CELL_OUTPUT_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "read_notebook_cell_output",
        Arc::new(
            ReadNotebookCellOutputTool::new(&root).map_err(|error| anyhow!(error.to_string()))?,
        ),
    );

    /*
     * 取网页文本。
     *
     * 它一直缺着：`FetchWebpageTool` 与 `FETCH_WEBPAGE_SCHEMA` 都写好了（含
     * SSRF 拦截、HTML 转文本、字节上限），但没有任何地方实例化它，于是模型看到的
     * 工具表里没有"取一个 URL"这一项 —— 用户贴一个 `.md` 链接，它只能开浏览器，
     * 被截断，再读一次。实测就是这样：链接进来先 `browser_navigate`，然后
     * `browser_read` 两次。
     *
     * 档位与 `browser_navigate` 一致（`Read`、不弹卡）：两者都是"对某个 URL 发一次
     * GET"，能力相同就必须同档，否则同一个动作换个入口就多一次审批。
     */
    broker
        .register(ToolDefinition::native(
            "fetch_webpage",
            "Fetch a URL and return its text: HTML is stripped, scripts and styles dropped, the body \
             capped at maxBytes. This is the cheap path for documentation, markdown, plain API \
             responses and anything whose text is what you need. It does not run JavaScript. Use the \
             browser_* tools instead only when the content appears after scripts run, when you must \
             be signed in, or when you need to click, fill or press something.",
            serde_json::from_str(opencot_tool_broker::FETCH_WEBPAGE_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        "fetch_webpage",
        Arc::new(
            opencot_tool_broker::FetchWebpageTool::new().map_err(|error| anyhow!(error.to_string()))?,
        ),
    );

    // Browser tools. They share one session, so the browser is started on
    // the first call and kept alive for the next one; the session itself is
    // what owns the DevTools socket and the last snapshot.
    let browser_session = Arc::new(opencot_tool_broker::BrowserSession::new());
    for spec in opencot_tool_broker::browser_tool_specs() {
        broker
            .register(
                ToolDefinition::native(spec.name, spec.description, spec.schema, spec.capability)
                    .requires_approval(spec.requires_approval),
            )
            .map_err(|error| anyhow!(error.to_string()))?;
        broker.register_executor(
            spec.name,
            Arc::new(opencot_tool_broker::BrowserToolExecutor::new(
                browser_session.clone(),
                spec.op,
            )),
        );
    }

    // Desktop tools. One bridge process for the whole broker: it owns the UIA
    // side, and a desktop is one machine that serialises calls anyway.
    //
    // Windows-only for now: the bridge speaks UI Automation, and advertising the
    // tools on a platform where every call would answer `bridge_unavailable`
    // teaches the model to try something that cannot work.
    #[cfg(windows)]
    {
        let computer_client = Arc::new(opencot_tool_broker::BridgeClient::new());
        // One sight registry for the whole family: "this window was captured" is a
        // fact about the desktop, and `computer_screenshot` is a different executor
        // from `computer_click`.
        let computer_sight = Arc::new(opencot_tool_broker::SightRegistry::new());
        for spec in opencot_tool_broker::computer_tool_specs() {
            broker
                .register(
                    ToolDefinition::native(spec.name, spec.description, spec.schema, spec.capability)
                        .requires_approval(spec.requires_approval),
                )
                .map_err(|error| anyhow!(error.to_string()))?;
            broker.register_executor(
                spec.name,
                Arc::new(opencot_tool_broker::ComputerToolExecutor::new(
                    computer_client.clone(),
                    spec.op,
                    computer_sight.clone(),
                )),
            );
        }
    }

    // Built-in knowledge base retrieval for agents (fast BM25 or SAG2 deep).
    broker
        .register(ToolDefinition::native(
            crate::knowledge::tool::TOOL_NAME,
            "Search the user's built-in knowledge base (indexed local folders, files, web pages and pasted text). \
             Returns matching passages with title, uri, heading and line numbers. \
             Use mode=fast for quick keyword lookup; mode=deep runs SAG2 evidence-chain retrieval \
             (uses the configured decision model and automatically falls back to fast if unavailable).",
            serde_json::from_str(crate::knowledge::tool::KNOWLEDGE_SEARCH_SCHEMA)
                .map_err(|error| anyhow!(error.to_string()))?,
            ToolCapability::Read,
        ))
        .map_err(|error| anyhow!(error.to_string()))?;
    broker.register_executor(
        crate::knowledge::tool::TOOL_NAME,
        Arc::new(crate::knowledge::tool::KnowledgeSearchTool::new(
            state
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?
                .runtime_path
                .clone(),
        )),
    );

    let editor_executor = Arc::new(EditorToolExecutor::new(state.clone()));
    let editor_tools = [
        (
            "editor.list",
            "List editors in a workspace",
            ToolCapability::Read,
            false,
        ),
        (
            "editor.read",
            "Read an open editor",
            ToolCapability::Read,
            false,
        ),
        (
            "editor.open",
            "Open a workspace resource in an editor",
            ToolCapability::Read,
            false,
        ),
        (
            "editor.write",
            "Write editor content",
            ToolCapability::Write,
            true,
        ),
        (
            "editor.save",
            "Save editor content to disk",
            ToolCapability::Write,
            true,
        ),
        (
            "editor.revert",
            "Reload editor content from disk",
            ToolCapability::Write,
            true,
        ),
        (
            "editor.close",
            "Close an editor",
            ToolCapability::Write,
            true,
        ),
    ];
    for (name, description, capability, requires_approval) in editor_tools {
        broker
            .register(
                ToolDefinition::native(name, description, editor_tool_schema(name), capability)
                    .requires_approval(requires_approval),
            )
            .map_err(|error| anyhow!(error.to_string()))?;
        broker.register_executor(name, editor_executor.clone());
    }
    let tools: Arc<dyn ToolPort> = Arc::new(BrokerToolPort::new_with_state(
        broker.clone(),
        state.clone(),
    ));

    let runtime = HostRuntime::new(
        state,
        provider_runtime.default_adapter(),
        tools,
        AgentConfig::default(),
    )?
    .with_provider_factory(Arc::new(provider_runtime));
    Ok((runtime, broker, provider_registry))
}

fn editor_tool_schema(name: &str) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    properties.insert("workspaceId".into(), json!({ "type": "string" }));
    required.push("workspaceId");
    match name {
        "editor.list" => {}
        "editor.open" => {
            properties.insert("resourceId".into(), json!({ "type": "string" }));
            required.push("resourceId");
        }
        "editor.read" | "editor.revert" | "editor.close" => {
            properties.insert("editorId".into(), json!({ "type": "string" }));
            required.push("editorId");
        }
        "editor.write" | "editor.save" => {
            properties.insert("editorId".into(), json!({ "type": "string" }));
            properties.insert(
                "expectedVersion".into(),
                json!({ "type": "integer", "minimum": 1 }),
            );
            properties.insert("content".into(), json!({ "type": "string" }));
            required.extend(["editorId", "expectedVersion", "content"]);
        }
        _ => {}
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::{
        events::{EventEnvelope, EventType},
        ids::{EventId, LaneId, OperationId, RunId, SessionId},
    };
    use serde_json::json;
    use tokio::time::{sleep, Duration};

    #[test]
    fn a_capture_transcript_keeps_the_two_voices_and_drops_the_rest() {
        let transcript = capture_transcript(&[
            json!({"role": "user", "content": "回滚前先在频道里说一声"}),
            json!({"role": "tool", "content": "exit code 0"}),
            json!({"role": "assistant", "content": "  好  "}),
        ])
        .expect("two voices is a transcript");
        assert!(transcript.contains("user: 回滚前先在频道里说一声"));
        assert!(transcript.contains("assistant: 好"));
        // A provider handed shell output will remember commands as knowledge;
        // the same filter the local engine applies has to apply here too.
        assert!(!transcript.contains("exit code 0"));
    }

    #[test]
    fn a_capture_with_nothing_sayable_is_skipped_rather_than_sent_empty() {
        assert!(capture_transcript(&[]).is_none());
        assert!(capture_transcript(&[json!({"role": "tool", "content": "ok"})]).is_none());
        assert!(capture_transcript(&[json!({"role": "user", "content": "   "})]).is_none());
    }


    #[test]
    fn live_subscription_filter_requires_matching_scope_and_new_cursor() {
        let input = EventSubscribe {
            session_id: SessionId::new("session-1"),
            run_id: Some(RunId::new("run-1")),
            after_seq: 3,
        };
        let event = EventEnvelope {
            event_id: EventId::new("event-1"),
            session_id: SessionId::new("session-1"),
            run_id: RunId::new("run-1"),
            lane_id: LaneId::new("lane-1"),
            operation_id: Some(OperationId::new("operation-1")),
            cursor: Some(4),
            aggregate_id: None,
            generation: None,
            session_seq: 4,
            occurred_at_ms: 1,
            event_type: EventType::RunStarted,
            payload: json!({}),
        };

        assert!(event_matches_subscription(&event, &input, 3));
        assert!(!event_matches_subscription(&event, &input, 4));
        assert!(!event_matches_subscription(
            &EventEnvelope {
                run_id: RunId::new("run-2"),
                ..event.clone()
            },
            &input,
            3
        ));
    }

    #[test]
    fn preserves_legacy_json_rpc_responses_without_double_wrapping() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "protocolVersion": 1,
            "result": {"host": "host-core"},
        });

        assert_eq!(success_response(json!(7), response.clone()), response);
    }

    #[tokio::test]
    async fn replacing_a_subscription_cancels_the_previous_connection_lease() {
        let registry = SubscriptionRegistry::default();
        let first = registry
            .replace(
                "subscription-1",
                SubscriptionMode::Event {
                    session_id: SessionId::new("session-1"),
                },
            )
            .await;
        let second = registry
            .replace(
                "subscription-2",
                SubscriptionMode::Event {
                    session_id: SessionId::new("session-2"),
                },
            )
            .await;

        assert!(!first.is_cancelled());
        assert!(!second.is_cancelled());

        registry.cancel("subscription-1").await;
        assert!(first.is_cancelled());
        registry.cancel("subscription-2").await;
        assert!(second.is_cancelled());
        sleep(Duration::from_millis(1)).await;
    }
}
