// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Broker-side tool policy.
//!
//! Two things live here and they are deliberately not the same thing:
//!
//! * [`ToolPermissions`] / [`ToolPolicy`] — the *capability* check every
//!   invocation already went through: can this caller reach a tool that needs
//!   these capabilities at all.
//! * The **crew policy** below — the resolved
//!   `agent ∩ crew ∩ expert ∩ task` record that the host registers when
//!   a crew run is created, and that [`ToolPolicy::allows_in_scope`] re-checks
//!   on *every* invoke.
//!
//! ## The broker is the boundary, not the caller's claim
//!
//! A caller supplies an [`InvocationScope`] and can put anything in it, so a
//! scope-borne policy would be a request, not a boundary: a caller that wrote
//! `ToolPermissions::all()` into its own scope would widen its own access. The
//! effective crew policy is therefore **registered by the host** in the
//! process-wide [`CREW_RUN_POLICIES`] registry and looked up by run id here, and
//! a run that is registered but has no active step grants **nothing**.
//!
//! The TypeScript twin (`apps/desktop/src/main/services/crew-policy.ts`) is a
//! UI summary of the same four layers. It is display-only: it never authorises
//! anything, and the broker is deliberately *stricter* than it (see
//! [`CrewToolPolicy::denial`]).

use crate::approval::CrewApprovalContext;
use crate::definition::{ToolCapability, ToolDefinition, ToolRequirements};
use crate::invocation::InvocationScope;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{OnceLock, RwLock};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPermissions {
    pub capabilities: BTreeSet<ToolCapability>,
}

impl ToolPermissions {
    pub fn none() -> Self {
        Self {
            capabilities: BTreeSet::new(),
        }
    }

    pub fn all() -> Self {
        Self {
            capabilities: [
                ToolCapability::Read,
                ToolCapability::Write,
                ToolCapability::Execute,
                ToolCapability::Network,
            ]
            .into_iter()
            .collect(),
        }
    }

    pub fn for_capability(capability: ToolCapability) -> Self {
        Self {
            capabilities: [capability].into_iter().collect(),
        }
    }

    pub fn allow(mut self, capability: ToolCapability) -> Self {
        self.capabilities.insert(capability);
        self
    }

    /// Parse a capability list (the canonical lowercase string form —
    /// `"read"`, `"write"`, `"execute"`, `"network"`) into a
    /// [`ToolPermissions`]. Unknown / blank names are silently dropped
    /// (the caller — agent-core's `intent_permissions_to_capabilities`
    /// — only emits known names, and the host-core wrapper is the
    /// authoritative place to log or reject unexpected ones).
    ///
    /// The output ordering follows the canonical scheme used by
    /// `BTreeSet<ToolCapability>` — `Read < Write < Execute < Network`
    /// — independent of the input slice order. Duplicate names are
    /// collapsed by the `BTreeSet`.
    pub fn from_capability_names(names: &[String]) -> Self {
        let mut out = Self::none();
        for name in names {
            match name.as_str() {
                "read" => {
                    out.capabilities.insert(ToolCapability::Read);
                }
                "write" => {
                    out.capabilities.insert(ToolCapability::Write);
                }
                "execute" => {
                    out.capabilities.insert(ToolCapability::Execute);
                }
                "network" => {
                    out.capabilities.insert(ToolCapability::Network);
                }
                // Unknown names are dropped on purpose — the projection
                // is a closed set (four booleans), and any drift
                // indicates an upstream bug we want to surface loudly
                // rather than silently widening permissions.
                _ => {}
            }
        }
        out
    }

