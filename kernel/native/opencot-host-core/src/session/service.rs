// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde_json::{json, Value};

use crate::HostState;

/// A required, non-blank string parameter.
fn required(params: &Value, name: &str) -> Result<String, Value> {
    params
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| json!({ "code": -32602, "message": format!("{name} is required") }))
}

/// An optional string parameter. Blank is treated as absent rather than as an
/// empty label, so `label: ""` from a UI that cleared the field means "no label"
/// instead of writing a row whose name is invisible in a list.
fn optional(params: &Value, name: &str) -> Option<String> {
    params
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn storage_error(error: impl std::fmt::Display) -> Value {
    json!({ "code": -32001, "message": error.to_string() })
}

/// `session.pin` — keep a session at the top of the agent-sessions rail.
///
/// Takes the *desired* state rather than toggling, so a retry of a request that
/// already succeeded cannot un-pin the session. Toggling would make the call
/// non-idempotent, and a pin that flips on a double click is worse than no pin.
fn pin(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    use rusqlite::params;

    let session_id = required(params, "sessionId")?;
    let pinned = match params.get("pinned") {
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(json!({ "code": -32602, "message": "pinned must be a boolean" })),
        // Absent means "flip", which is the only case where the caller has not
        // said which way it wants — and the read makes that safe even here.
        None => {
            let current: i64 = state
                .runtime
                .query_row(
                    "SELECT COALESCE(is_pinned, 0) FROM logical_sessions WHERE id = ?1",
                    params![&session_id],
                    |row| row.get(0),
                )
                .map_err(|error| {
                    if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                        json!({ "code": -32004, "message": format!("session not found: {session_id}") })
                    } else {
                        storage_error(error)
                    }
                })?;
            current == 0
        }
    };
    let changed = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET is_pinned = ?2 WHERE id = ?1",
            params![&session_id, i64::from(pinned)],
        )
        .map_err(storage_error)?;
    if changed == 0 {
        return Err(json!({ "code": -32004, "message": format!("session not found: {session_id}") }));
    }
    Ok(json!({ "sessionId": session_id, "isPinned": pinned }))
}

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "session.split" | "session.trash" | "session.restore" | "session.purge" =>
            Some(super::lifecycle::change(state, method, params)),
        "session.create" => Some(crate::create_session(state, params)),
        "session.list" => Some(crate::list_sessions(state, params)),
        "session.get" => Some(crate::get_session(state, params)),
        "session.info" => Some(crate::session_info(state, params)),
        "session.settings.update" => Some(crate::update_session_settings(state, params)),
        "session.runtime.upsert" => Some(crate::upsert_runtime_session(state, params)),
        "session.runtime.list" => Some(crate::list_runtime_sessions(state, params)),
        "session.rename" => Some(crate::rename_session(state, params)),
        "session.pin" => Some(pin(state, params)),
        "session.archive" => Some(crate::archive_session(state, params)),
        "session.delete" => Some(crate::delete_session(state, params)),
        branching::FORK_METHOD => Some(branching::fork(state, params)),
        branching::EXPORT_METHOD => Some(branching::export(state, params)),
        branching::BRANCH_LIST_METHOD => Some(branching::list(state, params)),
        branching::BRANCH_ACTIVATE_METHOD => Some(branching::activate(state, params)),
        branching::BRANCH_RESET_METHOD => Some(branching::reset(state, params)),
        branching::BRANCH_DELETE_METHOD => Some(branching::delete(state, params)),
        branching::CHECKPOINT_CREATE_METHOD => Some(branching::checkpoint_create(state, params)),
        branching::CHECKPOINT_LIST_METHOD => Some(branching::checkpoint_list(state, params)),
        branching::CHECKPOINT_RESTORE_METHOD => Some(branching::checkpoint_restore(state, params)),
        "retention.preview" => Some(crate::retention_preview(state, params)),
        "retention.apply" => Some(crate::retention_apply(state, params)),
        // Session composition is owned by host-core: the agent-bound identity
        // of a session, frozen once it produces durable content.
        opencot_protocol::commands::AGENT_SESSION_COMPOSITION_GET_METHOD => {
            Some(composition::get(state, params))
        }
        opencot_protocol::commands::AGENT_SESSION_COMPOSITION_SET_METHOD => {
            Some(composition::set(state, params))
        }
        opencot_protocol::commands::AGENT_SESSION_COMPOSITION_LOCK_METHOD => {
            Some(composition::lock(state, params))
        }
        // A model is deliberately outside the composition freeze — see
        // `composition::set_model`. One method, because "this session now runs
        // on that model" is one fact.
        opencot_protocol::commands::AGENT_SESSION_MODEL_SET_METHOD => {
            Some(composition::set_model(state, params))
        }
        crew_writeback::APPEND_METHOD => Some(crew_writeback::append(state, params)),
        crew_writeback::LIST_METHOD => Some(crew_writeback::list(state, params)),
        _ => None,
    }
}

