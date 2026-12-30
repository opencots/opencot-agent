// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use std::sync::Arc;

use opencot_agent_core::intent::{IntentRegistry, SkillBridgeSpec};
use opencot_protocol::{
    commands::*,
    endpoints::{EndpointHealth, EndpointHealthStatus},
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    permissions::{
        PermissionDecideRequest, PermissionDecideResult, PermissionDecision,
        PermissionDecisionStatus,
    },
    progress::{ProgressReplayRequest, ProgressSubscribeRequest},
    EndpointId, IntentId, PluginGeneration,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    event_log::progress::ProgressStore,
    intent_package::IntentDraft,
    l1::registry::RegistryService,
    runtime::intent_admin::{self, IntentRootsView, Scope},
    runtime::intent_edit,
};

use super::{
    subscriptions::{read_progress, LiveProgressSubscription},
    HostRuntime,
};

pub enum L1Outcome {
    Value(Value),
    ProgressSubscription(LiveProgressSubscription),
}

/// The async production surface. Unknown methods stay with the legacy router.
pub struct L1Router {
    registry: Arc<RegistryService>,
    progress: Arc<ProgressStore>,
    runtime: Arc<HostRuntime>,
    intent_registry: Arc<IntentRegistry>,
    /// Replaced wholesale whenever the main process re-reads the skill
    /// directories; the router is built once at startup and a slice owned by
    /// this struct would freeze the list at whatever existed then.
    skill_specs: Arc<std::sync::RwLock<Vec<SkillBridgeSpec>>>,
    roots_view: IntentRootsView,
}

impl L1Router {
    pub fn new(
        registry: Arc<RegistryService>,
        progress: ProgressStore,
        runtime: Arc<HostRuntime>,
        intent_registry: Arc<IntentRegistry>,
        skill_specs: Arc<std::sync::RwLock<Vec<SkillBridgeSpec>>>,
        roots_view: IntentRootsView,
    ) -> Self {
        Self {
            registry,
            progress: Arc::new(progress),
            runtime,
            intent_registry,
            skill_specs,
            roots_view,
        }
    }

    pub async fn route(&self, method: &str, params: Value) -> Option<ProtocolResult<L1Outcome>> {
        Some(match method {
            REGISTRY_SNAPSHOT_METHOD | INTENT_LIST_METHOD | ENDPOINT_LIST_METHOD => {
                self.registry_value(method, params)
            }
            ENDPOINT_HEALTH_METHOD => self.endpoint_health(params),
            PERMISSION_DECIDE_METHOD => self.permission_decide(params).await,
            PROGRESS_REPLAY_METHOD => self.replay(params),
            PROGRESS_SUBSCRIBE_METHOD => self.subscribe(params),
            INTENT_SHOW_METHOD => self.intent_show(params),
            INTENT_SET_SKILLS_METHOD => self.intent_set_skills(params),
            INTENT_PROMPT_METHOD => self.intent_prompt(params),
            INTENT_RESOLVE_SLASH_METHOD => self.intent_resolve_slash(params),
            INTENT_INSTALL_METHOD => self.intent_install(params).await,
            INTENT_UNINSTALL_METHOD => self.intent_uninstall(params),
            INTENT_DRAFT_GET_METHOD => self.intent_draft_get(params),
            INTENT_PACKAGE_LIST_METHOD => self.intent_package_list(params),
            INTENT_SET_LIST_METHOD => self.intent_set_list(params),
            INTENT_SET_GET_METHOD => self.intent_set_get(params),
            INTENT_SET_CREATE_METHOD => self.intent_set_create(params),
            INTENT_SET_MEMBER_SAVE_METHOD => self.intent_set_member_save(params),
            INTENT_SET_MEMBER_REMOVE_METHOD => self.intent_set_member_remove(params),
            INTENT_SET_VERSION_LIST_METHOD => self.intent_set_version_list(params),
            INTENT_SET_VERSION_BUILD_METHOD => self.intent_set_version_build(params),
            INTENT_SET_VERSION_READ_METHOD => self.intent_set_version_read(params),
            INTENT_SET_VERSION_PROMOTE_METHOD => self.intent_set_version_promote(params),
            INTENT_ENABLEMENT_SET_METHOD => self.intent_enablement_set(params),
            INTENT_ENABLEMENT_LIST_METHOD => self.intent_enablement_list(params),
            INTENT_DRAFT_SAVE_METHOD => self.intent_draft_save(params).await,
            INTENT_VERSION_LIST_METHOD => self.intent_version_list(params),
            INTENT_VERSION_BUILD_METHOD => self.intent_version_build(params),
            INTENT_VERSION_READ_METHOD => self.intent_version_read(params),
            INTENT_VERSION_PROMOTE_METHOD => self.intent_version_promote(params).await,
            TRANSPORT_PING_METHOD => object_params(&params).and_then(|()| {
                value(json!({
                    "protocolVersion": opencot_protocol::PROTOCOL_VERSION,
                    "sessionActions": true,
                    "sessionRecovery": 1,
                    "desktopAccount": u8::from(cfg!(windows)),
                    "timestampMs": crate::now_ms(),
                    "personalAssistant": true,
                    "agentAuthority": u8::from(super::authority::managed()),
                }))
            }),
            _ => return None,
        })
    }