    pub fn allows(&self, requirements: &ToolRequirements) -> bool {
        requirements
            .capabilities
            .iter()
            .all(|capability| self.capabilities.contains(capability))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ToolPolicy;

impl ToolPolicy {
    pub fn allows(&self, definition: &ToolDefinition) -> bool {
        definition.plugin_id.is_none() && definition.generation.is_none()
    }

    pub fn allows_in_scope(&self, definition: &ToolDefinition, scope: &InvocationScope) -> bool {
        if let (Some(expected), Some(actual)) = (&definition.plugin_id, &scope.plugin_id) {
            if expected != actual {
                return false;
            }
        }
        if !scope.allows(&definition.requirements()) {
            return false;
        }
        // The crew re-check is last on purpose: capability denial is the
        // coarser answer and the crew policy is the one that has to be
        // re-evaluated on every single invoke, including the one that runs
        // after an approval was granted.
        self.allows_crew_run(definition, scope)
    }

    /// The broker-side crew re-check.
    ///
    /// `true` when the invocation is not part of a registered crew run, or when
    /// the tool survives the run's effective policy. `false` for a tool the
    /// run's policy denies — *including* when the caller put
    /// [`ToolPermissions::all`] in its own scope, which is the whole point:
    /// a caller's claim is not an authorisation.
    pub fn allows_crew_run(&self, definition: &ToolDefinition, scope: &InvocationScope) -> bool {
        self.crew_run_denial(definition, scope).is_none()
    }

    /// Why the crew policy refused this invoke, with the layer that forced it.
    /// `None` when the invoke is allowed. The host logs this; the denial
    /// itself is reported as [`crate::error::ToolError::PermissionDenied`].
    pub fn crew_run_denial(
        &self,
        definition: &ToolDefinition,
        scope: &InvocationScope,
    ) -> Option<CrewToolDenial> {
        let run_id = scope.run_id.as_deref()?;
        // A run id nobody registered is not a crew invoke, so the ordinary
        // capability check stands. A *registered* run is always a crew invoke.
        let binding = crew_run_policy(run_id)?;
        match binding.active_policy() {
            Some(policy) => policy.denial(&definition.name),
            // Registered but idle: between steps, paused, or being recovered.
            // None of those may spend a tool, so this is a refusal and not a
            // fall-through to "no policy applies".
            None => Some(CrewToolDenial {
                tool_name: definition.name.clone(),
                reason: "the crew run has no member executing a step right now, so it holds no \
                         tool permission"
                    .to_string(),
                restricted_by: None,
            }),
        }
    }
}

/* -------------------------------------------------------------------------- */
/* Crew policy: the resolved four-layer record                                 */
/* -------------------------------------------------------------------------- */

/// The four permission layers, in intersection order.
///
/// The order is positional: a host resolves them agent → crew → expert → task,
/// and `agent` is the first layer whose `deny` is reported as the forcing layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrewPolicyLayer {
    Agent,
    Crew,
    Expert,
    Task,
}

impl CrewPolicyLayer {
    /// Declaration order, which is also intersection order.
    pub const ALL: [Self; 4] = [Self::Agent, Self::Crew, Self::Expert, Self::Task];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Crew => "crew",
            Self::Expert => "expert",
            Self::Task => "task",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|layer| layer.as_str() == value)
    }
}

/// The permission dimensions a crew step is resolved over.
///
/// A dimension is a *category of side effect*, not a tool. Keeping the two
/// apart is what lets the tool→dimension table in
/// [`TOOL_DIMENSION_BY_NAME`] stay explicit: a tool nobody mapped is not
/// silently placed in a category by guessing at its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CrewPolicyDimension {
    WebSearch,
    FileRead,
    BashExecution,
    NetworkAccess,
    SchedulerCreate,
    ChannelPush,
}

impl CrewPolicyDimension {
    /// Declaration order, which is also the order provenance is reported in.
    pub const ALL: [Self; 6] = [
        Self::WebSearch,
        Self::FileRead,
        Self::BashExecution,
        Self::NetworkAccess,
        Self::SchedulerCreate,
        Self::ChannelPush,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebSearch => "webSearch",
            Self::FileRead => "fileRead",
            Self::BashExecution => "bashExecution",
            Self::NetworkAccess => "networkAccess",
            Self::SchedulerCreate => "schedulerCreate",
            Self::ChannelPush => "channelPush",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.as_str() == value)
    }
}

/// What the intersection concluded about one dimension.
///
/// `Unspecified` is a first-class verdict, not a gap: no layer had an opinion,
/// and an unstated permission is never an implicit grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CrewPolicyDimensionState {
    Allow,
    Deny,
    Unspecified,
}

