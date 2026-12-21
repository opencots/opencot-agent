// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Stable wire contracts shared by OpenCoT's host, agent, tools, CLI and
//! JavaScript bridges.
//!
//! P0 v2: introduces ten new modules — `permissions`, `intents`, `tools`,
//! `endpoints`, `requests`, `progress`, `editing`, `hooks`, `chat` and
//! `registry` — and bumps `PROTOCOL_VERSION` to 2. Existing v1 modules
//! are unchanged on the wire: their types remain exported at the crate
//! root for back-compat.

pub mod a2a;
pub mod agent_settings;
pub mod agents;
pub mod bridge;
pub mod capabilities;
pub mod chat;
pub mod commands;
pub mod context;
pub mod crews;
pub mod cursor;
pub mod editing;
pub mod endpoints;
pub mod errors;
pub mod events;
pub mod experts;
pub mod hooks;
pub mod ids;
pub mod initialize;
pub mod intents;
pub mod permissions;
pub mod plugins;
pub mod progress;
pub mod registry;
pub mod requests;
pub mod resources;
pub mod rpc;
pub mod seams;
pub mod plugin_packages;
pub mod skills;
pub mod snapshots;
pub mod surfaces;
pub mod tools;
pub mod transport;

// ---------------------------------------------------------------------------
// v1 re-exports — preserved verbatim so existing consumers don't break.
// ---------------------------------------------------------------------------

pub use agent_settings::{AgentMode, PermissionMode, ThinkingLevel};
pub use capabilities::{AgentCapability, Capability};
pub use commands::{
    ActionResult, AgentInitialize, AgentInitializeResult, ApprovalAnswer, Attachment,
    ConversationSendMessage, EventReplay, EventSubscribe, EventUnsubscribe, IntentCancelRequest,
    IntentCancelResponse, IntentInstallRequest, IntentInstallResponse, IntentResolveResolution,
    IntentResolveSlashRequest, IntentResolveSlashResponse, IntentShowRequest, IntentShowResponse,
    IntentUninstallRequest, IntentUninstallResponse, QuestionAnswer, RunCancel, RunInput,
    RunResume, RunStart, SessionAction, SessionActionRequest, ToolCancel, ToolInvoke, ToolList,
    AGENT_INITIALIZE_METHOD, EVENT_UNSUBSCRIBE_METHOD, INTENT_INSTALL_METHOD,
    INTENT_RESOLVE_SLASH_METHOD, INTENT_SHOW_METHOD, INTENT_UNINSTALL_METHOD,
    SESSION_ACTION_METHOD, SESSION_SNAPSHOT_METHOD,
};
pub use context::ContextSnapshot;
pub use cursor::{EventCursor, ReplayWindow};
pub use errors::{ProtocolError, ProtocolErrorCode, ProtocolResult};
pub use events::{EventEnvelope, EventPayload, EventType, EVENT_NOTIFICATION_METHOD};
pub use ids::{
    A2AEndpointId, AgentId, BindingId, ContextId, ConversationId, CrewId, CrewRunId, CrewStepId,
    DocumentId, EditingSessionId, EditorId, EndpointId, EventId, ExpertId,
    ExpertVersionId, ExtensionId, ExtensionInstanceId, HookId, IntentId, InvocationId, LaneId,
    MessageId, OperationId, PluginGeneration, PluginId, PresentationId, RemoteSessionId,
    ResourceId, ResponseId, RunId, SeamId, SessionId, SurfaceId, ToolInvocationId, TurnId,
    WindowId, WorkingSetId, WorkspaceId,
};
pub use rpc::{RpcError, RpcFrame, RpcId, RpcNotification, RpcRequest, RpcResponse};
pub use seams::SeamDescriptor;
pub use snapshots::SessionSnapshot;
pub use surfaces::{PresentationRef, SurfaceRef};

// ---------------------------------------------------------------------------
// v2 re-exports. The new wire types are *module-qualified* by default to
// avoid colliding with v1 names that already occupy the crate root
// (e.g. `ToolResult` could be confused with the legacy `ToolInvoke`
// shape; `ProgressEnvelope` is unique enough but the rule is uniform).
// Consumers should refer to them as
// `opencot_protocol::permissions::TrustLevel`, etc.
// ---------------------------------------------------------------------------

// Permissions
pub use permissions::{
    PermissionDecideRequest, PermissionDecideResult, PermissionDecision, PermissionDecisionStatus,
    PermissionLevel, PermissionRequest, PermissionScope, TrustLevel, TrustPolicy,
};

// Intents
pub use intents::{
    IntentContribution, IntentDescriptor, IntentInvocation, IntentProgressWrapper, IntentResult,
};

// Tools
// (none re-exported at crate root — `ToolResult` would collide with the
// broker's local `ToolResult` import in many host files. Use the
// module-qualified path `opencot_protocol::tools::ToolResult`.)

// Endpoints
// (none re-exported — same reason: `EndpointDescriptor` is short enough
// that qualified access keeps imports honest.)

// Requests
pub use requests::{
    ChatMessage, ChatReasoning, ChatRequest, ChatRequestSettings, ChatResponse, ChatRole,
    ChatStreamChunk, ChatToolCall, UsageSummary,
};

// Progress
pub use progress::{
    tool_completed, tool_executing, tool_failed, tool_proposed, ProgressEnvelope, ProgressPage,
    ProgressPart, ProgressReplayRequest, ProgressSubscribeRequest, ProgressSubscription,
    RunLifecycleState, SystemNoticeSeverity,
};

