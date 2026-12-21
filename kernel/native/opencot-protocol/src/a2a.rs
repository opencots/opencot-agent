// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A2A endpoints and the remote session boundary.
//!
//! Wire twin of `apps/desktop/src/shared/a2a-contract.ts`.
//!
//! A2A crosses a process, host and trust boundary. Two rules are encoded in the
//! *types*, not in comments:
//!
//!   1. Credentials are *referenced*, never inlined. [`A2AEndpoint::auth_ref`]
//!      names a secret held by the local credential store; there is no token,
//!      header or key field on the endpoint, so one cannot be put there.
//!   2. A remote session is a *separate remote session*. [`RemoteSessionRecord`]
//!      keys on [`RemoteSessionId`], a distinct newtype from
//!     [`crate::ids::SessionId`], so handing a remote id to a local session API
//!     is a compile error rather than a runtime mix-up. The transcript, tool
//!     traffic and workspace never come back by default.
//!
//! Casing follows the TypeScript contract exactly. Structs are `camelCase`
//! (copied from `permissions.rs`); enums whose TS union is `snake_case` use
//! `rename_all = "snake_case"`, and the kebab-case capability names get explicit
//! per-variant renames (copied from `events.rs`).

use crate::{
    errors::{ProtocolError, ProtocolResult},
    experts::{require_id, require_text},
    ids::{A2AEndpointId, CrewRunId, CrewStepId, RemoteSessionId},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Connection states. Every value stays distinguishable in the UI — an
/// unreachable endpoint, an incompatible one and a denied one are three
/// different problems, not one "unavailable".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2AStatus {
    Configured,
    Unreachable,
    Incompatible,
    Denied,
    Ready,
}

impl A2AStatus {
    pub const ALL: [Self; 5] = [
        Self::Configured,
        Self::Unreachable,
        Self::Incompatible,
        Self::Denied,
        Self::Ready,
    ];

    /// Whether a crew run may use this endpoint as-is.
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Configured | Self::Ready)
    }
}

/// Capabilities a remote agent structurally cannot honour.
///
/// Listed explicitly so the UI can *show* them as unsupported instead of
/// silently emulating them. The wire strings are the TS
/// `A2A_UNSUPPORTED_CAPABILITIES` values, kebab-case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum A2AUnsupportedCapability {
    #[serde(rename = "persona-injection")]
    PersonaInjection,
    #[serde(rename = "tool-filtering")]
    ToolFiltering,
    #[serde(rename = "remote-workspace")]
    RemoteWorkspace,
    #[serde(rename = "transcript-replay")]
    TranscriptReplay,
}

impl A2AUnsupportedCapability {
    pub const ALL: [Self; 4] = [
        Self::PersonaInjection,
        Self::ToolFiltering,
        Self::RemoteWorkspace,
        Self::TranscriptReplay,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PersonaInjection => "persona-injection",
            Self::ToolFiltering => "tool-filtering",
            Self::RemoteWorkspace => "remote-workspace",
            Self::TranscriptReplay => "transcript-replay",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cap| cap.as_str() == value)
    }
}

/// Declared capability set of a remote agent.
///
/// `unsupported` is an explicit list rather than an absence: an endpoint that
/// has not declared a capability must be reported as unknown, not as available.
///
/// The list is `Vec<String>` because the TS contract is an open
/// `readonly string[]` — a remote may report its own extra limitation, and
/// narrowing the field would make Rust reject a payload TypeScript accepts.
/// The four structural impossibilities stay typed via
/// [`A2ACapabilities::structural_unsupported`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2ACapabilities {
    pub capabilities: Vec<String>,
    pub unsupported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
}

impl A2ACapabilities {
    /// The subset of [`Self::unsupported`] that names one of the four
    /// structural impossibilities.
    pub fn structural_unsupported(&self) -> Vec<A2AUnsupportedCapability> {
        self.unsupported
            .iter()
            .filter_map(|entry| A2AUnsupportedCapability::from_wire(entry))
            .collect()
    }

