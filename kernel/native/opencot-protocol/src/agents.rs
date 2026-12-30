// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Agents and the durable sessions bound to them.
//!
//! Wire twin of `apps/desktop/src/shared/agent-contract.ts` plus the
//! composition snapshot of `agent-session-contract.ts`.
//!
//! This module replaces the old "digital human" surface. The difference is not
//! a rename, it is where the identity lives:
//!
//!   - [`Agent`] is a **row**: an id, a name, a model, a tool policy and a
//!     pointer to the directory its documents live in. It is editable, because
//!     an agent is a thing a person writes and then improves.
//!   - The persona text is **not on the row**. It lives in
//!     `<agents_root>/<id>/AGENT.md`, so it is diffable, reviewable and
//!     versionable with the project. `content_hash` is the SHA-256 of that
//!     file, and it is what a session pins.
//!
//! The two properties that used to fight each other are separated here:
//!
//!   - **Editing an agent is allowed.** Nothing in this module makes an
//!     identity immutable, because an identity that cannot be corrected is a
//!     dead end (and the previous surface proved it: it had no write path at
//!     all).
//!   - **A session's history still cannot be rewritten.** A pinned session
//!     records `(agent_id, content_hash, model_id, permission_level,
//!     skill_ids)`, so editing `AGENT.md` afterwards changes what a *new*
//!     session runs with and never what an old one did.
//!
//! Three composition shapes exist on purpose:
//!
//!   - [`AgentComposition`] is the fully populated composition of a session
//!     created after composition snapshots existed. Every field is required.
//!   - [`AgentCompositionSnapshot`] is the wire form. Every field is optional
//!     because sessions that predate the snapshot must still round-trip, and
//!     `kind: "legacy"` records how much the snapshot is worth.
//!
//! Casing follows the TypeScript contract exactly, same convention as
//! `permissions.rs` and `events.rs`.

use crate::{
    errors::{ProtocolError, ProtocolResult},
    experts::{require_id, require_text},
    ids::{AgentId, SessionId, SkillId},
};
use serde::{Deserialize, Serialize};

/// How an agent's skills are decided.
///
/// The distinction is not cosmetic. `Pinned` names the skills the agent works
/// with; `Auto` says "do not hand-pick — advertise the whole installed set and
/// let the run decide". Without the second state an agent with no declared
/// skills and an agent that delegated the choice look identical on the wire, and
/// the run cannot tell "this agent needs nothing" from "this agent takes
/// whatever is there".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    /// The declared `skill_ids` are the whole set.
    #[default]
    Pinned,
    /// Advertise every installed skill instead of a chosen subset.
    Auto,
}

impl SkillMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Auto => "auto",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pinned" => Some(Self::Pinned),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Whether a set is "everything that exists" or "the ids I named".
///
/// Shared by plugins and connectors because the question is identical, and two
/// enums with the same two arms is how "all" ends up meaning something subtly
/// different in each surface. `All` is the default: an agent that says nothing
/// keeps the behaviour it had, which for both was "everything enabled".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeMode {
    #[default]
    All,
    Selected,
}

impl ScopeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Selected => "selected",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "all" | "auto" => Some(Self::All),
            "selected" => Some(Self::Selected),
            _ => None,
        }
    }
}

/// Serde helpers: a default is the absence of an opinion, so it is not sent.
///
/// `skillMode: "pinned"` and `pluginMode: "all"` are what a reader assumes when
/// the key is missing, and the renderer's guards already read a missing key that
/// way. Writing them out would make every wire payload longer to say nothing,
/// and would break the shared fixtures, which pin the shape of an agent that
/// expresses no preferences at all.
fn is_pinned_skill_mode(mode: &SkillMode) -> bool {
    *mode == SkillMode::Pinned
}

fn is_all_scope(mode: &ScopeMode) -> bool {
    *mode == ScopeMode::All
}