/// `session.fork` / `session.export` / `session.branch.*` / `session.checkpoint.*`
/// — branching a conversation, exporting a detached copy, and naming restore
/// points.
///
/// This module is the RPC skin over [`crate::session::store`]; the rules about
/// what a branch owns and where a fork point may be live there, not here. What
/// lives here is the *wire* concern: translating JSON-RPC errors into the codes
/// the renderer already handles, and refusing to leak a store error's wording
/// as an opaque `-32001` when it is really a bad request.
///
/// ## Two different things that both look like "fork"
///
/// [`fork`] makes a **branch**: same session, shared prefix, the two sides
/// diverge. [`export`] makes a **detached copy**: a new session with its own
/// turns, messages and parts, sharing nothing with the source. They are not
/// interchangeable and neither is a substitute for the other — a branch is
/// what you want to explore an alternative inside one conversation, a copy is
/// what you want to take somewhere else entirely.
///
/// This is also the reason `conversation.fork` is gone. It did the copy half,
/// but it wrote into `conversation_messages`, whose `content_json` has no
/// schema, so every copy it ever made was a second-class transcript the new
/// reader could not render. The copy semantics are worth keeping; that
/// particular implementation of them was not.
pub(crate) mod branching {
    use super::*;
    use crate::session::store;
    use rusqlite::params;
    use rusqlite::OptionalExtension;

    pub(super) const FORK_METHOD: &str = "session.fork";
    pub(super) const EXPORT_METHOD: &str = "session.export";
    pub(super) const BRANCH_LIST_METHOD: &str = "session.branch.list";
    pub(super) const BRANCH_ACTIVATE_METHOD: &str = "session.branch.activate";
    pub(super) const BRANCH_RESET_METHOD: &str = "session.branch.reset";
    pub(super) const BRANCH_DELETE_METHOD: &str = "session.branch.delete";
    pub(super) const CHECKPOINT_CREATE_METHOD: &str = "session.checkpoint.create";
    pub(super) const CHECKPOINT_LIST_METHOD: &str = "session.checkpoint.list";
    pub(super) const CHECKPOINT_RESTORE_METHOD: &str = "session.checkpoint.restore";

    /// A store error that is the caller's fault, not the host's.
    ///
    /// A fork point that is not on the current branch and a branch id that does
    /// not exist are both `-32602` rather than `-32001`: the renderer shows
    /// "invalid params" to the user and a generic storage error to nobody, so
    /// the split decides whether a wrong click is legible.
    fn client_error(error: anyhow::Error) -> Value {
        let message = error.to_string();
        let is_client = message.starts_with("turn ")
            || message.starts_with("branch ")
            || message.starts_with("checkpoint ")
            || message.starts_with("session ")
            || message.contains("is not on branch")
            || message.contains("belongs to branch");
        if is_client {
            serde_json::json!({ "code": -32602, "message": message })
        } else {
            storage_error(error)
        }
    }

    pub(super) fn fork(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let turn_id = required(params, "turnId")?;
        let branch_id = required(params, "branchId")?;
        let label = optional(params, "label");
        let now = crate::now_ms();
        let branch = store::fork_at(
            &state.runtime,
            &session_id,
            &turn_id,
            &branch_id,
            label.as_deref(),
            now,
        )
        .map_err(client_error)?;
        Ok(serde_json::json!({
            "sessionId": session_id,
            "branchId": branch.branch_id,
            "headTurnId": branch.head_turn_id,
            "baseTurnId": branch.base_turn_id,
            "parentBranchId": branch.parent_branch_id,
            "label": branch.label,
            "createdAt": branch.created_at,
        }))
    }

