// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Authoritative session composition: build, persist, freeze, restore.
//!
//! host-core owns the composition of every agent-bound session. The renderer is
//! a projection: it asks for a snapshot, renders it, and never invents one.
//! Three rules are structural here rather than in comments:
//!
//! 1. **A composition is pinned once, then frozen.** [`set`] refuses any change
//!    as soon as the session has produced durable content or is explicitly
//!    locked. The condition itself is *not* re-derived: it comes from the
//!    protocol's [`can_change_session_composition`], the same guard the
//!    TypeScript contract exposes.
//! 2. **The first durable message pins the agent's hash.** [`observe_durable_content`]
//!    captures whatever the row already holds and locks it. A later edit to
//!    `AGENT.md` never re-pins, so improving an agent cannot rewrite a
//!    session's history.
//! 3. **A session with no usable pin is `legacy`, not a best guess.** [`load`]
//!    returns [`StoredComposition::legacy`] for a missing row, and a legacy row
//!    is never backfilled with an agent, a model or a skill list.
//!
//! ## What the pin actually protects
//!
//! `agent_content_hash` is the field that makes rules 1 and 2 separable. The
//! `agents` row stays editable — a person can fix a name, a model or the
//! persona text — while an already-pinned session continues to say which
//! `AGENT.md` it started with. Without the hash, "the agent was edited" and
//! "the session changed" would be the same event, and the only way to keep
//! history honest would be to make agents immutable. That is what the module
//! this replaces chose, and it is why nothing could be corrected.

use anyhow::{anyhow, Context, Result};
use opencot_protocol::agents::{
    can_change_session_composition, AgentCompositionSnapshot, IntentCardPin, IntentMount,
    SessionCompositionKind, SessionCompositionLockable,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// The expert layer a session pinned.
///
/// A content hash rather than a version: an expert is a file, and the thing that
/// changes when somebody edits it is the bytes, not a number nobody increments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertPin {
    pub id: String,
    /// `builtin` or `workspace` — which root answered at pin time.
    pub source: String,
    /// `sha256:<hex>` of the document at pin time.
    pub content_hash: String,
}

/// A composition row as the host serves it: the snapshot plus the lock flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredComposition {
    pub snapshot: AgentCompositionSnapshot,
    pub composition_locked: bool,
    /// The intent card this session started on.
    ///
    /// Kept beside the snapshot rather than inside it: the wire snapshot is
    /// shared with callers that must keep round-tripping, and adding a field
    /// there means every constructor (including tests) learns about it. The pin
    /// only needs to survive here, because the only reader is the prompt
    /// builder.
    pub intent_card: Option<IntentCardPin>,
    /// The tool list this session started under.
    ///
    /// Beside the snapshot for the same reason the card is: it is a property of
    /// the agent at pin time, and the snapshot is a wire type that every caller
    /// round-trips. `None` means the column predates the session or the agent
    /// said nothing — both read as "no opinion", which is what those sessions
    /// were actually running with.
    pub tool_policy: Option<crate::tool_policy::AgentToolPolicy>,
    /// The expert layer this session started under.
    ///
    /// Beside the snapshot for the same reason the two above are: it is a
    /// property of the run at pin time, and the snapshot is a wire type every
    /// caller round-trips. `None` means the session pinned no expert — which is
    /// every session that existed before this column, and every session that
    /// simply did not choose one.
    pub expert: Option<ExpertPin>,
}

impl StoredComposition {
    /// A session with no usable pin: read-only, no agent.
    pub fn legacy() -> Self {
        Self {
            snapshot: AgentCompositionSnapshot::legacy(),
            composition_locked: true,
            intent_card: None,
            tool_policy: None,
            expert: None,
        }
    }

    pub fn is_legacy(&self) -> bool {
        self.snapshot.is_legacy()
    }
}