    fn registry_value(&self, method: &str, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let snapshot = self.registry.snapshot()?;
        match method {
            INTENT_LIST_METHOD => value(snapshot.intents),
            ENDPOINT_LIST_METHOD => value(snapshot.endpoints),
            _ => value(snapshot),
        }
    }

    fn endpoint_health(&self, params: Value) -> ProtocolResult<L1Outcome> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            endpoint_id: EndpointId,
        }
        let input: Request = decode(params)?;
        if input.endpoint_id.as_str().trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "endpointId must not be blank",
            ));
        }
        if !self
            .registry
            .snapshot()?
            .endpoints
            .iter()
            .any(|endpoint| endpoint.endpoint_id == input.endpoint_id)
        {
            return Err(ProtocolError::new(
                ProtocolErrorCode::NotFound,
                "endpoint not found",
                false,
            ));
        }
        value(EndpointHealth {
            endpoint_id: input.endpoint_id,
            status: EndpointHealthStatus::Unknown,
            latency_ms: None,
            error_rate: -1.0,
            message: None,
            observed_at_ms: crate::now_ms(),
        })
    }

    async fn permission_decide(&self, params: Value) -> ProtocolResult<L1Outcome> {
        let input: PermissionDecideRequest = decode(params)?;
        input.validate()?;
        let (status, approved) = match input.decision {
            PermissionDecision::Grant { ttl_ms: Some(_) } => {
                return Err(ProtocolError::new(
                    ProtocolErrorCode::CapabilityNotSupported,
                    "permission grant TTL is not supported",
                    false,
                ))
            }
            PermissionDecision::Grant { ttl_ms: None } => {
                (PermissionDecisionStatus::Granted, Some(true))
            }
            PermissionDecision::Deny { .. } => (PermissionDecisionStatus::Denied, Some(false)),
            PermissionDecision::Defer => (PermissionDecisionStatus::Deferred, None),
        };
        let operation = self
            .runtime
            .pending_approval(&input.operation_id, approved.is_some())?;
        if let Some(approved) = approved {
            self.runtime
                .answer_approval(&operation, approved)
                .await
                .map_err(|_| ProtocolError::internal("permission decision failed"))?;
        }
        value(PermissionDecideResult {
            operation_id: input.operation_id,
            status,
        })
    }

    fn replay(&self, params: Value) -> ProtocolResult<L1Outcome> {
        let input: ProgressReplayRequest = decode(params)?;
        value(read_progress(&self.runtime.state(), &self.progress, input)?)
    }

    fn subscribe(&self, params: Value) -> ProtocolResult<L1Outcome> {
        let input: ProgressSubscribeRequest = decode(params)?;
        input.validate()?;
        // Subscribe before replay, so concurrently committed events cannot fall
        // between the durable snapshot and the live receiver.
        let receiver = self.runtime.subscribe();
        LiveProgressSubscription::new(self.runtime.state(), self.progress.clone(), input, receiver)
            .map(L1Outcome::ProgressSubscription)
    }

    /// Replace the skill list used by slash resolution.
    ///
    /// The main process owns skill discovery (two on-disk formats, three roots,
    /// workspace overlays). Re-implementing that here would be a second parser
    /// to keep in step, so the parsed result is pushed instead.
    fn intent_set_skills(&self, params: Value) -> ProtocolResult<L1Outcome> {
        let specs: Vec<SkillBridgeSpec> = params
            .get("skills")
            .cloned()
            .map(|value| serde_json::from_value::<Vec<SkillBridgeSpec>>(value))
            .transpose()
            .map_err(|error| {
                ProtocolError::new(
                    ProtocolErrorCode::InvalidRequest,
                    format!("intent.setSkills payload is not a skill list: {error}"),
                    false,
                )
            })?
            .unwrap_or_default();
        let count = specs.len();
        let mut guard = self.skill_specs.write().map_err(|_| {
            ProtocolError::new(
                ProtocolErrorCode::Internal,
                "skill spec registry poisoned".to_string(),
                false,
            )
        })?;
        *guard = specs;
        Ok(L1Outcome::Value(json!({ "count": count })))
    }

    fn intent_show(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let input: IntentShowRequest = decode(params)?;
        input.validate()?;
        let intent_id = input.intent_id.as_str();
        if intent_id.trim().is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "intentId must not be blank",
                false,
            ));
        }
        let record = self
            .intent_registry
            .contribution(intent_id)
            .ok_or_else(|| {
                ProtocolError::new(
                    ProtocolErrorCode::IntentNotFound,
                    format!("intent `{intent_id}` is not registered"),
                    false,
                )
            })?;
        let mut response = IntentShowResponse {
            descriptor: record.descriptor.clone(),
            contribution: None,
        };
        if matches!(
            record.descriptor.source,
            opencot_protocol::intents::IntentSource::Plugin
        ) {
            response.contribution = Some(opencot_protocol::IntentContribution {
                plugin_id: record.descriptor.owner_plugin.clone(),
                generation: PluginGeneration::new(record.generation),
            });
        }
        response.validate()?;
        value(response)
    }

    /// 只读地返回某个意图的系统提示词正文。
    ///
    /// 意图的提示词以前只存在于 Rust 常量 / 目录包里,界面上完全看不见 —— 于是
    /// "这个 run 到底带着什么指令"没法回答。这里把它暴露出来,但仍然**只读**:
    /// 覆盖要走文件系统意图包(优先级低于内建,见 descriptor_source_priority)。
    fn intent_prompt(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let input: IntentShowRequest = decode(params)?;
        input.validate()?;
        let intent_id = input.intent_id.as_str();
        if intent_id.trim().is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "intentId must not be blank",
                false,
            ));
        }
        let expert = self.intent_registry.resolve(intent_id).ok_or_else(|| {
            ProtocolError::new(
                ProtocolErrorCode::IntentNotFound,
                format!("intent {intent_id} is not registered"),
                false,
            )
        })?;
        value(json!({
            "intentId": intent_id,
            "prompt": expert.system_prompt(),
        }))
    }
    fn intent_resolve_slash(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let input: IntentResolveSlashRequest = decode(params)?;
        input.validate()?;
        let token = input.token.as_str();
        if token.trim().is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "intent.resolveSlash token must not be blank",
                false,
            ));
        }
        let skills = self
        .skill_specs
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let resolution = intent_admin::resolve(&self.intent_registry, token, &skills)?;
        value(IntentResolveSlashResponse { resolution })
    }

    async fn intent_install(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let input: IntentInstallRequest = decode(params)?;
        input.validate()?;
        let scope = Scope::from_wire(input.scope.as_deref())?;
        let source_path = std::path::PathBuf::from(&input.path);
        if !source_path.is_dir() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                format!(
                    "intent install source must be a directory: `{}`",
                    source_path.display()
                ),
                false,
            ));
        }
        let outcome = intent_admin::install(
            self.intent_registry.clone(),
            self.registry.clone(),
            &self.roots_view,
            &source_path,
            scope,
        )
        .await?;
        let response = IntentInstallResponse {
            descriptor: outcome.descriptor,
            generation: outcome.generation,
        };
        response.validate()?;
        value(response)
    }

    fn intent_uninstall(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        let input: IntentUninstallRequest = decode(params)?;
        input.validate()?;
        let intent_id = input.intent_id.as_str();
        if intent_id.trim().is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "intentId must not be blank",
                false,
            ));
        }
        let outcome = intent_admin::uninstall(
            self.intent_registry.clone(),
            self.registry.clone(),
            &self.roots_view,
            intent_id,
        )?;
        let response = IntentUninstallResponse {
            removed: outcome.removed,
        };
        response.validate()?;
        value(response)
    }

    /// Test-only handle to the registry so fixtures can build a router
    /// without first going through the full `stdio::run_async_stdio`
    /// bootstrap path.
    #[doc(hidden)]
    pub fn intent_registry_for_test(&self) -> Arc<IntentRegistry> {
        self.intent_registry.clone()
    }

    // -----------------------------------------------------------------------
    // Editable packages and their versions
    // -----------------------------------------------------------------------

    /// The three files as text. Reads the *files*, not the loaded registry: an
    /// intent can be edited after it has been mounted, and the editor has to see
    /// what is on disk rather than the copy the registry froze at load time.
    fn intent_draft_get(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::existing_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        value(intent_edit::read_draft(
            &roots,
            scope,
            &input.intent_id,
        )?)
    }

    /// Save the draft and make it live.
    async fn intent_draft_save(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            meta: String,
            prompt: String,
            #[serde(default)]
            tools: Option<String>,
            /// The hash the editor loaded. Optional, because a caller that
            /// creates a package from scratch has nothing to compare against.
            #[serde(default)]
            expected_content_hash: Option<String>,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::save_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        if let Some(expected) = input.expected_content_hash.as_deref() {
            // Two editors on one package: the second save would silently undo
            // the first. Refusing is the only answer that does not lose work —
            // and it is what makes versions trustworthy, since a build freezes
            // whatever is on disk.
            let current = intent_edit::read_draft(&roots, scope, &input.intent_id)?;
            if current.content_hash != expected {
                return Err(ProtocolError::new(
                    ProtocolErrorCode::EditConflict,
                    format!(
                        "intent `{}` changed since it was loaded (on disk {})",
                        input.intent_id, current.content_hash
                    ),
                    false,
                ));
            }
        }
        let draft = IntentDraft::new(input.meta, input.prompt, input.tools);
        value(
            intent_edit::save_draft(
                self.intent_registry.clone(),
                self.registry.clone(),
                &roots,
                scope,
                &input.intent_id,
                &draft,
            )
            .await?,
        )
    }

    /// Packages that exist on disk in the caller's workspace.
    ///
    /// The registry answers "what can run", once, from the process root. This
    /// answers "what is in this folder" — the question the editor opens with,
    /// and one the registry cannot answer because it never scanned here.
    fn intent_package_list(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = match input.scope.as_deref() {
            Some(_) => Some(Scope::from_wire(input.scope.as_deref())?),
            None => None,
        };
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        value(intent_edit::list_packages(&roots, scope)?)
    }

    fn intent_version_list(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::existing_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        value(intent_edit::list_versions(
            &roots,
            scope,
            &input.intent_id,
        )?)
    }

    fn intent_version_build(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            #[serde(default)]
            note: String,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::existing_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        value(intent_edit::build_version(
            &roots,
            scope,
            &input.intent_id,
            &input.note,
        )?)
    }

    fn intent_version_read(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            version: u32,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::existing_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        value(intent_edit::read_version(
            &roots,
            scope,
            &input.intent_id,
            input.version,
        )?)
    }

    async fn intent_version_promote(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            intent_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            version: u32,
        }
        let input: Request = decode(params)?;
        // The host starts with one project root; the panel can be looking at a
        // different workspace. Scoping per request is what makes "the intent I
        // just edited" the one in the folder on screen.
        let roots = self.roots_view.scoped(input.workspace_root.as_deref());
        let scope = intent_edit::existing_scope(
            &roots,
            &input.intent_id,
            intent_edit::requested_scope(input.scope.as_deref())?,
        )?;
        value(
            intent_edit::promote_version(
                self.intent_registry.clone(),
                self.registry.clone(),
                &roots,
                scope,
                &input.intent_id,
                input.version,
            )
            .await?,
        )
    }
}