    /// Whether the remote refused one of the four structural impossibilities.
    pub fn blocks_execution(&self) -> bool {
        !self.structural_unsupported().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2AEndpoint {
    pub id: A2AEndpointId,
    pub display_name: String,
    pub url: String,
    pub protocol_version: String,
    /// Reference to a locally stored credential. Never the credential itself —
    /// there is no field on this struct that could hold one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<A2ACapabilities>,
    pub status: A2AStatus,
    pub created_at: i64,
}

impl A2AEndpoint {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("endpointId", &self.id)?;
        require_text("displayName", &self.display_name)?;
        require_text("url", &self.url)?;
        require_text("protocolVersion", &self.protocol_version)?;
        if let Some(auth_ref) = &self.auth_ref {
            require_text("authRef", auth_ref)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSessionStatus {
    Active,
    Idle,
    Closed,
    Unreachable,
    Expired,
}

/// A remote session, persisted independently of the local session store.
///
/// The id is the remote agent's id, in [`RemoteSessionId`] — deliberately *not*
/// an `AgentSessionRecord.id`, so the two namespaces cannot collide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSessionRecord {
    pub remote_session_id: RemoteSessionId,
    pub endpoint_id: A2AEndpointId,
    pub protocol_version: String,
    pub created_at: i64,
    pub last_used_at: i64,
    pub status: RemoteSessionStatus,
}

impl RemoteSessionRecord {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("remoteSessionId", &self.remote_session_id)?;
        require_id("endpointId", &self.endpoint_id)?;
        require_text("protocolVersion", &self.protocol_version)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteRunStatus {
    Completed,
    Failed,
    Cancelled,
    Denied,
}

/// Severity of a safety note. `block` prevents artifact emission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Info,
    Warn,
    Block,
}

/// Safety notes produced remotely; diagnostics only, never raw remote payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSafetyDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// A protocol-permitted structured artifact. `uri` is always a *local*
/// reference produced by the artifact pipeline, never a remote path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStructuredArtifact {
    pub name: String,
    pub mime_type: String,
    pub uri: String,
}

/// What a remote run is allowed to give back: the final semantic result plus
/// protocol-permitted structured artifacts. Not a transcript, not tool calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRunResult {
    pub status: RemoteRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_text: Option<String>,
    pub structured_artifacts: Vec<RemoteStructuredArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    pub safety_diagnostics: Vec<RemoteSafetyDiagnostic>,
}

impl RemoteRunResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        for artifact in &self.structured_artifacts {
            require_text("structuredArtifacts[].name", &artifact.name)?;
            require_text("structuredArtifacts[].uri", &artifact.uri)?;
        }
        // A blocked run must not ship artifacts: `block` forbids emission, so
        // the payload is rejected rather than quietly forwarded.
        if self
            .safety_diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Block)
            && !self.structured_artifacts.is_empty()
        {
            return Err(ProtocolError::invalid_request(
                "a blocked remote run must not emit structured artifacts",
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Native state (Task 7)
// ---------------------------------------------------------------------------
//
// The types below are what host-core persists. They are *not* a second event
// model: every one of them is the payload a `CrewEvent` already carries, and
// they exist so a restarted process can resume a remote conversation without
// re-deriving anything a log replay would not also produce.
//
// Three invariants are encoded in the types rather than in the store:
//
//   1. **A remote id is typed as a remote id.** [`A2ARemoteRunState`] carries a
//      [`RemoteSessionId`], never a `SessionId`, so writing a remote id where a
//      local session id is expected does not compile.
//   2. **A stop reason is an enum, not prose.** [`A2AStopReasonKind`] has one
//      variant per fact, so `remote-cancelled` and `locally-cancelled` cannot
//      collapse into one "cancelled" on the way to disk.
//   3. **Nothing that must not be stored has a field.** There is no field for a
//      remote transcript, a credential, a raw stderr blob or a local path, so
//      [`A2ARemoteRunState`] cannot be serialised into one by accident.

/// The `a2a.*` RPC surface host-core answers. Pinned here so the desktop
/// bridge and the host cannot drift into two different spellings.
pub const A2A_ENDPOINT_UPSERT_METHOD: &str = "a2a.endpoint.upsert";
pub const A2A_ENDPOINT_GET_METHOD: &str = "a2a.endpoint.get";
pub const A2A_ENDPOINT_LIST_METHOD: &str = "a2a.endpoint.list";
pub const A2A_ENDPOINT_HEALTH_METHOD: &str = "a2a.endpoint.health";
pub const A2A_SESSION_GET_METHOD: &str = "a2a.session.get";
pub const A2A_SESSION_LIST_METHOD: &str = "a2a.session.list";
pub const A2A_SESSION_OPEN_METHOD: &str = "a2a.session.open";
pub const A2A_RUN_RECORD_METHOD: &str = "a2a.run.record";
pub const A2A_RUN_GET_METHOD: &str = "a2a.run.get";
pub const A2A_STATE_REPLAY_METHOD: &str = "a2a.state.replay";

/// Every `a2a.*` method, in declaration order.
pub const A2A_METHODS: [&str; 10] = [
    A2A_ENDPOINT_UPSERT_METHOD,
    A2A_ENDPOINT_GET_METHOD,
    A2A_ENDPOINT_LIST_METHOD,
    A2A_ENDPOINT_HEALTH_METHOD,
    A2A_SESSION_GET_METHOD,
    A2A_SESSION_LIST_METHOD,
    A2A_SESSION_OPEN_METHOD,
    A2A_RUN_RECORD_METHOD,
    A2A_RUN_GET_METHOD,
    A2A_STATE_REPLAY_METHOD,
];

/// Why a remote run stopped. One variant per distinct fact.
///
/// `RemoteUnreachable` / `RemoteIncompatible` / `RemoteDenied` are kept apart
/// from the [`A2AStatus`] of the same name because they answer a different
/// question: the status describes the *endpoint*, this describes the *run*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum A2AStopReasonKind {
    Completed,
    RemoteCancelled,
    LocallyCancelled,
    RemoteDenied,
    RemoteUnreachable,
    RemoteIncompatible,
    RemoteFailed,
    BlockedBySafetyGate,
    UnsupportedCapability,
    Unknown,
}

impl A2AStopReasonKind {
    pub const ALL: [Self; 10] = [
        Self::Completed,
        Self::RemoteCancelled,
        Self::LocallyCancelled,
        Self::RemoteDenied,
        Self::RemoteUnreachable,
        Self::RemoteIncompatible,
        Self::RemoteFailed,
        Self::BlockedBySafetyGate,
        Self::UnsupportedCapability,
        Self::Unknown,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::RemoteCancelled => "remote-cancelled",
            Self::LocallyCancelled => "locally-cancelled",
            Self::RemoteDenied => "remote-denied",
            Self::RemoteUnreachable => "remote-unreachable",
            Self::RemoteIncompatible => "remote-incompatible",
            Self::RemoteFailed => "remote-failed",
            Self::BlockedBySafetyGate => "blocked-by-safety-gate",
            Self::UnsupportedCapability => "unsupported-capability",
            Self::Unknown => "unknown",
        }
    }

    /// Inverse of [`Self::as_str`]. An unrecognised head is [`Self::Unknown`].
    pub fn from_wire(value: &str) -> Self {
        let head = value.split(':').next().unwrap_or("").trim();
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == head)
            .unwrap_or(Self::Unknown)
    }

    /// Whether this stop reason is a cancellation at all. Kept as a predicate so
    /// no caller has to match on two variants to answer one question.
    pub const fn is_cancellation(self) -> bool {
        matches!(self, Self::RemoteCancelled | Self::LocallyCancelled)
    }

    /// The stop reason an endpoint's health implies for a run that never
    /// reached it. The three probe failures keep their own variants, so a UI can
    /// still tell "the peer is down" from "the peer refused the credential".
    pub const fn from_probe_status(status: A2AStatus) -> Self {
        match status {
            A2AStatus::Unreachable => Self::RemoteUnreachable,
            A2AStatus::Incompatible => Self::RemoteIncompatible,
            A2AStatus::Denied => Self::RemoteDenied,
            A2AStatus::Configured | A2AStatus::Ready => Self::Unknown,
        }
    }
}

