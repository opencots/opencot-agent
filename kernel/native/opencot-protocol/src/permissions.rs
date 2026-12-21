// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Trust + permission contracts. P0 defines the wire shape; authorization
//! is enforced by the host's policy engine, not by this module.

use crate::{
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    ids::{ConversationId, OperationId, RunId, ToolInvocationId},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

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

/// Where a requestor is coming from. NOT a security-level ordering — use
/// [`TrustPolicy::allows`] for authorization, never derive Ord comparisons
/// across variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    Development,
    Workspace,
    Trusted,
    Untrusted,
}

impl TrustLevel {
    /// Every level, in declaration order.
    ///
    /// Consumers that need to *offer* a choice (a consent dialog, a CLI flag)
    /// should read this rather than restating the list: a level added here
    /// would otherwise be accepted by `parse` and unreachable from the UI.
    pub const ALL: [Self; 4] = [
        Self::Development,
        Self::Workspace,
        Self::Trusted,
        Self::Untrusted,
    ];

    /// The wire spelling. Identical to what serde emits for this enum, by
    /// construction — `trust_level_spelling_matches_serde` pins that.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Workspace => "workspace",
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }

    /// Parse a wire spelling. Returns `None` for anything else, including
    /// `"unknown"` — the absence of a level is not a level, and
    /// [`crate::plugin_packages::PluginTrust`] is the type that models it.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "development" => Some(Self::Development),
            "workspace" => Some(Self::Workspace),
            "trusted" => Some(Self::Trusted),
            "untrusted" => Some(Self::Untrusted),
            _ => None,
        }
    }
}

/// User-facing permission posture for an agent run. Distinct from
/// [`TrustLevel`]: the former describes the human's posture, the latter
/// describes the source of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    Default,
    Assisted,
    AutoApprove,
    Autopilot,
}

/// The kind of side-effect a permission request is gating. `Other` is the
/// catch-all so P0 can ship descriptors for known scopes without forcing
/// every future scope to land in v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    ReadFile,
    WriteFile,
    RunShell,
    NetworkEgress,
    EditWorkingSet,
    Summarize,
    Other,
}

impl PermissionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadFile => "read_file",
            Self::WriteFile => "write_file",
            Self::RunShell => "run_shell",
            Self::NetworkEgress => "network_egress",
            Self::EditWorkingSet => "edit_working_set",
            Self::Summarize => "summarize",
            Self::Other => "other",
        }
    }
}

/// Which crew step a permission request belongs to.
///
/// Present only for an approval raised inside a `CrewRun`. It is the wire form
/// of the broker's own approval correlation, and it carries the pinned expert
/// `{ id, version }` because "which version of which expert is asking" is the
/// question a human is actually answering. Every id is required to be nonblank,
/// so a request that names no run cannot masquerade as a crew request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionCrewContext {
    pub crew_id: String,
    /// The `CrewRunId` as a string, matching the run id the broker's policy
    /// registry is keyed by.
    pub run_id: String,
    pub step_id: String,
    pub member_id: String,
    /// `agent` | `expert` | `a2a`.
    pub member_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert_id: Option<String>,
    /// A concrete version. Never "latest" — see
    /// [`opencot_protocol::ids::ExpertVersionId::is_valid_pin`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert_version: Option<String>,
    pub tool_name: String,
}

impl PermissionCrewContext {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("crew.crewId", &self.crew_id)?;
        require_id("crew.runId", &self.run_id)?;
        require_id("crew.stepId", &self.step_id)?;
        require_id("crew.memberId", &self.member_id)?;
        require_id("crew.memberKind", &self.member_kind)?;
        require_text("crew.toolName", &self.tool_name)?;
        if let Some(version) = &self.expert_version {
            if !crate::ids::ExpertVersionId::new(version).is_valid_pin() {
                return Err(ProtocolError::invalid_request(format!(
                    "crew.expertVersion must be a concrete version, got \"{version}\""
                )));
            }
        }
        Ok(())
    }
}

/// A request the host routes to a human (or autopilot policy) asking
/// whether a scope may execute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub operation_id: OperationId,
    pub conversation_id: ConversationId,
    pub run_id: RunId,
    pub scope: PermissionScope,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_invocation: Option<ToolInvocationId>,
    /// Unix millis when the host first emitted the request. The CLI/UI
    /// layer uses this to compute remaining TTL against
    /// [`PermissionDecision::Grant::ttl_ms`].
    pub requested_at_ms: i64,
    /// Set only for a request raised inside a `CrewRun`, so the UI can answer
    /// with the crew / step / member / expert in front of it. Omitted for an
    /// ordinary agent run, which keeps the existing wire shape byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<PermissionCrewContext>,
}

impl PermissionRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)?;
        require_id("conversationId", &self.conversation_id)?;
        require_id("runId", &self.run_id)?;
        require_text("reason", &self.reason)?;
        if let Some(invocation) = &self.tool_invocation {
            require_id("toolInvocation", invocation)?;
        }
        if let Some(crew) = &self.crew {
            crew.validate()?;
        }
        if self.requested_at_ms < 0 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "requestedAtMs must not be negative",
                false,
            ));
        }
        Ok(())
    }

    /// Attach the crew correlation, returning the request for chaining.
    pub fn with_crew_context(mut self, crew: PermissionCrewContext) -> Self {
        self.crew = Some(crew);
        self
    }
}