/// One layer's origin. `package_id` / `version` are the pinned expert reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewPolicySource {
    pub layer: CrewPolicyLayer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl CrewPolicySource {
    pub fn layer(layer: CrewPolicyLayer) -> Self {
        Self {
            layer,
            label: None,
            package_id: None,
            version: None,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        let label = label.into();
        self.label = Some(label);
        self
    }

    pub fn with_expert(
        mut self,
        package_id: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        self.package_id = Some(package_id.into());
        self.version = Some(version.into());
        self
    }

    /// `crew pkg@version`, or the layer name on its own. Stable and
    /// deterministic so the same policy always renders the same line.
    pub fn describe(&self) -> String {
        match (&self.package_id, &self.version) {
            (Some(package), Some(version)) => {
                format!("{} {package}@{version}", self.layer.as_str())
            }
            (Some(package), None) => format!("{} {package}", self.layer.as_str()),
            (None, _) => match &self.label {
                Some(label) => format!("{} {label}", self.layer.as_str()),
                None => self.layer.as_str().to_string(),
            },
        }
    }
}

/// What one layer said about one dimension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewPolicyLayerInput {
    pub source: CrewPolicySource,
    pub value: CrewPolicyDimensionState,
}

/// Why a dimension ended up where it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewPolicyDimensionProvenance {
    pub dimension: CrewPolicyDimension,
    pub effective: CrewPolicyDimensionState,
    /// One entry per layer, in [`CrewPolicyLayer::ALL`] order.
    pub inputs: Vec<CrewPolicyLayerInput>,
    /// The first layer that denied — the one that forced the restriction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted_by: Option<CrewPolicySource>,
}

/// What one layer declared for a tool list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewPolicyListInput {
    pub source: CrewPolicySource,
    pub declared: Vec<String>,
}

/// What a tool list resolved to, and who narrowed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewPolicyListProvenance {
    pub effective: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted_by: Option<CrewPolicySource>,
    pub inputs: Vec<CrewPolicyListInput>,
}

/// The pinned expert behind an effective policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewExpertVersion {
    /// The expert package id — `ExpertId` on the wire, called `packageId` by
    /// the TypeScript twin.
    pub package_id: String,
    /// A concrete version. Never "latest": a historical run must stay
    /// reproducible.
    pub version: String,
}

impl CrewExpertVersion {
    pub fn new(package_id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            package_id: package_id.into(),
            version: version.into(),
        }
    }

    pub fn is_pinned(&self) -> bool {
        !self.version.trim().is_empty() && self.version.trim() != "latest"
    }
}

/// Why one tool was refused, and which layer forced the refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewToolDenial {
    pub tool_name: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted_by: Option<CrewPolicySource>,
}

/// The resolved `agent ∩ crew ∩ expert ∩ task` policy for one member.
///
/// Produced by the host (`opencot-host-core::crew::policy`), registered for the
/// run, stored in the run snapshot, and **enforced by this crate** on every
/// invoke. It narrows only: there is no constructor here that can add a tool to
/// an existing policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewToolPolicy {
    pub dimensions: BTreeMap<CrewPolicyDimension, CrewPolicyDimensionState>,
    /// Non-empty means "only these tools". Empty means *no allowlist
    /// restriction*, which is not the same as "nothing is allowed".
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// The union of every layer's denylist.
    #[serde(default)]
    pub denylist: Vec<String>,
    /// All four layers, in intersection order.
    #[serde(default)]
    pub sources: Vec<CrewPolicySource>,
    #[serde(default)]
    pub dimension_provenance: Vec<CrewPolicyDimensionProvenance>,
    #[serde(default)]
    pub allowlist_provenance: CrewPolicyListProvenance,
    #[serde(default)]
    pub denylist_provenance: CrewPolicyListProvenance,
    /// The pinned expert package, when the expert layer declared one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<CrewExpertVersion>,
}

impl Default for CrewPolicyListProvenance {
    fn default() -> Self {
        Self {
            effective: Vec::new(),
            restricted_by: None,
            inputs: Vec::new(),
        }
    }
}

impl CrewToolPolicy {
    /// The resolved state of one dimension, `Unspecified` when no layer spoke
    /// about it.
    pub fn state(&self, dimension: CrewPolicyDimension) -> CrewPolicyDimensionState {
        self.dimensions
            .get(&dimension)
            .copied()
            .unwrap_or(CrewPolicyDimensionState::Unspecified)
    }