/// Read a session's composition. A missing row is a `legacy` session, and the
/// result is locked so the composition cannot be changed behind the caller's
/// back.
pub fn load(conn: &Connection, session_id: &str) -> Result<StoredComposition> {
    let row = conn
        .query_row(
            "SELECT agent_id, agent_content_hash, model_id, permission_level,
                    skill_ids_json, skill_mode, captured_at, kind, composition_locked,
                    intent_card_json, tool_policy_json, expert_json, agent_uid
             FROM agent_session_compositions WHERE session_id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((
        agent_id,
        agent_content_hash,
        model_id,
        permission_level,
        skill_ids_json,
        skill_mode,
        captured_at,
        kind,
        composition_locked,
        intent_card_json,
        tool_policy_json,
        expert_json,
        agent_uid,
    )) = row
    else {
        return Ok(StoredComposition::legacy());
    };

    let skill_ids = serde_json::from_str::<Vec<opencot_protocol::ids::SkillId>>(&skill_ids_json)
        .with_context(|| format!("parse skill ids for session {session_id}"))?;

    let kind = match kind.as_str() {
        "pinned" => SessionCompositionKind::Pinned,
        _ => SessionCompositionKind::Legacy,
    };
    let snapshot = AgentCompositionSnapshot {
        agent_uid,
        agent_id: agent_id.map(opencot_protocol::ids::AgentId::new),
        agent_content_hash: (!agent_content_hash.is_empty()).then_some(agent_content_hash),
        model_id,
        permission_level,
        skill_ids: if kind == SessionCompositionKind::Pinned {
            Some(skill_ids)
        } else {
            None
        },
        // Only a pinned composition has a mode worth reporting: a legacy row
        // never acquired one, and saying `pinned` for it would be a claim.
        skill_mode: (kind == SessionCompositionKind::Pinned)
            .then(|| opencot_protocol::agents::SkillMode::parse(&skill_mode))
            .flatten(),
        captured_at,
        kind: Some(kind),
    };
    Ok(StoredComposition {
        snapshot,
        composition_locked: composition_locked != 0,
        // An unreadable pin is treated as no pin: the prompt builder then falls
        // back to the agent file, which is what the session was actually
        // running with before the column existed.
        intent_card: intent_card_json
            .and_then(|json| serde_json::from_str::<IntentCardPin>(&json).ok()),
        tool_policy: tool_policy_json
            .and_then(|json| serde_json::from_str::<crate::tool_policy::AgentToolPolicy>(&json).ok()),
        // Same rule as the two above: an unreadable pin reads as "no expert",
        // never as a guess. A session that pinned one and then had its row
        // damaged must not silently acquire a different expert.
        expert: expert_json.and_then(|json| serde_json::from_str::<ExpertPin>(&json).ok()),
    })
}

/// Whether a composition row exists at all. Distinguishes "pre-snapshot
/// session" from "session with a legacy marker", which the migration path and
/// the UI both care about.
pub fn exists(conn: &Connection, session_id: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM agent_session_compositions WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Record a composition for a session that has not produced content yet.
///
/// This is the create path: an empty session may be re-pointed at another
/// agent, model, tool policy or skill set, and that is allowed. A `legacy`
/// snapshot carrying an agent is rejected by the protocol before it reaches the
/// database.
pub fn save(
    conn: &Connection,
    session_id: &str,
    snapshot: &AgentCompositionSnapshot,
    now: i64,
) -> Result<()> {
    save_with_expert(conn, session_id, snapshot, None, now)
}

/// The same, with the expert layer the session starts under.
///
/// A separate entry rather than a fifth argument on [`save`] because every
/// existing caller — the session create path, the tests, the migration — has no
/// expert to name, and making them all pass `None` would be noise that hides the
/// one caller that does.
pub fn save_with_expert(
    conn: &Connection,
    session_id: &str,
    snapshot: &AgentCompositionSnapshot,
    expert: Option<ExpertPin>,
    now: i64,
) -> Result<()> {
    snapshot
        .validate()
        .map_err(|error| anyhow!("invalid composition: {error}"))?;
    let scope = conn.query_row(
        "SELECT w.id, w.root_path FROM logical_sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=?",
        [session_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)),
    ).optional()?;
    let agent_uid = match (&scope, &snapshot.agent_id) {
        (Some((workspace, path)), Some(id)) => {
            let root = std::path::Path::new(path);
            crate::resource::check_registration(conn, workspace, root)
                .map_err(|e| anyhow!("{}", e["message"]))?;
            let agent = crate::agents::get(conn, workspace, root, id.as_str())?
                .ok_or_else(|| anyhow!("agent not found in session workspace"))?;
            Some(agent.agent_uid)
        }
        _ => None,
    };
    if snapshot.agent_uid.is_some() && snapshot.agent_uid != agent_uid {
        return Err(anyhow!(
            "agentUid does not match the session workspace and agentId"
        ));
    }
    let root = scope.as_ref().map(|(_, path)| std::path::Path::new(path));
    let skill_ids = snapshot.skill_ids.clone().unwrap_or_default();
    let kind = snapshot.kind();
    // The card is resolved here rather than passed in by the caller: this is the
    // one place that knows which agent the session pinned, and the card is a
    // property of that agent. A caller that had to remember to send it would be
    // a second chance to forget.
    let intent_card = resolve_intent_pin(root, snapshot.agent_id.as_ref().map(|id| id.as_str()));
    // Resolved here for the same reason the card is: this is the one place that
    // knows which agent the session pinned. A session that pinned an agent keeps
    // the list it started with, so editing the agent later cannot widen what an
    // existing conversation may do.
    let tool_policy = resolve_tool_policy(root, snapshot.agent_id.as_ref().map(|id| id.as_str()));
    let tool_policy_json = tool_policy
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let intent_card_json = intent_card
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let expert_json = expert.as_ref().map(serde_json::to_string).transpose()?;
    conn.execute(
        "INSERT INTO agent_session_compositions (
           session_id, agent_id, agent_content_hash, model_id, permission_level,
           skill_ids_json, skill_mode, captured_at, kind, composition_locked, created_at, updated_at,
           intent_card_json, tool_policy_json, expert_json, agent_uid
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(session_id) DO UPDATE SET
           agent_id = excluded.agent_id,
           agent_uid = excluded.agent_uid,
           agent_content_hash = excluded.agent_content_hash,
           model_id = excluded.model_id,
           permission_level = excluded.permission_level,
           skill_ids_json = excluded.skill_ids_json,
           skill_mode = excluded.skill_mode,
           captured_at = excluded.captured_at,
           kind = excluded.kind,
           updated_at = excluded.updated_at,
           intent_card_json = excluded.intent_card_json,
           tool_policy_json = excluded.tool_policy_json,
           expert_json = excluded.expert_json",
        params![
            session_id,
            snapshot.agent_id.as_ref().map(|id| id.as_str()),
            snapshot.agent_content_hash.as_deref().unwrap_or_default(),
            snapshot.model_id,
            snapshot.permission_level,
            serde_json::to_string(&skill_ids)?,
            snapshot.skill_mode.unwrap_or_default().as_str(),
            snapshot.captured_at,
            kind.as_str(),
            now,
            intent_card_json,
            tool_policy_json,
            expert_json,
            agent_uid,
        ],
    )?;
    Ok(())
}

/* ── pinning an agent onto a session ─────────────────────────────────────── */

/// Why a session could not be pinned to an agent.
///
/// The facts a caller needs in order to act are carried, not just a verdict:
/// a refusal that only says "no" leaves the person who asked for the change
/// with nothing to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinAgentError {
    /// The session already carries an identity, and it is a different agent.
    AlreadyBound {
        session_id: String,
        existing: String,
        requested: String,
    },
    /// The session recorded "no agent" and must not acquire one retroactively.
    LegacySession { session_id: String },
    /// The agent does not exist in this workspace.
    UnknownAgent { agent_id: String, workspace_id: String },
    /// The agent declares no model, so it cannot be a session's identity.
    AgentHasNoModel { agent_id: String },
    /// `agentId` was given without a workspace to resolve it in.
    NoWorkspace,
    /// The agent or the pin could not be read or written.
    Failed { detail: String },
}

