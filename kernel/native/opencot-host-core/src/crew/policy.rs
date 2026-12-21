// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The effective tool policy of one crew step, and the safety gate in front of
//! its artifacts.
//!
//! This module owns the *resolution*; `opencot-tool-broker` owns the
//! *enforcement*. Splitting them is deliberate and is the whole security
//! argument of this task:
//!
//! ```text
//!   digital-human  ┐
//!   crew           ├─▶ resolve_crew_tool_policy ─▶ CrewToolPolicy ─▶ registered
//!   expert         │        (narrowing only)        (provenance)      for the run
//!   task           ┘                                                   │
//!                                                                    ▼
//!                                            every invoke re-checked in ToolPolicy
//! ```
//!
//! Three properties are structural here rather than in comments:
//!
//! 1. **Narrowing only.** [`resolve_crew_tool_policy`] takes four declarations
//!    and can only remove. A permissive expert cannot widen a restrictive
//!    digital human, because an `allow` is only ever *kept* when no other layer
//!    denied the same dimension.
//! 2. **Provenance survives.** Every dimension keeps the four per-layer inputs
//!    plus the layer that forced the restriction, and the pinned expert's
//!    `{ id, version }` travels with the policy. A run that is inspected a year
//!    later can say *why* a tool was unavailable.
//! 3. **Unspecified grants nothing.** A dimension no layer declared resolves to
//!    [`CrewPolicyDimensionState::Unspecified`], and the broker refuses the
//!    tools mapped to it. An unstated permission is never an implicit grant.
//!
//! The TypeScript file `apps/desktop/src/main/services/crew-policy.ts` resolves
//! the same four layers for the UI. It is a **summary**: it renders lines, it
//! authorises nothing, and it is deliberately more permissive about tools it
//! does not know (the broker refuses them instead — see
//! [`opencot_tool_broker::policy::CrewToolPolicy::denial`]).
//!
//! ## What this host wires today
//!
//! `CrewRunner::new()` installs [`UnresolvedPolicyResolver`] and no member
//! executor, so a native crew run resolves **no** layers and executes no
//! member: every member keeps the deny-by-default record and the broker refuses
//! every invoke. That is a refusal, not a gap — but it also means nothing here
//! reads an agent's `AGENT.md` yet.
//!
//! A future [`CrewPolicyResolver`] would have to answer two questions this
//! module cannot answer for it:
//!
//!   - **which agent** a member is. Identity is `(workspaceId, agentId)`, and a
//!     crew definition carries neither: only [`CrewMember::Agent`]'s optional
//!     `session_id` reaches a workspace.
//!   - **how `tools: none` is spelled.** An agent that declared no tools cannot
//!     be expressed as an empty [`CrewPolicyDeclaration::allowlist`], because an
//!     empty allowlist means *no restriction declared*. A resolver that mapped
//!     one onto the other would widen a self-denying agent into an unrestricted
//!     one. The TypeScript projection carries a separate `denyAll` flag for
//!     exactly this reason; the Rust side has no equivalent yet, so the field
//!     is deliberately absent rather than present-and-ignored.

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use opencot_protocol::crews::{
    CrewArtifactRef, CrewMember, CrewMemberPermission, CrewToolPermissionEffect,
};
use opencot_protocol::ids::ExpertVersionId;
use opencot_protocol::permissions::{PermissionCrewContext, PermissionRequest, PermissionScope};
use opencot_protocol::{ConversationId, RunId};
use opencot_tool_broker::approval::ApprovalRecord;
use opencot_tool_broker::policy::{
    begin_crew_step, clear_crew_run_policy, crew_run_policy, end_crew_step,
    register_crew_run_policy, CrewExpertVersion, CrewPolicyDimension,
    CrewPolicyDimensionProvenance, CrewPolicyDimensionState, CrewPolicyLayer, CrewPolicyLayerInput,
    CrewPolicyListInput, CrewPolicyListProvenance, CrewPolicySource, CrewRunPolicyBinding,
    CrewStepContext, CrewToolPolicy,
};
use serde::{Deserialize, Serialize};

/// Where the host is when it resolves a member's four layers.
///
/// Returning `None` is the honest "this host has not resolved anything yet"
/// answer, and the runner turns it into the same deny-by-default record it has
/// always written. Guessing a permissive layer here would be the one code path
/// that could widen a policy, so the port cannot express one.
pub trait CrewPolicyResolver: Send + Sync {
    fn layers(&self, member: &CrewMember) -> Option<CrewPolicyLayers>;
}

/// The default: nothing is resolved, so every member is deny-by-default.
pub struct UnresolvedPolicyResolver;

impl CrewPolicyResolver for UnresolvedPolicyResolver {
    fn layers(&self, _member: &CrewMember) -> Option<CrewPolicyLayers> {
        None
    }
}

/* -------------------------------------------------------------------------- */
/* Layer declarations                                                          */
/* -------------------------------------------------------------------------- */