/// The persisted health of one endpoint: its status, what it declared, and how
/// far the last negotiation got.
///
/// `cursor` is the endpoint-scoped resumption point. It is an opaque token
/// minted by the remote, never a local filesystem path and never a local session
/// id, so replaying it after a restart resumes the same remote conversation
/// instead of opening a third one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2AEndpointHealth {
    pub endpoint_id: A2AEndpointId,
    pub status: A2AStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<A2ACapabilities>,
    /// Why the status is what it is. Already sanitised by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub checked_at: i64,
}

impl A2AEndpointHealth {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("endpointId", &self.endpoint_id)
    }
}

/// The durable record of one remote run inside a crew run.
///
/// This is the row a restart reads back, and it is deliberately *not* a second
/// event model: the same facts are appended as a `CrewEvent` with source `a2a`,
/// and [`A2AReplayState`] proves the two agree after a replay. What this type
/// adds is the lookup key — `(runId, stepId)` — plus the `final_text` the
/// handoff to the next member needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2ARemoteRunState {
    pub run_id: CrewRunId,
    pub step_id: CrewStepId,
    pub member_id: String,
    pub endpoint_id: A2AEndpointId,
    /// The remote agent's own id. A `RemoteSessionId`, never a local `SessionId`.
    pub remote_session_id: RemoteSessionId,
    pub status: RemoteRunStatus,
    pub stop_reason: A2AStopReasonKind,
    /// The remote's own wording after the encoded kind, already sanitised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_stop_reason: Option<String>,
    #[serde(default)]
    pub safety_diagnostics: Vec<RemoteSafetyDiagnostic>,
    #[serde(default)]
    pub structured_artifacts: Vec<RemoteStructuredArtifact>,
    /// The sanitised final semantic result. Never a transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_text: Option<String>,
    /// Where the remote conversation resumes. Opaque, endpoint-scoped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub updated_at: i64,
}