impl PinAgentError {
    /// The JSON-RPC code the surface reports this with.
    ///
    /// `-32010` is this host's "CONFLICT": the session is already taken by
    /// somebody else. It is deliberately not `-32009` (`LEASE_CONFLICT`), which
    /// means "a task holds a live lease" and is marked retryable — retrying a
    /// bound session with another agent can never succeed.
    pub fn code(&self) -> i64 {
        match self {
            Self::AlreadyBound { .. } => -32010,
            Self::LegacySession { .. } | Self::AgentHasNoModel { .. } | Self::NoWorkspace => {
                -32602
            }
            Self::UnknownAgent { .. } => -32004,
            Self::Failed { .. } => -32001,
        }
    }

    /// The message a person reads. A refusal names both agents.
    pub fn message(&self) -> String {
        match self {
            Self::AlreadyBound {
                session_id,
                existing,
                requested,
            } => format!(
                "session {session_id} is bound to agent {existing}; it cannot be re-pointed at {requested}"
            ),
            Self::LegacySession { session_id } => format!(
                "session {session_id} predates agent binding and cannot be pinned to an agent"
            ),
            Self::UnknownAgent {
                agent_id,
                workspace_id,
            } => format!("unknown agent {agent_id} in workspace {workspace_id}"),
            Self::AgentHasNoModel { agent_id } => format!(
                "agent {agent_id} declares no model, so it cannot be a session's identity"
            ),
            Self::NoWorkspace => {
                "workspaceId is required to bind an agent to a session".to_string()
            }
            Self::Failed { detail } => detail.clone(),
        }
    }
}