    /// Whether the policy allows the tool at all, ignoring whether a human
    /// still has to approve it.
    pub fn allows(&self, tool_name: &str) -> bool {
        self.denial(tool_name).is_none()
    }

    /// The refusal, with the forcing layer, or `None` when the tool survives.
    ///
    /// Order matters and is the reason the broker is stricter than the
    /// TypeScript summary:
    ///
    /// 1. the unioned denylist,
    /// 2. a non-empty allowlist the tool is not in,
    /// 3. the tool's dimension — which must be *explicitly* `allow`,
    /// 4. a tool no dimension maps to is **refused**. A name nobody classified
    ///    is not evidence that the tool is harmless, so an unmapped tool
    ///    cannot slip past a policy that was never told about it. The UI twin
    ///    answers "the lists did not mention it" because a summary is allowed
    ///    to be optimistic; a boundary is not.
    pub fn denial(&self, tool_name: &str) -> Option<CrewToolDenial> {
        if self.denylist.iter().any(|name| name == tool_name) {
            return Some(denial(
                tool_name,
                "the tool is on the unioned denylist",
                self.denylist_provenance.restricted_by.clone(),
            ));
        }
        if !self.allowlist.is_empty() && !self.allowlist.iter().any(|name| name == tool_name) {
            return Some(denial(
                tool_name,
                "a declared allowlist restricts this tool set and the tool is not in it",
                self.allowlist_provenance.restricted_by.clone(),
            ));
        }
        let Some(dimension) = dimension_for_tool(tool_name) else {
            return Some(denial(
                tool_name,
                "no permission dimension maps this tool; an unmapped tool is refused, \
                 because a policy that was never told about a tool cannot allow it",
                None,
            ));
        };
        match self.state(dimension) {
            CrewPolicyDimensionState::Allow => None,
            CrewPolicyDimensionState::Deny => Some(denial(
                tool_name,
                "a layer explicitly denied this permission dimension",
                self.dimension_provenance
                    .iter()
                    .find(|entry| entry.dimension == dimension)
                    .and_then(|entry| entry.restricted_by.clone()),
            )),
            CrewPolicyDimensionState::Unspecified => Some(denial(
                tool_name,
                "no layer declared this permission dimension; an unspecified dimension grants nothing",
                None,
            )),
        }
    }

    /// The names this policy talks about: the two lists plus every table tool
    /// whose dimension the policy has an opinion about. Used to build the
    /// snapshot's `toolNames`, which has to be explainable without the table.
    pub fn named_tools(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .allowlist
            .iter()
            .chain(self.denylist.iter())
            .cloned()
            .collect();
        names.extend(
            TOOL_DIMENSION_BY_NAME
                .iter()
                .filter(|(_, dimension)| self.dimensions.contains_key(dimension))
                .map(|(name, _)| (*name).to_string()),
        );
        names.sort();
        names.dedup();
        names
    }
}

fn denial(
    tool_name: &str,
    reason: &str,
    restricted_by: Option<CrewPolicySource>,
) -> CrewToolDenial {
    CrewToolDenial {
        tool_name: tool_name.to_string(),
        reason: reason.to_string(),
        restricted_by,
    }
}

/* -------------------------------------------------------------------------- */
/* The tool → dimension table                                                  */
/* -------------------------------------------------------------------------- */