impl A2ARemoteRunState {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        require_id("stepId", &self.step_id)?;
        require_id("memberId", &self.member_id)?;
        require_id("endpointId", &self.endpoint_id)?;
        require_id("remoteSessionId", &self.remote_session_id)?;
        // A blocked run emits no artifact at all — not one that is later hidden.
        if self
            .safety_diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Block)
            && !self.structured_artifacts.is_empty()
        {
            return Err(ProtocolError::invalid_request(
                "a remote run blocked by the safety gate must not keep artifacts",
            ));
        }
        Ok(())
    }

    /// Whether a `block` diagnostic withheld the artifacts.
    pub fn is_blocked(&self) -> bool {
        self.safety_diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Block)
    }
}

/// Everything a restarted process needs to resume remote work without asking a
/// remote agent anything it has already said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct A2AReplayState {
    #[serde(default)]
    pub endpoints: Vec<A2AEndpointHealth>,
    #[serde(default)]
    pub sessions: Vec<RemoteSessionRecord>,
    /// Keyed by `stepId`; every run's last recorded remote run, newest last.
    #[serde(default)]
    pub runs: BTreeMap<String, A2ARemoteRunState>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_has_no_field_that_could_hold_a_credential() {
        let endpoint = A2AEndpoint {
            id: A2AEndpointId::new("a2a.peer"),
            display_name: "Peer agent".into(),
            url: "https://peer.example/a2a".into(),
            protocol_version: "0.3.0".into(),
            auth_ref: Some("secret://a2a/peer".into()),
            capabilities: None,
            status: A2AStatus::Ready,
            created_at: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&endpoint).unwrap();
        assert!(json.contains("\"authRef\":\"secret://a2a/peer\""), "{json}");
        for forbidden in ["token", "apiKey", "bearer", "password", "secret"] {
            assert!(
                !json.contains(&format!("\"{forbidden}\"")),
                "{forbidden} must not be a field: {json}"
            );
        }
    }

    #[test]
    fn unsupported_capabilities_use_the_kebab_wire_strings() {
        assert_eq!(
            serde_json::to_string(&A2AUnsupportedCapability::PersonaInjection).unwrap(),
            "\"persona-injection\""
        );
        assert_eq!(
            serde_json::to_string(&A2AUnsupportedCapability::TranscriptReplay).unwrap(),
            "\"transcript-replay\""
        );
    }

    #[test]
    fn structural_capabilities_stay_typed_inside_the_open_list() {
        let capabilities = A2ACapabilities {
            capabilities: vec!["text".into()],
            unsupported: vec![
                "persona-injection".into(),
                "something-remote-specific".into(),
                "tool-filtering".into(),
            ],
            streaming: Some(true),
            artifacts: Some(false),
            protocol_version: Some("0.3.0".into()),
        };
        assert_eq!(
            capabilities.structural_unsupported(),
            vec![
                A2AUnsupportedCapability::PersonaInjection,
                A2AUnsupportedCapability::ToolFiltering
            ]
        );
        assert!(capabilities.blocks_execution());
    }

    #[test]
    fn a_blocked_run_may_not_emit_artifacts() {
        let blocked = RemoteRunResult {
            status: RemoteRunStatus::Denied,
            final_text: None,
            structured_artifacts: vec![RemoteStructuredArtifact {
                name: "deck".into(),
                mime_type: "text/markdown".into(),
                uri: "opencot://artifacts/deck.md".into(),
            }],
            stop_reason: Some("safety".into()),
            safety_diagnostics: vec![RemoteSafetyDiagnostic {
                code: "remote.blocked".into(),
                severity: DiagnosticSeverity::Block,
                message: "remote refused to run".into(),
            }],
        };
        assert!(blocked.validate().is_err());
    }

    fn remote_run(blocked: bool) -> A2ARemoteRunState {
        A2ARemoteRunState {
            run_id: CrewRunId::new("run-1"),
            step_id: CrewStepId::new("step-2"),
            member_id: "m-remote".into(),
            endpoint_id: A2AEndpointId::new("a2a.peer"),
            remote_session_id: RemoteSessionId::new("remote-abc"),
            status: RemoteRunStatus::Completed,
            stop_reason: A2AStopReasonKind::Completed,
            remote_stop_reason: None,
            safety_diagnostics: if blocked {
                vec![RemoteSafetyDiagnostic {
                    code: "local.gate".into(),
                    severity: DiagnosticSeverity::Block,
                    message: "withheld".into(),
                }]
            } else {
                Vec::new()
            },
            structured_artifacts: vec![RemoteStructuredArtifact {
                name: "deck".into(),
                mime_type: "text/markdown".into(),
                uri: "opencot://artifacts/deck.md".into(),
            }],
            final_text: Some("done".into()),
            cursor: Some("c-7".into()),
            updated_at: 1_780_000_000_000,
        }
    }

    #[test]
    fn the_two_cancellations_are_different_variants() {
        assert_ne!(
            A2AStopReasonKind::RemoteCancelled,
            A2AStopReasonKind::LocallyCancelled
        );
        assert!(A2AStopReasonKind::RemoteCancelled.is_cancellation());
        assert!(A2AStopReasonKind::LocallyCancelled.is_cancellation());
        // …and a wire string that only says "cancelled" is not read as either.
        assert_eq!(A2AStopReasonKind::from_wire("cancelled"), A2AStopReasonKind::Unknown);
    }

    #[test]
    fn a_kinded_stop_reason_round_trips_through_its_prefix() {
        let encoded = format!(
            "{}: the remote gave up",
            A2AStopReasonKind::RemoteCancelled.as_str()
        );
        assert_eq!(
            A2AStopReasonKind::from_wire(&encoded),
            A2AStopReasonKind::RemoteCancelled
        );
        assert_eq!(
            serde_json::to_string(&A2AStopReasonKind::BlockedBySafetyGate).unwrap(),
            "\"blocked-by-safety-gate\""
        );
    }

    #[test]
    fn a_blocked_remote_run_may_not_keep_artifacts() {
        assert!(remote_run(false).validate().is_ok());
        let blocked = remote_run(true);
        assert!(blocked.is_blocked());
        assert!(blocked.validate().is_err());
    }

    #[test]
    fn a_remote_run_records_a_remote_session_id_and_no_local_one() {
        // The point of the newtype: there is no `session_id` field to write a
        // local session id into.
        let json = serde_json::to_value(remote_run(false)).unwrap();
        assert_eq!(json["remoteSessionId"], "remote-abc");
        assert!(json.get("sessionId").is_none());
        assert_eq!(json["stopReason"], "completed");
        assert_eq!(json["cursor"], "c-7");
    }

    #[test]
    fn the_replay_state_is_a_self_contained_resume_snapshot() {
        let state = A2AReplayState {
            endpoints: vec![A2AEndpointHealth {
                endpoint_id: A2AEndpointId::new("a2a.peer"),
                status: A2AStatus::Ready,
                capabilities: Some(A2ACapabilities {
                    capabilities: vec!["text".into()],
                    unsupported: A2AUnsupportedCapability::ALL
                        .iter()
                        .map(|cap| cap.as_str().to_string())
                        .collect(),
                    streaming: None,
                    artifacts: None,
                    protocol_version: Some("1.0".into()),
                }),
                reason: None,
                cursor: Some("c-7".into()),
                checked_at: 1_780_000_000_000,
            }],
            sessions: Vec::new(),
            runs: BTreeMap::from([("step-2".to_string(), remote_run(false))]),
        };
        let round_tripped: A2AReplayState =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert_eq!(round_tripped, state);
    }

    #[test]
    fn every_a2a_method_is_unique_and_namespaced() {
        let mut seen = std::collections::BTreeSet::new();
        for method in A2A_METHODS {
            assert!(method.starts_with("a2a."), "{method}");
            assert!(seen.insert(method), "{method} is declared twice");
        }
    }
}