impl L1Router {
    /// The scope root suites are created under (`<ws>/.opencot`).
    ///
    /// `intent_set` joins `intent-sets` itself, so this is the *parent* of the
    /// intents directory. Passing the sets directory here writes
    /// `intent-sets/intent-sets/<id>` — and the suite the caller then lists is a
    /// different, empty one, while the members land somewhere nobody reads.
    fn sets_root(&self, scope: Scope, workspace_root: Option<&str>) -> std::path::PathBuf {
        let intents = self
            .roots_view
            .scoped(workspace_root)
            .dir_for(scope)
            .to_path_buf();
        intents
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or(intents)
    }

    /// The scope a suite already lives in, else the one the caller asked for.
    fn set_scope(
        &self,
        set_id: &str,
        requested: Option<Scope>,
        workspace_root: Option<&str>,
    ) -> ProtocolResult<Scope> {
        if let Some(scope) = requested {
            return Ok(scope);
        }
        for scope in [Scope::Workspace, Scope::User] {
            if crate::intent_set::set_dir(&self.sets_root(scope, workspace_root), set_id).is_dir() {
                return Ok(scope);
            }
        }
        // Nothing on disk yet: a new suite belongs to the project that made it.
        Ok(Scope::Workspace)
    }

    fn intent_set_list(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let mut sets: Vec<opencot_protocol::intents::IntentSetSummary> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for scope in [Scope::Workspace, Scope::User] {
            let root = self.sets_root(scope, input.workspace_root.as_deref());
            let found = crate::intent_set::list_sets(&root)
                .map_err(|error| ProtocolError::new(
                    ProtocolErrorCode::Internal,
                    format!("could not list suites: {error}"),
                    false,
                ))?;
            for entry in found {
                if !seen.insert(entry.id.clone()) {
                    continue;
                }
                sets.push(opencot_protocol::intents::IntentSetSummary {
                    set_id: entry.id,
                    name: entry.name,
                    description: entry.description,
                    member_count: entry.members,
                    versions: entry.versions,
                });
            }
        }
        value(sets)
    }

