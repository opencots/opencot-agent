// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `switch_model` — let an agent move its own conversation onto another model.
//!
//! ## What the list is, and why it is the agent's
//!
//! An agent may declare several models (`models:` in `AGENT.md`, surfaced as
//! `Agent::model_ids`). `model:` stays the default the session starts on; the
//! list is the set it may move to. The check here is against that list and
//! nothing else — not "any model this install has configured". A tool that
//! accepted any configured id would let an agent start spending somebody's
//! quota on a model they never chose for it, and the person would find out from
//! a bill rather than from the screen.
//!
//! ## Why the switch lands on the session, not on this request
//!
//! The adapter for a run is built once, before the first token (`see
//! HostRuntime::start_run_with_id`). Nothing in this tool can retarget a request
//! that is already streaming — so the honest effect is "from the next message",
//! the tool result says exactly that, and the prompt says it too. Pretending
//! otherwise would produce an agent that claims it switched models while its
//! answer is still coming from the old one.
//!
//! ## Why a second connection
//!
//! Same reason as `intent_load` and `skill_load`: the host's `Connection` sits
//! behind the mutex the run loop is driving, and a tool executes *during* the
//! turn. A short connection to a WAL database is cheaper than serialising this
//! write behind the whole turn.

use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolError, ToolInvocation, ToolResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

pub const TOOL_NAME: &str = "switch_model";

pub struct SwitchModelTool {
    runtime_path: PathBuf,
}

impl SwitchModelTool {
    pub fn new(runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_path: runtime_path.into(),
        }
    }
}

#[async_trait]
impl ToolExecutor for SwitchModelTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let model = request
            .arguments
            .get("model")
            .or_else(|| request.arguments.get("modelId"))
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "switch_model requires a model id string, copied exactly as listed".into(),
                )
            })?
            .to_owned();
        let run_id = request
            .run_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "switch_model needs the run it belongs to; the session is resolved from it"
                        .into(),
                )
            })?;
        let session_id = request
            .scope
            .as_ref()
            .and_then(|scope| scope.session_id.clone());

        let runtime_path = self.runtime_path.clone();
        let switched = tokio::task::spawn_blocking(move || {
            switch(&runtime_path, session_id.as_deref(), &run_id, &model)
        })
        .await
        .map_err(|error| {
            ToolError::Io(std::io::Error::other(format!(
                "switch_model task failed: {error}"
            )))
        })??;

        Ok(ToolResult {
            output: json!({
                "model": switched.model,
                "previous": switched.previous,
                // Named so the model can repeat it truthfully: an agent that
                // says "switched" without this reads as a lie to anyone who
                // watches the next reply come from the old model.
                "takesEffect": "next-message",
                "note": "This conversation now runs on that model from the next message on. \
                         The reply you are writing now still comes from the previous model.",
            }),
            operation_id: None,
        })
    }

    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[derive(Debug)]
struct Switched {
    model: String,
    previous: Option<String>,
}

