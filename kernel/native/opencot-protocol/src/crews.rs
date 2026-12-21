// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Crews, crew runs and the crew transition table.
//!
//! Wire twin of `apps/desktop/src/shared/crew-contract.ts` (and the execution
//! ports in `crew-runtime-contract.ts`).
//!
//! A crew is a *reference graph*, not a bundle of agents:
//!
//!   - [`CrewDefinition`] stores member references (an agent id, a package id +
//!     version, or an A2A endpoint id) plus the orchestration graph. It must
//!     never embed a copy of an agent's identity, a persona prompt, or an
//!     expert's body.
//!   - [`CrewRun`] stores an immutable [`CrewRunConfigurationSnapshot`]
//!     captured at start time. Historical runs read that snapshot, never the
//!     currently installed expert version, so a later expert upgrade never
//!     rewrites history.
//!
//! [`CrewMember`] is a tagged enum whose arms hold *only* references. Because
//! the payload types are the arm fields themselves, "a member that embeds an
//! agent's identity" is not expressible: there is no field for it.
//!
//! Casing follows the TypeScript contract exactly. Structs are `camelCase`
//! (copied from `permissions.rs`); enums use `rename_all = "snake_case"` where
//! the TS union is snake_case and explicit per-variant `rename` where it is not
//! (`agent`, copied from `events.rs`).

use std::collections::BTreeMap;

use crate::{
    errors::{ProtocolError, ProtocolResult},
    experts::{require_id, require_text},
    ids::{
        A2AEndpointId, CrewId, CrewRunId, CrewStepId, AgentId, ExpertId, ExpertVersionId,
        SessionId,
    },
};
use serde::{Deserialize, Serialize};

use CrewRunStatus::{Cancelled, Completed, Failed, Paused, Queued, Running, WaitingApproval};

/// A crew member is an agent, an installed expert, or a remote agent.
///
/// The wire string is `agent`, matching the TS `CrewMemberKind` union and the
/// `CREW_MEMBER_KINDS` array. It used to be `digital-human`, which named a
/// participant kind that no longer exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CrewMemberKind {
    #[serde(rename = "agent")]
    Agent,
    #[serde(rename = "expert")]
    Expert,
    #[serde(rename = "a2a")]
    A2A,
}

impl CrewMemberKind {
    pub const ALL: [Self; 3] = [Self::Agent, Self::Expert, Self::A2A];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Expert => "expert",
            Self::A2A => "a2a",
        }
    }
}

/// Reference payload of an agent member. Exactly one identity, and only its
/// id: no name, model or persona can appear here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMemberRef {
    /// Reference to an [`crate::agents::Agent`]; the record itself is not
    /// copied.
    pub agent_id: AgentId,
    /// Optional durable session this member talks into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// Reference payload of an expert member: an installed package id and the
/// pinned version. Never the manifest, the prompt, or the skill bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertMemberRef {
    /// Reference to an installed expert package record.
    pub package_id: ExpertId,
    /// The pinned version, never a floating "latest".
    pub package_version: ExpertVersionId,
}

/// Reference payload of an A2A member. Credentials stay behind the endpoint's
/// `auth_ref`; nothing secret can appear on a member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2AMemberRef {
    pub endpoint_id: A2AEndpointId,
}

/// One crew member, discriminated on `kind`.
///
/// The payload structs are `#[serde(flatten)]`ed, so the wire is the *flat* TS
/// object (`{ kind, memberId, roleName, agentId, ... }`) while each arm still
/// holds a single named reference payload. Because a payload type has no
/// name / model / persona field, "a member that embeds an agent's identity" is
/// not expressible: there is nowhere to put it.
///
/// The same `tag = "..."` + `rename_all_fields = "camelCase"` combination as
/// `PermissionDecision` in `permissions.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all_fields = "camelCase")]
pub enum CrewMember {
    #[serde(rename = "agent")]
    Agent {
        member_id: String,
        role_name: String,
        #[serde(flatten)]
        reference: AgentMemberRef,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lead: Option<bool>,
    },
    #[serde(rename = "expert")]
    Expert {
        member_id: String,
        role_name: String,
        #[serde(flatten)]
        reference: ExpertMemberRef,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lead: Option<bool>,
    },
    #[serde(rename = "a2a")]
    A2A {
        member_id: String,
        role_name: String,
        #[serde(flatten)]
        reference: A2AMemberRef,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lead: Option<bool>,
    },
}