    /// Copy a session's transcript into a new, completely detached session.
    ///
    /// The copy gets its own id, its own turn chain, its own message ids and
    /// its own parts. Nothing links it back and nothing is shared, so editing
    /// one side can never reach the other — which is the whole point of an
    /// export and the reason it is not [`fork`].
    ///
    /// The source is read on the branch it is currently on, so what gets
    /// copied is what the user is looking at rather than a union of every
    /// branch they ever made. A turn tree is a path, so the copy is rebuilt as
    /// a path: the first copied turn is a root and each later one hangs off the
    /// previous.
    ///
    /// Composition is deliberately **not** copied. A composition pins an
    /// agent, a model, a tool policy and a skill list, and
    /// [`crate::session::composition`] freezes it on first durable content for
    /// exactly the reason that would be wrong here: an export is a new
    /// conversation that has produced no content yet, so it has earned no pin
    /// and must compose itself from whatever the user picks next.
    pub(super) fn export(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let source_id = required(params, "sessionId")?;
        let now = crate::now_ms();
        let target_id = optional(params, "newSessionId")
            .unwrap_or_else(|| format!("session-{now}-{}", export_suffix(&state.runtime, now)));

        let source: (Option<String>, Option<String>, String) = state
            .runtime
            .query_row(
                "SELECT workspace_id, project_path, title FROM logical_sessions WHERE id = ?1",
                params![&source_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|error| {
                if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                    serde_json::json!({ "code": -32004, "message": format!("session not found: {source_id}") })
                } else {
                    storage_error(error)
                }
            })?;

        // Read the source exactly as the user sees it, then cut at the
        // requested point. A marker that does not resolve is an error rather
        // than a silent full copy: a caller that asked for "up to message X" and
        // got everything back has no way to tell that X was not honoured.
        let transcript = store::list_branch_transcript(&state.runtime, &source_id)
            .map_err(storage_error)?;
        let at_message = params.get("atMessageId").and_then(Value::as_str);
        let at_turn = params.get("atTurnId").and_then(Value::as_str);
        let cut = at_message
            .and_then(|id| transcript.iter().position(|m| m.id == id))
            .map(|index| index + 1)
            .or_else(|| {
                at_turn
                    .and_then(|turn| transcript.iter().rposition(|m| m.turn_id == turn))
                    .map(|index| index + 1)
            });
        if (at_message.is_some() || at_turn.is_some()) && cut.is_none() {
            return Err(serde_json::json!({
                "code": -32602,
                "message": "atMessageId is not in the source transcript",
            }));
        }
        let kept: Vec<&store::Message> = match cut {
            Some(count) => transcript[..count].iter().collect(),
            None => transcript.iter().collect(),
        };
        if kept.is_empty() {
            return Err(serde_json::json!({
                "code": -32602,
                "message": "nothing to export: the source session has no messages on this branch",
            }));
        }

        let title = optional(params, "title").unwrap_or_else(|| format!("Copy of {}", source.2));
        let tx = state.runtime.unchecked_transaction().map_err(storage_error)?;
        state
            .runtime
            .execute(
                "INSERT INTO logical_sessions
                   (id, workspace_id, runtime, project_path, title, status, created_at, updated_at)
                 VALUES (?1, ?2, 'opencot', ?3, ?4, 'idle', ?5, ?5)",
                params![&target_id, source.0, source.1, title, now],
            )
            .map_err(storage_error)?;
        store::ensure_default_branch(&state.runtime, &target_id, now).map_err(storage_error)?;

        // One turn per distinct source turn, rebuilt as a straight line. Turn
        // ids are NOT carried over: they are keys into the source session's
        // tree, and reusing them would make the copy read as a branch of the
        // source rather than a transcript of it.
        let mut previous_turn: Option<String> = None;
        let mut turns_created = 0i64;
        for message in &kept {
            if previous_turn.as_deref() != Some(message.turn_id.as_str()) {
                let new_turn = format!("{}-t{}", target_id, turns_created + 1);
                store::insert_turn(
                    &state.runtime,
                    &target_id,
                    &new_turn,
                    previous_turn.as_deref(),
                    message.created_at,
                )
                .map_err(storage_error)?;
                previous_turn = Some(new_turn);
                turns_created += 1;
            }
            let turn_id = previous_turn.clone().expect("a turn exists by now");
            let new_message_id = format!("{}-{}-{}", target_id, turns_created, message.id);
            store::upsert_message(
                &state.runtime,
                &new_message_id,
                &target_id,
                &turn_id,
                &message.role,
                &message.content_json,
                message.created_at,
            )
            .map_err(storage_error)?;
            // Parts are copied by payload, not by id: `data_json` *is* the
            // part's content, and the id the reader hands out is derived from
            // the message id — which is already new here.
            if !message.parts.is_empty() {
                let parts: Vec<store::Part> = message
                    .parts
                    .iter()
                    .map(|part| store::Part {
                        idx: part.idx,
                        kind: part.kind.clone(),
                        data_json: part.data_json.clone(),
                    })
                    .collect();
                store::replace_parts(&state.runtime, &new_message_id, &parts).map_err(storage_error)?;
            }
        }
        if let Some(last) = previous_turn.as_deref() {
            store::complete_turn(&state.runtime, last, now).map_err(storage_error)?;
        }
        if let Some(last) = kept.last() {
            crate::session::active_work::fork_at(&tx, &source_id, &target_id, &last.id, now)
                .map_err(storage_error)?;
        }
        tx.commit().map_err(storage_error)?;

        Ok(serde_json::json!({
            "sessionId": target_id,
            "sourceSessionId": source_id,
            "title": title,
            "turns": turns_created,
            "messages": kept.len(),
        }))
    }