// Editing
// (qualified — `EditRange` could plausibly collide with future ranges
// in other modules. Spec §4.10 doesn't require root re-export.)

// Hooks
pub use hooks::{HookDescriptor, HookInvocation, HookPolicy, HookResult, HookStage, HookTrigger};

// Chat
pub use chat::{ChatContextSlice, ChatModelSnapshot, ChatSessionDescriptor, TokenEstimate};

// Registry
pub use registry::RegistrySnapshot;

// ---------------------------------------------------------------------------
// Agent / expert / crew / A2A surface.
//
// The new typed IDs above are re-exported at the crate root because they are
// collision-free and every consumer needs them. The *domain* types are
// deliberately **module-qualified** — `experts`, `agents`, `crews` and
// `a2a` each export types whose bare names (`ExpertHealth`, `ExpertMemberRef`,
// `CrewRun`, `A2AStatus`, ...) could collide with a future module or with a
// host-local import, and `crew-contract.ts` uses a `namespace`-shaped module on
// the TS side too. Refer to them as
// `opencot_protocol::crews::CrewRun`, `opencot_protocol::a2a::A2AStatus`, etc.
//
// The crew event envelope is the one exception: it lives in `events` next to
// `EventType` and is re-exported below so `opencot_protocol::CrewEvent` keeps
// working alongside `opencot_protocol::EventEnvelope`.
// ---------------------------------------------------------------------------

pub use events::{first_crew_event_sequence_break, CrewEvent, CrewEventSource, CrewEventType};

// ---------------------------------------------------------------------------
// P0 v2 method constants — flattened into a single re-export so callers
// can `use opencot_protocol::*;` and get every dotted name. The full
// list is in `commands::P0_V2_METHODS`.
// ---------------------------------------------------------------------------
pub use commands::{
    AGENT_SETTINGS_GET_METHOD, AGENT_SETTINGS_SET_METHOD, CONTEXT_DESCRIBE_METHOD,
    CONVERSATION_APPEND_METHOD, CONVERSATION_GET_METHOD, CONVERSATION_LIST_METHOD,
    DEBUG_DUMP_METHOD, EDITING_APPLY_METHOD, EDITING_DRY_RUN_METHOD, EDITING_REVERT_METHOD,
    ENDPOINT_HEALTH_METHOD, ENDPOINT_LIST_METHOD, EVENT_REPLAY_METHOD, HOOK_FIRE_METHOD,
    HOST_PROBE_METHOD, HOST_SHUTDOWN_METHOD, INTENT_CANCEL_METHOD, INTENT_INVOKE_METHOD,
    INTENT_LIST_METHOD, PERMISSION_BATCH_DECIDE_METHOD, PERMISSION_DECIDE_METHOD,
    PROGRESS_NOTIFICATION_METHOD, PROGRESS_REPLAY_METHOD, PROGRESS_SUBSCRIBE_METHOD,
    REGISTRY_SNAPSHOT_METHOD, SUMMARIZER_RUN_METHOD, SUMMARIZER_STATUS_METHOD, TOOL_INVOKE_METHOD,
    TOOL_LIST_METHOD, TRANSPORT_PING_METHOD,
};

// Pre-existing tool-bridge method names. These already exist on
// `bridge::TOOL_EXTERNAL_*` — the new `tool.invoke` / `tool.list` constants
// above are the L1 v2 wire surface; the external-bridge constants remain
// in use by the legacy Electron bridge contract.
pub use bridge::{TOOL_EXTERNAL_CANCEL_METHOD, TOOL_EXTERNAL_INVOKE_METHOD};

// Agent / expert / crew method constants. Flattened like the P0 v2 block above
// so `use opencot_protocol::*;` keeps working.
pub use commands::{
    AGENT_CREATE_METHOD, AGENT_DELETE_METHOD, AGENT_GET_METHOD, AGENT_LIST_METHOD,
    AGENT_SESSION_COMPOSITION_GET_METHOD, AGENT_SESSION_COMPOSITION_LOCK_METHOD,
    AGENT_SESSION_COMPOSITION_SET_METHOD, AGENT_UPDATE_METHOD, CREW_DELETE_METHOD, CREW_GET_METHOD,
    CREW_LIST_METHOD, CREW_RUN_CANCEL_METHOD, CREW_RUN_EVENTS_METHOD, CREW_RUN_GET_METHOD,
    CREW_RUN_PAUSE_METHOD, CREW_RUN_RESUME_METHOD, CREW_RUN_START_METHOD, CREW_SAVE_METHOD,
    CREW_VALIDATE_METHOD, EXPERT_IMPORT_METHOD, EXPERT_INSPECT_METHOD,
    EXPERT_REFRESH_METHOD, EXPERT_REMOVE_METHOD,
};

// ---------------------------------------------------------------------------
// Protocol version — bumped 1 -> 2 in P0. v1 types stay exported.
// ---------------------------------------------------------------------------

pub const MIN_PROTOCOL_VERSION: u32 = 1;
pub const PROTOCOL_VERSION: u32 = 2;

pub const fn crate_name() -> &'static str {
    "opencot-protocol"
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn protocol_version_is_two() {
        assert_eq!(PROTOCOL_VERSION, 2);
    }

    #[test]
    fn minimum_protocol_version_is_one() {
        assert_eq!(MIN_PROTOCOL_VERSION, 1);
    }
}