impl std::fmt::Display for PinAgentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl From<anyhow::Error> for PinAgentError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed {
            detail: error.to_string(),
        }
    }
}

/// What a pin attempt resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum PinPlan {
    /// The session already carries this agent: nothing to write.
    AlreadyPinned,
    /// The session is to be pinned to this snapshot.
    Pin(AgentCompositionSnapshot),
}

/// Resolve the pin a session should carry for `agent_id`, without writing it.
///
/// Split from the write so a refusal happens **before** the session row is
/// touched: an unknown agent or a session that already belongs to somebody else
/// must not leave a half-made session behind.
///
/// The existing pin is read first, because it is the session's identity: the
/// persona, the agent's own memory layer and the model all come from it. A
/// session that already carries an agent is never re-pointed — that would
/// rewrite the identity of a transcript that was produced under the old one.
pub fn plan_pin(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    workspace_id: Option<&str>,
    now: i64,
) -> Result<PinPlan, PinAgentError> {
    let requested = agent_id.trim();
    let Some(workspace_id) = workspace_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Err(PinAgentError::NoWorkspace);
    };
    if requested.is_empty() {
        return Err(PinAgentError::UnknownAgent {
            agent_id: requested.to_string(),
            workspace_id: workspace_id.to_string(),
        });
    }
    if exists(conn, session_id)? {
        let stored = load(conn, session_id)?;
        return match stored.snapshot.agent_id.as_ref().map(|id| id.as_str()) {
            Some(existing) if existing == requested => Ok(PinPlan::AlreadyPinned),
            Some(existing) => Err(PinAgentError::AlreadyBound {
                session_id: session_id.to_string(),
                existing: existing.to_string(),
                requested: requested.to_string(),
            }),
            // A row that says "no agent" is a recorded fact, not a missing one:
            // the protocol forbids backfilling it, and this host is not the
            // place to invent an identity a session never had.
            None => Err(PinAgentError::LegacySession {
                session_id: session_id.to_string(),
            }),
        };
    }
    let root = workspace_root(conn, workspace_id).ok_or_else(|| PinAgentError::UnknownAgent {
        agent_id: requested.to_string(),
        workspace_id: workspace_id.to_string(),
    })?;
    crate::resource::check_registration(conn, workspace_id, std::path::Path::new(&root))
        .map_err(|e| PinAgentError::Failed { detail: e["message"].to_string() })?;
    let agent = crate::agents::get(
        conn,
        workspace_id,
        std::path::Path::new(&root),
        requested,
    )
    .map_err(|error| PinAgentError::Failed {
        detail: error.to_string(),
    })?
    .ok_or_else(|| PinAgentError::UnknownAgent {
        agent_id: requested.to_string(),
        workspace_id: workspace_id.to_string(),
    })?;
    // A pinned composition names the model the session started with, and the
    // protocol rejects a pin without one. An agent that declares no model
    // therefore cannot be a session's identity — the same rule the composer
    // already applies when it refuses to start a session for such an agent.
    if agent.model_id.trim().is_empty() {
        return Err(PinAgentError::AgentHasNoModel {
            agent_id: requested.to_string(),
        });
    }
    Ok(PinPlan::Pin(AgentCompositionSnapshot {
        agent_uid: Some(agent.agent_uid.clone()),
        agent_id: Some(agent.id.clone()),
        agent_content_hash: Some(agent.content_hash.clone()),
        model_id: Some(agent.model_id.clone()),
        permission_level: Some(agent.permission_level.clone()),
        skill_ids: Some(agent.skill_ids.clone()),
        skill_mode: Some(agent.skill_mode),
        captured_at: Some(now),
        kind: Some(SessionCompositionKind::Pinned),
    }))
}