/// One layer's declaration. Every field is optional: a layer that says nothing
/// about a dimension abstains instead of denying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewPolicyDeclaration {
    layer: CrewPolicyLayer,
    label: Option<String>,
    package_id: Option<String>,
    version: Option<String>,
    dimensions: BTreeMap<CrewPolicyDimension, bool>,
    allowlist: Vec<String>,
    denylist: Vec<String>,
}

impl CrewPolicyDeclaration {
    pub fn new(layer: CrewPolicyLayer) -> Self {
        Self {
            layer,
            label: None,
            package_id: None,
            version: None,
            dimensions: BTreeMap::new(),
            allowlist: Vec::new(),
            denylist: Vec::new(),
        }
    }

    pub fn layer(&self) -> CrewPolicyLayer {
        self.layer
    }

    /// Record whether one dimension is permitted. This is the only way a
    /// dimension gets an opinion; anything undeclared stays unspecified.
    pub fn dimension(mut self, dimension: CrewPolicyDimension, allowed: bool) -> Self {
        self.dimensions.insert(dimension, allowed);
        self
    }

    pub fn dimensions<I>(mut self, entries: I) -> Self
    where
        I: IntoIterator<Item = (CrewPolicyDimension, bool)>,
    {
        for (dimension, allowed) in entries {
            self.dimensions.insert(dimension, allowed);
        }
        self
    }

    /// Non-empty means "only these tools" — a restriction, not a wish.
    pub fn allowlist<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowlist = unique(names);
        self
    }

    pub fn denylist<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.denylist = unique(names);
        self
    }

    /// The human-facing origin, e.g. a digital human id.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The pinned expert this layer speaks for. A layer without both parts
    /// contributes no expert reference rather than a floating one.
    pub fn expert(mut self, package_id: impl Into<String>, version: impl Into<String>) -> Self {
        self.package_id = Some(package_id.into());
        self.version = Some(version.into());
        self
    }

    pub fn source(&self) -> CrewPolicySource {
        let mut source = CrewPolicySource::layer(self.layer);
        source.label = self.label.clone();
        source.package_id = self.package_id.clone();
        source.version = self.version.clone();
        source
    }

    fn state(&self, dimension: CrewPolicyDimension) -> CrewPolicyDimensionState {
        match self.dimensions.get(&dimension) {
            Some(true) => CrewPolicyDimensionState::Allow,
            Some(false) => CrewPolicyDimensionState::Deny,
            None => CrewPolicyDimensionState::Unspecified,
        }
    }

    fn expert_version(&self) -> Option<CrewExpertVersion> {
        let package_id = self.package_id.as_ref()?;
        let version = self.version.as_ref()?;
        if !ExpertVersionId::new(version).is_valid_pin() {
            // A floating version is not provenance. Recorded as absent, and the
            // policy that is built from it is the narrower one.
            return None;
        }
        Some(CrewExpertVersion::new(package_id.clone(), version.clone()))
    }
}

fn unique<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut out: Vec<String> = names.into_iter().map(Into::into).collect();
    out.sort();
    out.dedup();
    out
}

/// The four layers, in intersection order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewPolicyLayers {
    pub agent: CrewPolicyDeclaration,
    pub crew: CrewPolicyDeclaration,
    pub expert: CrewPolicyDeclaration,
    pub task: CrewPolicyDeclaration,
}

impl CrewPolicyLayers {
    /// Four layers that all abstain. Every dimension resolves to
    /// `Unspecified`, so every mapped tool is refused.
    pub fn abstaining() -> Self {
        Self {
            agent: CrewPolicyDeclaration::new(CrewPolicyLayer::Agent),
            crew: CrewPolicyDeclaration::new(CrewPolicyLayer::Crew),
            expert: CrewPolicyDeclaration::new(CrewPolicyLayer::Expert),
            task: CrewPolicyDeclaration::new(CrewPolicyLayer::Task),
        }
    }

    pub fn agent(self, declaration: CrewPolicyDeclaration) -> Self {
        Self {
            agent: declaration,
            ..self
        }
    }

    pub fn crew(self, declaration: CrewPolicyDeclaration) -> Self {
        Self {
            crew: declaration,
            ..self
        }
    }

    pub fn expert(self, declaration: CrewPolicyDeclaration) -> Self {
        Self {
            expert: declaration,
            ..self
        }
    }

    pub fn task(self, declaration: CrewPolicyDeclaration) -> Self {
        Self {
            task: declaration,
            ..self
        }
    }

    /// The layers in intersection order. Positional, and the order is what
    /// makes "the first layer that denied" a stable answer.
    pub fn ordered(&self) -> [&CrewPolicyDeclaration; 4] {
        [&self.agent, &self.crew, &self.expert, &self.task]
    }
}