/// Outcome the user / policy returned for a [`PermissionRequest`].
///
/// Wire shape is internally tagged — `{"type":"grant", ...}` / `deny` /
/// `defer` — because the variants carry distinct fields and a single
/// payload key is easier for the UI to switch on than adjacently tagged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PermissionDecision {
    /// Approve, optionally for a duration. `Some(0)` means single-use;
    /// omission leaves the duration to host policy.
    Grant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u64>,
    },
    /// Refuse with an optional nonblank explanation for the user.
    Deny {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Punt to a later decision (e.g. user opened a sub-dialog). The host
    /// keeps the request pending and re-emits a `permissionRequested`
    /// progress part if the human comes back.
    Defer,
}

impl PermissionDecision {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Deny {
                reason: Some(reason),
            } => require_text("reason", reason),
            Self::Deny { reason: None } | Self::Grant { .. } | Self::Defer => Ok(()),
        }
    }

    pub fn ttl(&self) -> Option<Duration> {
        match self {
            Self::Grant { ttl_ms } => ttl_ms.map(Duration::from_millis),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDecideRequest {
    pub operation_id: OperationId,
    pub decision: PermissionDecision,
}

impl PermissionDecideRequest {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)?;
        self.decision.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecisionStatus {
    Granted,
    Denied,
    Deferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDecideResult {
    pub operation_id: OperationId,
    pub status: PermissionDecisionStatus,
}

impl PermissionDecideResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("operationId", &self.operation_id)
    }
}

/// Host-side policy configuration. P0 ships the type; policy resolution
/// itself is a P1 host-core concern.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustPolicy {
    pub default_trust: TrustLevel,
    pub intent_minimum_trust: TrustLevel,
    pub tool_minimum_trust: TrustLevel,
    /// When false, requests whose [`TrustLevel`] is `Development` (i.e.
    /// a local mount or hot-reload) are rejected unless the host is
    /// itself in dev mode. Defaults to false in production.
    #[serde(default)]
    pub allow_development_mounts: bool,
}

impl Default for TrustPolicy {
    fn default() -> Self {
        Self {
            default_trust: TrustLevel::Workspace,
            intent_minimum_trust: TrustLevel::Workspace,
            tool_minimum_trust: TrustLevel::Workspace,
            allow_development_mounts: false,
        }
    }
}

impl TrustPolicy {
    /// Explicit matrix per spec §4.2: `Untrusted` is never allowed.
    /// `Development` is only allowed when the policy opts in via
    /// [`TrustPolicy::allow_development_mounts`].
    pub fn allows(&self, level: TrustLevel, required: TrustLevel) -> bool {
        match (level, required) {
            (TrustLevel::Development, TrustLevel::Development | TrustLevel::Workspace) => {
                self.allow_development_mounts
            }
            (TrustLevel::Workspace, TrustLevel::Workspace)
            | (TrustLevel::Trusted, TrustLevel::Workspace)
            | (TrustLevel::Trusted, TrustLevel::Trusted) => true,
            _ => false,
        }
    }

    /// Convenience: does `Autopilot` clearance survive the trust matrix?
    /// Autopilot requires [`TrustLevel::Trusted`] *exactly* — Workspace,
    /// Development or Untrusted are never enough, even when the trust
    /// matrix otherwise passes (spec §4.2).
    pub fn autopilot_allowed(&self, level: TrustLevel) -> bool {
        matches!(level, TrustLevel::Trusted) && self.allows(level, TrustLevel::Trusted)
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        // The matrix itself is total; only sanity-check that the levels
        // are real (no blank/null variants exist, but this gives the host
        // a hook if Custom-style trust levels land later).
        let _ = self.default_trust;
        let _ = self.intent_minimum_trust;
        let _ = self.tool_minimum_trust;
        Ok(())
    }
}