impl CrewMember {
    pub fn kind(&self) -> CrewMemberKind {
        match self {
            Self::Agent { .. } => CrewMemberKind::Agent,
            Self::Expert { .. } => CrewMemberKind::Expert,
            Self::A2A { .. } => CrewMemberKind::A2A,
        }
    }

    pub fn member_id(&self) -> &str {
        match self {
            Self::Agent { member_id, .. }
            | Self::Expert { member_id, .. }
            | Self::A2A { member_id, .. } => member_id,
        }
    }

    pub fn role_name(&self) -> &str {
        match self {
            Self::Agent { role_name, .. }
            | Self::Expert { role_name, .. }
            | Self::A2A { role_name, .. } => role_name,
        }
    }

    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Agent { enabled, .. }
            | Self::Expert { enabled, .. }
            | Self::A2A { enabled, .. } => *enabled,
        }
    }

    pub fn is_lead(&self) -> bool {
        match self {
            Self::Agent { lead, .. } | Self::Expert { lead, .. } | Self::A2A { lead, .. } => {
                lead.unwrap_or(false)
            }
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("members[].memberId", self.member_id())?;
        require_text("members[].roleName", self.role_name())?;
        match self {
            Self::Expert {
                reference: ExpertMemberRef {
                    package_id,
                    package_version,
                },
                ..
            } => {
                require_id("members[].packageId", package_id)?;
                if !package_version.is_valid_pin() {
                    return Err(ProtocolError::invalid_request(
                        "members[].packageVersion must be a concrete pin, never \"latest\"",
                    ));
                }
            }
            Self::Agent {
                reference:
                    AgentMemberRef {
                        agent_id, ..
                    },
                ..
            } => require_id("members[].agentId", agent_id)?,
            Self::A2A {
                reference: A2AMemberRef { endpoint_id },
                ..
            } => require_id("members[].endpointId", endpoint_id)?,
        }
        Ok(())
    }
}

/// A handoff edge in the orchestration graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewEdge {
    pub id: String,
    pub from_member_id: String,
    pub to_member_id: String,
    /// Optional guard expression evaluated before the handoff fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

impl CrewEdge {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("edges[].id", &self.id)?;
        require_text("edges[].fromMemberId", &self.from_member_id)?;
        require_text("edges[].toMemberId", &self.to_member_id)
    }
}

/// Orchestration modes. All three are retained in the data structure on
/// purpose: only [`CrewOrchestration::Sequential`] is enabled in v1, and the
/// builder UI renders the other two as disabled rather than pretending they do
/// not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewOrchestration {
    Sequential,
    Parallel,
    Hierarchical,
}

impl CrewOrchestration {
    pub const ALL: [Self; 3] = [Self::Sequential, Self::Parallel, Self::Hierarchical];

    /// The subset the runtime can execute today.
    pub const ENABLED: [Self; 1] = [Self::Sequential];

    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Sequential)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewDefinition {
    pub id: CrewId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub members: Vec<CrewMember>,
    pub edges: Vec<CrewEdge>,
    pub orchestration: CrewOrchestration,
    pub created_at: i64,
    pub updated_at: i64,
}