/// Resolve the four layers into the one policy the broker enforces.
///
/// Per dimension the rule is *an explicit deny anywhere beats an allow
/// anywhere*; a layer that omits the dimension abstains, and a dimension nobody
/// declared stays `Unspecified`, which the broker refuses. A non-empty
/// allowlist in any layer restricts the result to the intersection of every
/// such list; denylists are unioned. No branch here can add a tool.
pub fn resolve_crew_tool_policy(layers: &CrewPolicyLayers) -> CrewToolPolicy {
    let declarations = layers.ordered();
    let sources: Vec<CrewPolicySource> = declarations
        .iter()
        .map(|declaration| declaration.source())
        .collect();

    let mut dimensions = BTreeMap::new();
    let mut dimension_provenance = Vec::with_capacity(CrewPolicyDimension::ALL.len());
    for dimension in CrewPolicyDimension::ALL {
        let inputs: Vec<CrewPolicyLayerInput> = declarations
            .iter()
            .map(|declaration| CrewPolicyLayerInput {
                source: declaration.source(),
                value: declaration.state(dimension),
            })
            .collect();
        let denier = inputs
            .iter()
            .find(|input| input.value == CrewPolicyDimensionState::Deny);
        let allower = inputs
            .iter()
            .find(|input| input.value == CrewPolicyDimensionState::Allow);
        let effective = if denier.is_some() {
            CrewPolicyDimensionState::Deny
        } else if allower.is_some() {
            CrewPolicyDimensionState::Allow
        } else {
            CrewPolicyDimensionState::Unspecified
        };
        dimensions.insert(dimension, effective);
        dimension_provenance.push(CrewPolicyDimensionProvenance {
            dimension,
            effective,
            restricted_by: denier.map(|input| input.source.clone()),
            inputs,
        });
    }

    let allowlist_inputs: Vec<CrewPolicyListInput> = declarations
        .iter()
        .map(|declaration| CrewPolicyListInput {
            source: declaration.source(),
            declared: declaration.allowlist.clone(),
        })
        .collect();
    let restrictive: Vec<&CrewPolicyListInput> = allowlist_inputs
        .iter()
        .filter(|input| !input.declared.is_empty())
        .collect();
    let allowlist = match restrictive.split_first() {
        None => Vec::new(),
        Some((first, rest)) => first
            .declared
            .iter()
            .filter(|name| rest.iter().all(|other| other.declared.contains(name)))
            .cloned()
            .collect(),
    };

    let denylist_inputs: Vec<CrewPolicyListInput> = declarations
        .iter()
        .map(|declaration| CrewPolicyListInput {
            source: declaration.source(),
            declared: declaration.denylist.clone(),
        })
        .collect();
    let contributors: Vec<&CrewPolicyListInput> = denylist_inputs
        .iter()
        .filter(|input| !input.declared.is_empty())
        .collect();
    let denylist = unique(
        contributors
            .iter()
            .flat_map(|input| input.declared.iter().cloned()),
    );

    let allowlist_provenance = CrewPolicyListProvenance {
        restricted_by: restrictive.first().map(|input| input.source.clone()),
        effective: allowlist.clone(),
        inputs: allowlist_inputs,
    };
    let denylist_provenance = CrewPolicyListProvenance {
        restricted_by: contributors.first().map(|input| input.source.clone()),
        effective: denylist.clone(),
        inputs: denylist_inputs,
    };

    CrewToolPolicy {
        dimensions,
        allowlist,
        denylist,
        sources,
        dimension_provenance,
        allowlist_provenance,
        denylist_provenance,
        expert: layers.expert.expert_version(),
    }
}

/// Project a resolved policy into the snapshot's `CrewMemberPermission`.
///
/// The effects are the broker's verdicts, not the UI twin's, so a historical
/// run records what was *enforced*.
pub fn to_crew_member_permission(
    member_id: &str,
    policy: &CrewToolPolicy,
    tool_names: Option<&[String]>,
) -> CrewMemberPermission {
    let tool_names = match tool_names {
        Some(names) => unique(names.iter().cloned()),
        None => policy.named_tools(),
    };
    let mut effects = BTreeMap::new();
    for name in &tool_names {
        let effect = if policy.allows(name) {
            CrewToolPermissionEffect::Allow
        } else {
            CrewToolPermissionEffect::Deny
        };
        effects.insert(name.clone(), effect);
    }
    CrewMemberPermission {
        member_id: member_id.to_string(),
        tool_names,
        effects,
        sources: policy
            .sources
            .iter()
            .map(CrewPolicySource::describe)
            .collect(),
    }
}

/* -------------------------------------------------------------------------- */
/* The safety gate                                                             */
/* -------------------------------------------------------------------------- */

/// The gate's verdict. Mirrors the TypeScript `SafetyDecision` union's three
/// arms, and carries the same asymmetry: only `pass` finalises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewSafetyDecision {
    Pass,
    NeedsRevision,
    Block,
}

impl CrewSafetyDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::NeedsRevision => "needs_revision",
            Self::Block => "block",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "pass" => Ok(Self::Pass),
            "needs_revision" => Ok(Self::NeedsRevision),
            "block" => Ok(Self::Block),
            other => Err(anyhow!("unknown crew safety decision: {other}")),
        }
    }

    /// The one and only answer to "may this step finalise an artifact".
    ///
    /// `needs_revision` is *not* finalisation: it means the content is publishable
    /// after a rewrite, and a run that may not finalise may not emit.
    pub const fn allows_artifact_emission(self) -> bool {
        matches!(self, Self::Pass)
    }
}