    /// A short suffix so two exports in the same millisecond still differ.
    /// Only a tiebreaker, not a correctness requirement — a caller that wants a
    /// stable id passes `newSessionId` instead.
    fn export_suffix(conn: &rusqlite::Connection, now: i64) -> String {
        let existing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM logical_sessions WHERE id LIKE 'session-' || ?1 || '-%'",
                params![now.to_string()],
                |row| row.get(0),
            )
            .unwrap_or(0);
        existing.to_string()
    }

    /// Refuse a session id that does not exist.
    ///
    /// `store::current_branch` creates the root branch on read, which is the
    /// right repair for a legacy session but the wrong answer for an id that was
    /// never a session: both `list` and `reset` would succeed and leave a `main`
    /// branch row behind for a conversation nobody has.
    fn require_session(state: &HostState, session_id: &str) -> Result<(), Value> {
        let exists: Option<i64> = state
            .runtime
            .query_row(
                "SELECT 1 FROM logical_sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        if exists.is_none() {
            return Err(serde_json::json!({
                "code": -32004,
                "message": format!("session not found: {session_id}"),
            }));
        }
        Ok(())
    }

    pub(super) fn list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        require_session(state, &session_id)?;
        let branches = store::list_branches(&state.runtime, &session_id).map_err(storage_error)?;
        let current = store::current_branch(&state.runtime, &session_id).map_err(storage_error)?;
        Ok(serde_json::json!({
            "branches": branches
                .iter()
                .map(|branch| serde_json::json!({
                    "branchId": branch.branch_id,
                    "headTurnId": branch.head_turn_id,
                    "baseTurnId": branch.base_turn_id,
                    "parentBranchId": branch.parent_branch_id,
                    "label": branch.label,
                    "createdAt": branch.created_at,
                    "isCurrent": branch.branch_id == current.branch_id,
                }))
                .collect::<Vec<_>>(),
            "currentBranchId": current.branch_id,
        }))
    }

    pub(super) fn activate(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let branch_id = required(params, "branchId")?;
        // Checked here rather than letting the UPDATE silently match zero rows:
        // activating a branch that does not exist would leave the session on
        // whatever it was on, and the caller would render a switch that did
        // nothing.
        if store::get_branch(&state.runtime, &session_id, &branch_id)
            .map_err(storage_error)?
            .is_none()
        {
            return Err(serde_json::json!({
                "code": -32602,
                "message": format!("branch not found: {branch_id}"),
            }));
        }
        store::set_current_branch(&state.runtime, &session_id, &branch_id).map_err(client_error)?;
        Ok(serde_json::json!({ "sessionId": session_id, "currentBranchId": branch_id }))
    }

    /// Discard every turn the current branch created, keeping what it inherited.
    ///
    /// The honest "start over": a checkpoint is a point the user named and can
    /// consume, while this always means the same thing and works as often as the
    /// user asks. On a fork the inherited prefix survives — resetting a branch
    /// is not deleting the conversation it branched from.
    pub(super) fn reset(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        require_session(state, &session_id)?;
        let removed = store::reset_branch(&state.runtime, &session_id).map_err(client_error)?;
        let messages =
            store::list_branch_transcript(&state.runtime, &session_id).map_err(storage_error)?;
        let branch = store::current_branch(&state.runtime, &session_id).map_err(storage_error)?;
        Ok(serde_json::json!({
            "sessionId": session_id,
            "branchId": branch.branch_id,
            "removedMessages": removed,
            "messageCount": messages.len(),
        }))
    }

    /// Close a branch: its own turns and its restore points go, the prefix stays.
    ///
    /// Deleting the branch the session is on is allowed from the UI's point of
    /// view ("close this branch") but not from the store's: something has to be
    /// current. So the session moves to the parent first, then the branch goes.
    /// The root branch is refused — it *is* the conversation, and the caller's
    /// answer for that is deleting the session.
    pub(super) fn delete(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let branch_id = required(params, "branchId")?;
        require_session(state, &session_id)?;
        let branch = store::get_branch(&state.runtime, &session_id, &branch_id)
            .map_err(storage_error)?
            .ok_or_else(|| {
                serde_json::json!({
                    "code": -32004,
                    "message": format!("branch not found: {branch_id}"),
                })
            })?;
        let current = store::current_branch(&state.runtime, &session_id).map_err(storage_error)?;
        if current.branch_id == branch_id {
            let parent = branch
                .parent_branch_id
                .clone()
                .unwrap_or_else(|| "main".to_owned());
            store::set_current_branch(&state.runtime, &session_id, &parent).map_err(client_error)?;
        }
        let (removed, next) = store::delete_branch(&state.runtime, &session_id, &branch_id)
            .map_err(client_error)?;
        let messages =
            store::list_branch_transcript(&state.runtime, &session_id).map_err(storage_error)?;
        Ok(serde_json::json!({
            "sessionId": session_id,
            "branchId": branch_id,
            "currentBranchId": next,
            "removedMessages": removed,
            "messageCount": messages.len(),
        }))
    }

    pub(super) fn checkpoint_create(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let turn_id = required(params, "turnId")?;
        let label = optional(params, "label").unwrap_or_else(|| "Checkpoint".to_owned());
        let now = crate::now_ms();
        let id = optional(params, "checkpointId")
            .unwrap_or_else(|| format!("ckpt-{session_id}-{turn_id}-{now}"));
        let checkpoint = store::create_checkpoint(
            &state.runtime,
            &session_id,
            &id,
            &turn_id,
            &label,
            now,
        )
        .map_err(client_error)?;
        Ok(serde_json::json!({
            "checkpointId": checkpoint.id,
            "branchId": checkpoint.branch_id,
            "turnId": checkpoint.turn_id,
            "label": checkpoint.label,
            "createdAt": checkpoint.created_at,
        }))
    }

    pub(super) fn checkpoint_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let checkpoints = store::list_checkpoints(&state.runtime, &session_id).map_err(storage_error)?;
        Ok(serde_json::json!({
            "checkpoints": checkpoints
                .iter()
                .map(|checkpoint| serde_json::json!({
                    "checkpointId": checkpoint.id,
                    "branchId": checkpoint.branch_id,
                    "turnId": checkpoint.turn_id,
                    "label": checkpoint.label,
                    "createdAt": checkpoint.created_at,
                }))
                .collect::<Vec<_>>(),
        }))
    }

    pub(super) fn checkpoint_restore(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let checkpoint_id = required(params, "checkpointId")?;
        let removed =
            store::restore_checkpoint(&state.runtime, &session_id, &checkpoint_id).map_err(client_error)?;
        let messages = store::list_branch_transcript(&state.runtime, &session_id).map_err(storage_error)?;
        Ok(serde_json::json!({
            "sessionId": session_id,
            "checkpointId": checkpoint_id,
            "removedMessages": removed,
            "messageCount": messages.len(),
        }))
    }
}