/// How an agent is tied to an intent card.
///
/// Three states, and the difference between them is the whole point:
///
///   * [`Follow`](IntentMount::Follow) — `AGENT.md` has no `intents:` key. The
///     agent inherits whatever the workspace default is, so changing that
///     default moves every agent that never expressed an opinion.
///   * [`Off`](IntentMount::Off) — `intents: none`. This agent deliberately
///     mounts nothing; it must not be swept along by the default.
///   * [`Card`](IntentMount::Card) — `intents: basic@2`. A card, optionally
///     pinned to one build.
///
/// A single `Option<Card>` cannot express this: "no key" and "the key says
/// none" are different files and must stay different, or clearing a mount and
/// following the default collapse into the same state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum IntentMount {
    #[default]
    Follow,
    Off,
    Card {
        #[serde(rename = "cardId")]
        card_id: String,
        /// `None` follows the card's newest build. A number pins one, which is
        /// what makes a session reproducible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<u32>,
    },
}

impl IntentMount {
    /// Used as a serde skip predicate, so "no opinion" stays off the wire.
    pub fn is_follow(&self) -> bool {
        matches!(self, Self::Follow)
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Follow | Self::Off => Ok(()),
            Self::Card { card_id, version } => {
                require_id("intentMount.cardId", card_id)?;
                if card_id.contains('@') {
                    return Err(ProtocolError::invalid_request(
                        "intentMount.cardId must not contain `@`; the version is its own field",
                    ));
                }
                if *version == Some(0) {
                    return Err(ProtocolError::invalid_request(
                        "intentMount.version must be a positive integer",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// The intent card a session pinned.
///
/// Recorded on the session, not looked up at run time: a card can be edited or
/// rebuilt, and a session that quietly started following its newest build would
/// no longer be the session its transcript describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentCardPin {
    pub card_id: String,
    /// `None` follows the newest build — allowed, but it is a pin that moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// SHA-256 of the suite at pin time; empty when it was never computed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
}

/// Which tools an agent may use.
///
/// `allow: None` is "no opinion" — every registered tool stays available, which
/// is what every agent written before this field existed means. `Some(vec![])`
/// is `tools: none`. Selectors use the same semantics as the intent policy
/// (`glob`, `editor.*`), so one syntax serves both.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
}

impl AgentToolPolicy {
    pub fn unfiltered() -> Self {
        Self { allow: None }
    }

    pub fn is_unfiltered(&self) -> bool {
        self.allow.is_none()
    }
}

/// An agent as the catalog serves it.
///
/// No persona text, no preset id, no expert package list, no A2A flag. Those
/// four used to ride on the identity and every one of them was a fact source
/// that did not exist: the preset table was only ever written by tests, the
/// expert list was reported "ready" while nothing was installed, and the A2A
/// flag gated an endpoint list the host never populated. An agent is the id,
/// the model it runs on, the policy that bounds it, and a pointer to its
/// directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    /// Permanent identity assigned by the owning host. The id below is a local alias.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_uid: String,
    pub id: AgentId,
    /// Display name. Free text, edited in place.
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Model id this agent runs on by default. A session pins the value it
    /// actually started with.
    pub model_id: String,
    /// The models this agent may switch itself between.
    ///
    /// A *list*, not a second default: `model_id` is where the session starts,
    /// and this is the set it may move to. The `switch_model` tool refuses an id
    /// outside it, so the list is the boundary of what the agent can choose for
    /// itself — an agent allowed to name any model would be a session quietly
    /// spending somebody else's quota on a model they never picked.
    ///
    /// Empty means "no choice": the agent runs on `model_id` and has nothing to
    /// switch to. `model_id` is always part of the set even when the file leaves
    /// it out, so the list can never disagree with the model the agent starts
    /// on — that disagreement is exactly how a picker shows a value the run
    /// cannot use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_ids: Vec<String>,
    /// Id or hash of the core tool policy. Permissions are resolved, not
    /// listed.
    pub permission_level: String,
    /// Skills this agent declares. A session copies them into its pin, so an
    /// edit here changes what the next session runs with and never what an old
    /// one did.
    #[serde(default)]
    pub skill_ids: Vec<SkillId>,
    /// Whether `skill_ids` is the whole set, or the run picks from everything
    /// installed. Defaults to `pinned` so a file with no opinion keeps the
    /// behaviour it had.
    #[serde(default, skip_serializing_if = "is_pinned_skill_mode")]
    pub skill_mode: SkillMode,
    /// Which plugins may contribute tools to this agent's runs. `all` by
    /// default, which is what every agent had before the field existed.
    #[serde(default, skip_serializing_if = "is_all_scope")]
    pub plugin_mode: ScopeMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_ids: Vec<String>,
    /// Which MCP connectors this agent's runs may talk to. `all` means every
    /// connector that is ready at run time.
    #[serde(default, skip_serializing_if = "is_all_scope")]
    pub connector_mode: ScopeMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connector_ids: Vec<String>,
    /// 知识库来源 id：这个 agent 的会话在没有单独勾选知识库时自动引用它们。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub knowledge_source_ids: Vec<String>,
    /// Which intent card this agent runs on. Absent means "follow the workspace
    /// default", which is what every agent written before this field existed
    /// meant — so the default has to be `Follow`, not "mount nothing".
    #[serde(default, skip_serializing_if = "IntentMount::is_follow")]
    pub intent_mount: IntentMount,
    /// Which tools this agent may use. Absent means "no opinion".
    #[serde(default, skip_serializing_if = "AgentToolPolicy::is_unfiltered")]
    pub tool_policy: AgentToolPolicy,
    /// Directory holding `AGENT.md`, `memory/` and any files the agent needs.
    /// Absolute, so the renderer can offer "open folder" without guessing.
    pub workspace_dir: String,
    /// SHA-256 of `AGENT.md`, hex. Empty when the file does not exist yet.
    pub content_hash: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Agent {
    /// Structural checks only.
    ///
    /// `model_id` and `permission_level` are allowed to be empty here, and that
    /// is deliberate: an `AGENT.md` written by hand may leave `model:` out, and
    /// a file that cannot be listed is a file its owner cannot fix. The update
    /// request still requires a model **when it sets one**, so an update can
    /// never blank a field that means something; the create request accepts a
    /// blank one, because the first agent of a fresh workspace exists before
    /// anyone has picked a model. An agent without a model is visible and
    /// refuses to start a session, which is the honest failure.
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("agentId", &self.id)?;
        require_text("name", &self.name)?;
        require_text("workspaceDir", &self.workspace_dir)?;
        for skill in &self.skill_ids {
            require_id("skillIds", skill)?;
        }
        for source_id in &self.knowledge_source_ids {
            require_text("knowledgeSourceIds", source_id.trim())?;
        }
        for model in &self.model_ids {
            require_text("modelIds", model)?;
        }
        self.intent_mount.validate()?;
        Ok(())
    }

    /// The models this agent may switch between, with `model_id` always first
    /// and duplicates removed.
    ///
    /// One resolution used by the prompt listing, the tool's schema and the
    /// tool's check, so "what the agent is told it can pick" and "what it is
    /// allowed to pick" cannot drift. A blank `model_id` contributes nothing —
    /// an agent with no model has no list, which is the same honest state
    /// [`Self::validate`] allows.
    pub fn models_it_may_use(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |candidate: &str| {
            let candidate = candidate.trim();
            if candidate.is_empty() || out.iter().any(|known| known == candidate) {
                return;
            }
            out.push(candidate.to_owned());
        };
        push(&self.model_id);
        for model in &self.model_ids {
            push(model);
        }
        out
    }
}

/// An agent together with the document body that is not stored on its row.
///
/// `body` is the markdown under the front matter in `AGENT.md`. It is returned
/// separately rather than folded into [`Agent`] because the row and the file
/// have different write paths: a rename touches the row, a persona edit touches
/// the file and bumps `content_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetail {
    pub agent: Agent,
    #[serde(default)]
    pub body: String,
}

impl AgentDetail {
    pub fn validate(&self) -> ProtocolResult<()> {
        self.agent.validate()
    }
}

/// Pinned expert package reference. The version is mandatory: a session must be
/// reconstructable from its snapshot without consulting what is installed
/// *now*.
///
/// `content_hash` is the layer document the run actually read, when the caller
/// could see it. A layer has no version number to bump, so a version alone
/// cannot say which revision of a hand-edited `EXPERT.md` ran; the hash can. It
/// is optional on purpose: a producer that cannot reach the workspace records
/// `None`, never an empty string — an empty hash would claim a document whose
/// content is empty, which is a different fact from "nobody looked".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExpertRef {
    pub package_id: crate::ids::ExpertId,
    pub version: crate::ids::ExpertVersionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

impl SessionExpertRef {
    pub fn new(
        package_id: impl Into<crate::ids::ExpertId>,
        version: impl Into<crate::ids::ExpertVersionId>,
    ) -> Self {
        Self {
            package_id: package_id.into(),
            version: version.into(),
            content_hash: None,
        }
    }

    /// Record the bytes this pin refers to. A blank hash is not a hash.
    pub fn with_content_hash(mut self, content_hash: Option<impl Into<String>>) -> Self {
        self.content_hash = content_hash
            .map(Into::into)
            .filter(|hash| !hash.trim().is_empty());
        self
    }

    /// Rejects a blank package id and a floating version.
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("expertRefs[].packageId", &self.package_id)?;
        if !self.version.is_valid_pin() {
            return Err(ProtocolError::invalid_request(
                "expertRefs[].version must be a concrete pin, never \"latest\"",
            ));
        }
        Ok(())
    }
}

/// The frozen composition of a session, fully populated. Captured once, then
/// immutable.
///
/// `agent_content_hash` is the load-bearing field: it is what makes "the agent
/// was edited" and "the session's history changed" two different events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentComposition {
    pub agent_id: AgentId,
    /// SHA-256 of the `AGENT.md` this session pinned.
    pub agent_content_hash: String,
    pub model_id: String,
    pub permission_level: String,
    #[serde(default)]
    pub skill_ids: Vec<SkillId>,
    /// The mode recorded at pin time: a session that started on `auto` keeps
    /// saying so even if the agent is later narrowed to a list.
    #[serde(default)]
    pub skill_mode: SkillMode,
    pub captured_at: i64,
}