/// A verdict plus why. `diagnostics` are short, reviewable strings — never raw
/// remote frames and never the artifact itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewSafetyVerdict {
    pub decision: CrewSafetyDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

impl CrewSafetyVerdict {
    pub fn pass() -> Self {
        Self {
            decision: CrewSafetyDecision::Pass,
            reason: None,
            diagnostics: Vec::new(),
        }
    }

    pub fn needs_revision(reason: impl Into<String>) -> Self {
        Self {
            decision: CrewSafetyDecision::NeedsRevision,
            reason: Some(reason.into()),
            diagnostics: Vec::new(),
        }
    }

    pub fn block(reason: impl Into<String>) -> Self {
        Self {
            decision: CrewSafetyDecision::Block,
            reason: Some(reason.into()),
            diagnostics: Vec::new(),
        }
    }

    pub fn allows_artifact_emission(&self) -> bool {
        self.decision.allows_artifact_emission()
    }

    /// The event-payload form. Withholding an artifact is always recorded with
    /// a reason, never silently.
    pub fn to_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "decision": self.decision.as_str(),
            "reason": self.reason,
            "diagnostics": self.diagnostics,
        })
    }
}

/// What the gate is asked about. Closed on purpose: the step's identity, its
/// input, and the artifacts it wants to emit.
#[derive(Debug, Clone)]
pub struct CrewSafetyContext {
    pub run_id: String,
    pub step_id: String,
    pub member_id: String,
    pub input: String,
    pub artifact_refs: Vec<CrewArtifactRef>,
}

/// The gate port. The host owns the implementation; the runner never inspects
/// content itself.
pub trait CrewSafetyGate: Send + Sync {
    fn evaluate(&self, context: &CrewSafetyContext) -> CrewSafetyVerdict;
}

/// The fail-closed default: no gate is wired, so nothing finalises.
///
/// `needs_revision` rather than `block` because "no decision" is not a claim
/// that the content is unsafe — it is an absent decision, and the artifacts are
/// withheld with exactly that reason in the log.
pub struct UndecidedSafetyGate;

impl CrewSafetyGate for UndecidedSafetyGate {
    fn evaluate(&self, _context: &CrewSafetyContext) -> CrewSafetyVerdict {
        CrewSafetyVerdict::needs_revision(
            "no content safety gate is wired into this host build; artifacts are withheld \
             until a decision exists",
        )
    }
}

/// What one step may do: the tool policy the broker enforces, plus the gate's
/// verdict on its artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewStepPolicy {
    pub member_id: String,
    pub tool_policy: CrewToolPolicy,
    pub safety: CrewSafetyVerdict,
}

impl CrewStepPolicy {
    pub fn new(
        member_id: impl Into<String>,
        tool_policy: CrewToolPolicy,
        safety: CrewSafetyVerdict,
    ) -> Self {
        Self {
            member_id: member_id.into(),
            tool_policy,
            safety,
        }
    }

    pub fn allows_tool(&self, tool_name: &str) -> bool {
        self.tool_policy.allows(tool_name)
    }

    pub fn allows_artifact_emission(&self) -> bool {
        self.safety.allows_artifact_emission()
    }

    /// The artifacts this step may emit, and the ones it may not.
    pub fn partition_artifacts(
        &self,
        artifact_refs: &[CrewArtifactRef],
    ) -> (Vec<CrewArtifactRef>, Vec<CrewArtifactRef>) {
        partition_artifacts(&self.safety, artifact_refs)
    }
}

/// Split a step's artifacts into the ones the verdict permits and the ones it
/// withholds. `pass` emits everything; `needs_revision` and `block` emit
/// nothing. The withheld list is returned rather than discarded so the runner
/// can record *what* was suppressed and why.
pub fn partition_artifacts(
    safety: &CrewSafetyVerdict,
    artifact_refs: &[CrewArtifactRef],
) -> (Vec<CrewArtifactRef>, Vec<CrewArtifactRef>) {
    if safety.allows_artifact_emission() {
        (artifact_refs.to_vec(), Vec::new())
    } else {
        (Vec::new(), artifact_refs.to_vec())
    }
}

/* -------------------------------------------------------------------------- */
/* Run registration — the hand-off to the broker                               */
/* -------------------------------------------------------------------------- */

/// Register a run's per-member policies with the broker.
///
/// Only members whose four layers resolved appear in the map. An absent member
/// is denied at the broker, which is why "unresolved" and "permissive" cannot be
/// confused for one another.
pub fn register_run(
    run_id: &str,
    crew_id: &str,
    member_policies: BTreeMap<String, CrewToolPolicy>,
    now_ms: i64,
) -> Result<()> {
    register_crew_run_policy(
        run_id,
        CrewRunPolicyBinding {
            crew_id: crew_id.to_string(),
            run_id: run_id.to_string(),
            member_policies,
            current_step: None,
            registered_at_ms: now_ms,
        },
    )
    .map_err(|error| anyhow!(error))
}

