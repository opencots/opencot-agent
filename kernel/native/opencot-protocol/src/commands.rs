// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-22 by OpenCoT Agent contributors for per-turn media inputs.

use std::collections::BTreeMap;

use crate::{
    agents::{Agent, AgentCompositionSnapshot, IntentCardPin, SessionCompositionLockable},
    crews::{CrewDefinition, CrewOrchestration, CrewRun, CrewToolPermissionEffect},
    cursor::ReplayWindow,
    errors::{ProtocolError, ProtocolResult},
    events::{first_crew_event_sequence_break, CrewEvent},
    experts::{ExpertCatalogEntry, ExpertPackageRecord},
    ids::{
        AgentId, CrewId, CrewRunId, ExpertId, LaneId, OperationId, PluginGeneration, RunId,
        SessionId, ToolInvocationId, WorkspaceId,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const AGENT_INITIALIZE_METHOD: &str = "agent.initialize";
pub const SESSION_SNAPSHOT_METHOD: &str = "session.snapshot";
pub const SESSION_ACTION_METHOD: &str = "session.action";
pub const EVENT_UNSUBSCRIBE_METHOD: &str = "event.unsubscribe";

// ---------------------------------------------------------------------------
// P0 v2 method constants — 28 in total, dotted naming per spec §4.10.
// These constants are *protocol declarations*: presence here does NOT
// mean the host implements the route. The only ones that P0 CLI typed
// helpers actually call are `INTENT_INVOKE_METHOD`, `PROGRESS_SUBSCRIBE_METHOD`
// and `PERMISSION_DECIDE_METHOD` (see spec §5).
// ---------------------------------------------------------------------------

// Intent surface
pub const INTENT_INVOKE_METHOD: &str = "intent.invoke";
pub const INTENT_LIST_METHOD: &str = "intent.list";
pub const INTENT_CANCEL_METHOD: &str = "intent.cancel";
pub const INTENT_SHOW_METHOD: &str = "intent.show";
/// 只读地取某个意图的系统提示词正文。
///
/// 为什么单独开一个方法而不是塞进 descriptor:INTENT_DESCRIPTOR_KEYS 与 JS side
/// 的 drift 测试逐键对齐,往里加一个可能很大的字符串会让每次 list 都带上 19 份
/// 提示词正文。正文只在用户点开某个意图时才需要。
pub const INTENT_PROMPT_METHOD: &str = "intent.prompt";
pub const INTENT_RESOLVE_SLASH_METHOD: &str = "intent.resolveSlash";
/// Replace the skill list slash resolution consults.
///
/// Skill discovery lives in the main process — two on-disk formats, three
/// roots, workspace overlays — and host-core used to be built with an empty
/// list, so only skills that happened to share an intent's id could be
/// resolved. Pushing the parsed result keeps one parser instead of two.
pub const INTENT_SET_SKILLS_METHOD: &str = "intent.setSkills";
pub const INTENT_INSTALL_METHOD: &str = "intent.install";
pub const INTENT_UNINSTALL_METHOD: &str = "intent.uninstall";

// Editable packages and their frozen versions.
//
// Separate from `intent.show` / `intent.prompt`, which read through the loaded
// registry: these read and write the *files*, so an edit is possible for an
// intent the registry has already mounted, and a version build does not need a
// reload first.
pub const INTENT_DRAFT_GET_METHOD: &str = "intent.draft.get";
pub const INTENT_DRAFT_SAVE_METHOD: &str = "intent.draft.save";
/// Packages that exist on disk in one workspace.
///
/// The registry is built once from the process's project root, so it cannot
/// answer "what does *this* folder have" — which is the question the editor
/// opens with.
pub const INTENT_PACKAGE_LIST_METHOD: &str = "intent.package.list";
pub const INTENT_VERSION_LIST_METHOD: &str = "intent.version.list";
pub const INTENT_VERSION_BUILD_METHOD: &str = "intent.version.build";
pub const INTENT_VERSION_READ_METHOD: &str = "intent.version.read";
/// Copy a frozen version back over the draft. Rolling back is an edit, so the
/// version that was rejected stays in the history to compare against.
pub const INTENT_VERSION_PROMOTE_METHOD: &str = "intent.version.promote";

// Intent suites: several packages edited, versioned and mounted together.
//
// The version methods above freeze one package; these freeze a set of them
// under one number, which is what a mount pins when the prompts are meant to be
// used together.
pub const INTENT_SET_LIST_METHOD: &str = "intent.set.list";
pub const INTENT_SET_GET_METHOD: &str = "intent.set.get";
pub const INTENT_SET_CREATE_METHOD: &str = "intent.set.create";
pub const INTENT_SET_MEMBER_SAVE_METHOD: &str = "intent.set.member.save";
pub const INTENT_SET_MEMBER_REMOVE_METHOD: &str = "intent.set.member.remove";
pub const INTENT_SET_VERSION_LIST_METHOD: &str = "intent.set.version.list";
pub const INTENT_SET_VERSION_BUILD_METHOD: &str = "intent.set.version.build";
pub const INTENT_SET_VERSION_READ_METHOD: &str = "intent.set.version.read";
pub const INTENT_SET_VERSION_PROMOTE_METHOD: &str = "intent.set.version.promote";

// Which intents a card may use, decided at three scopes.
//
// `session` beats `workspace` beats `global`; nothing recorded means enabled.
// The scopes exist because the same prompt set serves a repo, a person and one
// conversation, and each of them has a different opinion about which parts are
// relevant.
pub const INTENT_ENABLEMENT_SET_METHOD: &str = "intent.enablement.set";
pub const INTENT_ENABLEMENT_LIST_METHOD: &str = "intent.enablement.list";

// What a run may use, read from the agent's `tools:` line plus this
// conversation's overrides. The agent's list lives in `AGENT.md` so it is
// diffable and pinned by the session's content hash; there is no global or
// workspace layer because the agent file already is that statement.
pub const TOOL_POLICY_METHOD: &str = "tool.policy";
pub const TOOL_ENABLEMENT_SET_METHOD: &str = "tool.enablement.set";

// Progress streaming
pub const PROGRESS_SUBSCRIBE_METHOD: &str = "progress.subscribe";
pub const PROGRESS_REPLAY_METHOD: &str = "progress.replay";
pub const PROGRESS_NOTIFICATION_METHOD: &str = "progress.notification";

pub const P1_V2_METHODS: &[&str] = &[PROGRESS_REPLAY_METHOD, PROGRESS_NOTIFICATION_METHOD];

// Editing operations
pub const EDITING_APPLY_METHOD: &str = "editing.apply";
pub const EDITING_DRY_RUN_METHOD: &str = "editing.dryRun";
pub const EDITING_REVERT_METHOD: &str = "editing.revert";

// Permissions
pub const PERMISSION_DECIDE_METHOD: &str = "permission.decide";
pub const PERMISSION_BATCH_DECIDE_METHOD: &str = "permission.batchDecide";

// Hook execution
pub const HOOK_FIRE_METHOD: &str = "hook.fire";

// Tool surface (broker)
pub const TOOL_LIST_METHOD: &str = "tool.list";
pub const TOOL_INVOKE_METHOD: &str = "tool.invoke";

// Endpoints
pub const ENDPOINT_HEALTH_METHOD: &str = "endpoint.health";
pub const ENDPOINT_LIST_METHOD: &str = "endpoint.list";

// Conversation control
pub const CONVERSATION_GET_METHOD: &str = "conversation.get";
pub const CONVERSATION_LIST_METHOD: &str = "conversation.list";
pub const CONVERSATION_APPEND_METHOD: &str = "conversation.append";

// Registry snapshot
pub const REGISTRY_SNAPSHOT_METHOD: &str = "registry.snapshot";

// Context description
pub const CONTEXT_DESCRIBE_METHOD: &str = "context.describe";

// Agent settings (per-conversation)
pub const AGENT_SETTINGS_GET_METHOD: &str = "agentSettings.get";
pub const AGENT_SETTINGS_SET_METHOD: &str = "agentSettings.set";

// Summarizer (name reserved; DTO + runtime land in P1)
pub const SUMMARIZER_RUN_METHOD: &str = "summarizer.run";
pub const SUMMARIZER_STATUS_METHOD: &str = "summarizer.status";

// Event replay
pub const EVENT_REPLAY_METHOD: &str = "event.replay";

// Transport / debug / host probe
pub const TRANSPORT_PING_METHOD: &str = "transport.ping";
pub const DEBUG_DUMP_METHOD: &str = "debug.dump";
pub const HOST_PROBE_METHOD: &str = "host.probe";
pub const HOST_SHUTDOWN_METHOD: &str = "host.shutdown";

/// All P0 v2 method names, in the exact order spec §4.10 lists them
/// (Task 0 adds intent.show / intent.resolveSlash / intent.install /
/// intent.uninstall at the tail of the intent surface).
/// Exposed for tests, fixture builders, and CLI help text.
pub const P0_V2_METHODS: &[&str] = &[
    INTENT_INVOKE_METHOD,
    INTENT_LIST_METHOD,
    INTENT_CANCEL_METHOD,
    INTENT_SHOW_METHOD,
    INTENT_RESOLVE_SLASH_METHOD,
    INTENT_INSTALL_METHOD,
    INTENT_UNINSTALL_METHOD,
    PROGRESS_SUBSCRIBE_METHOD,
    EDITING_APPLY_METHOD,
    EDITING_DRY_RUN_METHOD,
    PERMISSION_DECIDE_METHOD,
    PERMISSION_BATCH_DECIDE_METHOD,
    HOOK_FIRE_METHOD,
    EDITING_REVERT_METHOD,
    TOOL_LIST_METHOD,
    TOOL_INVOKE_METHOD,
    ENDPOINT_HEALTH_METHOD,
    ENDPOINT_LIST_METHOD,
    CONVERSATION_GET_METHOD,
    CONVERSATION_LIST_METHOD,
    CONVERSATION_APPEND_METHOD,
    REGISTRY_SNAPSHOT_METHOD,
    CONTEXT_DESCRIBE_METHOD,
    AGENT_SETTINGS_GET_METHOD,
    AGENT_SETTINGS_SET_METHOD,
    SUMMARIZER_RUN_METHOD,
    SUMMARIZER_STATUS_METHOD,
    EVENT_REPLAY_METHOD,
    TRANSPORT_PING_METHOD,
    DEBUG_DUMP_METHOD,
    HOST_PROBE_METHOD,
    HOST_SHUTDOWN_METHOD,
];

pub use crate::initialize::{AgentInitialize, AgentInitializeResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionActionRequest {
    pub session_id: SessionId,
    pub workspace_id: Option<String>,
    pub operation_id: OperationId,
    pub action: SessionAction,
}

impl SessionActionRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        require_id("operationId", &self.operation_id)?;
        if let Some(workspace_id) = &self.workspace_id {
            require_id("workspaceId", workspace_id)?;
        }
        self.action.validate()
    }
}

/// Ceiling for plugin-recalled context injected into one prompt.
///
/// 8 KB ≈ 2K tokens ≈ 1.6% of a 128K window: enough for a recall payload with
/// sources, small enough that a chatty plugin cannot crowd out the transcript.
pub const MAX_INJECTED_CONTEXT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionAction {    SendMessage {
        text: String,
        provider_id: Option<String>,
        model_id: Option<String>,
        /// Context recalled *before* the turn, injected into the system prompt.
        ///
        /// This is where a memory plugin's `UserPromptSubmit` output lands. It
        /// travels as part of the action rather than being prepended to `text`
        /// so it stays out of the user's message: the transcript must show what
        /// the user typed, not what a plugin recalled for them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        injected_context: Option<String>,
        /// Per-run MCP connector selection.
        ///
        /// Carried on the action rather than only in `metadata` because the
        /// renderer is the only party that knows what the user picked in the
        /// composer; the host turns it into the run metadata that the tool port
        /// reads (`McpRunPolicy::METADATA_KEY`). Identifiers only — see the
        /// `deny_unknown_fields` note on [`McpRunPolicy`].
        ///
        /// Absent means "no selection", which hides every connector tool from
        /// the run. That default is deliberate: a run that never asked for a
        /// connector must not inherit one just because it happens to be ready.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp: Option<McpRunPolicy>,
        /// Per-run skill selection, picked in the composer next to the
        /// connector picker.
        ///
        /// Absent means "the agent decides" — its pinned list, or its own
        /// `skills: auto`. Present means the user overrode that for this turn,
        /// including `selected` with no ids ("use no skill").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<SkillRunPolicy>,
    },
    CancelRun {
        run_id: RunId,
        reason: Option<String>,
    },
    ResumeRun {
        run_id: RunId,
    },
    AnswerApproval {
        operation_id: OperationId,
        approved: bool,
        reason: Option<String>,
    },
    AnswerQuestion {
        operation_id: OperationId,
        answer: Value,
    },
}

impl SessionAction {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::SendMessage {
                text,
                injected_context,
                mcp,
                skills,
                ..
            } => {
                require_text("text", text)?;
                // Recalled context is optional, but a plugin that returns
                // megabytes must not be able to fill the window: the same
                // ceiling the prompt composer applies, enforced at the protocol
                // edge where a bad caller is still identifiable.
                if let Some(context) = injected_context {
                    if context.len() > MAX_INJECTED_CONTEXT_BYTES {
                        return Err(ProtocolError::invalid_request(format!(
                            "injectedContext exceeds {MAX_INJECTED_CONTEXT_BYTES} bytes"
                        )));
                    }
                }
                // Blank identifiers are rejected here rather than at the tool
                // port: by then the run exists and the failure reads as "no
                // tools" instead of "your selection was malformed".
                if let Some(policy) = mcp {
                    policy.normalized()?;
                }
                // Same for the skill selection: `selected` with a blank id is a
                // caller bug, and `selected` with no ids at all is a legitimate
                // "use none", so only the shape is checked here.
                if let Some(policy) = skills {
                    policy.normalized()?;
                }
                Ok(())
            }
            Self::CancelRun { run_id, .. } | Self::ResumeRun { run_id } => {
                require_id("runId", run_id)
            }
            Self::AnswerApproval { operation_id, .. } => require_id("operationId", operation_id),
            Self::AnswerQuestion { operation_id, .. } => require_id("operationId", operation_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub operation_id: OperationId,
    pub status: String,
    pub run_id: Option<RunId>,
    pub result: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventUnsubscribe {
    pub subscription_id: String,
}

impl EventUnsubscribe {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("subscriptionId", &self.subscription_id)
    }
}

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunStart {
    pub session_id: SessionId,
    pub lane_id: Option<LaneId>,
    pub prompt: String,
    pub model: Option<String>,
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl Attachment {
    pub const MAX_SIZE_BYTES: u64 = 20 * 1024 * 1024;

    pub fn is_agent_media(&self) -> bool {
        matches!(
            self.mime_type.as_str(),
            "application/pdf"
                | "application/msword"
                | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                | "application/vnd.ms-excel"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.ms-powerpoint"
                | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                | "video/mp4"
                | "audio/wav"
                | "audio/mpeg"
                | "audio/mp4"
                | "audio/ogg"
        )
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        let mime = self.mime_type.trim().to_ascii_lowercase();
        let supported = matches!(
            mime.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "text/plain"
                | "text/markdown"
                | "application/pdf"
        );
        if !supported {
            return Err(ProtocolError::invalid_request(format!(
                "attachment MIME type is not supported: {}",
                self.mime_type
            )));
        }
        if self.size_bytes > Self::MAX_SIZE_BYTES {
            return Err(ProtocolError::invalid_request(format!(
                "attachment exceeds the {} byte limit",
                Self::MAX_SIZE_BYTES
            )));
        }
        if self
            .path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
            && self
                .data
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none()
        {
            return Err(ProtocolError::invalid_request(
                "attachment must include data or a path",
            ));
        }
        Ok(())
    }

    pub fn is_image(&self) -> bool {
        self.mime_type
            .trim()
            .to_ascii_lowercase()
            .starts_with("image/")
    }

    pub fn reference(&self) -> String {
        let name = self.name.as_deref().unwrap_or("unnamed attachment");
        let location = self
            .path
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("inline data");
        format!("[Attachment: {name} ({}) at {location}]", self.mime_type)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSendMessage {
    pub conversation_id: crate::ids::ConversationId,
    pub message_id: Option<crate::ids::MessageId>,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub lane_id: Option<LaneId>,
    pub model: Option<String>,
    pub metadata: Option<Value>,
}

impl ConversationSendMessage {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("conversationId", &self.conversation_id)?;
        if let Some(message_id) = &self.message_id {
            require_id("messageId", message_id)?;
        }
        if let Some(lane_id) = &self.lane_id {
            require_id("laneId", lane_id)?;
        }
        for attachment in &self.attachments {
            attachment.validate()?;
        }
        require_text("text", &self.text)
    }
}

impl RunStart {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        if let Some(lane_id) = &self.lane_id {
            require_id("laneId", lane_id)?;
        }
        require_text("prompt", &self.prompt)?;
        // A malformed MCP policy is a client bug, not a runtime condition:
        // reject it before the run is created so the persisted metadata is
        // always a policy host-core can re-derive.
        self.mcp_policy()?;
        // Same rule for skills: a policy host-core cannot re-derive must not be
        // persisted. The action validates its own field; a `RunStart` that
        // carries the key directly in metadata is validated here too.
        skill_policy_from_metadata(self.metadata.as_ref())?;
        Ok(())
    }

    /// The normalized per-run skill policy carried under `metadata.skillPolicy`.
    pub fn skill_policy(&self) -> ProtocolResult<Option<SkillRunPolicy>> {
        skill_policy_from_metadata(self.metadata.as_ref())
    }

    /// The normalized per-run MCP policy carried under `metadata.mcp`, or
    /// `None` when the caller selected no connectors at all.
    pub fn mcp_policy(&self) -> ProtocolResult<Option<McpRunPolicy>> {
        mcp_policy_from_metadata(self.metadata.as_ref())
    }
}

/// How a run decides which plugin-provided tools it may use.
///
/// The connector policy has had this shape since the MCP gate landed; plugins
/// were only ever enabled or disabled globally, so an agent could not say "this
/// one may use the plugin's tools" without turning it on for every run. The
/// enforcement points are the same two the connector policy uses, which is why
/// this is a policy rather than a filter in the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRunMode {
    /// Every plugin that is enabled and trusted may contribute tools.
    #[default]
    All,
    /// Only the plugins named in `plugin_ids` may contribute tools.
    Selected,
}

/// Per-run plugin selection. Identifiers only — a plugin's manifest, hooks or
/// credentials never travel here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginRunPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_plugin_mode")]
    pub mode: PluginRunMode,
}

fn is_default_plugin_mode(mode: &PluginRunMode) -> bool {
    *mode == PluginRunMode::default()
}

impl PluginRunPolicy {
    /// Metadata key the renderer writes and the host persists.
    pub const METADATA_KEY: &'static str = "plugins";

    pub fn normalized(&self) -> Self {
        Self {
            plugin_ids: self
                .plugin_ids
                .iter()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect::<Vec<_>>()
                .into_iter()
                .fold(Vec::new(), |mut acc, id| {
                    if !acc.contains(&id) {
                        acc.push(id);
                    }
                    acc
                }),
            mode: self.mode,
        }
    }

    /// True when this policy narrows nothing.
    pub fn is_empty(&self) -> bool {
        self.mode == PluginRunMode::All && self.plugin_ids.is_empty()
    }

    /// Does this policy allow a tool from `plugin_id`?
    ///
    /// `None` is a native or core tool, which no plugin policy may restrict:
    /// the same rule the connector policy applies to non-connector tools.
    pub fn permits(&self, plugin_id: Option<&str>) -> bool {
        let Some(plugin_id) = plugin_id else {
            return true;
        };
        match self.mode {
            PluginRunMode::All => true,
            PluginRunMode::Selected => self
                .plugin_ids
                .iter()
                .any(|allowed| allowed == plugin_id),
        }
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum McpRunMode {
    /// Only the connectors named in `connector_ids` are visible to the run.
    #[default]
    Selected,
    /// Every connector that is *currently ready* is visible. Readiness is
    /// resolved against live connector state at run time; the policy itself
    /// never carries a readiness flag, so a stopped connector stays invisible.
    AllReady,
}

/// Per-run MCP capability selection.
///
/// This type carries identifiers only. Credentials, commands, URLs, headers
/// and raw server specs are rejected by `deny_unknown_fields` and must never
/// be added here — transport secrets live in the main process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpRunPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connector_ids: Vec<String>,
    /// Optional per-tool narrowing applied *within* the selected connectors.
    /// Empty means "every tool the selected connectors expose".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_mode")]
    pub mode: McpRunMode,
}

fn is_default_mode(mode: &McpRunMode) -> bool {
    *mode == McpRunMode::default()
}

impl McpRunPolicy {
    /// Metadata key the renderer writes and the host persists.
    pub const METADATA_KEY: &'static str = "mcp";

    /// Trim, reject blanks, and de-duplicate both id lists while preserving
    /// the caller's ordering. Idempotent: normalizing twice is a no-op.
    pub fn normalized(&self) -> ProtocolResult<Self> {
        Ok(Self {
            connector_ids: normalize_ids("connectorIds", &self.connector_ids)?,
            tool_allowlist: normalize_ids("toolAllowlist", &self.tool_allowlist)?,
            mode: self.mode,
        })
    }

    /// True when the policy selects nothing at all.
    pub fn is_empty(&self) -> bool {
        self.connector_ids.is_empty()
            && self.tool_allowlist.is_empty()
            && self.mode == McpRunMode::Selected
    }

    pub fn allows_connector(&self, connector_id: &str) -> bool {
        match self.mode {
            McpRunMode::AllReady => true,
            McpRunMode::Selected => {
                self.connector_ids.iter().any(|id| id == connector_id)
            }
        }
    }

    pub fn allows_tool(&self, tool_name: &str) -> bool {
        self.tool_allowlist.is_empty()
            || self.tool_allowlist.iter().any(|name| name == tool_name)
    }

    /// Authorize one tool for this run. `connector_id` is `None` for native /
    /// core tools, which MCP policy must never restrict.
    pub fn permits(&self, connector_id: Option<&str>, tool_name: &str) -> bool {
        match connector_id {
            None => true,
            Some(connector) => self.allows_connector(connector) && self.allows_tool(tool_name),
        }
    }
}

fn normalize_ids(name: &str, values: &[String]) -> ProtocolResult<Vec<String>> {
    let mut out: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(ProtocolError::invalid_request(format!(
                "{name} must not contain blank identifiers"
            )));
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

/// Parse and normalize `metadata.mcp`. `None` and JSON `null` both mean "no
/// MCP selection", which is distinct from an empty-but-present policy.
pub fn mcp_policy_from_metadata(metadata: Option<&Value>) -> ProtocolResult<Option<McpRunPolicy>> {
    let Some(value) = metadata.and_then(|metadata| metadata.get(McpRunPolicy::METADATA_KEY)) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let policy: McpRunPolicy = serde_json::from_value(value.clone()).map_err(|error| {
        ProtocolError::invalid_request(format!("metadata.mcp is invalid: {error}"))
    })?;
    Ok(Some(policy.normalized()?))
}

/// Read the run's plugin policy out of `metadata.plugins`.
///
/// A missing key is `None`, not "deny everything": a run that never expressed an
/// opinion gets the historical behaviour (every enabled plugin). Only an
/// explicit `selected` policy narrows.
pub fn plugin_policy_from_metadata(metadata: Option<&Value>) -> ProtocolResult<Option<PluginRunPolicy>> {
    let Some(value) = metadata.and_then(|metadata| metadata.get(PluginRunPolicy::METADATA_KEY)) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let policy: PluginRunPolicy = serde_json::from_value(value.clone()).map_err(|error| {
        ProtocolError::invalid_request(format!("metadata.plugins is invalid: {error}"))
    })?;
    Ok(Some(policy.normalized()))
}

/// Rewrite `metadata.mcp` into its normalized form in place, so what the host
/// persists and replays is exactly what host-core derives at run time.
pub fn normalize_mcp_policy_metadata(metadata: &mut Value) -> ProtocolResult<()> {
    let Some(object) = metadata.as_object_mut() else {
        return Ok(());
    };
    let Some(raw) = object.get(McpRunPolicy::METADATA_KEY).cloned() else {
        return Ok(());
    };
    if raw.is_null() {
        object.remove(McpRunPolicy::METADATA_KEY);
        return Ok(());
    }
    let policy: McpRunPolicy = serde_json::from_value(raw).map_err(|error| {
        ProtocolError::invalid_request(format!("metadata.mcp is invalid: {error}"))
    })?;
    let normalized = policy.normalized()?;
    if normalized.is_empty() {
        object.remove(McpRunPolicy::METADATA_KEY);
    } else {
        object.insert(
            McpRunPolicy::METADATA_KEY.to_owned(),
            serde_json::to_value(&normalized).map_err(|error| {
                ProtocolError::invalid_request(format!("metadata.mcp is invalid: {error}"))
            })?,
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SkillRunMode {
    /// Only the skills named in `skill_ids` are advertised to the run.
    ///
    /// An empty id list is a real choice — "use no skill this turn" — and is
    /// different from the field being absent, which means "say nothing, keep
    /// whatever the agent pinned".
    #[default]
    Selected,
    /// Every installed skill is advertised, the way `skills: auto` on an agent
    /// does. The prompt carries the count and the name of `skill_list` rather
    /// than a list of every skill, for the reason `with_pinned_skills`
    /// documents: thirty lines a turn is a menu the model works through.
    AllReady,
}

/// Per-run skill selection — which skills this turn may use.
///
/// Mirrors [`McpRunPolicy`] on purpose: the two are picked in the same composer
/// and land in the same place (run metadata read by the prompt assembler), so a
/// shape that differed would only invite one of them to drift.
///
/// Identifiers only. A skill's *body* is never here: `skill_load` reads it from
/// the catalog when the model asks, and a policy that carried bodies would put
/// every selected skill in the prompt whether or not the turn needed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillRunPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_skill_mode")]
    pub mode: SkillRunMode,
}

fn is_default_skill_mode(mode: &SkillRunMode) -> bool {
    *mode == SkillRunMode::default()
}

impl SkillRunPolicy {
    /// Metadata key the action carries and the prompt assembler reads.
    ///
    /// Deliberately **not** `skills`: `metadata.skills` is the rendered
    /// `Name — description` list the assembler already consumes, and writing
    /// ids there would put `skill.diff-review` in front of the model.
    pub const METADATA_KEY: &'static str = "skillPolicy";

    /// Trim, reject blanks, de-duplicate while preserving order. Idempotent.
    pub fn normalized(&self) -> ProtocolResult<Self> {
        Ok(Self {
            skill_ids: normalize_ids("skillIds", &self.skill_ids)?,
            mode: self.mode,
        })
    }
}

/// Parse and normalize `metadata.skillPolicy`.
///
/// `None` / JSON `null` mean "this run said nothing", which keeps the agent's
/// own `pinned` / `auto` behaviour. An empty `selected` policy is *not* the
/// same thing and must survive parsing: it is the user having unticked
/// everything, and the turn then has no skills at all.
pub fn skill_policy_from_metadata(metadata: Option<&Value>) -> ProtocolResult<Option<SkillRunPolicy>> {
    let Some(value) = metadata.and_then(|metadata| metadata.get(SkillRunPolicy::METADATA_KEY)) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let policy: SkillRunPolicy = serde_json::from_value(value.clone()).map_err(|error| {
        ProtocolError::invalid_request(format!("metadata.skillPolicy is invalid: {error}"))
    })?;
    Ok(Some(policy.normalized()?))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInput {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub prompt: String,
}

impl RunInput {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        require_id("runId", &self.run_id)?;
        require_text("prompt", &self.prompt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCancel {
    pub run_id: RunId,
    pub reason: Option<String>,
}

impl RunCancel {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResume {
    pub run_id: RunId,
}

impl RunResume {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSubscribe {
    pub session_id: SessionId,
    pub run_id: Option<RunId>,
    pub after_seq: i64,
}

impl EventSubscribe {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        if let Some(run_id) = &self.run_id {
            require_id("runId", run_id)?;
        }
        ReplayWindow {
            after_seq: self.after_seq,
            limit: 1,
        }
        .validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventReplay {
    pub session_id: SessionId,
    pub run_id: Option<RunId>,
    pub after_seq: i64,
    pub limit: u32,
}

impl EventReplay {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        if let Some(run_id) = &self.run_id {
            require_id("runId", run_id)?;
        }
        ReplayWindow {
            after_seq: self.after_seq,
            limit: self.limit,
        }
        .validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolList {
    pub session_id: Option<SessionId>,
    pub run_id: Option<RunId>,
}

impl ToolList {
    pub fn validate(&self) -> ProtocolResult<()> {
        if let Some(session_id) = &self.session_id {
            require_id("sessionId", session_id)?;
        }
        if let Some(run_id) = &self.run_id {
            require_id("runId", run_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInvoke {
    pub run_id: RunId,
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    pub arguments: Value,
    pub plugin_generation: PluginGeneration,
}

impl ToolInvoke {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        require_id("invocationId", &self.invocation_id)?;
        require_text("toolName", &self.tool_name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCancel {
    pub invocation_id: ToolInvocationId,
}

impl ToolCancel {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalAnswer {
    pub operation_id: OperationId,
    pub approved: bool,
    pub reason: Option<String>,
}

impl ApprovalAnswer {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    pub operation_id: OperationId,
    pub answer: Value,
}

impl QuestionAnswer {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)
    }
}

// ---------------------------------------------------------------------------
// Task 0 — Intent Platform IPC DTOs. Additive on top of the P0 v2 method
// surface: intent.show / intent.resolveSlash / intent.install /
// intent.uninstall. Each DTO carries a `validate()` hook so the host can
// reject malformed requests before dispatch.
// ---------------------------------------------------------------------------

use crate::{
    ids::{IntentId, InvocationId},
    intents::{IntentContribution, IntentDescriptor},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentShowRequest {
    pub intent_id: IntentId,
}

impl IntentShowRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("intentId", &self.intent_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentShowResponse {
    pub descriptor: IntentDescriptor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contribution: Option<IntentContribution>,
}

impl IntentShowResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.descriptor.validate()?;
        if let Some(contribution) = &self.contribution {
            contribution.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentResolveSlashRequest {
    /// Slash token, with or without leading `/`.
    pub token: String,
}

impl IntentResolveSlashRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        let trimmed = self.token.trim();
        if trimmed.is_empty() {
            return Err(ProtocolError::invalid_request(
                "intent.resolveSlash token must not be blank",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentResolveResolution {
    /// `"direct"` (host-routed) or `"forked"` (plugin-provided).
    pub kind: String,
    pub intent_id: IntentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl IntentResolveResolution {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self.kind.as_str() {
            "direct" | "forked" => {}
            _ => {
                return Err(ProtocolError::invalid_request(
                    "resolution.kind must be one of direct | forked",
                ))
            }
        }
        require_id("intentId", &self.intent_id)?;
        if let Some(body) = &self.body {
            if body.trim().is_empty() {
                return Err(ProtocolError::invalid_request(
                    "resolution.body must not be blank when set",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentResolveSlashResponse {
    pub resolution: IntentResolveResolution,
}

impl IntentResolveSlashResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.resolution.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentInstallRequest {
    pub path: String,
    /// `"user"` or `"workspace"`. Defaults to host policy when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl IntentInstallRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("path", &self.path)?;
        if let Some(scope) = &self.scope {
            match scope.as_str() {
                "user" | "workspace" => {}
                _ => {
                    return Err(ProtocolError::invalid_request(
                        "intent.install scope must be one of user | workspace",
                    ))
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentInstallResponse {
    pub descriptor: IntentDescriptor,
    pub generation: crate::ids::PluginGeneration,
}

impl IntentInstallResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.descriptor.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentUninstallRequest {
    pub intent_id: IntentId,
}

impl IntentUninstallRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("intentId", &self.intent_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentUninstallResponse {
    pub removed: bool,
}

impl IntentUninstallResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentCancelRequest {
    pub invocation_id: InvocationId,
}

impl IntentCancelRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentCancelResponse {
    pub cancelled: bool,
}

impl IntentCancelResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Agent / expert / crew surface.
//
// Same posture as the P0 v2 block above: these are *protocol declarations*.
// Naming keeps the dotted camelCase style already used by `intent.resolveSlash`
// and `agentSettings.get`.
//
// Note: these are native RPC method names, deliberately distinct from the
// Electron IPC channel names (`opencot/crew/list`), which the desktop preload
// maps onto them.
// ---------------------------------------------------------------------------

// Expert packages
pub const EXPERT_INSPECT_METHOD: &str = "expert.inspect";
pub const EXPERT_IMPORT_METHOD: &str = "expert.import";
pub const EXPERT_REMOVE_METHOD: &str = "expert.remove";
pub const EXPERT_REFRESH_METHOD: &str = "expert.refresh";

// Agents
pub const AGENT_LIST_METHOD: &str = "agent.list";
pub const AGENT_GET_METHOD: &str = "agent.get";
pub const AGENT_CREATE_METHOD: &str = "agent.create";
pub const AGENT_UPDATE_METHOD: &str = "agent.update";
pub const AGENT_DELETE_METHOD: &str = "agent.delete";
/// The memory files an agent reads on every turn, with the byte counts the
/// injection budgets are measured against.
///
/// A read of the two layers (`persona` over `workspace`), not of the retrieval
/// index: the question this answers is "what does this agent carry into every
/// conversation", and an index row is not part of that answer.
pub const AGENT_MEMORY_FILES_METHOD: &str = "agent.memory.files";
/// Read one memory file, for the editor.
pub const AGENT_MEMORY_FILE_GET_METHOD: &str = "agent.memory.file.get";
/// Write one memory file back.
///
/// A separate method from the catalog read because this is the only writer the
/// app exposes to a person: the automatic one is `memory.fold`, and it must stay
/// the only path that appends a *fact*. This one replaces a whole file, which is
/// what an editor does.
pub const AGENT_MEMORY_FILE_PUT_METHOD: &str = "agent.memory.file.put";

// Session composition
pub const AGENT_SESSION_COMPOSITION_GET_METHOD: &str = "agentSession.composition.get";
pub const AGENT_SESSION_COMPOSITION_SET_METHOD: &str = "agentSession.composition.set";
/// Point one session at another model, without touching anything else about its
/// identity.
///
/// A method of its own rather than a field of `agentSession.composition.set`:
/// the composition is frozen once the session has produced content, and a model
/// is deliberately outside that freeze — the agent, the persona hash, the tool
/// policy and the skill list are what a transcript was produced *under*, while
/// the model is the thing that changed between two turns of one conversation.
/// Folding this into the frozen setter would either mean widening the freeze or
/// re-deriving which of four fields was the exception.
pub const AGENT_SESSION_MODEL_SET_METHOD: &str = "session.model.set";
pub const AGENT_SESSION_COMPOSITION_LOCK_METHOD: &str = "agentSession.composition.lock";

// Crew definitions
pub const CREW_LIST_METHOD: &str = "crew.list";
pub const CREW_GET_METHOD: &str = "crew.get";
pub const CREW_SAVE_METHOD: &str = "crew.save";
pub const CREW_DELETE_METHOD: &str = "crew.delete";
pub const CREW_VALIDATE_METHOD: &str = "crew.validate";

// Crew runs
pub const CREW_RUN_START_METHOD: &str = "crewRun.start";
pub const CREW_RUN_GET_METHOD: &str = "crewRun.get";
pub const CREW_RUN_EVENTS_METHOD: &str = "crewRun.events";
pub const CREW_RUN_PAUSE_METHOD: &str = "crewRun.pause";
pub const CREW_RUN_RESUME_METHOD: &str = "crewRun.resume";
pub const CREW_RUN_CANCEL_METHOD: &str = "crewRun.cancel";

/// Every method name introduced with the agent / expert / crew surface, in
/// declaration order.
pub const AGENT_CREW_METHODS: &[&str] = &[
    EXPERT_INSPECT_METHOD,
    EXPERT_IMPORT_METHOD,
    EXPERT_REMOVE_METHOD,
    EXPERT_REFRESH_METHOD,
    AGENT_LIST_METHOD,
    AGENT_GET_METHOD,
    AGENT_CREATE_METHOD,
    AGENT_UPDATE_METHOD,
    AGENT_DELETE_METHOD,
    AGENT_MEMORY_FILES_METHOD,
    AGENT_MEMORY_FILE_GET_METHOD,
    AGENT_MEMORY_FILE_PUT_METHOD,
    AGENT_SESSION_COMPOSITION_GET_METHOD,
    AGENT_SESSION_COMPOSITION_SET_METHOD,
    AGENT_SESSION_COMPOSITION_LOCK_METHOD,
    CREW_LIST_METHOD,
    CREW_GET_METHOD,
    CREW_SAVE_METHOD,
    CREW_DELETE_METHOD,
    CREW_VALIDATE_METHOD,
    CREW_RUN_START_METHOD,
    CREW_RUN_GET_METHOD,
    CREW_RUN_EVENTS_METHOD,
    CREW_RUN_PAUSE_METHOD,
    CREW_RUN_RESUME_METHOD,
    CREW_RUN_CANCEL_METHOD,
];

// ---------------------------------------------------------------------------
// Expert package DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertListRequest {}

impl ExpertListRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

/// Cold catalog read: metadata only, no capability body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertListResponse {
    pub entries: Vec<ExpertCatalogEntry>,
}

impl ExpertListResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        for entry in &self.entries {
            entry.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertInspectRequest {
    pub package_id: ExpertId,
}

impl ExpertInspectRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("packageId", &self.package_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertInspectResponse {
    pub record: ExpertPackageRecord,
}

impl ExpertInspectResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.record.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertImportRequest {
    /// Path of the archive on the host. Resolved by the host, never by the
    /// renderer, and never taken from inside the archive.
    pub source_path: String,
}

impl ExpertImportRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("sourcePath", &self.source_path)
    }
}

/// The outcome of importing an expert package.
///
/// `creates_agent` and `creates_session` are wire fields on purpose: the
/// invariant "importing an expert never creates an agent or a session" is
/// observable by both sides, and [`ExpertImportResponse::validate`] rejects a
/// host that claims otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertImportResponse {
    pub record: ExpertPackageRecord,
    pub creates_agent: bool,
    pub creates_session: bool,
}

impl ExpertImportResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        if self.creates_agent {
            return Err(ProtocolError::invalid_request(
                "importing an expert package must not create an agent",
            ));
        }
        if self.creates_session {
            return Err(ProtocolError::invalid_request(
                "importing an expert package must not create a session",
            ));
        }
        self.record.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertRemoveRequest {
    pub package_id: ExpertId,
}

impl ExpertRemoveRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("packageId", &self.package_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertRemoveResponse {
    pub removed: bool,
}

impl ExpertRemoveResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertRefreshRequest {}

impl ExpertRefreshRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertRefreshResponse {
    pub records: Vec<ExpertPackageRecord>,
}

impl ExpertRefreshResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        for record in &self.records {
            record.validate()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Agent DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListRequest {
    /// Agents belong to one workspace; there is no global catalog.
    pub workspace_id: WorkspaceId,
}

impl AgentListRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workspaceId", &self.workspace_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListResponse {
    pub agents: Vec<Agent>,
}

impl AgentListResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        for agent in &self.agents {
            agent.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGetRequest {
    pub workspace_id: WorkspaceId,
    pub agent_id: AgentId,
}

impl AgentGetRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workspaceId", &self.workspace_id)?;
        require_id("agentId", &self.agent_id)
    }
}

/// The agent plus the `AGENT.md` body, which is not stored on the row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGetResponse {
    pub agent: Agent,
    #[serde(default)]
    pub body: String,
}

impl AgentGetResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.agent.validate()
    }
}

/// Create an agent.
///
/// `id` is optional: when it is absent the host derives one from `name`, which
/// is what a form-driven "New agent" flow needs. An explicit id is allowed for
/// an import that already knows the identity it wants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCreateRequest {
    /// Agents live under a workspace; there is no global catalog, so creating
    /// one has to say which repository it belongs to.
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<AgentId>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    pub model_id: String,
    /// Models this agent may switch itself between. Empty = `model_id` only.
    #[serde(default)]
    pub model_ids: Vec<String>,
    #[serde(default = "default_permission_level")]
    pub permission_level: String,
    /// Whether `skill_ids` is the whole set, or the run advertises every
    /// installed skill and lets the model choose.
    #[serde(default)]
    pub skill_mode: crate::agents::SkillMode,
    /// Which plugins may contribute tools; `all` unless narrowed.
    #[serde(default)]
    pub plugin_mode: crate::agents::ScopeMode,
    #[serde(default)]
    pub plugin_ids: Vec<String>,
    /// Which MCP connectors a run may talk to; `all` unless narrowed.
    #[serde(default)]
    pub connector_mode: crate::agents::ScopeMode,
    #[serde(default)]
    pub connector_ids: Vec<String>,
    /// 知识库来源 id：这个 agent 的会话在未单独设置会话引用时自动引用它们。
    #[serde(default)]
    pub knowledge_source_ids: Vec<String>,
    /// Skills the agent declares. A session copies these into its pin.
    #[serde(default)]
    pub skill_ids: Vec<crate::ids::SkillId>,
    /// Intent card this agent runs on. Absent = follow the workspace default.
    #[serde(default)]
    pub intent_mount: crate::agents::IntentMount,
    /// Initial markdown body. Empty means "write the scaffold only".
    #[serde(default)]
    pub body: String,
}

fn default_permission_level() -> String {
    "ask".to_string()
}

impl AgentCreateRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workspaceId", &self.workspace_id)?;
        if let Some(id) = &self.id {
            require_id("agentId", id)?;
        }
        require_text("name", &self.name)?;
        // `modelId` may be empty. A model is a choice about *where* the work
        // runs, and the first agent of a fresh workspace is created before
        // anyone has made that choice — refusing the request would make the
        // workspace un-creatable rather than merely model-less.
        //
        // What a blank model may not do is **start a session**:
        // `agentSession/create` refuses it, because a pin that records "no
        // model" while the run falls back to a default is exactly the drift
        // the pin exists to prevent. An agent with no model is visible and
        // fixable, which is the honest state.
        for model in &self.model_ids {
            require_text("modelIds", model)?;
        }
        for source_id in &self.knowledge_source_ids {
            require_text("knowledgeSourceIds", source_id.trim())?;
        }
        require_text("permissionLevel", &self.permission_level)?;
        self.intent_mount.validate()
    }
}

/// Change an agent in place.
///
/// Every field is optional and `None` means "leave it alone". This is the write
/// path the old surface never had: editing an agent is the normal case, and a
/// session that already pinned the previous `content_hash` is unaffected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUpdateRequest {
    pub workspace_id: WorkspaceId,
    pub agent_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Replace the switchable model list. `None` leaves it alone; an empty
    /// vector clears it, which is how an agent goes back to "no choice".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_level: Option<String>,
    /// Replace the declared skill list. `None` leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_ids: Option<Vec<crate::ids::SkillId>>,
    /// Replace the mode. `None` leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_mode: Option<crate::agents::SkillMode>,
    /// Replace the plugin scope; `None` leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_mode: Option<crate::agents::ScopeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_ids: Option<Vec<String>>,
    /// Replace the connector scope; `None` leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_mode: Option<crate::agents::ScopeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_ids: Option<Vec<String>>,
    /// Replace the knowledge source ids bound to this agent. `None` leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_source_ids: Option<Vec<String>>,
    /// Replace the `AGENT.md` body. `None` leaves the file untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Replace the intent mount. `None` leaves it alone; `Some(Follow)` removes
    /// the key, which is how an agent goes back to the workspace default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_mount: Option<crate::agents::IntentMount>,
    /// Replace the tool list. `None` leaves it alone; `Some(unfiltered)` removes
    /// the key, which is how an agent goes back to "every tool available".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<crate::agents::AgentToolPolicy>,
}

impl AgentUpdateRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workspaceId", &self.workspace_id)?;
        require_id("agentId", &self.agent_id)?;
        if let Some(name) = &self.name {
            require_text("name", name)?;
        }
        if let Some(model) = &self.model_id {
            require_text("modelId", model)?;
        }
        for model in self.model_ids.iter().flatten() {
            require_text("modelIds", model)?;
        }
        if let Some(policy) = &self.permission_level {
            require_text("permissionLevel", policy)?;
        }
        for skill in self.skill_ids.iter().flatten() {
            require_id("skillIds", skill)?;
        }
        for source_id in self.knowledge_source_ids.iter().flatten() {
            require_text("knowledgeSourceIds", source_id.trim())?;
        }
        if let Some(mount) = &self.intent_mount {
            mount.validate()?;
        }
        Ok(())
    }

    /// True when the request changes nothing at all, which is a caller bug
    /// rather than a no-op worth persisting.
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.description.is_none()
            && self.avatar.is_none()
            && self.model_id.is_none()
            && self.model_ids.is_none()
            && self.permission_level.is_none()
            && self.skill_ids.is_none()
            && self.skill_mode.is_none()
            && self.plugin_mode.is_none()
            && self.plugin_ids.is_none()
            && self.connector_mode.is_none()
            && self.connector_ids.is_none()
            && self.knowledge_source_ids.is_none()
            && self.intent_mount.is_none()
            && self.tool_policy.is_none()
            && self.body.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUpdateResponse {
    pub agent: Agent,
    #[serde(default)]
    pub body: String,
}

impl AgentUpdateResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.agent.validate()
    }
}

/// Delete an agent and its directory.
///
/// A session that pinned this agent keeps its history: the `agents` row is
/// gone, but the composition snapshot still names the id and the hash, so an
/// old transcript continues to say which identity produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteRequest {
    pub workspace_id: WorkspaceId,
    pub agent_id: AgentId,
}

impl AgentDeleteRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workspaceId", &self.workspace_id)?;
        require_id("agentId", &self.agent_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteResponse {
    /// False when the id was already gone, which is not an error.
    pub deleted: bool,
}

impl AgentDeleteResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Session composition DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionGetRequest {
    pub session_id: SessionId,
}

impl AgentSessionCompositionGetRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionGetResponse {
    /// A pre-snapshot session restores as `kind: "legacy"` with no expert
    /// versions — never as a best guess.
    pub composition: AgentCompositionSnapshot,
    /// The card this session pinned, when it pinned one.
    ///
    /// Carried *beside* the snapshot rather than inside it: the snapshot is what
    /// a caller sends back through `set`, and a pin that round-tripped through
    /// that path would let an editor change what a running session mounts. Read
    /// only here, so "which card is this session on" finally has an answer that
    /// is not a re-derivation from `AGENT.md` (which moves when the agent is
    /// edited, while the session does not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_card: Option<IntentCardPin>,
}

impl AgentSessionCompositionGetResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.composition.validate()
    }
}

/// Change a session's composition.
///
/// The lockable fields travel with the request so the composition-lock rule can
/// be enforced on the wire, not re-derived by each caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionSetRequest {
    pub session_id: SessionId,
    pub composition: AgentCompositionSnapshot,
    pub message_count: u64,
    pub composition_locked: bool,
    /// The expert layer to pin alongside the agent, when the caller chose one.
    ///
    /// Optional and additive: a caller that predates expert layers writes no
    /// expert, which is every session that simply did not pick one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<SessionExpertPin>,
}

/// The expert layer a session started under, as the wire carries it.
///
/// Declared here rather than reusing `session::composition::ExpertPin` because
/// the host type is storage-shaped and this one is a request field; keeping them
/// apart means a storage change cannot silently alter a wire contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExpertPin {
    pub id: String,
    /// `builtin` or `workspace` — which root answered at pin time.
    pub source: String,
    /// `sha256:<hex>` of the document at pin time.
    pub content_hash: String,
}

impl AgentSessionCompositionSetRequest {
    /// The lockable projection of the request, for
    /// [`SessionCompositionLockable::can_change_composition`].
    pub fn lockable(&self) -> SessionCompositionLockable {
        SessionCompositionLockable {
            message_count: self.message_count,
            composition_locked: self.composition_locked,
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        self.composition.validate()?;
        if !self.lockable().can_change_composition() {
            return Err(ProtocolError::invalid_request(
                "session composition is frozen: the session has produced content or is locked",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionSetResponse {
    pub composition: AgentCompositionSnapshot,
}

impl AgentSessionCompositionSetResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.composition.validate()
    }
}

/// Freeze a session's composition before it produces its first message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionLockRequest {
    pub session_id: SessionId,
    pub message_count: u64,
}

impl AgentSessionCompositionLockRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionCompositionLockResponse {
    pub composition: AgentCompositionSnapshot,
    pub composition_locked: bool,
}

impl AgentSessionCompositionLockResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.composition.validate()
    }
}

// ---------------------------------------------------------------------------
// Crew DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewListRequest {}

impl CrewListRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewListResponse {
    pub crews: Vec<CrewDefinition>,
}

impl CrewListResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        for crew in &self.crews {
            crew.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewGetRequest {
    pub crew_id: CrewId,
}

impl CrewGetRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("crewId", &self.crew_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewGetResponse {
    pub definition: CrewDefinition,
}

impl CrewGetResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.definition.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewSaveRequest {
    pub definition: CrewDefinition,
}

impl CrewSaveRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.definition.validate()?;
        let duplicates = self.definition.duplicate_member_ids();
        if !duplicates.is_empty() {
            return Err(ProtocolError::invalid_request(format!(
                "duplicate member ids: {}",
                duplicates.join(", ")
            )));
        }
        let dangling = self.definition.dangling_edge_ids();
        if !dangling.is_empty() {
            return Err(ProtocolError::invalid_request(format!(
                "dangling edge ids: {}",
                dangling.join(", ")
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewSaveResponse {
    pub definition: CrewDefinition,
}

impl CrewSaveResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.definition.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewDeleteRequest {
    pub crew_id: CrewId,
}

impl CrewDeleteRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("crewId", &self.crew_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewDeleteResponse {
    pub deleted: bool,
}

impl CrewDeleteResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewValidateRequest {
    pub definition: CrewDefinition,
}

impl CrewValidateRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.definition.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewValidateResponse {
    pub valid: bool,
    /// Non-empty means the definition is invalid.
    pub duplicate_member_ids: Vec<String>,
    pub dangling_edge_ids: Vec<String>,
    /// Orchestration modes present in the definition that the host cannot run
    /// yet. Reported, never silently downgraded to `sequential`.
    pub unsupported_orchestrations: Vec<CrewOrchestration>,
}

impl CrewValidateResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Crew run DTOs
// ---------------------------------------------------------------------------

/// Start a crew run. Mirrors the TS `CrewRunInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunStartRequest {
    pub crew_id: CrewId,
    pub input: String,
    /// The durable agent session the run was started from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_member_id: Option<String>,
    /// Task-level permission override, intersected with crew and member policy.
    /// `memberId` → `toolName` → effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_overrides: Option<BTreeMap<String, BTreeMap<String, CrewToolPermissionEffect>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl CrewRunStartRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("crewId", &self.crew_id)?;
        require_text("input", &self.input)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunStartResponse {
    pub run: CrewRun,
}

impl CrewRunStartResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.run.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunGetRequest {
    pub run_id: CrewRunId,
}

impl CrewRunGetRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunGetResponse {
    /// Reads the run's pinned snapshot; never the currently installed catalog.
    pub run: CrewRun,
}

impl CrewRunGetResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.run.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunEventsRequest {
    pub run_id: CrewRunId,
    /// Replay anything strictly newer than this per-run sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<u64>,
}

impl CrewRunEventsRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunEventsResponse {
    pub events: Vec<CrewEvent>,
}

impl CrewRunEventsResponse {
    /// Rejects a page whose sequences do not strictly increase: a consumer
    /// deduplicates on `sequence`, so a redelivered or reordered page must not
    /// be applied.
    pub fn validate(&self) -> ProtocolResult<()> {
        for event in &self.events {
            event.validate()?;
        }
        if first_crew_event_sequence_break(&self.events).is_some() {
            return Err(ProtocolError::invalid_request(
                "crew event sequences must strictly increase per run",
            ));
        }
        Ok(())
    }
}

macro_rules! crew_run_transition_request {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            pub run_id: CrewRunId,
        }

        impl $name {
            pub fn validate(&self) -> ProtocolResult<()> {
                require_id("runId", &self.run_id)
            }
        }
    };
}

crew_run_transition_request!(CrewRunPauseRequest);
crew_run_transition_request!(CrewRunResumeRequest);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunCancelRequest {
    pub run_id: CrewRunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CrewRunCancelRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        if let Some(reason) = &self.reason {
            require_text("reason", reason)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunTransitionResponse {
    pub run: CrewRun,
}

impl CrewRunTransitionResponse {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.run.validate()
    }
}

#[cfg(test)]
mod agent_crew_method_tests {
    use super::*;
    use crate::crews::{can_transition_crew_run, CrewRunStatus};
    use crate::experts::ExpertOrigin;

    /// An update that only narrows the plugin or connector scope is a real
    /// change. The guard exists to catch a caller sending nothing at all, and it
    /// only catches that if every field is listed — a field added later without
    /// this line makes "set the plugin scope" a silent refusal.
    #[test]
    fn an_update_that_only_touches_a_scope_is_not_empty() {
        let base = AgentUpdateRequest {
            workspace_id: crate::ids::WorkspaceId::new("ws-1"),
            agent_id: crate::ids::AgentId::new("agent.reviewer"),
            name: None,
            description: None,
            avatar: None,
            model_id: None,
            model_ids: None,
            knowledge_source_ids: None,
            permission_level: None,
            skill_ids: None,
            skill_mode: None,
            plugin_mode: None,
            plugin_ids: None,
            connector_mode: None,
            connector_ids: None,
            body: None,
            intent_mount: None,
            tool_policy: None,
        };
        assert!(base.is_empty(), "a request with no fields changes nothing");

        assert!(!AgentUpdateRequest {
            plugin_mode: Some(crate::agents::ScopeMode::Selected),
            ..base.clone()
        }
        .is_empty());
        assert!(!AgentUpdateRequest {
            plugin_ids: Some(vec!["plugin.alpha".into()]),
            ..base.clone()
        }
        .is_empty());
        assert!(!AgentUpdateRequest {
            connector_mode: Some(crate::agents::ScopeMode::Selected),
            ..base.clone()
        }
        .is_empty());
        assert!(!AgentUpdateRequest {
            connector_ids: Some(vec!["plugin.alpha/github".into()]),
            ..base
        }
        .is_empty());
    }

    /// The plugin gate has to be a real filter, not a field: `all` permits
    /// everything, `selected` permits the named plugins only, and a native tool
    /// — which has no plugin — is never restricted by either.
    #[test]
    fn a_plugin_policy_only_narrows_what_it_names() {
        let all = PluginRunPolicy::default();
        assert_eq!(all.mode, PluginRunMode::All);
        assert!(all.permits(Some("acme.linter")));
        assert!(all.permits(None));
        assert!(all.is_empty(), "the default narrows nothing");

        let selected = PluginRunPolicy {
            plugin_ids: vec!["acme.linter".into()],
            mode: PluginRunMode::Selected,
        };
        assert!(selected.permits(Some("acme.linter")));
        assert!(
            !selected.permits(Some("acme.deploy")),
            "a plugin that was not named must be refused"
        );
        assert!(
            selected.permits(None),
            "a native tool belongs to no plugin and must never be gated by one"
        );
        assert!(!selected.is_empty());
    }

    /// The same narrow-only rule for connectors, plus the readiness nuance:
    /// `all-ready` defers to live connector state rather than naming ids.
    #[test]
    fn a_connector_policy_only_narrows_what_it_names() {
        let all = McpRunPolicy {
            mode: McpRunMode::AllReady,
            ..McpRunPolicy::default()
        };
        assert!(all.permits(Some("github"), "create_issue"));
        assert!(
            all.permits(None, "fs.read"),
            "a core tool is not a connector tool"
        );

        let selected = McpRunPolicy {
            connector_ids: vec!["github".into()],
            mode: McpRunMode::Selected,
            ..McpRunPolicy::default()
        };
        assert!(selected.permits(Some("github"), "create_issue"));
        assert!(!selected.permits(Some("linear"), "create_issue"));
    }

    #[test]
    fn a_plugin_policy_is_read_from_metadata_and_normalized() {
        let metadata = serde_json::json!({
            "plugins": { "mode": "selected", "pluginIds": [" acme.linter ", "acme.linter", ""] }
        });
        let policy = plugin_policy_from_metadata(Some(&metadata))
            .expect("valid metadata")
            .expect("a policy");
        assert_eq!(policy.mode, PluginRunMode::Selected);
        assert_eq!(policy.plugin_ids, vec!["acme.linter".to_string()]);

        // No key at all is "no opinion", not "deny everything".
        assert!(plugin_policy_from_metadata(Some(&serde_json::json!({}))).unwrap().is_none());
    }

    #[test]
    fn new_method_names_are_dotted_and_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for method in AGENT_CREW_METHODS {
            assert!(method.contains('.'), "{method} must be dotted");
            assert!(
                !method.ends_with('.') && !method.starts_with('.'),
                "{method} must not have an empty segment"
            );
            assert!(seen.insert(*method), "{method} is declared twice");
        }
        // No collision with the pre-existing P0 v2 surface.
        for method in AGENT_CREW_METHODS {
            assert!(
                !crate::commands::P0_V2_METHODS.contains(method),
                "{method} collides with a P0 v2 method"
            );
        }
    }

    #[test]
    fn importing_an_expert_never_creates_an_identity() {
        let record = ExpertPackageRecord {
            id: ExpertId::new("pkg.ppt-master"),
            display_name: "PPT 大师".into(),
            source_format: crate::experts::ExpertSourceFormat::DouchatAgent,
            version: crate::ids::ExpertVersionId::new("1.2.0"),
            install_state: crate::experts::ExpertInstallState::Installed,
            integrity: crate::experts::ExpertIntegrity {
                digest: "sha256:abc".into(),
                state: crate::experts::ExpertIntegrityState::Verified,
                checked_at: None,
                reason: None,
            },
            health: crate::experts::ExpertHealth {
                status: crate::experts::ExpertHealthStatus::Ok,
                detail: None,
                checked_at: None,
            },
            capability_ref: crate::experts::ExpertCapabilityRef {
                capability_id: "cap.ppt-master".into(),
                version: "1.2.0".into(),
            },
            persona_summary: None,
            skill_refs: vec![],
            tool_permissions: vec![],
            installed_at: None,
            source_dir: None,
            origin: ExpertOrigin::User,
            license: None,
        };
        let honest = ExpertImportResponse {
            record: record.clone(),
            creates_agent: false,
            creates_session: false,
        };
        assert!(honest.validate().is_ok());
        let created_human = ExpertImportResponse {
            record: record.clone(),
            creates_agent: true,
            creates_session: false,
        };
        assert!(created_human.validate().is_err());
        let created_session = ExpertImportResponse {
            record,
            creates_agent: false,
            creates_session: true,
        };
        assert!(created_session.validate().is_err());
    }

    #[test]
    fn composition_changes_are_refused_once_a_session_produced_content() {
        let request = AgentSessionCompositionSetRequest {
            session_id: SessionId::new("sess-1"),
            composition: AgentCompositionSnapshot::legacy(),
            message_count: 3,
            composition_locked: false,
            expert: None,
        };
        assert!(!request.lockable().can_change_composition());
        assert!(request.validate().is_err());
    }

    #[test]
    fn a_legacy_composition_cannot_be_saved_with_an_agent() {
        let request = AgentSessionCompositionSetRequest {
            session_id: SessionId::new("sess-1"),
            composition: AgentCompositionSnapshot {
                kind: Some(crate::agents::SessionCompositionKind::Legacy),
                agent_id: Some(crate::ids::AgentId::new("agent.reviewer")),
                ..AgentCompositionSnapshot::default()
            },
            message_count: 0,
            composition_locked: false,
            expert: None,
        };
        assert!(request.validate().is_err());
    }

    /// The pause / resume / cancel methods are only legal from the states the
    /// transition table allows, so the method surface cannot offer a move the
    /// runner would reject.
    #[test]
    fn run_transition_methods_follow_the_transition_table() {
        // A queued run can only be cancelled, never paused.
        assert!(can_transition_crew_run(
            CrewRunStatus::Queued,
            CrewRunStatus::Cancelled
        ));
        assert!(!can_transition_crew_run(
            CrewRunStatus::Queued,
            CrewRunStatus::Paused
        ));
        // A paused run resumes, and never returns to completed directly.
        assert!(can_transition_crew_run(
            CrewRunStatus::Paused,
            CrewRunStatus::Running
        ));
        assert!(!can_transition_crew_run(
            CrewRunStatus::Paused,
            CrewRunStatus::Completed
        ));
        // No method may resurrect a finished run.
        for terminal in CrewRunStatus::TERMINAL {
            assert!(!can_transition_crew_run(terminal, CrewRunStatus::Running));
        }
    }

    #[test]
    fn only_sequential_is_enabled_in_v1() {
        assert_eq!(CrewOrchestration::ENABLED.len(), 1);
        assert!(CrewOrchestration::Sequential.is_enabled());
        assert!(!CrewOrchestration::Parallel.is_enabled());
        assert!(!CrewOrchestration::Hierarchical.is_enabled());
    }
}

#[cfg(test)]
mod skill_policy_tests {
    use super::*;
    use serde_json::json;

    fn send_message(skills: Option<SkillRunPolicy>) -> SessionAction {
        SessionAction::SendMessage {
            text: "hello".into(),
            provider_id: None,
            model_id: None,
            injected_context: None,
            mcp: None,
            skills,
        }
    }

    #[test]
    fn an_absent_policy_means_the_agent_decides() {
        let action = send_message(None);
        action.validate().expect("valid");
        match action {
            SessionAction::SendMessage { skills, .. } => assert!(skills.is_none()),
            _ => unreachable!(),
        }
        assert!(skill_policy_from_metadata(Some(&json!({}))).unwrap().is_none());
        // JSON null reads as absent, not as "selected nothing".
        assert!(skill_policy_from_metadata(Some(&json!({ "skillPolicy": null })))
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_empty_selection_survives_parsing() {
        // "unticked everything" must not collapse into "no opinion". The mode is
        // the default, so it does not serialize — the presence of the key is
        // what carries the decision.
        let policy = skill_policy_from_metadata(Some(&json!({
            "skillPolicy": { "skillIds": [], "mode": "selected" }
        })))
        .unwrap()
        .expect("policy present");
        assert!(policy.skill_ids.is_empty());
        assert_eq!(policy.mode, SkillRunMode::Selected);
        assert_eq!(serde_json::to_value(&policy).unwrap(), json!({}));
        // …and `{}` under the key still parses back as "selected, nothing".
        let again = skill_policy_from_metadata(Some(&json!({ "skillPolicy": {} })))
            .unwrap()
            .expect("policy present");
        assert_eq!(again, policy);
    }

    #[test]
    fn all_ready_round_trips_and_carries_no_ids() {
        let policy = skill_policy_from_metadata(Some(&json!({
            "skillPolicy": { "mode": "all-ready" }
        })))
        .unwrap()
        .expect("policy present");
        assert_eq!(policy.mode, SkillRunMode::AllReady);
        assert_eq!(serde_json::to_value(&policy).unwrap(), json!({ "mode": "all-ready" }));
        // 未知字段被拒：策略里不该出现路径、正文或凭据。
        assert!(skill_policy_from_metadata(Some(&json!({
            "skillPolicy": { "mode": "selected", "body": "…" }
        })))
        .is_err());
    }

    #[test]
    fn blank_ids_are_refused_at_the_action_boundary() {
        let action = send_message(Some(SkillRunPolicy {
            skill_ids: vec!["  ".into()],
            mode: SkillRunMode::Selected,
        }));
        assert!(action.validate().is_err());
    }

    #[test]
    fn normalization_trims_and_deduplicates_skill_ids() {
        let policy = SkillRunPolicy {
            skill_ids: vec![" commit ".into(), "commit".into(), "code-review".into()],
            mode: SkillRunMode::Selected,
        };
        assert_eq!(
            policy.normalized().unwrap().skill_ids,
            vec!["commit", "code-review"]
        );
    }
}

#[cfg(test)]
mod mcp_policy_tests {
    use super::*;
    use serde_json::json;

    fn run_start_with_metadata(metadata: Value) -> RunStart {
        RunStart {
            session_id: SessionId::new("session-1"),
            lane_id: None,
            prompt: "hello".into(),
            model: None,
            metadata: Some(metadata),
        }
    }

    #[test]
    fn empty_policy_serializes_without_leaking_empty_containers() {
        let policy = McpRunPolicy::default();
        assert_eq!(serde_json::to_value(&policy).unwrap(), json!({}));
        assert!(policy.is_empty());
    }

    #[test]
    fn selected_connectors_round_trip_through_camel_case_metadata() {
        let input = run_start_with_metadata(json!({
            "mcp": { "connectorIds": ["p/a", "p/b"], "mode": "selected" }
        }));
        let policy = input.mcp_policy().unwrap().expect("policy present");
        assert_eq!(policy.connector_ids, vec!["p/a", "p/b"]);
        assert_eq!(policy.mode, McpRunMode::Selected);
        assert!(policy.allows_connector("p/a"));
        assert!(!policy.allows_connector("p/c"));
    }

    #[test]
    fn all_ready_mode_ignores_the_connector_list_but_honours_the_allowlist() {
        let input = run_start_with_metadata(json!({
            "mcp": { "connectorIds": [], "toolAllowlist": ["p__a__search"], "mode": "all-ready" }
        }));
        let policy = input.mcp_policy().unwrap().expect("policy present");
        assert_eq!(policy.mode, McpRunMode::AllReady);
        assert!(policy.allows_connector("any/connector"));
        assert!(policy.allows_tool("p__a__search"));
        assert!(!policy.allows_tool("p__a__delete"));
    }

    #[test]
    fn normalization_trims_and_deduplicates_ids() {
        let policy = McpRunPolicy {
            connector_ids: vec![" p/a ".into(), "p/a".into(), "p/b".into()],
            tool_allowlist: vec![" t ".into(), "t".into()],
            mode: McpRunMode::Selected,
        }
        .normalized()
        .unwrap();
        assert_eq!(policy.connector_ids, vec!["p/a", "p/b"]);
        assert_eq!(policy.tool_allowlist, vec!["t"]);
        // Normalization is idempotent so the host can re-normalize replayed
        // metadata without changing it.
        assert_eq!(policy.clone(), policy.normalized().unwrap());
    }

    #[test]
    fn blank_identifiers_are_rejected() {
        let policy = McpRunPolicy {
            connector_ids: vec!["p/a".into(), "   ".into()],
            ..Default::default()
        };
        assert!(policy.normalized().is_err());
        let policy = McpRunPolicy {
            tool_allowlist: vec!["".into()],
            ..Default::default()
        };
        assert!(policy.normalized().is_err());
    }

    #[test]
    fn unknown_policy_fields_are_rejected_so_secrets_cannot_be_smuggled() {
        let input = run_start_with_metadata(json!({
            "mcp": { "connectorIds": ["p/a"], "headers": { "Authorization": "Bearer secret" } }
        }));
        assert!(input.mcp_policy().is_err());
        let input = run_start_with_metadata(json!({
            "mcp": { "connectorIds": ["p/a"], "env": { "TOKEN": "secret" } }
        }));
        assert!(input.validate().is_err());
    }

    #[test]
    fn native_tools_are_never_restricted_by_the_mcp_policy() {
        let policy = McpRunPolicy {
            connector_ids: vec!["p/a".into()],
            tool_allowlist: vec!["p__a__search".into()],
            mode: McpRunMode::Selected,
        };
        assert!(policy.permits(None, "editor.read"));
        assert!(policy.permits(Some("p/a"), "p__a__search"));
        assert!(!policy.permits(Some("p/a"), "p__a__delete"));
        assert!(!policy.permits(Some("p/b"), "p__a__search"));
    }

    #[test]
    fn absent_and_null_policies_are_not_selected_policies() {
        assert!(run_start_with_metadata(json!({})).mcp_policy().unwrap().is_none());
        assert!(run_start_with_metadata(json!({ "mcp": null }))
            .mcp_policy()
            .unwrap()
            .is_none());
    }

    #[test]
    fn metadata_normalization_rewrites_in_place_and_drops_empty_policies() {
        let mut metadata = json!({
            "mcp": { "connectorIds": [" p/a ", "p/a"], "mode": "selected" },
            "intentId": "review"
        });
        normalize_mcp_policy_metadata(&mut metadata).unwrap();
        assert_eq!(
            metadata,
            json!({ "mcp": { "connectorIds": ["p/a"] }, "intentId": "review" })
        );

        let mut empty = json!({ "mcp": { "connectorIds": [] }, "model": "x" });
        normalize_mcp_policy_metadata(&mut empty).unwrap();
        assert_eq!(empty, json!({ "model": "x" }));
    }

    #[test]
    fn run_start_validate_surfaces_policy_errors_before_persistence() {
        let bad = run_start_with_metadata(json!({ "mcp": { "mode": "sometimes" } }));
        assert!(bad.validate().is_err());
        let good = run_start_with_metadata(json!({ "mcp": { "connectorIds": ["p/a"] } }));
        assert!(good.validate().is_ok());
    }
}