impl AgentComposition {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("composition.agentId", &self.agent_id)?;
        require_text("composition.modelId", &self.model_id)?;
        require_text("composition.permissionLevel", &self.permission_level)?;
        for skill in &self.skill_ids {
            require_id("composition.skillIds", skill)?;
        }
        Ok(())
    }
}

/// How much a [`AgentCompositionSnapshot`] is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCompositionKind {
    /// The snapshot is authoritative: the session rebuilds its identity,
    /// skills and permissions from it, never from the agent's current state.
    Pinned,
    /// The session predates composition snapshots. It restores read-only on
    /// the default configuration and must NOT acquire an agent or skills.
    Legacy,
}

impl SessionCompositionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Legacy => "legacy",
        }
    }
}

/// The composition snapshot as it crosses the IPC boundary.
///
/// Every field is optional because sessions that predate the snapshot must
/// still round-trip. `kind` is what decides whether the snapshot is
/// authoritative — see [`SessionCompositionKind`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCompositionSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_ids: Option<Vec<SkillId>>,
    /// Absent means `pinned`, which is what a snapshot written before this field
    /// existed meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_mode: Option<SkillMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<i64>,
    /// Absent on the wire means "degrade to legacy" — see [`Self::kind`].
    #[serde(default)]
    pub kind: Option<SessionCompositionKind>,
}