/// `session.crewWriteback.*` — a finished crew run written back into the
/// **initiating** agent's session.
///
/// Why it is here and not in the renderer: a writeback that lives in a Jotai
/// atom is gone after a restart, so the result a user can come back to would
/// not exist. This appends to the session's rollout transcript, which is what
/// `session.get` and `replay` already read, so durability comes from the same
/// place every other session message comes from.
///
/// What it deliberately does not do:
///
/// * **No composition write.** A crew result carries no preset, model, tool set
///   or expert version, and this path never calls [`composition::set`] or
///   [`composition::observe_durable_content`]. `composition_snapshot`,
///   `composition_locked` and the pinned expert refs come back byte-identical
///   after a writeback.
/// * **No artifact emission.** The host records what a run reported; it never
///   opens anything and never turns a uri into a local path. `openRequest` is a
///   value only the renderer's resource policy may produce, and it is derived
///   for one workspace root, so it is dropped on the way in and re-derived on
///   the way out.
/// * **No second run identity.** Every persisted part has to name this run, so
///   a result can always be traced back from the session to the run.
pub(crate) mod crew_writeback {
    use super::*;
    use crate::session::rollout::{self, RolloutEvent, RolloutWriter};
    use rusqlite::OptionalExtension;
    use serde_json::{json, Value};

    pub(super) const APPEND_METHOD: &str = "session.crewWriteback.append";
    pub(super) const LIST_METHOD: &str = "session.crewWriteback.list";

    /// Idempotence key in the ingest ledger. One run writes back once, however
    /// many times the renderer retries.
    const EVENT_PREFIX: &str = "crew-result:";
    /// The only three part types a session may carry from a crew run.
    const CREW_PART_TYPES: [&str; 3] = ["crewProgress", "crewHandoff", "crewArtifact"];

    fn invalid(message: impl Into<String>) -> Value {
        json!({ "code": -32602, "message": message.into() })
    }

    fn storage_error(error: impl std::fmt::Display) -> Value {
        json!({ "code": -32001, "message": error.to_string() })
    }