/// Which permission dimension gates which tool name.
///
/// **An explicit table, on purpose.** Inferring a dimension from a name is a
/// *widening* heuristic: a tool the heuristic fails to recognise escapes the
/// restriction that was meant to contain it. Every entry below is a tool the
/// broker actually registers; a tool that is missing is refused by
/// [`CrewToolPolicy::denial`] rather than guessed at.
pub const TOOL_DIMENSION_BY_NAME: &[(&str, CrewPolicyDimension)] = &[
    // bashExecution
    ("run_in_terminal", CrewPolicyDimension::BashExecution),
    ("run_tests", CrewPolicyDimension::BashExecution),
    ("run_vscode_command", CrewPolicyDimension::BashExecution),
    ("run_notebook_cell", CrewPolicyDimension::BashExecution),
    // webSearch
    ("fetch_webpage", CrewPolicyDimension::WebSearch),
    ("web_search", CrewPolicyDimension::WebSearch),
    ("search_web", CrewPolicyDimension::WebSearch),
    // networkAccess
    ("github_repo", CrewPolicyDimension::NetworkAccess),
    ("github_text_search", CrewPolicyDimension::NetworkAccess),
    ("fetch_url", CrewPolicyDimension::NetworkAccess),
    // fileRead — the same grouping the TypeScript twin uses, writes included,
    // so the two never disagree about which gate a file tool sits behind.
    ("read", CrewPolicyDimension::FileRead),
    ("read_file", CrewPolicyDimension::FileRead),
    ("read_project_structure", CrewPolicyDimension::FileRead),
    ("list_dir", CrewPolicyDimension::FileRead),
    ("file_search", CrewPolicyDimension::FileRead),
    ("grep_search", CrewPolicyDimension::FileRead),
    ("get_changed_files", CrewPolicyDimension::FileRead),
    ("get_errors", CrewPolicyDimension::FileRead),
    ("get_notebook_summary", CrewPolicyDimension::FileRead),
    ("read_notebook_cell_output", CrewPolicyDimension::FileRead),
    ("get_terminal_output", CrewPolicyDimension::FileRead),
    ("search_workspace_symbols", CrewPolicyDimension::FileRead),
    ("find_test_files", CrewPolicyDimension::FileRead),
    ("view_image", CrewPolicyDimension::FileRead),
    ("memory_note", CrewPolicyDimension::FileRead),
    ("resolve_memory_file_uri", CrewPolicyDimension::FileRead),
    ("write_file", CrewPolicyDimension::FileRead),
    ("create_file", CrewPolicyDimension::FileRead),
    ("create_directory", CrewPolicyDimension::FileRead),
    ("create_new_workspace", CrewPolicyDimension::FileRead),
    ("create_new_jupyter_notebook", CrewPolicyDimension::FileRead),
    ("apply_patch", CrewPolicyDimension::FileRead),
    ("replace_string_in_file", CrewPolicyDimension::FileRead),
    (
        "multi_replace_string_in_file",
        CrewPolicyDimension::FileRead,
    ),
    ("insert_edit_into_file", CrewPolicyDimension::FileRead),
    ("edit_notebook_file", CrewPolicyDimension::FileRead),
    ("editor.list", CrewPolicyDimension::FileRead),
    ("editor.read", CrewPolicyDimension::FileRead),
    ("editor.open", CrewPolicyDimension::FileRead),
    ("editor.write", CrewPolicyDimension::FileRead),
    ("editor.save", CrewPolicyDimension::FileRead),
    ("editor.revert", CrewPolicyDimension::FileRead),
    ("editor.close", CrewPolicyDimension::FileRead),
    // schedulerCreate
    ("create_schedule", CrewPolicyDimension::SchedulerCreate),
    ("scheduler_create", CrewPolicyDimension::SchedulerCreate),
    // channelPush
    ("push_channel", CrewPolicyDimension::ChannelPush),
    ("channel_push", CrewPolicyDimension::ChannelPush),
];

/// The dimension gating `tool_name`, or `None` when the table does not map it.
pub fn dimension_for_tool(tool_name: &str) -> Option<CrewPolicyDimension> {
    TOOL_DIMENSION_BY_NAME
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, dimension)| *dimension)
}

/* -------------------------------------------------------------------------- */
/* The registered run bindings                                                 */
/* -------------------------------------------------------------------------- */

/// The step a crew run is currently executing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewStepContext {
    pub step_id: String,
    pub member_id: String,
    /// `agent` | `expert` | `a2a` — the protocol's member kind, lower cased, so
    /// a UI can pick an origin without guessing.
    pub member_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<CrewExpertVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
}

/// One registered crew run: the per-member policies plus the step in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewRunPolicyBinding {
    pub crew_id: String,
    pub run_id: String,
    /// memberId → the policy that member runs under. A member the host could
    /// not resolve is simply absent, which denies it.
    pub member_policies: BTreeMap<String, CrewToolPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_step: Option<CrewStepContext>,
    pub registered_at_ms: i64,
}