/// Mark the step a run is executing, with the member identity an approval must
/// be correlated to.
pub fn begin_step(
    run_id: &str,
    step_id: &str,
    member: &CrewMember,
    pinned_expert_version: Option<&str>,
) -> Result<()> {
    let member_id = member.member_id().to_string();
    let context = match member {
        CrewMember::Agent { reference, .. } => CrewStepContext {
            step_id: step_id.to_string(),
            member_id,
            member_kind: "agent".to_string(),
            agent_id: Some(reference.agent_id.as_str().to_string()),
            expert: None,
            endpoint_id: None,
        },
        CrewMember::Expert { reference, .. } => CrewStepContext {
            step_id: step_id.to_string(),
            member_id,
            member_kind: "expert".to_string(),
            agent_id: None,
            expert: pinned_expert_version
                .filter(|version| ExpertVersionId::new(*version).is_valid_pin())
                .map(|version| {
                    CrewExpertVersion::new(reference.package_id.as_str().to_string(), version)
                }),
            endpoint_id: None,
        },
        CrewMember::A2A { reference, .. } => CrewStepContext {
            step_id: step_id.to_string(),
            member_id,
            member_kind: "a2a".to_string(),
            agent_id: None,
            expert: None,
            endpoint_id: Some(reference.endpoint_id.as_str().to_string()),
        },
    };
    begin_crew_step(run_id, context).map_err(|error| anyhow!(error))
}

/// End the step in flight, so a run that is between steps, paused or being
/// recovered grants nothing.
pub fn end_step(run_id: &str, step_id: &str) {
    end_crew_step(run_id, step_id);
}

/// Forget a run. Called when it reaches a terminal status.
pub fn clear_run(run_id: &str) {
    clear_crew_run_policy(run_id);
}

/// The policy registered for one member of one run, if any.
pub fn member_policy(run_id: &str, member_id: &str) -> Option<CrewToolPolicy> {
    let binding = crew_run_policy(run_id)?;
    binding.member_policies.get(member_id).cloned()
}

/// The permission scope a tool sits behind, for the wire-level permission
/// request. Derived from the tool→dimension table the broker enforces, so the
/// request a human answers and the check the broker runs cannot drift.
pub fn permission_scope_for_tool(tool_name: &str) -> PermissionScope {
    use opencot_tool_broker::policy::dimension_for_tool;
    use CrewPolicyDimension as Dimension;
    match dimension_for_tool(tool_name) {
        Some(Dimension::BashExecution) => PermissionScope::RunShell,
        Some(Dimension::FileRead) => PermissionScope::ReadFile,
        Some(Dimension::WebSearch) | Some(Dimension::NetworkAccess) => {
            PermissionScope::NetworkEgress
        }
        Some(Dimension::SchedulerCreate) | Some(Dimension::ChannelPush) => {
            PermissionScope::EditWorkingSet
        }
        // An unmapped tool has no dimension, and the broker refuses it anyway;
        // `Other` is the honest catch-all rather than a guess at a scope.
        None => PermissionScope::Other,
    }
}