impl CrewDefinition {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("crewId", &self.id)?;
        require_text("name", &self.name)?;
        for member in &self.members {
            member.validate()?;
        }
        for edge in &self.edges {
            edge.validate()?;
        }
        Ok(())
    }

    /// Member ids that appear more than once. Non-empty means the definition is
    /// invalid.
    pub fn duplicate_member_ids(&self) -> Vec<String> {
        let mut seen: Vec<&str> = Vec::new();
        let mut duplicates: Vec<String> = Vec::new();
        for member in &self.members {
            if seen.contains(&member.member_id()) {
                if !duplicates.iter().any(|id| id == member.member_id()) {
                    duplicates.push(member.member_id().to_string());
                }
            } else {
                seen.push(member.member_id());
            }
        }
        duplicates
    }

    /// Edges whose endpoints do not resolve to a member of this definition.
    pub fn dangling_edge_ids(&self) -> Vec<String> {
        self.edges
            .iter()
            .filter(|edge| {
                !self
                    .members
                    .iter()
                    .any(|member| member.member_id() == edge.from_member_id)
                    || !self
                        .members
                        .iter()
                        .any(|member| member.member_id() == edge.to_member_id)
            })
            .map(|edge| edge.id.clone())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewRunStatus {
    Queued,
    Running,
    WaitingApproval,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl CrewRunStatus {
    pub const ALL: [Self; 7] = [
        Self::Queued,
        Self::Running,
        Self::WaitingApproval,
        Self::Paused,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Statuses with no outgoing transition. A run in one of these is over.
    pub const TERMINAL: [Self; 3] = [Self::Completed, Self::Failed, Self::Cancelled];

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Total transition table for run status.
///
/// Data, not nested conditionals, so the UI can render the same graph the
/// runtime uses. Unlisted transitions — including self-transitions and every
/// transition out of a terminal state — are rejected.
pub const CREW_RUN_TRANSITIONS: &[(CrewRunStatus, &[CrewRunStatus])] = &[
    (Queued, &[Running, Cancelled]),
    (Running, &[WaitingApproval, Paused, Completed, Failed, Cancelled]),
    (WaitingApproval, &[Running, Paused, Cancelled]),
    (Paused, &[Running, Cancelled]),
    (Completed, &[]),
    (Failed, &[]),
    (Cancelled, &[]),
];

/// Whether a run may move from `from` to `to`. Total: false for unknown pairs.
///
/// This is the Rust twin of the TS `CREW_RUN_TRANSITIONS` /
/// `canTransitionCrewRun` pair in `crew-contract.ts`; `tests/` pins both tables
/// with the same expectations so they cannot drift.
pub fn can_transition_crew_run(from: CrewRunStatus, to: CrewRunStatus) -> bool {
    CREW_RUN_TRANSITIONS
        .iter()
        .find(|(status, _)| *status == from)
        .is_some_and(|(_, allowed)| allowed.contains(&to))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewRunStepStatus {
    Pending,
    Running,
    Handoff,
    Completed,
    Failed,
    Skipped,
    Cancelled,
}

/// Effect of one resolved tool permission. Same wire union as the expert
/// package's own tool permission effect, kept as a distinct type so a crew
/// permission cannot be silently swapped for an expert's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewToolPermissionEffect {
    Allow,
    Deny,
    Ask,
}

/// Resolved permissions for one member, kept for reproducibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewMemberPermission {
    pub member_id: String,
    pub tool_names: Vec<String>,
    /// tool name → effect. Sorted on the wire because the map is a `BTreeMap`.
    pub effects: BTreeMap<String, CrewToolPermissionEffect>,
    /// Provenance of each constraint, e.g. `agent`, `crew`, `expert`.
    pub sources: Vec<String>,
}

impl CrewMemberPermission {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("effectivePermissions[].memberId", &self.member_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewArtifactKind {
    File,
    Markdown,
    Html,
    Code,
    Image,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewArtifactRef {
    pub artifact_id: String,
    pub kind: CrewArtifactKind,
    pub uri: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_member_id: Option<String>,
    pub created_at: i64,
}

impl CrewArtifactRef {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("artifactRefs[].artifactId", &self.artifact_id)?;
        require_text("artifactRefs[].uri", &self.uri)?;
        require_text("artifactRefs[].mimeType", &self.mime_type)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunStep {
    pub id: CrewStepId,
    pub run_id: CrewRunId,
    pub member_id: String,
    pub order: u32,
    pub status: CrewRunStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Summaries only — never raw tool traffic, never credentials.
    pub tool_call_summaries: Vec<String>,
    pub artifact_refs: Vec<CrewArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

impl CrewRunStep {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("steps[].id", &self.id)?;
        require_id("steps[].runId", &self.run_id)?;
        require_text("steps[].memberId", &self.member_id)?;
        for artifact in &self.artifact_refs {
            artifact.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunHandoff {
    pub id: String,
    pub from_step_id: CrewStepId,
    pub to_step_id: CrewStepId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub at: i64,
}

impl CrewRunHandoff {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("handoffs[].id", &self.id)?;
        require_id("handoffs[].fromStepId", &self.from_step_id)?;
        require_id("handoffs[].toStepId", &self.to_step_id)
    }
}

/// Immutable configuration captured when the run starts.
///
/// Everything needed to reproduce the run lives here: the resolved crew
/// definition (itself reference-only), the session ids, the *pinned* expert
/// versions, the effective permissions, the model ids, and the original input.
/// A later expert upgrade must NOT change this snapshot — which is why
/// `expert_versions` is a list of concrete pins and never "latest".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunConfigurationSnapshot {
    pub crew_id: CrewId,
    pub crew_definition: CrewDefinition,
    /// memberId → durable session id, for agent members.
    pub session_ids: BTreeMap<String, SessionId>,
    /// Pinned expert versions at capture time. Never a floating version.
    pub expert_versions: Vec<crate::agents::SessionExpertRef>,
    pub effective_permissions: Vec<CrewMemberPermission>,
    /// memberId → model id resolved for that member.
    pub model_ids: BTreeMap<String, String>,
    pub input: String,
    pub captured_at: i64,
}

impl CrewRunConfigurationSnapshot {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("configurationSnapshot.crewId", &self.crew_id)?;
        self.crew_definition.validate()?;
        for expert in &self.expert_versions {
            expert
                .validate()
                .map_err(|err| ProtocolError::invalid_request(format!(
                    "configurationSnapshot.expertVersions: {err}"
                )))?;
        }
        for permission in &self.effective_permissions {
            permission.validate()?;
        }
        Ok(())
    }

    /// The pinned version of `package_id` as of capture time, or the reason
    /// this run cannot execute it.
    ///
    /// Reads the snapshot, never the installed catalog: a historical run must
    /// report the version it actually ran with, not the one that happens to be
    /// installed today.
    pub fn pinned_expert_version(&self, package_id: &str) -> ProtocolResult<&str> {
        self.expert_versions
            .iter()
            .find(|expert| expert.package_id.as_str() == package_id)
            .map(|expert| expert.version.as_str())
            .ok_or_else(|| {
                ProtocolError::invalid_request(format!(
                    "no pinned expert version for {package_id} in run snapshot"
                ))
            })
    }
}

/// Where a paused or failed run can be resumed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunResumePoint {
    pub step_id: CrewStepId,
    pub member_id: String,
    pub order: u32,
    /// Handoffs already completed; a retry resumes after the last of them.
    pub completed_handoff_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRun {
    pub id: CrewRunId,
    pub crew_id: CrewId,
    pub status: CrewRunStatus,
    pub configuration_snapshot: CrewRunConfigurationSnapshot,
    pub steps: Vec<CrewRunStep>,
    pub handoffs: Vec<CrewRunHandoff>,
    pub artifact_refs: Vec<CrewArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_point: Option<CrewRunResumePoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

impl CrewRun {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.id)?;
        require_id("crewId", &self.crew_id)?;
        self.configuration_snapshot.validate()?;
        for step in &self.steps {
            step.validate()?;
        }
        for handoff in &self.handoffs {
            handoff.validate()?;
        }
        for artifact in &self.artifact_refs {
            artifact.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same 12 accepted pairs `crew-contract.test.ts` pins.
    const ACCEPTED: [(CrewRunStatus, CrewRunStatus); 12] = [
        (Queued, Running),
        (Running, WaitingApproval),
        (WaitingApproval, Running),
        (Paused, Running),
        (Running, Completed),
        (Running, Failed),
        (Running, Cancelled),
        (Queued, Cancelled),
        (Running, Paused),
        (WaitingApproval, Paused),
        (WaitingApproval, Cancelled),
        (Paused, Cancelled),
    ];

    #[test]
    fn accepts_the_documented_forward_transitions() {
        for (from, to) in ACCEPTED {
            assert!(
                can_transition_crew_run(from, to),
                "expected {from:?} -> {to:?} to be accepted"
            );
        }
    }

    #[test]
    fn rejects_completed_back_to_running() {
        assert!(!can_transition_crew_run(Completed, Running));
    }

    #[test]
    fn rejects_cancelled_back_to_paused() {
        assert!(!can_transition_crew_run(Cancelled, Paused));
    }

    #[test]
    fn rejects_self_transitions_and_unlisted_pairs() {
        for status in CrewRunStatus::ALL {
            assert!(!can_transition_crew_run(status, status), "{status:?} -> itself");
        }
        assert!(!can_transition_crew_run(Paused, Completed));
        assert!(!can_transition_crew_run(Queued, Completed));
        assert!(!can_transition_crew_run(Queued, WaitingApproval));
        assert!(!can_transition_crew_run(WaitingApproval, Completed));
    }

    #[test]
    fn rejects_every_transition_out_of_a_terminal_state() {
        for terminal in CrewRunStatus::TERMINAL {
            for to in CrewRunStatus::ALL {
                assert!(
                    !can_transition_crew_run(terminal, to),
                    "expected {terminal:?} -> {to:?} to be rejected"
                );
            }
        }
    }

    /// The table is total: every status has exactly one row, and that row's
    /// contents are exactly the accepted set — so the two tables can only agree
    /// if this holds. Comparison is over membership, not declaration order:
    /// `can_transition_crew_run` does not care about the order, and the TS
    /// table declares the same pairs in a different order.
    #[test]
    fn table_is_total_and_matches_the_accepted_set() {
        assert_eq!(CREW_RUN_TRANSITIONS.len(), CrewRunStatus::ALL.len());
        for status in CrewRunStatus::ALL {
            let mut row: Vec<CrewRunStatus> = CREW_RUN_TRANSITIONS
                .iter()
                .find(|(from, _)| *from == status)
                .map(|(_, allowed)| allowed.to_vec())
                .unwrap_or_default();
            let mut expected: Vec<CrewRunStatus> = ACCEPTED
                .iter()
                .filter(|(from, _)| *from == status)
                .map(|(_, to)| *to)
                .collect();
            row.sort();
            expected.sort();
            assert_eq!(row, expected, "row for {status:?}");
        }
    }

    #[test]
    fn a2a_member_uses_the_kebab_free_a2a_wire_string() {
        let member = CrewMember::A2A {
            member_id: "m-remote".into(),
            role_name: "Remote peer".into(),
            reference: A2AMemberRef {
                endpoint_id: A2AEndpointId::new("a2a.peer"),
            },
            enabled: true,
            lead: None,
        };
        let json = serde_json::to_string(&member).unwrap();
        assert!(json.contains("\"kind\":\"a2a\""), "{json}");
        assert_eq!(
            serde_json::from_str::<CrewMember>(&json).unwrap().kind(),
            CrewMemberKind::A2A
        );
    }

    #[test]
    fn agent_member_uses_the_plain_kind_string() {
        let member = CrewMember::Agent {
            member_id: "m-lead".into(),
            role_name: "Lead host".into(),
            reference: AgentMemberRef {
                agent_id: AgentId::new("dh.ling"),
                session_id: Some(SessionId::new("sess-1")),
            },
            enabled: true,
            lead: Some(true),
        };
        let json = serde_json::to_string(&member).unwrap();
        assert!(json.contains("\"kind\":\"agent\""), "{json}");
        // An embedded identity is not representable: the payload only holds ids.
        for forbidden in ["persona", "presetId", "modelId", "avatar", "profile"] {
            assert!(!json.contains(forbidden), "{forbidden} must not appear: {json}");
        }
    }

    #[test]
    fn expert_member_rejects_a_floating_package_version() {
        let member = CrewMember::Expert {
            member_id: "m-ppt".into(),
            role_name: "PPT 大师".into(),
            reference: ExpertMemberRef {
                package_id: ExpertId::new("pkg.ppt-master"),
                package_version: ExpertVersionId::new("latest"),
            },
            enabled: true,
            lead: None,
        };
        assert!(member.validate().is_err());
    }
}
