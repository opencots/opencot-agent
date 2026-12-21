// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `intent_load` — read one mounted intent's instructions by id.
//!
//! The prompt carries the card's manifest (id plus one line, see
//! `agents::pinned`) and not the bodies: a card is the 19 shipped intents, and
//! inlining them would put roughly ten thousand tokens into every request
//! whether or not the turn needed one. This is the other half of that trade —
//! the model asks for the body it decided it needs.
//!
//! ## Why this resolves per run instead of per process
//!
//! Two cards can be mounted by two agents at once, and a process-wide executor
//! that guessed "the" card would serve one agent another's prompts. The
//! invocation already carries the run id, and the card a run started on is
//! recorded on its session (`agent_session_compositions.intent_card_json`), so
//! the answer is a lookup rather than a registration: no per-run executor to
//! install, leak or clean up.
//!
//! ## Why a second connection
//!
//! Same reason as `skill_load`: the host's `Connection` sits behind a mutex and
//! a tool runs *during* a turn, so reaching for that lock here would serialise a
//! read behind the write path. A short read-only connection to a WAL database is
//! cheaper than the risk.

use async_trait::async_trait;
use opencot_protocol::agents::IntentCardPin;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolError, ToolInvocation, ToolResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub struct IntentLoadTool {
    runtime_path: PathBuf,
}

impl IntentLoadTool {
    pub fn new(runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_path: runtime_path.into(),
        }
    }
}

#[async_trait]
impl ToolExecutor for IntentLoadTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let intent_id = request
            .arguments
            .get("intentId")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArguments("intent_load requires an intentId string".into())
            })?
            .to_owned();
        if intent_id.contains('/') || intent_id.contains('\\') || intent_id.contains("..") {
            return Err(ToolError::InvalidArguments(
                "intentId must be a single id, not a path".into(),
            ));
        }
        let run_id = request
            .run_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "intent_load needs the run it belongs to; the card is resolved from it".into(),
                )
            })?;
        let workspace_root = request
            .scope
            .as_ref()
            .and_then(|scope| scope.workspace_root.clone())
            .ok_or_else(|| {
                ToolError::InvalidArguments("intent_load needs a workspace scope".into())
            })?;

        // The scope carries the session; the fallback inside `resolve` is the
        // run row, for a caller that only filled in the run id.
        let scope_session = request.scope.as_ref().and_then(|scope| scope.session_id.clone());
        let scope_workspace = request
            .scope
            .as_ref()
            .and_then(|scope| scope.workspace_id.clone());
        let runtime_path = self.runtime_path.clone();
        let looked_up = intent_id.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            resolve(
                &runtime_path,
                Path::new(&workspace_root),
                scope_workspace.as_deref(),
                scope_session.as_deref(),
                &run_id,
                &looked_up,
            )
        })
        .await
        .map_err(|error| {
            ToolError::Io(std::io::Error::other(format!(
                "intent_load lookup task failed: {error}"
            )))
        })??;

        Ok(ToolResult {
            output: json!({
                "intentId": intent_id,
                "cardId": loaded.card_id,
                "version": loaded.version,
                "body": loaded.body,
            }),
            operation_id: None,
        })
    }

    /// Reading one file has nothing to abort half-way; the trait requires the
    /// member, and a no-op is the honest implementation.
    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

struct Loaded {
    card_id: String,
    version: Option<u32>,
    body: String,
}

/// What the run's session mounts.
///
/// The same three states the prompt's manifest is built from
/// (`agents::pinned::with_intent_manifest`): a pinned card, the shipped
/// built-ins, or nothing. Resolving only the pin left the common case broken —
/// a session with no agent is told "Mounted intents (default (19 built-in)) …
/// call intent_load", and every such call answered "this run mounted no intent
/// card, so there is nothing to load". An advertised tool that always refuses is
/// worse than no tool: the model reads the refusal as a mistake on its part.
enum Mount {
    Card(IntentCardPin),
    Builtin,
    Nothing,
}