/// The root path of a workspace, read from the index.
fn workspace_root(conn: &Connection, workspace_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT root_path FROM workspaces WHERE id = ?1",
        params![workspace_id],
        |row| row.get(0),
    )
    .ok()
}

/// The card an agent mounts, as a pin the session keeps.
///
/// Read from `AGENT.md` at composition time — the moment the session is created
/// — so a later edit to the agent cannot change what this session runs with.
/// That is the whole point of pinning: the transcript has to describe a run that
/// actually happened.
fn resolve_intent_pin(
    root: Option<&std::path::Path>,
    agent_id: Option<&str>,
) -> Option<IntentCardPin> {
    let root = root?;
    match crate::agents::read_intent_mount(root, agent_id?)? {
        IntentMount::Card { card_id, version } => {
            // The hash makes the pin checkable: a version number alone does not
            // prove the bytes are still that build's bytes.
            let content_hash = version
                .and_then(|version| {
                    crate::intent_set::read_version(
                        &root.join(".opencot"),
                        &card_id,
                        version,
                    )
                    .ok()
                })
                .map(|draft| draft.content_hash())
                .unwrap_or_default();
            Some(IntentCardPin {
                card_id,
                version,
                content_hash,
            })
        }
        IntentMount::Follow | IntentMount::Off => None,
    }
}

/// The tool list an agent declares, as a pin the session keeps.
///
/// A missing agent, a missing file or an absent `tools:` line all answer `None`
/// — which means "no opinion" and leaves the run unfiltered. That is what those
/// sessions were already running with, so upgrading does not narrow anything by
/// accident.
fn resolve_tool_policy(
    root: Option<&std::path::Path>,
    agent_id: Option<&str>,
) -> Option<crate::tool_policy::AgentToolPolicy> {
    let policy = crate::agents::read_tool_policy(root?, agent_id?);
    // Nothing declared is stored as no pin rather than as "everything": the two
    // read the same today, and `None` keeps the column meaning "this session
    // never had a list" for a future reader.
    crate::tool_policy::is_filtered(&policy).then_some(policy)
}

/// Change a session's composition, enforcing the freeze.
///
/// `message_count` is the caller's durable message count (see
/// [`durable_message_count`]). The freeze itself is
/// [`can_change_session_composition`]'s job — this function only supplies the
/// inputs and reports the refusal.
pub fn set(
    conn: &Connection,
    session_id: &str,
    snapshot: &AgentCompositionSnapshot,
    message_count: u64,
    now: i64,
) -> Result<StoredComposition> {
    set_with_expert(conn, session_id, snapshot, message_count, None, now)
}