    fn intent_set_get(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            /// The workspace and conversation the enablement is resolved for.
            /// Absent is not an error: it means only global decisions apply.
            #[serde(default)]
            workspace_id: Option<String>,
            #[serde(default)]
            session_id: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(
            &input.set_id,
            match input.scope.as_deref() {
                Some(_) => Some(Scope::from_wire(input.scope.as_deref())?),
                None => None,
            },
            input.workspace_root.as_deref(),
        )?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        // Reported, not strict: one unreadable member must not hide the rest of
        // the card. A build still goes through `read_set`, which refuses.
        let (meta, reports) =
            crate::intent_set::read_set_report(&root, &input.set_id).map_err(set_error)?;
        let effective = self
            .runtime
            .with_runtime_db(|conn| {
                crate::intent_enablement::resolve(
                    conn,
                    &input.set_id,
                    input.workspace_id.as_deref(),
                    input.session_id.as_deref(),
                )
            })
            .map_err(|error| ProtocolError::internal(format!("read intent enablement: {error}")))?;
        value(set_text_report(
            &input.set_id,
            meta,
            reports,
            &effective,
            crate::intent_set::set_dir(&root, &input.set_id),
        ))
    }

    fn intent_enablement_set(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            /// A member id, or absent/empty for the card itself.
            #[serde(default)]
            intent_id: Option<String>,
            enabled: bool,
            /// `global` | `workspace` | `session`.
            scope: String,
            #[serde(default)]
            workspace_id: Option<String>,
            #[serde(default)]
            session_id: Option<String>,
        }
        let input: Request = decode(params)?;
        crate::intent_set::validate_set_id(&input.set_id).map_err(set_error)?;
        let scope = crate::intent_enablement::ScopeKind::parse(&input.scope).ok_or_else(|| {
            ProtocolError::invalid_request(
                "scope must be `global`, `workspace` or `session`".to_string(),
            )
        })?;
        let key = match scope {
            crate::intent_enablement::ScopeKind::Global => String::new(),
            crate::intent_enablement::ScopeKind::Workspace => input
                .workspace_id
                .clone()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::invalid_request(
                        "workspace scope needs a workspaceId".to_string(),
                    )
                })?,
            crate::intent_enablement::ScopeKind::Session => input
                .session_id
                .clone()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::invalid_request("session scope needs a sessionId".to_string())
                })?,
        };
        let intent_id = input
            .intent_id
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let now = crate::now_ms();
        self.runtime
            .with_runtime_db(|conn| {
                crate::intent_enablement::set(
                    conn,
                    scope,
                    &key,
                    &input.set_id,
                    &intent_id,
                    input.enabled,
                    now,
                )
            })
            .map_err(|error| ProtocolError::internal(format!("write intent enablement: {error}")))?;
        value(json!({
            "setId": input.set_id,
            "intentId": intent_id,
            "scope": scope.as_str(),
            "enabled": input.enabled,
        }))
    }

    fn intent_enablement_list(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            #[serde(default)]
            workspace_id: Option<String>,
            #[serde(default)]
            session_id: Option<String>,
        }
        let input: Request = decode(params)?;
        let effective = self
            .runtime
            .with_runtime_db(|conn| {
                crate::intent_enablement::resolve(
                    conn,
                    &input.set_id,
                    input.workspace_id.as_deref(),
                    input.session_id.as_deref(),
                )
            })
            .map_err(|error| ProtocolError::internal(format!("read intent enablement: {error}")))?;
        let mut members: Vec<Value> = effective
            .members
            .iter()
            .map(|(intent_id, enabled)| json!({ "intentId": intent_id, "enabled": enabled }))
            .collect();
        members.sort_by(|left, right| {
            left["intentId"]
                .as_str()
                .unwrap_or_default()
                .cmp(right["intentId"].as_str().unwrap_or_default())
        });
        value(json!({
            "setId": input.set_id,
            "card": effective.card,
            "members": members,
            "decidedBy": effective.decided_by.map(|scope| scope.as_str()),
        }))
    }

    fn intent_set_create(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
            /// `builtin` (default) forks every built-in intent into the new
            /// card; `empty` starts with no members.
            #[serde(default)]
            seed: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = match input.scope.as_deref() {
            Some(_) => Scope::from_wire(input.scope.as_deref())?,
            None => Scope::Workspace,
        };
        // The scope root is the *parent* of the intents directory.
        let intents_root = self.roots_view.scoped(input.workspace_root.as_deref()).dir_for(scope).to_path_buf();
        let scope_root = intents_root
            .parent()
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| ProtocolError::internal("intent root has no parent"))?;
        crate::intent_set::create_set(&scope_root, &input.set_id, &input.name, &input.description)
            .map_err(set_error)?;
        // A card is a *customisable copy of the shipped intents*, not an empty
        // folder: "basic" means the 19 defaults, every one of them editable. An
        // empty card would make the user rebuild the whole set by hand before
        // they could change anything.
        if input.seed.as_deref() != Some("empty") {
            self.seed_builtin_members(&scope_root, &input.set_id)?;
        }
        let draft = crate::intent_set::read_set(&scope_root, &input.set_id).map_err(set_error)?;
        value(set_text(&input.set_id, draft))
    }

    fn intent_set_member_save(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            intent_id: String,
            meta: String,
            prompt: String,
            #[serde(default)]
            tools: Option<String>,
            #[serde(default)]
            scope: Option<String>,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(
            &input.set_id,
            match input.scope.as_deref() {
                Some(_) => Some(Scope::from_wire(input.scope.as_deref())?),
                None => None,
            },
            input.workspace_root.as_deref(),
        )?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        let member = crate::intent_set::MemberDraft::new(
            input.intent_id,
            input.meta,
            input.prompt,
            input.tools,
        );
        crate::intent_set::write_member(&root, &input.set_id, &member).map_err(set_error)?;
        let draft = crate::intent_set::read_set(&root, &input.set_id).map_err(set_error)?;
        value(set_text(&input.set_id, draft))
    }

    fn intent_set_member_remove(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            intent_id: String,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(&input.set_id, None, input.workspace_root.as_deref())?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        crate::intent_set::remove_member(&root, &input.set_id, &input.intent_id).map_err(set_error)?;
        let draft = crate::intent_set::read_set(&root, &input.set_id).map_err(set_error)?;
        value(set_text(&input.set_id, draft))
    }

    fn intent_set_version_list(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(&input.set_id, None, input.workspace_root.as_deref())?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        let versions = crate::intent_set::list_versions(&root, &input.set_id).map_err(set_error)?;
        value(versions.into_iter().map(set_version_summary).collect::<Vec<_>>())
    }

    fn intent_set_version_build(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            #[serde(default)]
            note: String,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(&input.set_id, None, input.workspace_root.as_deref())?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        let version = crate::intent_set::build_version(
            &root,
            &input.set_id,
            &input.note,
            crate::now_ms(),
        )
        .map_err(set_error)?;
        value(set_version_summary(version))
    }

    fn intent_set_version_read(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            version: u32,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(&input.set_id, None, input.workspace_root.as_deref())?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        let draft = crate::intent_set::read_version(&root, &input.set_id, input.version)
            .map_err(set_error)?;
        value(set_text(&input.set_id, draft))
    }

    fn intent_set_version_promote(&self, params: Value) -> ProtocolResult<L1Outcome> {
        object_params(&params)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            set_id: String,
            version: u32,
            #[serde(default)]
            workspace_root: Option<String>,
        }
        let input: Request = decode(params)?;
        let scope = self.set_scope(&input.set_id, None, input.workspace_root.as_deref())?;
        let root = self.sets_root(scope, input.workspace_root.as_deref());
        let draft = crate::intent_set::promote_version(&root, &input.set_id, input.version)
            .map_err(set_error)?;
        value(set_text(&input.set_id, draft))
    }
}