    fn required(params: &Value, name: &str) -> Result<String, Value> {
        params
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("{name} is required")))
    }

    /// Same derivation as `crewResultMessageId` in
    /// `renderer/src/lib/crew-session-writeback.ts`, so a renderer that sends
    /// nothing still addresses one message per run.
    pub(crate) fn message_id_for(run_id: &str) -> String {
        format!("crew:result:{run_id}")
    }

    /// The safety gate's emission rule, restated for the shape this layer has.
    ///
    /// `pass` emits; `needs_revision` and `block` do not; a step the gate never
    /// judged is not gated. This is the same rule as
    /// `allowsArtifactEmission` in `main/services/content-safety-gate.ts`,
    /// where `producesArtifact` is the literal `true` only in the `pass` arm.
    /// The host repeats it because it is the authority for what gets persisted:
    /// a renderer that offered a blocked artifact anyway would still have it
    /// dropped here.
    fn allows_artifact_emission(decision: Option<&str>) -> bool {
        match decision {
            Some("pass") | None => true,
            _ => false,
        }
    }

    struct SafetyDecision {
        step_id: String,
        decision: String,
        at: i64,
    }

    fn parse_safety_decisions(params: &Value) -> Vec<SafetyDecision> {
        params
            .get("safetyDecisions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(SafetyDecision {
                            step_id: item.get("stepId")?.as_str()?.trim().to_owned(),
                            decision: item.get("decision")?.as_str()?.trim().to_owned(),
                            at: item.get("at").and_then(Value::as_i64).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The last decision for a step wins, so a re-judged step that was later
    /// cleared is no longer suppressed.
    fn last_decision<'a>(decisions: &'a [SafetyDecision], step_id: &str) -> Option<&'a str> {
        let mut latest: Option<&SafetyDecision> = None;
        for decision in decisions.iter().filter(|item| item.step_id == step_id) {
            match latest {
                None => latest = Some(decision),
                Some(previous) if decision.at >= previous.at => latest = Some(decision),
                Some(_) => {}
            }
        }
        latest.map(|decision| decision.decision.as_str())
    }

    /// Drop every derived, workspace-scoped field. `openRequest` and
    /// `blockedReason` are answers the resource policy gives for *one* root
    /// path; a stale copy persisted here would outlive that root and would be
    /// rendered as if it were still true.
    fn without_derived_fields(item: &Value) -> Value {
        let mut out = item.clone();
        if let Some(object) = out.as_object_mut() {
            object.remove("openRequest");
            object.remove("blockedReason");
        }
        out
    }

    /// Artifacts this run may persist, plus how many the safety gate withheld.
    fn persistable_artifacts(
        params: &Value,
        decisions: &[SafetyDecision],
    ) -> (Vec<Value>, usize) {
        let mut kept = Vec::new();
        let mut suppressed = 0usize;
        for item in params
            .get("artifacts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let step_id = item
                .get("stepId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if allows_artifact_emission(last_decision(decisions, step_id)) {
                kept.push(without_derived_fields(item));
            } else {
                suppressed += 1;
            }
        }
        (kept, suppressed)
    }

    /// The part list as persisted: crew parts only, all naming this run, and
    /// with the artifact list replaced by what the gate allowed.
    fn persistable_parts(
        params: &Value,
        run_id: &str,
        artifacts: &[Value],
        suppressed: usize,
    ) -> Result<Vec<Value>, Value> {
        let parts = params
            .get("parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if parts.is_empty() {
            return Err(invalid("parts must carry at least one crew part"));
        }
        let mut out = Vec::new();
        for part in parts {
            let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
            if !CREW_PART_TYPES.contains(&kind) {
                continue;
            }
            if part.get("runId").and_then(Value::as_str) != Some(run_id) {
                // A part pointing at another run would leave the session with a
                // result nobody can trace back to a run.
                return Err(invalid("every crew part must carry the written runId"));
            }
            let mut part = part.clone();
            if kind == "crewArtifact" {
                if let Some(object) = part.as_object_mut() {
                    object.insert("artifacts".into(), Value::Array(artifacts.to_vec()));
                    object.insert("suppressedCount".into(), json!(suppressed));
                }
            }
            out.push(part);
        }
        if out.is_empty() {
            return Err(invalid("no crew part survived validation"));
        }
        Ok(out)
    }

    /// The durable record, built once and shared by the session and the
    /// conversation append so both land the same bytes.
    pub(crate) struct Writeback {
        pub message_id: String,
        pub turn_id: String,
        pub run_id: String,
        pub seq: i64,
        pub content_json: String,
        pub artifacts_emitted: usize,
        pub artifacts_suppressed: usize,
    }

    pub(crate) fn build(params: &Value, seq: i64) -> Result<Writeback, Value> {
        let run_id = required(params, "crewRunId")?;
        let crew_id = required(params, "crewId")?;
        let message_id = required(params, "messageId").unwrap_or_else(|_| message_id_for(&run_id));
        let turn_id = required(params, "turnId").unwrap_or_else(|_| message_id.clone());
        let decisions = parse_safety_decisions(params);
        let (artifacts, suppressed) = persistable_artifacts(params, &decisions);
        let parts = persistable_parts(params, &run_id, &artifacts, suppressed)?;

        let crew_result = json!({
            "runId": run_id,
            "crewId": crew_id,
            "crewName": params.get("crewName").and_then(Value::as_str).unwrap_or_default(),
            "status": params.get("status").and_then(Value::as_str).unwrap_or("completed"),
            "outcome": params.get("outcome").and_then(Value::as_str).unwrap_or("completed"),
            "summary": params.get("summary").and_then(Value::as_str).unwrap_or_default(),
            "sourceSessionId": params.get("sourceSessionId").cloned().unwrap_or(Value::Null),
            "markdown": params.get("markdown").and_then(Value::as_str).unwrap_or_default(),
            "parts": parts,
            "safetyDecisions": decisions
                .iter()
                .map(|decision| json!({
                    "stepId": decision.step_id,
                    "decision": decision.decision,
                    "at": decision.at,
                }))
                .collect::<Vec<_>>(),
            "unsupported": params.get("unsupported").cloned().unwrap_or_else(|| json!([])),
            "artifactsEmitted": artifacts.len(),
            "artifactsSuppressed": suppressed,
        });
        let summary = crew_result["summary"].as_str().unwrap_or_default().to_owned();
        let content = json!({ "text": summary, "parts": parts, "crewResult": crew_result });
        Ok(Writeback {
            message_id,
            turn_id,
            run_id,
            seq,
            content_json: content.to_string(),
            artifacts_emitted: artifacts.len(),
            artifacts_suppressed: suppressed,
        })
    }

    pub(super) fn append(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let run_id = required(params, "crewRunId")?;
        let message_id = required(params, "messageId").unwrap_or_else(|_| message_id_for(&run_id));
        let event_id = format!("{EVENT_PREFIX}{run_id}");

        let transcript = rollout::rollout_path(&state.rollout_root, &session_id);
        let replay = rollout::replay(&transcript).map_err(storage_error)?;
        let recorded = replay.messages.iter().find(|message| message.id == message_id);
        let logged: bool = state
            .runtime
            .query_row(
                "SELECT 1 FROM runtime_ingest_events WHERE event_id=?1",
                [&event_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(storage_error)?
            .is_some();
        if let Some(existing) = recorded {
            // The transcript already holds this run's result. Re-writing the
            // same run appends nothing, so parts can never duplicate on replay.
            return Ok(json!({
                "messageId": existing.id,
                "turnId": existing.turn_id,
                "runId": run_id,
                "seq": existing.seq,
                "duplicate": true,
            }));
        }
        if logged {
            return Err(json!({
                "code": -32008,
                "message": format!("crew run {run_id} was already written back to this session")
            }));
        }

        // `seq` is monotonic per session, and the transcript store is the
        // counter. It used to be `rollout.messages.len() + 1`, which stopped
        // counting the moment `message.append` began writing to SQLite instead
        // of the JSONL — two sources, one of which is now the authority.
        let durable = crate::session::store::durable_message_count(&state.runtime, &session_id)
            .map_err(storage_error)?;
        let writeback = build(params, durable as i64 + 1)?;
        let now = crate::now_ms();
        state
            .runtime
            .execute(
                "INSERT OR IGNORE INTO logical_sessions (id, runtime, status, created_at, updated_at)
                 VALUES (?1, 'opencot', 'idle', ?2, ?2)",
                rusqlite::params![&session_id, now],
            )
            .map_err(storage_error)?;
        let mut writer =
            RolloutWriter::open(&state.rollout_root, &session_id).map_err(storage_error)?;
        writer
            .append(&RolloutEvent::Message {
                id: writeback.message_id.clone(),
                turn_id: writeback.turn_id.clone(),
                seq: writeback.seq,
                role: "assistant".to_owned(),
                content_json: writeback.content_json.clone(),
                at: now,
            })
            .map_err(storage_error)?;
        // …and into the transcript store, so a crew result counts toward the
        // durable message total and shows up in the chat panel's history.
        let resolved_turn = crate::session::store::resolve_turn(
            &state.runtime,
            &session_id,
            Some(&writeback.turn_id),
            now,
        )
        .map_err(storage_error)?;
        crate::session::store::upsert_message(
            &state.runtime,
            &writeback.message_id,
            &session_id,
            &resolved_turn,
            "assistant",
            &writeback.content_json,
            now,
        )
        .map_err(storage_error)?;
        state
            .runtime
            .execute(
                "INSERT OR IGNORE INTO runtime_ingest_events
                    (event_id, session_id, turn_id, role, source_type, source_id, created_at)
                 VALUES (?1, ?2, ?3, 'assistant', 'crew', ?4, ?5)",
                rusqlite::params![&event_id, &session_id, &writeback.turn_id, &run_id, now],
            )
            .map_err(storage_error)?;
        Ok(json!({
            "messageId": writeback.message_id,
            "turnId": writeback.turn_id,
            "runId": writeback.run_id,
            "seq": writeback.seq,
            "duplicate": false,
            "artifactsEmitted": writeback.artifacts_emitted,
            "artifactsSuppressed": writeback.artifacts_suppressed,
        }))
    }

    /// Every crew result this session holds, in transcript order. The renderer
    /// replays these on re-hydrate instead of trusting its own memory.
    pub(super) fn list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = required(params, "sessionId")?;
        let replay = rollout::replay(&rollout::rollout_path(
            &state.rollout_root,
            &session_id,
        ))
        .map_err(storage_error)?;
        let mut results = Vec::new();
        for message in &replay.messages {
            let Ok(content) = serde_json::from_str::<Value>(&message.content_json) else {
                continue;
            };
            let Some(crew_result) = content.get("crewResult") else {
                continue;
            };
            results.push(json!({
                "messageId": message.id,
                "turnId": message.turn_id,
                "seq": message.seq,
                "createdAt": message.created_at,
                "crewResult": crew_result,
            }));
        }
        Ok(json!({ "results": results }))
    }
}