/// The same, pinning the expert layer the session starts under.
pub fn set_with_expert(
    conn: &Connection,
    session_id: &str,
    snapshot: &AgentCompositionSnapshot,
    message_count: u64,
    expert: Option<ExpertPin>,
    now: i64,
) -> Result<StoredComposition> {
    // A session with no row has not been composed yet, which is different from
    // a session that *is* legacy: only an existing row can already be locked.
    let composition_locked =
        exists(conn, session_id)? && load(conn, session_id)?.composition_locked;
    let lockable = SessionCompositionLockable {
        message_count,
        composition_locked,
    };
    if !can_change_session_composition(&lockable) {
        return Err(anyhow!(
            "session composition is frozen: the session has produced content or is locked"
        ));
    }
    save_with_expert(conn, session_id, snapshot, expert, now)?;
    load(conn, session_id)
}

/// Point a session at another model without touching its frozen identity.
///
/// The freeze inside [`set`] covers the agent, the persona hash, the tool policy
/// and the skill list: those are what a transcript was produced *under*, so
/// changing them would make old messages mean something they never said. A
/// model is not in that set — it is the one property a conversation is expected
/// to move between turns, which is why the TypeScript contract already has a
/// separate `applySessionModel` and why this has a separate entry point.
///
/// Refuses a session with no composition row: there is nothing to point, and
/// writing a row here would invent a pin (see [`StoredComposition::legacy`]).
pub fn set_model(
    conn: &Connection,
    session_id: &str,
    model_id: &str,
    now: i64,
) -> Result<StoredComposition> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return Err(anyhow!("modelId must not be blank"));
    }
    if !exists(conn, session_id)? {
        return Err(anyhow!(
            "session {session_id} has no composition, so it has no model to change"
        ));
    }
    conn.execute(
        "UPDATE agent_session_compositions
         SET model_id = ?2, updated_at = ?3
         WHERE session_id = ?1",
        params![session_id, model_id, now],
    )?;
    load(conn, session_id)
}

/// Freeze a session's composition on demand, before its first message.
pub fn lock(conn: &Connection, session_id: &str, now: i64) -> Result<StoredComposition> {
    conn.execute(
        "UPDATE agent_session_compositions
         SET composition_locked = 1, updated_at = ?2
         WHERE session_id = ?1",
        params![session_id, now],
    )?;
    load(conn, session_id)
}

/// Record that a session produced durable content.
///
/// The first message pins the composition: whatever the row holds at that
/// moment becomes the frozen identity, and the lock goes on. Subsequent calls
/// are no-ops for a `pinned` row — that is what stops a later agent edit from
/// rewriting a session's history.
///
/// A `legacy` row (or a session with no row at all) stays `legacy` and locked.
/// There is nothing to pin, and inventing an agent for a session that never
/// recorded one would be a lie.
pub fn observe_durable_content(
    conn: &Connection,
    session_id: &str,
    message_count: u64,
    now: i64,
) -> Result<StoredComposition> {
    if message_count == 0 {
        return load(conn, session_id);
    }
    let current = load(conn, session_id)?;
    if current.is_legacy() {
        // No usable composition to pin. Mark the session frozen so nothing can
        // write one in behind the renderer's back; the snapshot stays legacy.
        if exists(conn, session_id)? {
            conn.execute(
                "UPDATE agent_session_compositions
                 SET composition_locked = 1, updated_at = ?2
                 WHERE session_id = ?1 AND kind = 'legacy'",
                params![session_id, now],
            )?;
        }
        return load(conn, session_id);
    }
    conn.execute(
        "UPDATE agent_session_compositions
         SET composition_locked = 1, updated_at = ?2
         WHERE session_id = ?1",
        params![session_id, now],
    )?;
    load(conn, session_id)
}

/// Forget a session's composition. Used when the session itself is deleted;
/// a caller that wants to *change* a composition must use [`set`].
pub fn delete(conn: &Connection, session_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM agent_session_compositions WHERE session_id = ?1",
        params![session_id],
    )?;
    Ok(())
}

/// The session's durable message count, read from the transcript store.
///
/// This is a load-bearing number: it is what decides whether a composition may
/// still be changed, and getting it wrong does not fail loudly. Under-count and
/// every session looks empty, which silently un-freezes every composition —
/// meaning an agent edit could rewrite the history of a session that was
/// supposed to be pinned. That is precisely what rule 2 in the module docs
/// forbids.
///
/// A count that cannot be taken is a zero, not an error: the conservative
/// failure is "still empty", and every write path re-derives the count anyway.
pub fn durable_message_count(state: &crate::HostState, session_id: &str) -> Result<u64> {
    crate::session::store::durable_message_count(&state.runtime, session_id)
}