impl AgentCompositionSnapshot {
    /// A snapshot that was created without a usable pin: read-only, restored on
    /// the default configuration.
    pub fn legacy() -> Self {
        Self {
            kind: Some(SessionCompositionKind::Legacy),
            ..Self::default()
        }
    }

    /// The effective kind. An absent or non-`pinned` kind is legacy: a missing
    /// `kind` must never be read as "authoritative".
    pub fn kind(&self) -> SessionCompositionKind {
        self.kind.unwrap_or(SessionCompositionKind::Legacy)
    }

    /// A session without a usable pin.
    pub fn is_legacy(&self) -> bool {
        self.kind() != SessionCompositionKind::Pinned
    }

    /// A session whose composition is authoritative and frozen.
    pub fn is_pinned(&self) -> bool {
        self.kind() == SessionCompositionKind::Pinned
    }

    /// The fully populated composition, or the reason the snapshot cannot be
    /// treated as authoritative.
    ///
    /// A `legacy` snapshot has no populated composition at all — it never
    /// invents one, which is why it reports `Err` rather than defaulting
    /// fields in.
    pub fn to_composition(&self) -> ProtocolResult<AgentComposition> {
        if self.is_legacy() {
            return Err(ProtocolError::invalid_request(
                "legacy composition snapshot has no pinned composition",
            ));
        }
        let composition = AgentComposition {
            agent_id: self
                .agent_id
                .clone()
                .ok_or_else(|| ProtocolError::invalid_request("snapshot.agentId is required"))?,
            // `unwrap_or_default` is not laziness. An empty hash means "this
            // agent had no `AGENT.md` when the session was pinned", which is a
            // real state — the row exists, the file was never written. Refusing
            // it would make such a session unpinnable instead of honestly
            // unpinned-at-the-body-level.
            agent_content_hash: self.agent_content_hash.clone().unwrap_or_default(),
            model_id: self
                .model_id
                .clone()
                .ok_or_else(|| ProtocolError::invalid_request("snapshot.modelId is required"))?,
            permission_level: self.permission_level.clone().ok_or_else(|| {
                ProtocolError::invalid_request("snapshot.permissionLevel is required")
            })?,
            skill_ids: self.skill_ids.clone().unwrap_or_default(),
            skill_mode: self.skill_mode.unwrap_or_default(),
            captured_at: self.captured_at.unwrap_or_default(),
        };
        composition.validate()?;
        Ok(composition)
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        if self.is_legacy() {
            // A legacy snapshot may carry a capture time (the migration
            // sentinel) but must never carry an agent or skills: writing one
            // back would invent a fact the session never had.
            if self.agent_id.is_some() || self.agent_uid.is_some() {
                return Err(ProtocolError::invalid_request(
                    "legacy composition snapshot must not carry agentId",
                ));
            }
            if self.skill_ids.as_ref().is_some_and(|ids| !ids.is_empty()) {
                return Err(ProtocolError::invalid_request(
                    "legacy composition snapshot must not carry skillIds",
                ));
            }
            return Ok(());
        }
        self.to_composition().map(|_| ())
    }
}