impl L1Router {
    /// Copy every built-in intent into a new card.
    ///
    /// The built-ins live in Rust constants, not on disk, so a card that starts
    /// empty would force the user to rebuild all 19 by hand before they could
    /// change one. Copying them makes the card the editable copy and leaves the
    /// built-ins as the baseline the card was forked from.
    ///
    /// Sorted by id so the card hashes the same on every machine — a suite
    /// version that depends on registry iteration order would differ between
    /// two people with identical prompts.
    fn seed_builtin_members(
        &self,
        scope_root: &std::path::Path,
        set_id: &str,
    ) -> ProtocolResult<()> {
        let mut entries: Vec<_> = self
            .intent_registry
            .contributions()
            .into_iter()
            .filter(|(_, record)| {
                matches!(
                    record.descriptor.source,
                    opencot_protocol::intents::IntentSource::Builtin
                )
            })
            .collect();
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        for (intent_id, record) in entries {
            let descriptor = &record.descriptor;
            let meta = serde_json::json!({
                "id": intent_id,
                "name": descriptor.display_name,
                "description": descriptor.description,
                "aliases": descriptor.aliases,
                "category": descriptor.category,
                "tags": descriptor.tags,
                "intent": {
                    "max_tool_iterations": descriptor.max_tool_iterations,
                    "default_mode": descriptor.loop_kind,
                    "termination_signal": descriptor.termination_signal,
                },
            });
            let member = crate::intent_set::MemberDraft::new(
                intent_id.clone(),
                serde_json::to_string_pretty(&meta)
                    .map_err(|error| ProtocolError::internal(format!("cannot render meta: {error}")))?,
                record.expert.system_prompt().to_string(),
                None,
            );
            crate::intent_set::write_member(scope_root, set_id, &member).map_err(set_error)?;
        }
        Ok(())
    }
}