/// `agentSession.composition.*` handlers.
///
/// The freeze rule is not re-implemented here: the protocol's
/// `AgentSessionCompositionSetRequest::validate` and
/// `can_change_session_composition` decide whether a session may change, and
/// [`composition`] decides what the change looks like on disk.
mod composition {
    use super::*;
    use crate::session::composition;
    use opencot_protocol::commands::{
        AgentSessionCompositionGetRequest, AgentSessionCompositionGetResponse,
        AgentSessionCompositionLockRequest,
        AgentSessionCompositionSetRequest,
    };
    use opencot_protocol::agents::can_change_session_composition;
    use serde_json::json;

    fn invalid_params(error: impl std::fmt::Display) -> Value {
        json!({ "code": -32602, "message": error.to_string() })
    }

    fn storage_error(error: impl std::fmt::Display) -> Value {
        json!({ "code": -32001, "message": error.to_string() })
    }

    /// Durable message count straight from the rollout transcript, so the
    /// freeze follows the content that actually exists rather than a counter
    /// the caller could get wrong.
    fn message_count(state: &HostState, session_id: &str) -> u64 {
        composition::durable_message_count(state, session_id).unwrap_or(0)
    }

    pub(super) fn get(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let request =
            serde_json::from_value::<AgentSessionCompositionGetRequest>(params.clone())
                .map_err(invalid_params)?;
        request.validate().map_err(invalid_params)?;
        // A session with no composition row is a pre-snapshot session: it comes
        // back as `kind: "legacy"` with no expert versions, never as a guess.
        let stored = composition::load(&state.runtime, request.session_id.as_str())
            .map_err(storage_error)?;
        // The pin travels with the answer: "which card is this session on" is a
        // recorded fact, and re-deriving it from `AGENT.md` would answer with
        // what the agent mounts *now* instead of what the session started with.
        let response = AgentSessionCompositionGetResponse {
            composition: stored.snapshot,
            intent_card: stored.intent_card,
        };
        serde_json::to_value(response).map_err(storage_error)
    }