impl CrewRunPolicyBinding {
    /// The policy in force right now, or `None` when the run is between steps.
    pub fn active_policy(&self) -> Option<&CrewToolPolicy> {
        let step = self.current_step.as_ref()?;
        self.member_policies.get(&step.member_id)
    }

    /// The approval correlation for the step in flight.
    pub fn approval_context(&self, tool_name: &str) -> Option<CrewApprovalContext> {
        let step = self.current_step.as_ref()?;
        Some(CrewApprovalContext {
            crew_id: self.crew_id.clone(),
            run_id: self.run_id.clone(),
            step_id: Some(step.step_id.clone()),
            member_id: step.member_id.clone(),
            member_kind: step.member_kind.clone(),
            expert: step.expert.clone(),
            agent_id: step.agent_id.clone(),
            endpoint_id: step.endpoint_id.clone(),
            tool_name: tool_name.to_string(),
        })
    }
}

/// The host-registered crew policies of this process.
///
/// One registry rather than a per-broker field because a caller-supplied
/// policy is a request, not a boundary: only the host may write here, and the
/// broker reads it on every invoke. Keyed by run id because that is the
/// correlation the invocation scope carries.
#[derive(Debug, Default)]
struct CrewRunPolicyRegistry {
    runs: BTreeMap<String, CrewRunPolicyBinding>,
}

static CREW_RUN_POLICIES: OnceLock<RwLock<CrewRunPolicyRegistry>> = OnceLock::new();

fn registry() -> &'static RwLock<CrewRunPolicyRegistry> {
    CREW_RUN_POLICIES.get_or_init(|| RwLock::new(CrewRunPolicyRegistry::default()))
}

fn locked_registry(
) -> std::result::Result<std::sync::RwLockReadGuard<'static, CrewRunPolicyRegistry>, String> {
    registry()
        .read()
        .map_err(|_| "crew run policy registry is poisoned".to_string())
}

/// Register a run's per-member policies. Re-registering the same run id with a
/// different policy set is refused: a run's permissions are pinned when it is
/// created, and a later swap would be a widening path.
pub fn register_crew_run_policy(run_id: &str, binding: CrewRunPolicyBinding) -> Result<(), String> {
    if run_id.trim().is_empty() {
        return Err("crew run policy needs a run id".into());
    }
    let mut stored = registry()
        .write()
        .map_err(|_| "crew run policy registry is poisoned".to_string())?;
    if let Some(existing) = stored.runs.get(run_id) {
        if existing.crew_id != binding.crew_id
            || existing.member_policies != binding.member_policies
        {
            return Err(format!("crew run {run_id} already has a different policy"));
        }
        // Same pinned policy: only the step in flight may move.
        stored.runs.insert(run_id.to_string(), binding);
        return Ok(());
    }
    stored.runs.insert(run_id.to_string(), binding);
    Ok(())
}

/// Mark the step a registered run is executing.
///
/// Narrowing by construction: the policy itself cannot be touched here, only
/// *which* member's already-pinned policy applies.
pub fn begin_crew_step(run_id: &str, step: CrewStepContext) -> Result<(), String> {
    if step.step_id.trim().is_empty() || step.member_id.trim().is_empty() {
        return Err("a crew step needs a step id and a member id".into());
    }
    let mut stored = registry()
        .write()
        .map_err(|_| "crew run policy registry is poisoned".to_string())?;
    let binding = stored
        .runs
        .get_mut(run_id)
        .ok_or_else(|| format!("crew run {run_id} has no registered policy"))?;
    binding.current_step = Some(step);
    Ok(())
}

/// End the step in flight, so a run that is between steps, paused or being
/// recovered grants nothing. A no-op when the run already moved on.
pub fn end_crew_step(run_id: &str, step_id: &str) {
    let Ok(mut stored) = registry().write() else {
        return;
    };
    let Some(binding) = stored.runs.get_mut(run_id) else {
        return;
    };
    if binding
        .current_step
        .as_ref()
        .is_some_and(|step| step.step_id == step_id)
    {
        binding.current_step = None;
    }
}

/// Forget a run. Called when a run reaches a terminal status.
pub fn clear_crew_run_policy(run_id: &str) {
    let Ok(mut stored) = registry().write() else {
        return;
    };
    stored.runs.remove(run_id);
}