fn switch(
    runtime_path: &std::path::Path,
    scope_session: Option<&str>,
    run_id: &str,
    model: &str,
) -> Result<Switched, ToolError> {
    let conn = Connection::open(runtime_path).map_err(|error| {
        ToolError::ExecutorUnavailable(format!("cannot read the host database: {error}"))
    })?;
    let session_id = match scope_session.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => id.to_owned(),
        // A scope that names no session is not a reason to guess one: the run
        // row is the authority, and it is one column away.
        None => conn
            .query_row(
                "SELECT session_id FROM runs WHERE id = ?1",
                params![run_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!("cannot read run {run_id}: {error}"))
            })?
            .ok_or_else(|| {
                ToolError::InvalidArguments(format!("unknown run: {run_id}"))
            })?,
    };

    let composition = crate::session::composition::load(&conn, session_id.as_str()).map_err(|error| {
        ToolError::ExecutorUnavailable(format!("cannot read session {session_id}: {error}"))
    })?;
    let previous = composition.snapshot.model_id.clone();
    let Some(agent_id) = composition
        .snapshot
        .agent_id
        .as_ref()
        .map(|id| id.as_str().to_owned())
    else {
        return Err(ToolError::InvalidArguments(format!(
            "session {session_id} has no agent, so it declares no model list to switch within"
        )));
    };

    // An agent's identity is `(workspace_id, id)` — two repositories may both
    // have an `agent.ws-reviewer`, with different `model:` and `models:` lines.
    // Looking one up by id alone and taking the first row resolved the session
    // against *another* repository's agent, whose list then refused the very
    // model this one allowed ("model X is not one this agent may use; it may
    // switch between: <the other workspace's model>"). The session's own
    // workspace is the scope, and it is one column away.
    let workspace_id: Option<String> = conn
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id = ?1",
            params![session_id.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|error| {
            ToolError::ExecutorUnavailable(format!("cannot read session {session_id}: {error}"))
        })?
        .flatten();
    let Some(workspace_id) = workspace_id.filter(|id| !id.trim().is_empty()) else {
        return Err(ToolError::InvalidArguments(format!(
            "session {session_id} belongs to no workspace, so its agent cannot be resolved"
        )));
    };
    let root: Option<String> = conn
        .query_row(
            "SELECT root_path FROM workspaces WHERE id = ?1",
            params![workspace_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| {
            ToolError::ExecutorUnavailable(format!("cannot resolve workspace {workspace_id}: {error}"))
        })?;
    let Some(root) = root else {
        return Err(ToolError::InvalidArguments(format!(
            "workspace {workspace_id} has no root, so agent {agent_id} cannot be read"
        )));
    };
    let agent = crate::agents::get(
        &conn,
        workspace_id.as_str(),
        std::path::Path::new(&root),
        agent_id.as_str(),
    )
    .map_err(|error| ToolError::ExecutorUnavailable(error.to_string()))?
    .ok_or_else(|| {
        ToolError::InvalidArguments(format!(
            "agent {agent_id} no longer exists in workspace {workspace_id}"
        ))
    })?;

    let allowed = agent.models_it_may_use();
    if !allowed.iter().any(|candidate| candidate == model) {
        // The refusal names the set. "Not allowed" alone leaves the model
        // inventing a near-miss id and trying again, and each try is a turn.
        return Err(ToolError::InvalidArguments(format!(
            "model {model:?} is not one this agent may use; it may switch between: {}",
            if allowed.is_empty() {
                "(none declared)".to_string()
            } else {
                allowed.join(", ")
            }
        )));
    }
    if previous.as_deref() == Some(model) {
        // Not an error: the model asked for the state that already holds, and a
        // failure here would send it looking for a workaround.
        return Ok(Switched {
            model: model.to_owned(),
            previous,
        });
    }
    crate::session::composition::set_model(&conn, session_id.as_str(), model, crate::now_ms())
        .map_err(|error| {
            ToolError::ExecutorUnavailable(format!("cannot point the session at {model}: {error}"))
        })?;
    Ok(Switched {
        model: model.to_owned(),
        previous,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    /// A session pinned to an agent that declares `models`, built through the
    /// production RPC surface so the rows this tool reads are the rows the host
    /// actually writes.
    fn setup(model: &str, models: &[&str]) -> (tempfile::TempDir, PathBuf, String) {
        let directory = tempdir().unwrap();
        let root = directory.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let database = directory.path().join("host.sqlite");
        let mut state = crate::HostState::open(&database).unwrap();
        let ok = |state: &mut crate::HostState, method: &str, params: serde_json::Value| {
            let response = crate::dispatch(
                state,
                json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
            )
            .unwrap();
            assert!(response.get("error").is_none(), "{method}: {response}");
            response["result"].clone()
        };
        ok(
            &mut state,
            "workspace.open",
            json!({"workspaceId": "ws-1", "rootPath": root.to_string_lossy()}),
        );
        ok(
            &mut state,
            "session.create",
            json!({"workspaceId": "ws-1", "sessionId": "s-1", "runtime": "opencot"}),
        );
        let created = ok(
            &mut state,
            "agent.create",
            json!({
                "workspaceId": "ws-1",
                "id": "agent.reviewer",
                "name": "Reviewer",
                "modelId": model,
                "modelIds": models,
            }),
        );
        let content_hash = created["agent"]["contentHash"].as_str().unwrap().to_owned();
        ok(
            &mut state,
            "agentSession.composition.set",
            json!({
                "sessionId": "s-1",
                "messageCount": 0,
                "compositionLocked": false,
                "composition": {
                    "kind": "pinned",
                    "agentId": "agent.reviewer",
                    "agentContentHash": content_hash,
                    "modelId": model,
                    "permissionLevel": "ask",
                    "capturedAt": 1,
                },
            }),
        );
        (directory, database, "s-1".to_string())
    }

    #[test]
    fn a_listed_model_is_written_to_the_session_composition() {
        let (_directory, runtime_path, session_id) =
            setup("MiniMax-M3", &["MiniMax-M3", "MiniMax-M4"]);
        let switched = switch(&runtime_path, Some(&session_id), "r-1", "MiniMax-M4").unwrap();
        assert_eq!(switched.model, "MiniMax-M4");
        assert_eq!(switched.previous.as_deref(), Some("MiniMax-M3"));
        let conn = Connection::open(&runtime_path).unwrap();
        let stored = crate::session::composition::load(&conn, &session_id).unwrap();
        assert_eq!(stored.snapshot.model_id.as_deref(), Some("MiniMax-M4"));
    }

    #[test]
    fn a_model_outside_the_list_is_refused_and_changes_nothing() {
        let (_directory, runtime_path, session_id) =
            setup("MiniMax-M3", &["MiniMax-M3", "MiniMax-M4"]);
        let refused = switch(&runtime_path, Some(&session_id), "r-1", "gpt-5").unwrap_err();
        let message = refused.to_string();
        assert!(message.contains("not one this agent may use"), "{message}");
        assert!(message.contains("MiniMax-M4"), "the refusal names the set: {message}");
        let conn = Connection::open(&runtime_path).unwrap();
        let stored = crate::session::composition::load(&conn, &session_id).unwrap();
        assert_eq!(stored.snapshot.model_id.as_deref(), Some("MiniMax-M3"));
    }

    #[test]
    fn switching_to_the_model_already_in_use_is_not_an_error() {
        let (_directory, runtime_path, session_id) = setup("MiniMax-M3", &["MiniMax-M3"]);
        let switched = switch(&runtime_path, Some(&session_id), "r-1", "MiniMax-M3").unwrap();
        assert_eq!(switched.previous.as_deref(), Some("MiniMax-M3"));
    }

    /// A caller that filled in only the run id still reaches the right session
    /// — the run row is one column away, and a scope-less invocation is what a
    /// resumed or replayed turn looks like.
    #[test]
    fn the_run_row_is_used_when_the_scope_names_no_session() {
        let (_directory, runtime_path, session_id) = setup("MiniMax-M3", &["MiniMax-M3", "MiniMax-M4"]);
        let conn = Connection::open(&runtime_path).unwrap();
        conn.execute(
            "INSERT INTO runs (id, session_id, lane_id, status, prompt, created_at, updated_at)
             VALUES ('r-1', ?1, 'main', 'running', 'hi', 1, 1)",
            params![session_id],
        )
        .unwrap();
        drop(conn);
        let switched = switch(&runtime_path, None, "r-1", "MiniMax-M4").unwrap();
        assert_eq!(switched.model, "MiniMax-M4");
    }

    /// Two repositories may both own an `agent.ws-reviewer`. The allowed list
    /// must come from the **session's** workspace — resolving by agent id alone
    /// once picked another repo's row and refused the model this repo allows
    /// (seen in a real run: refusal said "only MiniMax-M3.1-Flash").
    #[test]
    fn the_model_list_comes_from_the_sessions_own_workspace() {
        let (directory, runtime_path, session_id) =
            setup("switch-e2e-a", &["switch-e2e-a", "switch-e2e-b"]);
        let other_root = directory.path().join("other-workspace");
        std::fs::create_dir_all(crate::agents::agent_dir(&other_root, "agent.reviewer")).unwrap();
        std::fs::write(
            crate::agents::document_path(&other_root, "agent.reviewer"),
            "---\nname: Reviewer\nmodel: other-a\nmodels: other-b\n---\n\n# Role\n",
        )
        .unwrap();
        let conn = Connection::open(&runtime_path).unwrap();
        conn.execute(
            "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
             VALUES ('ws-other', 'other', ?1, 1, 1)",
            params![other_root.to_string_lossy()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agents (workspace_id, id, name, model_id, created_at, updated_at)
             VALUES ('ws-other', 'agent.reviewer', 'Reviewer', 'other-a', 1, 1)",
            [],
        )
        .unwrap();
        drop(conn);

        // Allowed by the session's own workspace → succeeds.
        let switched = switch(&runtime_path, Some(&session_id), "r-1", "switch-e2e-b").unwrap();
        assert_eq!(switched.model, "switch-e2e-b");

        // Allowed only by the other repository's agent → refused, and the
        // refusal names *our* set, never the other repo's.
        let refused = switch(&runtime_path, Some(&session_id), "r-1", "other-b")
            .unwrap_err()
            .to_string();
        // The message names the requested id too, so assert on the *set* it
        // reports rather than on "other-b" being absent from the whole string.
        assert!(
            refused.contains("it may switch between: switch-e2e-a, switch-e2e-b"),
            "{refused}"
        );
        assert!(!refused.contains("other-a"), "another repo's list leaked: {refused}");
    }

    #[test]
    fn an_unknown_run_is_named_rather_than_guessed() {
        let (_directory, runtime_path, _session_id) = setup("MiniMax-M3", &["MiniMax-M3"]);
        let refused = switch(&runtime_path, None, "run-missing", "MiniMax-M3").unwrap_err();
        assert!(refused.to_string().contains("unknown run"), "{refused}");
    }
}