fn resolve(
    runtime_path: &Path,
    workspace_root: &Path,
    workspace_id: Option<&str>,
    session_id: Option<&str>,
    run_id: &str,
    intent_id: &str,
) -> Result<Loaded, ToolError> {
    let connection = Connection::open_with_flags(
        runtime_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
    let mount = mount_for(&connection, workspace_root, session_id, run_id)?;
    // A card or member switched off at any scope must not be readable through
    // the tool either: "the prompt is muted" and "the prompt is unavailable"
    // have to agree, or the manifest and the loader disagree about what exists.
    let card_key = match &mount {
        Mount::Card(pin) => pin.card_id.clone(),
        _ => DEFAULT_CARD_ID.to_owned(),
    };
    let enabled =
        crate::intent_enablement::resolve(&connection, &card_key, workspace_id, session_id)
            .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
    let decided = enabled
        .decided_by
        .map(|scope| scope.as_str())
        .unwrap_or("any");
    if !enabled.card_allows() {
        return Err(ToolError::InvalidArguments(format!(
            "card {card_key} is switched off at {decided} scope, so none of its intents are mounted; nothing to load"
        )));
    }
    if !enabled.allows(intent_id) {
        return Err(ToolError::InvalidArguments(format!(
            "intent {intent_id} is switched off at {decided} scope; list the mounted intents again - it is not in this run's list"
        )));
    }
    let (card_id, version, body) = match mount {
        Mount::Card(pin) => {
            let (card_id, version) = (pin.card_id.clone(), pin.version);
            let sets_root = workspace_root.join(".opencot");
            let member_dir = version
                .filter(|value| *value > 0)
                .map(|version| {
                    crate::intent_set::version_dir(&sets_root, &card_id, version)
                        .join(crate::intent_set::MEMBERS_DIR)
                        .join(intent_id)
                })
                .unwrap_or_else(|| {
                    crate::intent_set::set_dir(&sets_root, &card_id)
                        .join(crate::intent_set::MEMBERS_DIR)
                        .join(intent_id)
                });
            let prompt_path = member_dir.join("system-prompt.md");
            let body = std::fs::read_to_string(&prompt_path).map_err(|_| {
                ToolError::InvalidArguments(format!(
                    "intent {intent_id} is not in card {card_id}; list the mounted intents again"
                ))
            })?;
            (card_id, version, body)
        }
        Mount::Builtin => {
            let body = opencot_agent_core::intent::builtin::all()
                .into_iter()
                .find(|intent| intent.id() == intent_id)
                .map(|intent| intent.system_prompt().to_owned())
                .ok_or_else(|| {
                    ToolError::InvalidArguments(format!(
                        "intent {intent_id} is not one of the built-in intents; \
                         list the mounted intents again"
                    ))
                })?;
            (DEFAULT_CARD_ID.to_string(), None, body)
        }
        Mount::Nothing => {
            return Err(ToolError::InvalidArguments(
                "this agent mounts no intents (`intents: none`), so there is nothing to load".into(),
            ))
        }
    };
    Ok(Loaded {
        card_id,
        version,
        body,
    })
}

/// What heading the built-ins are reported under, matching the prompt's
/// `default (N built-in)`.
const DEFAULT_CARD_ID: &str = "default";

/// The mount this run's session resolves to.
fn mount_for(
    connection: &Connection,
    workspace_root: &Path,
    session_id: Option<&str>,
    run_id: &str,
) -> Result<Mount, ToolError> {
    let session_id = match session_id {
        Some(session_id) => Some(session_id.to_owned()),
        None => connection
            .query_row(
                "SELECT session_id FROM runs WHERE id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?,
    };
    let Some(session_id) = session_id else {
        return Ok(Mount::Builtin);
    };
    let row: Option<(Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT agent_id, intent_card_json FROM agent_session_compositions WHERE session_id = ?1",
            params![&session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
    let (agent_id, pinned) = row.unwrap_or((None, None));
    if let Some(pin) = pinned
        .and_then(|json| serde_json::from_str::<IntentCardPin>(&json).ok())
    {
        return Ok(Mount::Card(pin));
    }
    let Some(agent_id) = agent_id.filter(|id| !id.trim().is_empty()) else {
        // No agent, no opinion: that is `Follow`, and `Follow` is the default
        // card. Exactly what the prompt has just listed for this run.
        return Ok(Mount::Builtin);
    };
    Ok(
        match crate::agents::read_intent_mount(workspace_root, &agent_id) {
            Some(opencot_protocol::agents::IntentMount::Off) => Mount::Nothing,
            Some(opencot_protocol::agents::IntentMount::Card { card_id, version }) => {
                Mount::Card(IntentCardPin {
                    card_id,
                    version: version.filter(|value| *value > 0),
                    content_hash: String::new(),
                })
            }
            // `Follow`, or an agent file that is no longer there. The prompt
            // resolves a missing file to `Follow` too, so the two stay aligned.
            _ => Mount::Builtin,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_tool_broker::ToolInvocation;
    use serde_json::json;

    fn database(path: &Path) -> Connection {
        let connection = Connection::open(path).unwrap();
        crate::storage::migrations::apply_runtime_migrations(&connection).unwrap();
        connection
    }

    fn card(root: &Path, set_id: &str, intent_id: &str, prompt: &str) {
        let member = root
            .join(".opencot")
            .join("intent-sets")
            .join(set_id)
            .join("members")
            .join(intent_id);
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(
            member.join("meta.json"),
            format!(r#"{{"id":"{intent_id}","name":"{intent_id}"}}"#),
        )
        .unwrap();
        std::fs::write(member.join("system-prompt.md"), prompt).unwrap();
    }

    fn invocation(intent_id: &str, run_id: &str, root: &Path) -> ToolInvocation {
        let mut invocation = ToolInvocation::new(
            ToolInvocationId::new("inv-1"),
            "intent_load",
            json!({ "intentId": intent_id }),
        );
        invocation.run_id = Some(opencot_protocol::RunId::new(run_id));
        let mut scope = opencot_tool_broker::InvocationScope::native();
        scope.workspace_root = Some(root.to_string_lossy().into_owned());
        invocation.scope = Some(scope);
        invocation
    }

    fn pin_session(db: &Connection, session_id: &str, card_id: &str) {
        db.execute(
            "INSERT INTO runs (id, session_id, lane_id, prompt, status, created_at, updated_at)
             VALUES ('run-1', ?1, 'main', 'x', 'running', 0, 0)",
            params![session_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO agent_session_compositions
               (session_id, agent_content_hash, model_id, permission_level, skill_ids_json,
                skill_mode, kind, composition_locked, created_at, updated_at, intent_card_json)
             VALUES (?1, '', 'm', 'ask', '[]', 'pinned', 'pinned', 0, 0, 0, ?2)",
            params![
                session_id,
                json!({ "cardId": card_id }).to_string()
            ],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_mounted_intent_reads_its_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db_path = root.join("runtime.sqlite");
        let db = database(&db_path);
        pin_session(&db, "session-1", "basic");
        card(root, "basic", "review", "Review the diff.\n");
        drop(db);

        let result = IntentLoadTool::new(&db_path)
            .invoke(
                invocation("review", "run-1", root),
                CancellationToken::new(),
            )
            .await
            .expect("a result");
        assert_eq!(result.output["cardId"], "basic");
        assert!(result.output["body"]
            .as_str()
            .unwrap()
            .contains("Review the diff."));
    }

    #[tokio::test]
    async fn an_intent_the_card_does_not_have_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db_path = root.join("runtime.sqlite");
        let db = database(&db_path);
        pin_session(&db, "session-1", "basic");
        card(root, "basic", "review", "Review the diff.\n");
        drop(db);

        let error = IntentLoadTool::new(&db_path)
            .invoke(
                invocation("ghost", "run-1", root),
                CancellationToken::new(),
            )
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("not in card basic"), "{error}");
    }

    /// A session that pinned no card and has no agent is on `Follow`, which is
    /// the default card — the same 19 intents the prompt has just listed to it.
    /// The body comes from the shipped catalog rather than from disk, because
    /// there is no card directory to read: the defaults are Rust constants.
    #[tokio::test]
    async fn a_session_on_follow_reads_the_shipped_intent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db_path = root.join("runtime.sqlite");
        let db = database(&db_path);
        db.execute(
            "INSERT INTO runs (id, session_id, lane_id, prompt, status, created_at, updated_at)
             VALUES ('run-2', 'session-2', 'main', 'x', 'running', 0, 0)",
            [],
        )
        .unwrap();
        drop(db);

        let result = IntentLoadTool::new(&db_path)
            .invoke(
                invocation("review", "run-2", root),
                CancellationToken::new(),
            )
            .await
            .expect("the default card is mounted for a session with no agent");
        assert_eq!(result.output["cardId"], "default");
        assert!(
            !result.output["body"].as_str().unwrap_or_default().is_empty(),
            "a shipped intent has a body"
        );
    }

    /// `intents: none` is the one state that really has nothing to load, and it
    /// is an agent that said so — not a session that never had an opinion.
    #[tokio::test]
    async fn an_agent_that_mounts_nothing_still_refuses() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db_path = root.join("runtime.sqlite");
        let db = database(&db_path);
        db.execute(
            "INSERT INTO runs (id, session_id, lane_id, prompt, status, created_at, updated_at)
             VALUES ('run-3', 'session-3', 'main', 'x', 'running', 0, 0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO agent_session_compositions
               (session_id, agent_id, agent_content_hash, model_id, permission_level, skill_ids_json,
                skill_mode, kind, composition_locked, created_at, updated_at)
             VALUES ('session-3', 'agent.quiet', '', 'm', 'ask', '[]', 'pinned', 'pinned', 0, 0, 0)",
            [],
        )
        .unwrap();
        drop(db);
        let agent_dir = root.join(".opencot").join("agents").join("agent.quiet");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("AGENT.md"), "---\nintents: none\n---\n\nquiet\n").unwrap();

        let error = IntentLoadTool::new(&db_path)
            .invoke(
                invocation("review", "run-3", root),
                CancellationToken::new(),
            )
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("intents: none"), "{error}");
    }

    #[tokio::test]
    async fn a_path_shaped_id_is_refused_before_lookup() {
        let temp = tempfile::tempdir().unwrap();
        let tool = IntentLoadTool::new(temp.path().join("missing.sqlite"));
        let error = tool
            .invoke(
                invocation("../../secrets", "run-1", temp.path()),
                CancellationToken::new(),
            )
            .await
            .expect_err("must refuse");
        assert!(matches!(error, ToolError::InvalidArguments(_)), "{error}");
    }
}