/// Project a correlated approval into the protocol permission request the UI
/// answers.
///
/// Refused for a record with no crew context: an ordinary agent approval is not
/// a crew approval, and inventing a run/step/member for it would be a lie the
/// UI would render as fact.
pub fn permission_request_for(
    record: &ApprovalRecord,
    conversation_id: &str,
    run_id: RunId,
    requested_at_ms: i64,
) -> Result<PermissionRequest> {
    let crew = record
        .crew
        .as_ref()
        .ok_or_else(|| anyhow!("approval {} is not a crew approval", record.operation_id))?;
    let step_id = crew
        .step_id
        .clone()
        .ok_or_else(|| anyhow!("crew approval {} has no step", record.operation_id))?;
    let reason = format!(
        "Approve tool {} for crew {} step {} (member {})",
        crew.tool_name, crew.crew_id, step_id, crew.member_id
    );
    let request = PermissionRequest {
        operation_id: record.operation_id.clone(),
        conversation_id: ConversationId::new(conversation_id),
        run_id,
        scope: permission_scope_for_tool(&crew.tool_name),
        reason,
        tool_invocation: Some(record.invocation_id.clone()),
        requested_at_ms,
        crew: Some(PermissionCrewContext {
            crew_id: crew.crew_id.clone(),
            run_id: crew.run_id.clone(),
            step_id,
            member_id: crew.member_id.clone(),
            member_kind: crew.member_kind.clone(),
            expert_id: crew.expert.as_ref().map(|expert| expert.package_id.clone()),
            expert_version: crew.expert.as_ref().map(|expert| expert.version.clone()),
            tool_name: crew.tool_name.clone(),
        }),
    };
    request.validate().map_err(|error| anyhow!(error))?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The crew policy registry is process-global, and several cases clear it
    /// before they start. Concurrent cases then wipe each other's
    /// registration and fail as "no registered policy" — a real error shape
    /// caused by the scheduler rather than by the code. One function at a
    /// time is enough; these are microseconds each.
    fn crew_registry_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    use opencot_protocol::crews::{AgentMemberRef, ExpertMemberRef};
    use opencot_protocol::ids::{AgentId, ExpertId};

    fn allowing(dimensions: &[CrewPolicyDimension]) -> CrewPolicyDeclaration {
        CrewPolicyDeclaration::new(CrewPolicyLayer::Crew)
            .dimensions(dimensions.iter().map(|dimension| (*dimension, true)))
    }

    #[test]
    fn a_permissive_expert_cannot_widen_a_restrictive_agent() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Agent)
                    .label("mh-001")
                    .dimension(CrewPolicyDimension::NetworkAccess, false)
                    .dimension(CrewPolicyDimension::BashExecution, false),
            )
            .crew(allowing(&CrewPolicyDimension::ALL))
            .expert(CrewPolicyDeclaration::new(CrewPolicyLayer::Expert).expert("pkg.ppt", "1.0.0"))
            .task(allowing(&CrewPolicyDimension::ALL));
        let policy = resolve_crew_tool_policy(&layers);
        assert_eq!(
            policy.state(CrewPolicyDimension::NetworkAccess),
            CrewPolicyDimensionState::Deny
        );
        assert!(!policy.allows("github_repo"));
        assert!(!policy.allows("run_in_terminal"));
        assert!(policy.allows("fetch_webpage"));
    }

    #[test]
    fn a_restrictive_expert_narrows_a_permissive_agent() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(allowing(&CrewPolicyDimension::ALL))
            .expert(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Expert)
                    .expert("pkg.ppt", "1.0.0")
                    .denylist(["run_in_terminal", "run_tests"]),
            );
        let policy = resolve_crew_tool_policy(&layers);
        assert!(policy.allows("fetch_webpage"));
        assert!(!policy.allows("run_in_terminal"));
        let denial = policy.denial("run_tests").expect("denied");
        assert_eq!(
            denial.restricted_by.map(|source| source.layer),
            Some(CrewPolicyLayer::Expert)
        );
    }

    #[test]
    fn an_explicit_deny_in_any_layer_wins_over_every_other_allow() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(allowing(&[CrewPolicyDimension::FileRead]))
            .crew(allowing(&[CrewPolicyDimension::FileRead]))
            .task(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Task)
                    .dimension(CrewPolicyDimension::FileRead, false),
            );
        let policy = resolve_crew_tool_policy(&layers);
        let provenance = policy
            .dimension_provenance
            .iter()
            .find(|entry| entry.dimension == CrewPolicyDimension::FileRead)
            .expect("provenance");
        assert_eq!(provenance.effective, CrewPolicyDimensionState::Deny);
        assert_eq!(
            provenance.restricted_by.as_ref().map(|source| source.layer),
            Some(CrewPolicyLayer::Task)
        );
    }

    #[test]
    fn an_unspecified_dimension_grants_nothing() {
        let policy = resolve_crew_tool_policy(&CrewPolicyLayers::abstaining());
        for dimension in CrewPolicyDimension::ALL {
            assert_eq!(
                policy.state(dimension),
                CrewPolicyDimensionState::Unspecified,
                "{dimension:?}"
            );
        }
        assert!(!policy.allows("run_in_terminal"));
    }

    #[test]
    fn a_non_empty_allowlist_restricts_every_other_layer() {
        let layers = CrewPolicyLayers::abstaining()
            .crew(allowing(&CrewPolicyDimension::ALL))
            .expert(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Expert)
                    .allowlist(["fetch_webpage", "read_file"]),
            );
        let policy = resolve_crew_tool_policy(&layers);
        assert_eq!(policy.allowlist, vec!["fetch_webpage", "read_file"]);
        assert!(policy.allows("fetch_webpage"));
        assert!(!policy.allows("run_in_terminal"));
    }

    #[test]
    fn allowlists_intersect_and_an_empty_one_restricts_nothing() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Agent)
                    .allowlist(["read_file", "fetch_webpage"]),
            )
            .expert(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Expert)
                    .allowlist(["read_file", "web_search"]),
            );
        let policy = resolve_crew_tool_policy(&layers);
        assert_eq!(policy.allowlist, vec!["read_file"]);
        assert_eq!(
            policy
                .allowlist_provenance
                .restricted_by
                .as_ref()
                .map(|s| s.layer),
            Some(CrewPolicyLayer::Agent)
        );
        // No layer declared one: empty means "no allowlist restriction".
        let none = resolve_crew_tool_policy(&CrewPolicyLayers::abstaining());
        assert!(none.allowlist.is_empty());
        assert!(none.allowlist_provenance.restricted_by.is_none());
    }

    #[test]
    fn denylists_union_across_layers() {
        let layers = CrewPolicyLayers::abstaining()
            .crew(CrewPolicyDeclaration::new(CrewPolicyLayer::Crew).denylist(["run_tests"]))
            .expert(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Expert)
                    .expert("pkg.ppt", "1.0.0")
                    .denylist(["run_in_terminal", "run_tests"]),
            )
            .task(CrewPolicyDeclaration::new(CrewPolicyLayer::Task).denylist(["push_channel"]));
        let policy = resolve_crew_tool_policy(&layers);
        assert_eq!(
            policy.denylist,
            vec!["push_channel", "run_in_terminal", "run_tests"]
        );
        assert_eq!(
            policy
                .denylist_provenance
                .restricted_by
                .as_ref()
                .map(|s| s.layer),
            Some(CrewPolicyLayer::Crew)
        );
        assert_eq!(policy.denylist_provenance.inputs.len(), 4);
    }

    #[test]
    fn a_denylist_entry_beats_an_allowlist_entry() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Agent)
                    .allowlist(["run_in_terminal"]),
            )
            .crew(allowing(&[CrewPolicyDimension::BashExecution]))
            .task(CrewPolicyDeclaration::new(CrewPolicyLayer::Task).denylist(["run_in_terminal"]));
        let policy = resolve_crew_tool_policy(&layers);
        assert_eq!(
            policy.state(CrewPolicyDimension::BashExecution),
            CrewPolicyDimensionState::Allow
        );
        assert!(!policy.allows("run_in_terminal"));
    }

    #[test]
    fn provenance_records_the_forcing_layer_and_the_pinned_expert() {
        let layers = CrewPolicyLayers::abstaining()
            .agent(
                CrewPolicyDeclaration::new(CrewPolicyLayer::Agent)
                    .label("mh-001")
                    .dimension(CrewPolicyDimension::WebSearch, false),
            )
            .crew(allowing(&[CrewPolicyDimension::WebSearch]))
            .expert(CrewPolicyDeclaration::new(CrewPolicyLayer::Expert).expert("pkg.ppt", "1.0.0"));
        let policy = resolve_crew_tool_policy(&layers);
        let provenance = policy
            .dimension_provenance
            .iter()
            .find(|entry| entry.dimension == CrewPolicyDimension::WebSearch)
            .expect("provenance");
        assert_eq!(
            provenance
                .inputs
                .iter()
                .map(|input| (input.source.layer, input.value))
                .collect::<Vec<_>>(),
            vec![
                (
                    CrewPolicyLayer::Agent,
                    CrewPolicyDimensionState::Deny
                ),
                (CrewPolicyLayer::Crew, CrewPolicyDimensionState::Allow),
                (
                    CrewPolicyLayer::Expert,
                    CrewPolicyDimensionState::Unspecified
                ),
                (CrewPolicyLayer::Task, CrewPolicyDimensionState::Unspecified),
            ]
        );
        assert_eq!(
            provenance
                .restricted_by
                .as_ref()
                .and_then(|s| s.label.as_deref()),
            Some("mh-001")
        );
        assert_eq!(
            policy.expert,
            Some(CrewExpertVersion::new("pkg.ppt", "1.0.0"))
        );
        assert_eq!(
            policy
                .sources
                .iter()
                .map(|source| source.layer.as_str())
                .collect::<Vec<_>>(),
            vec!["agent", "crew", "expert", "task"]
        );
    }

    #[test]
    fn a_floating_expert_version_is_not_recorded() {
        let layers = CrewPolicyLayers::abstaining().expert(
            CrewPolicyDeclaration::new(CrewPolicyLayer::Expert).expert("pkg.ppt", "latest"),
        );
        assert!(resolve_crew_tool_policy(&layers).expert.is_none());
    }

    #[test]
    fn the_snapshot_projection_records_the_enforced_verdicts() {
        let layers = CrewPolicyLayers::abstaining().agent(
            CrewPolicyDeclaration::new(CrewPolicyLayer::Agent)
                .label("mh-001")
                .dimension(CrewPolicyDimension::NetworkAccess, false),
        );
        let policy = resolve_crew_tool_policy(&layers);
        let permission = to_crew_member_permission(
            "m-ppt",
            &policy,
            Some(&["fetch_webpage".to_string(), "no_such_tool".to_string()]),
        );
        assert_eq!(
            permission.effects["fetch_webpage"],
            CrewToolPermissionEffect::Deny
        );
        assert_eq!(
            permission.effects["no_such_tool"],
            CrewToolPermissionEffect::Deny
        );
        assert!(permission
            .sources
            .iter()
            .any(|source| source.contains("mh-001")));
    }

    #[test]
    fn only_a_clean_pass_may_emit_an_artifact() {
        for (verdict, expected) in [
            (CrewSafetyVerdict::pass(), true),
            (CrewSafetyVerdict::needs_revision("rewrite"), false),
            (CrewSafetyVerdict::block("unsafe"), false),
        ] {
            let step = CrewStepPolicy::new("m-1", CrewToolPolicy::default(), verdict);
            assert_eq!(step.allows_artifact_emission(), expected);
        }
        assert_eq!(
            CrewSafetyDecision::parse("needs_revision").unwrap(),
            CrewSafetyDecision::NeedsRevision
        );
        assert!(CrewSafetyDecision::parse("allow").is_err());
    }

    #[test]
    fn withheld_artifacts_are_reported_not_dropped() {
        let artifacts = vec![CrewArtifactRef {
            artifact_id: "a-1".into(),
            kind: opencot_protocol::crews::CrewArtifactKind::Markdown,
            uri: "opencot://workspace/deck.md".into(),
            mime_type: "text/markdown".into(),
            source_member_id: Some("m-1".into()),
            created_at: 0,
        }];
        let blocked = CrewStepPolicy::new(
            "m-1",
            CrewToolPolicy::default(),
            CrewSafetyVerdict::block("unsafe"),
        );
        let (emitted, withheld) = blocked.partition_artifacts(&artifacts);
        assert!(emitted.is_empty());
        assert_eq!(withheld.len(), 1);
        let passed =
            CrewStepPolicy::new("m-1", CrewToolPolicy::default(), CrewSafetyVerdict::pass());
        let (emitted, withheld) = passed.partition_artifacts(&artifacts);
        assert_eq!(emitted.len(), 1);
        assert!(withheld.is_empty());
    }

    #[test]
    fn the_undecided_gate_withholds() {
        let gate = UndecidedSafetyGate;
        let verdict = gate.evaluate(&CrewSafetyContext {
            run_id: "run-1".into(),
            step_id: "step-1".into(),
            member_id: "m-1".into(),
            input: "text".into(),
            artifact_refs: Vec::new(),
        });
        assert_eq!(verdict.decision, CrewSafetyDecision::NeedsRevision);
        assert!(!verdict.allows_artifact_emission());
    }

    #[test]
    fn a_step_registration_names_the_member_and_its_pinned_expert() {
        let _registry = crew_registry_guard();
        opencot_tool_broker::policy::clear_all_crew_run_policies();
        let mut policies = BTreeMap::new();
        policies.insert(
            "m-ppt".to_string(),
            resolve_crew_tool_policy(&CrewPolicyLayers::abstaining()),
        );
        register_run("crew-run-1", "crew-1", policies, 42).unwrap();
        let member = CrewMember::Expert {
            member_id: "m-ppt".into(),
            role_name: "PPT 大师".into(),
            reference: ExpertMemberRef {
                package_id: ExpertId::new("pkg.ppt"),
                package_version: ExpertVersionId::new("1.0.0"),
            },
            enabled: true,
            lead: None,
        };
        begin_step("crew-run-1", "step-2", &member, Some("1.0.0")).unwrap();
        let binding = opencot_tool_broker::policy::crew_run_policy("crew-run-1").unwrap();
        let step = binding.current_step.clone().expect("step");
        assert_eq!(step.member_kind, "expert");
        assert_eq!(
            step.expert,
            Some(CrewExpertVersion::new("pkg.ppt", "1.0.0"))
        );
        let context = binding.approval_context("fetch_webpage").expect("context");
        assert_eq!(context.step_id.as_deref(), Some("step-2"));
        assert_eq!(context.tool_name, "fetch_webpage");
        end_step("crew-run-1", "step-2");
        clear_run("crew-run-1");
        assert!(opencot_tool_broker::policy::crew_run_policy("crew-run-1").is_none());
    }

    #[test]
    fn an_agent_step_names_the_agent() {
        let _registry = crew_registry_guard();
        opencot_tool_broker::policy::clear_all_crew_run_policies();
        register_run("crew-run-2", "crew-1", BTreeMap::new(), 0).unwrap();
        let member = CrewMember::Agent {
            member_id: "m-lead".into(),
            role_name: "Lead".into(),
            reference: AgentMemberRef {
                agent_id: AgentId::new("agent.reviewer"),
                session_id: None,
            },
            enabled: true,
            lead: Some(true),
        };
        begin_step("crew-run-2", "step-1", &member, None).unwrap();
        let binding = opencot_tool_broker::policy::crew_run_policy("crew-run-2").unwrap();
        let step = binding.current_step.clone().expect("step");
        assert_eq!(step.member_kind, "agent");
        assert_eq!(step.agent_id.as_deref(), Some("agent.reviewer"));
        // No resolved policy for this member, so the broker refuses everything.
        assert!(binding.active_policy().is_none());
        clear_run("crew-run-2");
    }

    #[test]
    fn a_tool_scope_follows_the_enforced_dimension() {
        assert_eq!(
            permission_scope_for_tool("run_in_terminal"),
            PermissionScope::RunShell
        );
        assert_eq!(
            permission_scope_for_tool("read_file"),
            PermissionScope::ReadFile
        );
        assert_eq!(
            permission_scope_for_tool("fetch_webpage"),
            PermissionScope::NetworkEgress
        );
        assert_eq!(
            permission_scope_for_tool("no_such_tool"),
            PermissionScope::Other
        );
    }
}