/// Session lifecycle, not run lifecycle — per-run status lives in the run view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSessionStatus {
    Idle,
    Active,
    Closed,
    Archived,
}

/// The minimum shape the composition-lock rule needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompositionLockable {
    /// Drives the composition lock together with `compositionLocked`.
    pub message_count: u64,
    pub composition_locked: bool,
}

impl SessionCompositionLockable {
    /// Single source of truth for the "frozen identity" rule: a session may
    /// change its composition only while it is still empty and unlocked.
    ///
    /// False as soon as the session has produced content
    /// (`message_count > 0`) or when the lock is set. Callers go through this
    /// guard rather than re-deriving the condition.
    pub fn can_change_composition(&self) -> bool {
        self.message_count == 0 && !self.composition_locked
    }
}

/// Free-function twin of [`SessionCompositionLockable::can_change_composition`],
/// named after the TS `canChangeSessionComposition` it replaces.
pub fn can_change_session_composition(record: &SessionCompositionLockable) -> bool {
    record.can_change_composition()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionRecord {
    pub id: SessionId,
    /// Exactly one agent. A session binds one identity, not a set.
    pub agent_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: AgentSessionStatus,
    pub created_at: i64,
    pub last_activity_at: i64,
    /// Drives the composition lock together with `compositionLocked`.
    pub message_count: u64,
    pub composition: AgentComposition,
    pub composition_locked: bool,
}

impl AgentSessionRecord {
    /// The lockable projection of this record.
    pub fn lockable(&self) -> SessionCompositionLockable {
        SessionCompositionLockable {
            message_count: self.message_count,
            composition_locked: self.composition_locked,
        }
    }

    /// False once the session has produced content or is locked.
    pub fn can_change_composition(&self) -> bool {
        self.lockable().can_change_composition()
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.id)?;
        require_id("agentId", &self.agent_id)?;
        self.composition.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composition() -> AgentComposition {
        AgentComposition {
            agent_id: AgentId::new("agent.reviewer"),
            agent_content_hash: "sha256:abc".into(),
            model_id: "deepseek-chat".into(),
            permission_level: "sha256:policy".into(),
            skill_ids: vec![SkillId::new("skill.diff-review")],
            skill_mode: SkillMode::Pinned,
            captured_at: 1_700_000_000_000,
        }
    }

    fn composition_from_snapshot() -> AgentComposition {
        composition()
    }

    #[test]
    fn composition_freezes_once_the_session_produced_content() {
        let mut record = SessionCompositionLockable {
            message_count: 0,
            composition_locked: false,
        };
        assert!(record.can_change_composition());
        record.message_count = 1;
        assert!(!record.can_change_composition());
        record.message_count = 0;
        record.composition_locked = true;
        assert!(!record.can_change_composition());
    }

    #[test]
    fn legacy_snapshot_has_no_pinned_composition() {
        let legacy = AgentCompositionSnapshot::legacy();
        assert!(legacy.is_legacy());
        assert!(!legacy.is_pinned());
        assert!(legacy.to_composition().is_err());
        assert!(legacy.agent_id.is_none());
        assert!(legacy.validate().is_ok());
    }

    #[test]
    fn legacy_snapshot_rejects_an_invented_agent() {
        let legacy = AgentCompositionSnapshot {
            kind: Some(SessionCompositionKind::Legacy),
            agent_id: Some(AgentId::new("agent.reviewer")),
            ..AgentCompositionSnapshot::default()
        };
        assert!(legacy.validate().is_err());
    }

    #[test]
    fn pinned_snapshot_round_trips_its_pins() {
        let snapshot = AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(AgentId::new("agent.reviewer")),
            agent_content_hash: Some("sha256:abc".into()),
            model_id: Some("deepseek-chat".into()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(vec![SkillId::new("skill.diff-review")]),
            skill_mode: Some(SkillMode::Pinned),
            captured_at: Some(1_700_000_000_000),
            kind: Some(SessionCompositionKind::Pinned),
        };
        assert!(snapshot.validate().is_ok());
        assert_eq!(snapshot.to_composition().unwrap(), composition_from_snapshot());
    }

    #[test]
    fn floating_version_is_not_a_session_pin() {
        let ref_ = SessionExpertRef::new("pkg.ppt-master", "latest");
        assert!(ref_.validate().is_err());
    }

    /// The hash is what separates "edited the agent" from "rewrote history":
    /// two snapshots of the same agent with different hashes are different
    /// compositions, and neither can be read as the other.
    #[test]
    fn the_content_hash_travels_with_the_pin() {
        let pinned = AgentCompositionSnapshot {
            kind: Some(SessionCompositionKind::Pinned),
            ..AgentCompositionSnapshot {
                agent_uid: None,
                agent_id: Some(AgentId::new("agent.reviewer")),
                agent_content_hash: Some("sha256:before".into()),
                model_id: Some("deepseek-chat".into()),
                permission_level: Some("sha256:policy".into()),
                ..AgentCompositionSnapshot::default()
            }
        };
        let rebuilt = pinned.to_composition().unwrap();
        assert_eq!(rebuilt.agent_content_hash, "sha256:before");
    }
}