fn set_error(error: anyhow::Error) -> ProtocolError {
    ProtocolError::new(
        ProtocolErrorCode::IntentNotFound,
        format!("intent suite: {error}"),
        false,
    )
}

fn set_text(
    set_id: &str,
    draft: crate::intent_set::SetDraft,
) -> opencot_protocol::intents::IntentSetText {
    opencot_protocol::intents::IntentSetText {
        set_id: set_id.to_owned(),
        name: draft.meta.name.clone(),
        description: draft.meta.description.clone(),
        content_hash: draft.content_hash(),
        // A freshly written suite has no enablement rows to report and every
        // member is usable; the reporting reader is what says otherwise.
        decided_by: None,
        members: draft
            .members
            .into_iter()
            .map(|member| opencot_protocol::intents::IntentSetMemberText {
                content_hash: member.content_hash(),
                intent_id: member.intent_id,
                meta: member.meta,
                prompt: member.prompt,
                tools: member.tools,
                enabled: true,
                load_state: "loaded".to_owned(),
                load_message: None,
            })
            .collect(),
    }
}

/// The same shape `set_text` builds, from reports rather than a whole draft.
///
/// A member that could not be read keeps its row: the id is what a reader looks
/// for, and dropping it would turn "this prompt is broken" into "this prompt was
/// never in the card".
fn set_text_report(
    set_id: &str,
    meta: crate::intent_set::SetMeta,
    reports: Vec<crate::intent_set::MemberReport>,
    enabled: &crate::intent_enablement::Effective,
    card_dir: std::path::PathBuf,
) -> opencot_protocol::intents::IntentSetText {
    let readable: Vec<crate::intent_set::MemberDraft> =
        reports.iter().filter_map(|report| report.member.clone()).collect();
    // The hash covers what could be read. A card with a broken member therefore
    // hashes differently from the same card intact — which is the honest answer
    // to "what is in this suite right now".
    let content_hash = crate::intent_set::live_suite_hash(&card_dir, &meta, &readable);
    opencot_protocol::intents::IntentSetText {
        set_id: set_id.to_owned(),
        name: meta.name.clone(),
        description: meta.description.clone(),
        content_hash,
        decided_by: enabled.decided_by.map(|scope| scope.as_str().to_owned()),
        members: reports
            .into_iter()
            .map(|report| {
                let member = report.member;
                opencot_protocol::intents::IntentSetMemberText {
                    content_hash: member
                        .as_ref()
                        .map(crate::intent_set::MemberDraft::content_hash)
                        .unwrap_or_default(),
                    enabled: enabled.allows(&report.intent_id),
                    load_state: report.load.state().to_owned(),
                    load_message: report.load.message().map(str::to_owned),
                    intent_id: report.intent_id,
                    meta: member.as_ref().map(|m| m.meta.clone()).unwrap_or_default(),
                    prompt: member.as_ref().map(|m| m.prompt.clone()).unwrap_or_default(),
                    tools: member.and_then(|m| m.tools),
                }
            })
            .collect(),
    }
}