#[cfg(test)]
mod frozen_policy_tests {
    use super::*;

    /// A real host rather than hand-written DDL: `logical_sessions` is
    /// bootstrapped by `HostState::open`, not by the migration ledger, so a
    /// fixture that creates the table by hand drifts from the schema.
    fn fixture() -> (tempfile::TempDir, crate::HostState) {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO logical_sessions (id, runtime, status, created_at, updated_at)
                 VALUES ('s1', 'opencot', 'idle', 0, 0)",
                [],
            )
            .unwrap();
        (directory, state)
    }

    /// The point of the column: what a session may use is recorded once, not
    /// re-read from a file an edit can change underneath it.
    #[test]
    fn the_pinned_tool_list_survives_and_an_absent_one_reads_as_no_opinion() {
        let (_directory, state) = fixture();
        let conn = &state.runtime;
        conn.execute(
            "INSERT INTO agent_session_compositions
               (session_id, agent_id, agent_content_hash, model_id, permission_level,
                skill_ids_json, skill_mode, captured_at, kind, composition_locked,
                created_at, updated_at, tool_policy_json)
             VALUES ('s1', 'agent.x', '', 'm', 'ask', '[]', 'pinned', 0, 'pinned', 1, 0, 0, ?1)",
            params![r#"{"allow":["read","search_workspace_symbols"]}"#],
        )
        .unwrap();

        let stored = load(conn, "s1").unwrap();
        let policy = stored.tool_policy.expect("a pinned list");
        assert!(crate::tool_policy::permits(&policy, "read"));
        assert!(!crate::tool_policy::permits(&policy, "run_in_terminal"));

        // A session created before the column has no pin and no opinion: the
        // caller falls back to the file, which is what it was running with.
        conn.execute(
            "UPDATE agent_session_compositions SET tool_policy_json = NULL WHERE session_id = 's1'",
            [],
        )
        .unwrap();
        assert_eq!(load(conn, "s1").unwrap().tool_policy, None);
    }

    fn pinned_snapshot() -> AgentCompositionSnapshot {
        AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(opencot_protocol::ids::AgentId::new("agent.x")),
            agent_content_hash: None,
            model_id: Some("m".into()),
            permission_level: Some("ask".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: Some(opencot_protocol::agents::SkillMode::Pinned),
            captured_at: Some(0),
            kind: Some(SessionCompositionKind::Pinned),
        }
    }

    /// The expert pin is written once and read back verbatim — the same promise
    /// every other frozen field makes.
    #[test]
    fn a_session_pins_the_expert_it_started_with() {
        let (_directory, state) = fixture();
        let conn = &state.runtime;
        save_with_expert(
            conn,
            "s1",
            &pinned_snapshot(),
            Some(ExpertPin {
                id: "dev".into(),
                source: "workspace".into(),
                content_hash: "sha256:aaa".into(),
            }),
            1,
        )
        .unwrap();

        let stored = load(conn, "s1").unwrap();
        let pin = stored.expert.expect("a pinned expert");
        assert_eq!(pin.id, "dev");
        assert_eq!(pin.source, "workspace");
        assert_eq!(pin.content_hash, "sha256:aaa");
    }

    /// "No expert" and "not recorded" are the same answer, and neither may look
    /// like a pin with an empty id.
    #[test]
    fn a_session_without_an_expert_reads_back_none() {
        let (_directory, state) = fixture();
        let conn = &state.runtime;
        save(conn, "s1", &pinned_snapshot(), 1).unwrap();
        assert_eq!(load(conn, "s1").unwrap().expert, None);

        conn.execute(
            "UPDATE agent_session_compositions SET expert_json = '{not json' WHERE session_id = 's1'",
            [],
        )
        .unwrap();
        assert_eq!(load(conn, "s1").unwrap().expert, None);
    }
}