    pub(super) fn set(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let request =
            serde_json::from_value::<AgentSessionCompositionSetRequest>(params.clone())
                .map_err(invalid_params)?;
        request.validate().map_err(invalid_params)?;

        // The request carries the caller's view of the lockable fields; the host
        // adds what it actually knows (its own lock flag, the durable message
        // count) and asks the one shared guard. A session with no composition
        // row is not yet composed, not frozen, so only an existing row counts.
        let durable = message_count(state, request.session_id.as_str());
        let stored = composition::load(&state.runtime, request.session_id.as_str())
            .map_err(storage_error)?;
        let host_lock = composition::exists(&state.runtime, request.session_id.as_str())
            .map_err(storage_error)?
            && stored.composition_locked;
        let refused = !can_change_session_composition(&request.lockable())
            || !can_change_session_composition(&opencot_protocol::agents::SessionCompositionLockable {
                message_count: durable,
                composition_locked: host_lock,
            });
        if refused {
            return Err(json!({
                "code": -32008,
                "message": "session composition is frozen: the session has produced content or is locked"
            }));
        }
        let next = composition::set_with_expert(
            &state.runtime,
            request.session_id.as_str(),
            &request.composition,
            durable,
            request.expert.map(|pin| composition::ExpertPin {
                id: pin.id,
                source: pin.source,
                content_hash: pin.content_hash,
            }),
            crate::now_ms(),
        )
        .map_err(invalid_params)?;
        serde_json::to_value(json!({ "composition": next.snapshot })).map_err(storage_error)
    }

    pub(super) fn lock(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let request =
            serde_json::from_value::<AgentSessionCompositionLockRequest>(params.clone())
                .map_err(invalid_params)?;
        request.validate().map_err(invalid_params)?;
        let durable = message_count(state, request.session_id.as_str());
        // Locking is a one-way door, not a privileged operation: it is always
        // allowed. A session that already produced content goes through the
        // first-content path so its expert versions get pinned on the way in.
        let count = durable.max(request.message_count);
        let stored = if count > 0 {
            composition::observe_durable_content(
                &state.runtime,
                request.session_id.as_str(),
                count,
                crate::now_ms(),
            )
        } else {
            composition::lock(&state.runtime, request.session_id.as_str(), crate::now_ms())
        }
        .map_err(storage_error)?;
        serde_json::to_value(json!({
            "composition": stored.snapshot,
            "compositionLocked": stored.composition_locked
        }))
        .map_err(storage_error)
    }

    /// `session.model.set` — move one session onto another model.
    ///
    /// Takes effect from the **next** turn: this turn's adapter was built for
    /// the model it started on (see `HostRuntime::start_run_with_id`), and
    /// rebuilding it mid-stream would change which model an answer came from
    /// halfway through the answer. Saying so in the tool result is what keeps
    /// the model from claiming a switch it cannot yet make.
    pub(super) fn set_model(state: &mut HostState, params: &Value) -> Result<Value, Value> {
        let session_id = super::required(params, "sessionId")?;
        let model_id = super::required(params, "modelId")?;
        let stored = composition::set_model(
            &state.runtime,
            session_id.as_str(),
            model_id.as_str(),
            crate::now_ms(),
        )
        .map_err(|error| json!({ "code": -32008, "message": error.to_string() }))?;
        serde_json::to_value(json!({
            "sessionId": session_id,
            "modelId": stored.snapshot.model_id,
            "composition": stored.snapshot,
        }))
        .map_err(storage_error)
    }
}