/// Map a wire [`PermissionLevel`] to the legacy [`crate::agent_settings::PermissionMode`]
/// already used by v1 callers. `Autopilot` is intentionally NOT mapped
/// — the broker adapter fails closed for it (spec §6).
impl From<PermissionLevel> for crate::agent_settings::PermissionMode {
    fn from(value: PermissionLevel) -> Self {
        use crate::agent_settings::PermissionMode;
        match value {
            PermissionLevel::Default => PermissionMode::Ask,
            PermissionLevel::Assisted => PermissionMode::AcceptEdits,
            PermissionLevel::AutoApprove => PermissionMode::Auto,
            PermissionLevel::Autopilot => PermissionMode::Ask, // fail closed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_matrix_rejects_untrusted() {
        let policy = TrustPolicy::default();
        assert!(!policy.allows(TrustLevel::Untrusted, TrustLevel::Workspace));
        assert!(!policy.allows(TrustLevel::Untrusted, TrustLevel::Trusted));
    }

    #[test]
    fn workspace_does_not_satisfy_trusted() {
        let policy = TrustPolicy::default();
        assert!(policy.allows(TrustLevel::Workspace, TrustLevel::Workspace));
        assert!(!policy.allows(TrustLevel::Workspace, TrustLevel::Trusted));
        assert!(policy.allows(TrustLevel::Trusted, TrustLevel::Workspace));
        assert!(policy.allows(TrustLevel::Trusted, TrustLevel::Trusted));
    }

    #[test]
    fn development_mounts_require_opt_in() {
        let policy = TrustPolicy::default();
        assert!(!policy.allows(TrustLevel::Development, TrustLevel::Trusted));
        let permissive = TrustPolicy {
            allow_development_mounts: true,
            ..policy
        };
        assert!(permissive.allows(TrustLevel::Development, TrustLevel::Development));
        assert!(!permissive.allows(TrustLevel::Development, TrustLevel::Trusted));
    }

    #[test]
    fn autopilot_requires_trust() {
        let policy = TrustPolicy::default();
        assert!(!policy.autopilot_allowed(TrustLevel::Workspace));
        assert!(!policy.autopilot_allowed(TrustLevel::Untrusted));
    }

    #[test]
    fn permission_level_maps_to_legacy_mode() {
        use crate::agent_settings::PermissionMode;
        assert_eq!(
            PermissionMode::from(PermissionLevel::Default),
            PermissionMode::Ask
        );
        assert_eq!(
            PermissionMode::from(PermissionLevel::Assisted),
            PermissionMode::AcceptEdits
        );
        assert_eq!(
            PermissionMode::from(PermissionLevel::AutoApprove),
            PermissionMode::Auto
        );
        // Autopilot fails closed to Ask, never to Auto.
        assert_eq!(
            PermissionMode::from(PermissionLevel::Autopilot),
            PermissionMode::Ask
        );
    }

    #[test]
    fn decision_serializes_internally_tagged() {
        let grant = PermissionDecision::Grant {
            ttl_ms: Some(60_000),
        };
        let json = serde_json::to_string(&grant).unwrap();
        assert!(json.contains("\"type\":\"grant\""));
        let deny = PermissionDecision::Deny {
            reason: Some("user said no".to_owned()),
        };
        let json = serde_json::to_string(&deny).unwrap();
        assert!(json.contains("\"type\":\"deny\""));
    }

    fn crew_request() -> PermissionRequest {
        PermissionRequest {
            operation_id: OperationId::new("op-1"),
            conversation_id: ConversationId::new("conv-1"),
            run_id: RunId::new("run-1"),
            scope: PermissionScope::NetworkEgress,
            reason: "crew step wants to fetch".to_owned(),
            tool_invocation: Some(ToolInvocationId::new("inv-1")),
            requested_at_ms: 1_780_000_000_000,
            crew: None,
        }
    }

    #[test]
    fn a_request_without_a_crew_context_keeps_the_existing_wire_shape() {
        let request = crew_request();
        let json = serde_json::to_value(&request).unwrap();
        assert!(json.get("crew").is_none());
        let round_trip: PermissionRequest = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, request);
        assert!(request.validate().is_ok());
    }

    #[test]
    fn a_crew_context_round_trips_and_carries_the_pinned_expert() {
        let request = crew_request().with_crew_context(PermissionCrewContext {
            crew_id: "crew-1".to_owned(),
            run_id: "crew-run-1".to_owned(),
            step_id: "step-2".to_owned(),
            member_id: "m-ppt".to_owned(),
            member_kind: "expert".to_owned(),
            expert_id: Some("pkg.ppt-master".to_owned()),
            expert_version: Some("1.0.0".to_owned()),
            tool_name: "fetch_webpage".to_owned(),
        });
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["crew"]["expertVersion"], "1.0.0");
        let round_trip: PermissionRequest = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, request);
        assert!(request.validate().is_ok());
    }

    #[test]
    fn a_floating_expert_version_is_refused() {
        let request = crew_request().with_crew_context(PermissionCrewContext {
            crew_id: "crew-1".to_owned(),
            run_id: "crew-run-1".to_owned(),
            step_id: "step-2".to_owned(),
            member_id: "m-ppt".to_owned(),
            member_kind: "expert".to_owned(),
            expert_id: Some("pkg.ppt-master".to_owned()),
            expert_version: Some("latest".to_owned()),
            tool_name: "fetch_webpage".to_owned(),
        });
        assert!(request.validate().is_err());
    }

    #[test]
    fn a_blank_crew_member_id_is_refused() {
        let request = crew_request().with_crew_context(PermissionCrewContext {
            crew_id: "crew-1".to_owned(),
            run_id: "crew-run-1".to_owned(),
            step_id: "step-2".to_owned(),
            member_id: "  ".to_owned(),
            member_kind: "expert".to_owned(),
            expert_id: None,
            expert_version: None,
            tool_name: "fetch_webpage".to_owned(),
        });
        assert!(request.validate().is_err());
    }
}