/// The registered binding for a run, if any.
pub fn crew_run_policy(run_id: &str) -> Option<CrewRunPolicyBinding> {
    locked_registry().ok()?.runs.get(run_id).cloned()
}

/// Every registered run. Diagnostics and tests.
pub fn crew_run_policies() -> Vec<CrewRunPolicyBinding> {
    locked_registry()
        .map(|stored| stored.runs.values().cloned().collect())
        .unwrap_or_default()
}

/// Drop every registered run.
///
/// Only for process-level teardown and tests: a live host has no reason to
/// forget a run it is still executing, and callers that mean "this run is over"
/// want [`clear_crew_run_policy`].
#[doc(hidden)]
pub fn clear_all_crew_run_policies() {
    if let Ok(mut stored) = registry().write() {
        stored.runs.clear();
    }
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


    #[test]
    fn from_capability_names_read_network() {
        let names = vec!["read".to_string(), "network".to_string()];
        let perms = ToolPermissions::from_capability_names(&names);
        assert_eq!(perms.capabilities.len(), 2);
        assert!(perms.capabilities.contains(&ToolCapability::Read));
        assert!(perms.capabilities.contains(&ToolCapability::Network));
        assert!(!perms.capabilities.contains(&ToolCapability::Write));
        assert!(!perms.capabilities.contains(&ToolCapability::Execute));
    }

    #[test]
    fn from_capability_names_unknown_is_dropped() {
        let names = vec!["bogus".to_string()];
        let perms = ToolPermissions::from_capability_names(&names);
        assert!(perms.capabilities.is_empty());
        assert_eq!(perms, ToolPermissions::none());
    }

    #[test]
    fn from_capability_names_empty_is_none() {
        let perms = ToolPermissions::from_capability_names(&[]);
        assert!(perms.capabilities.is_empty());
        assert_eq!(perms, ToolPermissions::none());
    }

    #[test]
    fn from_capability_names_all_four() {
        let names = vec![
            "read".to_string(),
            "write".to_string(),
            "execute".to_string(),
            "network".to_string(),
        ];
        let perms = ToolPermissions::from_capability_names(&names);
        assert_eq!(perms.capabilities.len(), 4);
        assert_eq!(perms, ToolPermissions::all());
    }

    #[test]
    fn from_capability_names_dedupes_duplicates() {
        let names = vec!["read".to_string(), "read".to_string(), "read".to_string()];
        let perms = ToolPermissions::from_capability_names(&names);
        assert_eq!(perms.capabilities.len(), 1);
        assert!(perms.capabilities.contains(&ToolCapability::Read));
    }

    /* ------------------------------------------------------------------ */
    /* Crew policy                                                         */
    /* ------------------------------------------------------------------ */

    fn policy_granting(dimensions: &[CrewPolicyDimension]) -> CrewToolPolicy {
        CrewToolPolicy {
            dimensions: dimensions
                .iter()
                .map(|dimension| (*dimension, CrewPolicyDimensionState::Allow))
                .collect(),
            ..CrewToolPolicy::default()
        }
    }

    fn binding(run_id: &str, policy: CrewToolPolicy) -> CrewRunPolicyBinding {
        let mut member_policies = BTreeMap::new();
        member_policies.insert("m-1".to_string(), policy);
        CrewRunPolicyBinding {
            crew_id: "crew-1".into(),
            run_id: run_id.into(),
            member_policies,
            current_step: None,
            registered_at_ms: 0,
        }
    }

    fn step_context() -> CrewStepContext {
        CrewStepContext {
            step_id: "step-1".into(),
            member_id: "m-1".into(),
            member_kind: "expert".into(),
            agent_id: None,
            expert: Some(CrewExpertVersion::new("pkg.ppt", "1.0.0")),
            endpoint_id: None,
        }
    }

    #[test]
    fn dimension_table_is_explicit_and_total_over_its_entries() {
        assert_eq!(
            dimension_for_tool("run_in_terminal"),
            Some(CrewPolicyDimension::BashExecution)
        );
        assert_eq!(
            dimension_for_tool("fetch_webpage"),
            Some(CrewPolicyDimension::WebSearch)
        );
        assert_eq!(dimension_for_tool("no_such_tool"), None);
    }

    #[test]
    fn an_unspecified_dimension_denies_its_tools() {
        let policy = policy_granting(&[CrewPolicyDimension::WebSearch]);
        let denial = policy.denial("run_in_terminal").expect("denied");
        assert!(denial.reason.contains("unspecified dimension"));
        assert!(policy.allows("fetch_webpage"));
    }

    #[test]
    fn an_explicit_deny_reports_the_forcing_layer() {
        let forcing = CrewPolicySource::layer(CrewPolicyLayer::Agent).with_label("mh-1");
        let mut policy = policy_granting(&[CrewPolicyDimension::NetworkAccess]);
        policy.dimensions.insert(
            CrewPolicyDimension::NetworkAccess,
            CrewPolicyDimensionState::Deny,
        );
        policy
            .dimension_provenance
            .push(CrewPolicyDimensionProvenance {
                dimension: CrewPolicyDimension::NetworkAccess,
                effective: CrewPolicyDimensionState::Deny,
                inputs: Vec::new(),
                restricted_by: Some(forcing.clone()),
            });
        let denial = policy.denial("github_repo").expect("denied");
        assert_eq!(denial.restricted_by, Some(forcing));
    }

    #[test]
    fn an_unmapped_tool_is_refused_by_the_broker_policy() {
        // The UI twin answers "the lists did not mention it"; the boundary
        // refuses, because the policy was never told about the tool.
        let policy = policy_granting(&CrewPolicyDimension::ALL);
        let denial = policy.denial("some_plugin_tool").expect("refused");
        assert!(denial.reason.contains("no permission dimension maps"));
    }

    #[test]
    fn a_registered_run_denies_everything_while_no_step_is_active() {
        let _registry = crew_registry_guard();
        clear_all_crew_run_policies();
        register_crew_run_policy(
            "run-between-steps",
            binding(
                "run-between-steps",
                policy_granting(&CrewPolicyDimension::ALL),
            ),
        )
        .unwrap();
        let between = crew_run_policy("run-between-steps").unwrap();
        assert!(between.active_policy().is_none());
        begin_crew_step("run-between-steps", step_context()).unwrap();
        assert!(crew_run_policy("run-between-steps")
            .unwrap()
            .active_policy()
            .is_some());
        end_crew_step("run-between-steps", "step-1");
        let idle = crew_run_policy("run-between-steps").unwrap();
        assert!(idle.active_policy().is_none());
        // An idle run is a refusal, not a fall-through to "no policy applies".
        let definition = ToolDefinition::native(
            "read_file",
            "",
            serde_json::json!({"type": "object"}),
            ToolCapability::Read,
        );
        let mut scope = InvocationScope::native();
        scope.run_id = Some("run-between-steps".into());
        assert!(ToolPolicy::default()
            .crew_run_denial(&definition, &scope)
            .is_some());
        clear_all_crew_run_policies();
    }

    #[test]
    fn re_registering_a_run_with_a_wider_policy_is_refused() {
        let _registry = crew_registry_guard();
        clear_all_crew_run_policies();
        register_crew_run_policy(
            "run-pinned",
            binding("run-pinned", CrewToolPolicy::default()),
        )
        .unwrap();
        let mut wider = binding("run-pinned", policy_granting(&CrewPolicyDimension::ALL));
        wider.current_step = None;
        assert!(register_crew_run_policy("run-pinned", wider).is_err());
        clear_all_crew_run_policies();
    }

    #[test]
    fn a_step_never_widens_the_registered_policy() {
        let _registry = crew_registry_guard();
        clear_all_crew_run_policies();
        register_crew_run_policy(
            "run-narrow",
            binding("run-narrow", CrewToolPolicy::default()),
        )
        .unwrap();
        // `begin_crew_step` carries no policy at all — only the step identity.
        begin_crew_step("run-narrow", step_context()).unwrap();
        let stored = crew_run_policy("run-narrow").unwrap();
        assert_eq!(stored.member_policies["m-1"], CrewToolPolicy::default());
        clear_all_crew_run_policies();
    }

    #[test]
    fn an_unregistered_run_has_no_crew_policy() {
        let _registry = crew_registry_guard();
        clear_all_crew_run_policies();
        assert!(crew_run_policy("never-registered").is_none());
    }
}