fn set_version_summary(
    version: crate::intent_set::SetVersion,
) -> opencot_protocol::intents::IntentSetVersionSummary {
    opencot_protocol::intents::IntentSetVersionSummary {
        version: version.version,
        content_hash: version.content_hash,
        created_at_ms: version.created_at_ms,
        note: version.note,
        members: version.members.into_iter().map(|entry| entry.intent_id).collect(),
    }
}

fn decode<T: DeserializeOwned>(params: Value) -> ProtocolResult<T> {
    serde_json::from_value(params)
        .map_err(|_| ProtocolError::invalid_request("invalid method parameters"))
}

fn object_params(params: &Value) -> ProtocolResult<()> {
    if !params.is_object() {
        return Err(ProtocolError::invalid_request(
            "parameters must be an object",
        ));
    }
    Ok(())
}

fn value(input: impl Serialize) -> ProtocolResult<L1Outcome> {
    serde_json::to_value(input)
        .map(L1Outcome::Value)
        .map_err(|_| ProtocolError::internal("response serialization failed"))
}

// Convenience for tests: build an IntentRootsView from explicit values.
pub fn roots_view_from(workspace: std::path::PathBuf, user: std::path::PathBuf) -> IntentRootsView {
    use opencot_agent_core::intent::IntentRoots;
    IntentRootsView {
        roots: IntentRoots {
            workspace: Some(workspace.clone()),
            user: Some(user.clone()),
            extra: Vec::new(),
        },
        workspace_root: workspace,
        user_root: user,
    }
}

// Silence dead_code lint on IntentId when only used inside derive
// macros.
#[allow(dead_code)]
fn _force_link_intent_id(id: IntentId) -> IntentId {
    id
}
