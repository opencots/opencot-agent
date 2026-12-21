// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Bounded subagent definitions, and the native A2A state boundary.
//!
//! Two things live here, and the split is deliberate:
//!
//! * [`subagent definitions`] describe capabilities without executing them.
//!   `subagent.plan` creates a normal planned task through the existing task
//!   ledger, so a future executor can bind a child run without creating an
//!   untracked execution path.
//! * [`a2a`] owns the **durable remote state**: endpoint health and declared
//!   capabilities, remote sessions and their cursors, and the last result of
//!   every remote run inside a crew run.
//!
//! The A2A half exists because the network transport may stay in the Electron
//! main process but its *state* may not (plan "不变约束": "其 Session/运行状态
//! 必须通过 protocol 事件归一化并持久保存"). Five rules are structural here
//! rather than in comments:
//!
//! 1. **A remote session id is never a local session id.**
//!    [`a2a::assert_not_local_session_id`] asks the local session tables
//!    (`logical_sessions`, `runtime_sessions`, `agent_session_compositions`)
//!    whether they claim an id and refuses it in *both* directions: a remote id
//!    is not written where a local id is expected, and a local id is not
//!    accepted as a remote one. [`a2a::SqliteA2AStateStore`] calls it on every
//!    write, so no caller has to remember to.
//! 2. **Five failures stay five.** [`A2AEndpointHealth::status`] keeps
//!    `unreachable` / `incompatible` / `denied` apart, and
//!    [`A2AStopReasonKind`] keeps `remote-cancelled` apart from
//!    `locally-cancelled`. Nothing is collapsed into a generic failure.
//! 3. **Unsupported is reported, never emulated.** A required capability the
//!    remote cannot honour is stored as an
//!    [`A2AStopReasonKind::UnsupportedCapability`] run with no artifacts and no
//!    final text, which is what a locally faked result could never be.
//! 4. **A blocked run keeps no artifact.**
//!    [`a2a::record_run`] refuses a `block` diagnostic that arrives with
//!    artifacts attached, and drops the artifacts otherwise.
//! 5. **Both directions are sanitised.** [`a2a::sanitise`] strips
//!    credential-shaped text, internal filesystem paths and raw exception
//!    scaffolding from anything a remote said or anything a local error
//!    carries, so the renderer never receives a raw remote payload.
//!
//! [`subagent definitions`]: self

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use opencot_protocol::a2a::{
    A2AEndpointHealth, A2ARemoteRunState, A2AReplayState, A2AStatus, A2AStopReasonKind,
    RemoteRunStatus, RemoteSessionRecord, RemoteSessionStatus,
};
use opencot_protocol::ids::{A2AEndpointId, CrewRunId, CrewStepId, RemoteSessionId};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::HostState;

/// One subagent definition.
///
/// The unit is a **file**, not a row: `agents/<name>.md` in the workspace, with
/// frontmatter for metadata and the body as the system prompt. Three things
/// follow from that, and they are the reason for the choice:
///
/// - it is versioned with the project, so a subagent travels with the repo;
/// - a person can add their own without touching Rust or a database;
/// - installing is copying a file, not writing API state.
///
/// Unlike a graph-recompiled runtime there is no reload step here: the next
/// spawn re-reads the file, so an edit takes effect immediately.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentDefinition {
    pub name: String,
    pub description: String,
    /// The system prompt. Empty means "use the description", which is what a
    /// minimal file gets.
    pub instructions: String,
    /// Capability keys the subagent may use. Empty means no tools at all —
    /// a pure reasoning pass, which is the safe default.
    pub tools: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub read_only: bool,
    /// `builtin` or the workspace-relative path it was read from.
    pub source: String,
}

impl SubagentDefinition {
    fn to_json(&self) -> Value {
        // Kept for callers of the pre-file API: same keys plus the new ones.
        json!({
            "name": self.name,
            "description": self.description,
            "instructions": self.instructions,
            "tools": self.tools,
            "model": self.model,
            "readOnly": self.read_only,
            "allowedOperations": self.tools,
            "defaultMode": "spawn",
            "defaultContextMode": "fresh",
            "execution": "executable",
            "source": self.source,
        })
    }
}

/// What ships with the app.
///
/// Deliberately small and read-only. A built-in subagent that can write is a
/// built-in subagent that can surprise someone who never asked for it; the
/// useful default is "look and report", and anything else belongs in a file the
/// user wrote.
fn builtin_definitions() -> Vec<SubagentDefinition> {
    vec![
        SubagentDefinition {
            name: "explore".into(),
            description: "Read-only workspace exploration and symbol discovery.".into(),
            instructions: "你在一个只读的子任务里。用 list_files / read_file / search_text 找到与问题相关的文件与符号，然后回答。\n不要猜测文件内容：没读过的就说不确定。\n回答里给出你实际看过的路径。".into(),
            tools: vec!["list_files".into(), "read_file".into(), "search_text".into()],
            model: None,
            read_only: true,
            source: "builtin".into(),
        },
        SubagentDefinition {
            name: "lint-review".into(),
            description: "Read-only review of source changes, diagnostics, and project conventions.".into(),
            instructions: "你在一个只读的子任务里做代码审查。先读相关文件，再按项目既有约定指出具体问题。\n每条问题给出：文件路径、问题、为什么是问题。\n不要提无法从代码里验证的建议。".into(),
            tools: vec!["list_files".into(), "read_file".into(), "search_text".into()],
            model: None,
            read_only: true,
            source: "builtin".into(),
        },
        SubagentDefinition {
            name: "test-runner".into(),
            description: "Read project test config and report what would run, without executing anything.".into(),
            instructions: "你负责看测试，不负责跑。用 read_file / list_files / search_text 找出测试文件、测试命令与配置，说明哪些用例会跑、覆盖了什么。\n不要声称测试通过或失败 —— 你没有执行权限。".into(),
            tools: vec!["list_files".into(), "read_file".into(), "search_text".into()],
            model: None,
            read_only: true,
            source: "builtin".into(),
        },
    ]
}

/// Parse `key: value` frontmatter and the body after it.
///
/// A deliberately tiny parser: a full YAML dependency for six scalar keys would
/// be more surface than the feature. Anything it does not understand is ignored,
/// so a file with extra keys still works.
fn parse_definition(text: &str, source: &str) -> Option<SubagentDefinition> {
    let trimmed = text.trim_start();
    let mut name = String::new();
    let mut description = String::new();
    let mut instructions = String::new();
    let mut tools: Vec<String> = Vec::new();
    let mut model: Option<String> = None;
    let mut read_only = true;
    let mut body = trimmed;

    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            let front = &rest[..end];
            body = rest[end + 4..].trim_start_matches('\n');
            for line in front.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim().trim_matches('"').trim_matches('\'');
                match key.trim() {
                    "name" => name = value.to_string(),
                    "description" => description = value.to_string(),
                    "tools" | "allowedOperations" => {
                        tools = value
                            .trim_matches(|ch| ch == '[' || ch == ']')
                            .split(',')
                            .map(str::trim)
                            .filter(|entry| !entry.is_empty())
                            .map(str::to_string)
                            .collect();
                    }
                    "model" => {
                        if !value.is_empty() {
                            model = Some(value.to_string());
                        }
                    }
                    "readOnly" | "read_only" => read_only = value != "false",
                    _ => {}
                }
            }
        }
    }

    if name.is_empty() {
        return None;
    }
    Some(SubagentDefinition {
        name,
        description,
        instructions: body.trim().to_string(),
        tools,
        model,
        read_only,
        source: source.to_string(),
    })
}

/// Read `<root>/agents/*.md`.
///
/// A broken file is skipped rather than failing the listing: one malformed
/// markdown must not hide the other nine.
fn load_workspace(root: &Path) -> Vec<SubagentDefinition> {
    let directory = root.join("agents");
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("md") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let relative = format!(
            "agents/{}",
            path.file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("unknown.md")
        );
        if let Some(definition) = parse_definition(&text, &relative) {
            out.push(definition);
        }
    }
    out.sort_by(|left, right| left.name.cmp(&right.name));
    out
}

/// Built-ins first, then the workspace, with a same-named file winning.
///
/// Overriding is the point: a project that disagrees with the built-in `explore`
/// should be able to say so without renaming anything.
fn merged_definitions(root: Option<&Path>) -> Vec<SubagentDefinition> {
    let mut definitions = builtin_definitions();
    if let Some(root) = root {
        for local in load_workspace(root) {
            if let Some(existing) = definitions.iter_mut().find(|item| item.name == local.name) {
                *existing = local;
            } else {
                definitions.push(local);
            }
        }
    }
    definitions
}

fn workspace_root(params: &Value) -> Option<PathBuf> {
    params
        .get("workspaceRoot")
        .or_else(|| params.get("rootPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "subagent.list" => {
            let root = workspace_root(params);
            Some(Ok(json!({
                "definitions": merged_definitions(root.as_deref())
                    .iter()
                    .map(SubagentDefinition::to_json)
                    .collect::<Vec<_>>()
            })))
        }
        "subagent.get" => Some(get(params)),
        "subagent.install" => Some(install(params)),
        "subagent.plan" => Some(plan(state, params)),
        _ => None,
    }
}

fn get(params: &Value) -> Result<Value, Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code": -32602, "message": "name is required"}))?;
    let root = workspace_root(params);
    let definition = merged_definitions(root.as_deref())
        .into_iter()
        .find(|item| item.name == name)
        .ok_or_else(|| json!({"code": -32007, "message": "subagent definition not found"}))?;
    Ok(json!({ "definition": definition.to_json() }))
}

/// Copy a built-in into `<root>/agents/<name>.md`, merging if it was edited.
///
/// The file is one a person is meant to edit, so overwriting it on every install
/// silently throws work away — and "install" is also the only way to undo an
/// edit, so keeping theirs forever is not an option either. Both are true only
/// because there was no record of what we shipped last time; `.baselines/` is
/// that record. With it the three cases separate cleanly:
///
/// * unchanged since we wrote it -> overwrite (the shipped version wins, as before)
/// * edited by the user          -> three-way merge against the new shipped text
/// * merge conflict              -> keep the user's file, write ours as `<name>.md.new`
///
/// `force: true` keeps the old meaning for callers that mean "reset this file".
fn install(params: &Value) -> Result<Value, Value> {
    let name = params
        .get("name")
        .or_else(|| params.get("slug"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code": -32602, "message": "name is required"}))?;
    let root = workspace_root(params)
        .ok_or_else(|| json!({"code": -32602, "message": "workspaceRoot is required"}))?;
    let builtin = builtin_definitions()
        .into_iter()
        .find(|item| item.name == name)
        .ok_or_else(|| json!({"code": -32007, "message": "unknown builtin subagent"}))?;
    let directory = root.join("agents");
    std::fs::create_dir_all(&directory)
        .map_err(|error| json!({"code": -32001, "message": format!("cannot create agents dir: {error}")}))?;
    let path = directory.join(format!("{name}.md"));
    let tools = builtin.tools.join(", ");
    let text = format!(
        "---\nname: {name}\ndescription: {description}\ntools: [{tools}]\nreadOnly: true\n---\n\n{instructions}\n",
        description = builtin.description,
        instructions = builtin.instructions,
    );
    let force = params
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // The baseline is what we last shipped. Without it there is no way to tell
    // "the user edited this" from "we changed it", and any decision made without
    // that distinction is a guess about somebody else's file.
    let baselines = directory.join(".baselines");
    let baseline_path = baselines.join(format!("{name}.md"));
    let existing = std::fs::read_to_string(&path).ok();
    let baseline = std::fs::read_to_string(&baseline_path).ok();

    let write = |target: &std::path::Path, body: &str| -> Result<(), Value> {
        std::fs::write(target, body).map_err(|error| {
            json!({"code": -32001, "message": format!("cannot write {}: {error}", target.display())})
        })
    };
    let remember_baseline = |body: &str| -> Result<(), Value> {
        std::fs::create_dir_all(&baselines).map_err(|error| {
            json!({"code": -32001, "message": format!("cannot create baselines dir: {error}")})
        })?;
        write(&baseline_path, body)
    };

    let outcome = match (existing, baseline) {
        (None, _) => {
            write(&path, &text)?;
            remember_baseline(&text)?;
            "created"
        }
        (Some(current), Some(base)) if current == base || force => {
            write(&path, &text)?;
            remember_baseline(&text)?;
            "updated"
        }
        (Some(current), Some(base)) => match crate::merge::three_way(&base, &current, &text) {
            crate::merge::Merge::Clean(merged) => {
                write(&path, &merged)?;
                // The new baseline is what we shipped, not what the merge
                // produced: next time the differences must still read as edits.
                remember_baseline(&text)?;
                "merged"
            }
            crate::merge::Merge::Conflict => {
                let side = directory.join(format!("{name}.md.new"));
                write(&side, &text)?;
                return Ok(json!({
                    "name": name,
                    "path": format!("agents/{name}.md"),
                    "outcome": "conflict",
                    "kept": format!("agents/{name}.md"),
                    "incoming": format!("agents/{name}.md.new"),
                    "message": "the file was edited and the shipped version changed the same lines; \
                                the local copy was kept and the new one written beside it",
                }));
            }
        },
        (Some(current), None) => {
            // Installed before baselines existed. We cannot tell an edit from
            // what we shipped, so the safe reading is "this is theirs".
            if current == text || force {
                write(&path, &text)?;
                remember_baseline(&text)?;
                "updated"
            } else {
                let side = directory.join(format!("{name}.md.new"));
                write(&side, &text)?;
                remember_baseline(&text)?;
                "conflict"
            }
        }
    };

    Ok(json!({
        "name": name,
        "path": format!("agents/{name}.md"),
        "outcome": outcome,
    }))
}

fn plan(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let name = params
        .get("name")
        .or_else(|| params.get("agentName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code": -32602, "message": "name is required"}))?;
    let root = workspace_root(params);
    let definition = merged_definitions(root.as_deref())
        .into_iter()
        .find(|item| item.name == name)
        .ok_or_else(|| json!({"code": -32602, "message": "unknown subagent definition"}))?
        .to_json();
    let parent_session_id = params
        .get("parentSessionId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| json!({"code": -32602, "message": "parentSessionId is required"}))?;
    let prompt = params
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| json!({"code": -32602, "message": "prompt is required"}))?;

    let mut task_params = params.clone();
    let object = task_params
        .as_object_mut()
        .ok_or_else(|| json!({"code": -32602, "message": "params must be an object"}))?;
    object.insert("parentSessionId".into(), json!(parent_session_id));
    object.insert("agentName".into(), json!(name));
    object.insert("prompt".into(), json!(prompt));
    object.insert("mode".into(), json!("spawn"));
    object
        .entry("contextMode")
        .or_insert_with(|| json!("fresh"));
    let task = crate::create_task(state, &task_params)?;
    let task_record = task.get("task").cloned().unwrap_or(Value::Null);
    Ok(json!({
        "task": task_record,
        "session": task.get("session").cloned().unwrap_or(Value::Null),
        "definition": definition,
        "plannedOnly": true,
        "childRun": {
            "taskId": task_record.get("id").cloned().unwrap_or(Value::Null),
            "parentSessionId": parent_session_id,
            "parentTurnId": task_record.get("parentTurnId").cloned().unwrap_or(Value::Null),
            "childSessionId": task_record.get("childSessionId").cloned().unwrap_or(Value::Null),
            "runId": Value::Null,
            "status": "planned",
            "binding": "deferred"
        }
    }))
}

// ===========================================================================
// A2A — the native state boundary
// ===========================================================================

/// The durable A2A surface. Split out of this module so `router.rs` and the
/// crew runner can name it without importing the subagent registry.
pub mod a2a {
    //! Endpoint health, remote sessions, cursors, run results and recovery.
    //!
    //! The DDL lives in `storage::migrations` and is applied by the always-run
    //! idempotent batch, so this module only ever reads and writes.

    use super::*;
    use opencot_protocol::a2a::{
        DiagnosticSeverity, RemoteSafetyDiagnostic, RemoteStructuredArtifact,
        A2A_ENDPOINT_GET_METHOD, A2A_ENDPOINT_HEALTH_METHOD, A2A_ENDPOINT_LIST_METHOD,
        A2A_ENDPOINT_UPSERT_METHOD, A2A_RUN_GET_METHOD, A2A_RUN_RECORD_METHOD,
        A2A_SESSION_GET_METHOD, A2A_SESSION_LIST_METHOD, A2A_SESSION_OPEN_METHOD,
        A2A_STATE_REPLAY_METHOD,
    };

    /* -------------------------------------------------------------------- */
    /* Wire strings                                                          */
    /* -------------------------------------------------------------------- */

    pub fn status_str(status: A2AStatus) -> &'static str {
        match status {
            A2AStatus::Configured => "configured",
            A2AStatus::Unreachable => "unreachable",
            A2AStatus::Incompatible => "incompatible",
            A2AStatus::Denied => "denied",
            A2AStatus::Ready => "ready",
        }
    }

    /// An unrecognised string is `configured`, which is the honest "we have not
    /// probed this endpoint" answer rather than a guess at one of the failures.
    pub fn status_from_wire(value: &str) -> A2AStatus {
        match value {
            "unreachable" => A2AStatus::Unreachable,
            "incompatible" => A2AStatus::Incompatible,
            "denied" => A2AStatus::Denied,
            "ready" => A2AStatus::Ready,
            _ => A2AStatus::Configured,
        }
    }

    pub fn run_status_str(status: RemoteRunStatus) -> &'static str {
        match status {
            RemoteRunStatus::Completed => "completed",
            RemoteRunStatus::Failed => "failed",
            RemoteRunStatus::Cancelled => "cancelled",
            RemoteRunStatus::Denied => "denied",
        }
    }

    pub fn run_status_from_wire(value: &str) -> RemoteRunStatus {
        match value {
            "completed" => RemoteRunStatus::Completed,
            "cancelled" => RemoteRunStatus::Cancelled,
            "denied" => RemoteRunStatus::Denied,
            _ => RemoteRunStatus::Failed,
        }
    }

    pub fn session_status_str(status: RemoteSessionStatus) -> &'static str {
        match status {
            RemoteSessionStatus::Active => "active",
            RemoteSessionStatus::Idle => "idle",
            RemoteSessionStatus::Closed => "closed",
            RemoteSessionStatus::Unreachable => "unreachable",
            RemoteSessionStatus::Expired => "expired",
        }
    }

    pub fn session_status_from_wire(value: &str) -> RemoteSessionStatus {
        match value {
            "idle" => RemoteSessionStatus::Idle,
            "closed" => RemoteSessionStatus::Closed,
            "unreachable" => RemoteSessionStatus::Unreachable,
            "expired" => RemoteSessionStatus::Expired,
            _ => RemoteSessionStatus::Active,
        }
    }

    /// Whether a session may be continued. A closed or unreachable conversation
    /// is not resumed: the next submit opens a new one rather than pretending
    /// the old transcript is still there.
    pub fn resumable(record: &RemoteSessionRecord) -> bool {
        matches!(
            record.status,
            RemoteSessionStatus::Active | RemoteSessionStatus::Idle
        )
    }

    /* -------------------------------------------------------------------- */
    /* The namespace guard                                                   */
    /* -------------------------------------------------------------------- */

    /// The local tables that claim a session id. A remote id may never appear
    /// in one of them, and a local id may never become a remote session.
    const LOCAL_SESSION_TABLES: [&str; 3] = [
        "logical_sessions",
        "runtime_sessions",
        "agent_session_compositions",
    ];

    /// Whether the local session store already owns `session_id`.
    pub fn local_session_claims(conn: &Connection, session_id: &str) -> Result<bool> {
        if session_id.trim().is_empty() {
            return Ok(false);
        }
        for table in LOCAL_SESSION_TABLES {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            let claimed: bool = if table == "agent_session_compositions" {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_session_compositions WHERE session_id = ?1)",
                    params![session_id],
                    |row| row.get(0),
                )?
            } else {
                conn.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)"),
                    params![session_id],
                    |row| row.get(0),
                )?
            };
            if claimed {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Refuse a blank id, and refuse an id the local store claims.
    ///
    /// This is the runtime half of "a remote session is not a local session";
    /// the newtype is the compile-time half. Both directions are covered: a
    /// write path calls this on the id it is about to persist and a read path
    /// calls it on the id it is about to resolve.
    pub fn assert_not_local_session_id(
        conn: &Connection,
        session_id: &str,
    ) -> Result<RemoteSessionId> {
        if session_id.trim().is_empty() {
            return Err(anyhow!(
                "A2A_REMOTE_SESSION_BOUNDARY: a remote session id must not be blank"
            ));
        }
        if local_session_claims(conn, session_id)? {
            return Err(anyhow!(
                "A2A_REMOTE_SESSION_BOUNDARY: \"{session_id}\" belongs to the local session \
                 store; a remote session id is never merged into it"
            ));
        }
        Ok(RemoteSessionId::new(session_id))
    }

    /* -------------------------------------------------------------------- */
    /* Sanitisation (both directions)                                        */
    /* -------------------------------------------------------------------- */

    /// The bound. A remote answer is a semantic result, not a file.
    pub const MAX_SANITISED_CHARS: usize = 8_000;

    /// What a remote said — or what a local error carries — on its way to disk
    /// and on to the renderer.
    ///
    /// Four things are removed, in this order: raw exception scaffolding, an
    /// internal filesystem path, anything credential-shaped, and — last — the
    /// line is truncated. Truncating last means a hostile payload cannot hide a
    /// secret behind a page of padding: the padding is cut and the secret has
    /// already gone.
    pub fn sanitise(value: &str) -> String {
        let stripped = value
            .lines()
            .filter(|line| !is_stack_line(line.trim_start()))
            .collect::<Vec<_>>()
            .join("\n");
        let stripped = strip_credentials(&stripped);
        let stripped = strip_internal_paths(&stripped);
        stripped.trim().chars().take(MAX_SANITISED_CHARS).collect()
    }

    /// Whether a line is raw exception scaffolding rather than a fact about the
    /// remote agent.
    ///
    /// The list is deliberately the *shapes* a throw produces, not a language's
    /// whole stack format: a traceback header, a source-frame header, a frame
    /// line, and a throw site. Everything else the remote wrote is kept, because
    /// a diagnostic that swallows the remote's actual sentence is not a
    /// diagnostic.
    fn is_stack_line(line: &str) -> bool {
        const HEADERS: [&str; 3] = [
            "Traceback (most recent call last)",
            "File \"",
            "at ",
        ];
        const THROW_SITES: [&str; 5] = ["raise ", "throw ", "panic!", "fatal:", "Caused by:"];
        if HEADERS.iter().any(|header| line.starts_with(header)) {
            return true;
        }
        if THROW_SITES
            .iter()
            .any(|site| line.starts_with(site))
        {
            return true;
        }
        // A bare call frame — `RuntimeError('boom')`, `foo.bar(1:2)` — has no
        // spaces at all, which is what separates it from a sentence.
        let trimmed = line.trim();
        trimmed.ends_with(')')
            && trimmed.contains('(')
            && !trimmed.contains(char::is_whitespace)
    }

    /// Keys whose *value* is a credential. The list is the mirror of the TS
    /// `redactSecrets`, so a payload that is scrubbed on one side of the
    /// boundary is scrubbed on the other.
    const CREDENTIAL_KEYS: [&str; 8] = [
        "apikey",
        "api_key",
        "api-key",
        "token",
        "secret",
        "password",
        "passwd",
        "authorization",
    ];

    /// Replace the *value* after a credential key, and any bare `Bearer …`.
    ///
    /// Hand-rolled rather than regex-based: host-core has no `regex` dependency
    /// and a scanner is both smaller and easier to reason about than a
    /// hand-rolled engine.
    fn strip_credentials(value: &str) -> String {
        let redacted = redact_keyed(value);
        redact_bearer(&redacted)
    }

    /// `key=value`, `key: value`, `key = "value"` → `key=[REDACTED]`.
    ///
    /// The whole value is redacted, scheme prefix included: without that,
    /// `Authorization: Bearer abc` would lose the word `Bearer` and leave the
    /// token behind. A word that merely *ends* in a key (`monkey`) is not one,
    /// so the key must start at a word boundary.
    fn redact_keyed(value: &str) -> String {
        let lowered = value.to_ascii_lowercase();
        let bytes = value.as_bytes();
        let mut out = String::with_capacity(value.len());
        let mut cursor = 0;
        while cursor < value.len() {
            let Some(key_end) = find_credential_key(&lowered, cursor, bytes) else {
                break;
            };
            // Skip the separator (`=` or `:`) and any spaces around it.
            let mut index = key_end;
            while index < bytes.len() && (bytes[index] as char).is_whitespace() {
                index += 1;
            }
            if index >= bytes.len() || (bytes[index] != b'=' && bytes[index] != b':') {
                out.push_str(&value[cursor..key_end]);
                cursor = key_end;
                continue;
            }
            index += 1;
            while index < bytes.len() && (bytes[index] as char).is_whitespace() {
                index += 1;
            }
            // An optional scheme (`Bearer `, `Basic `, `token `) is part of the
            // value and is redacted with it.
            for scheme in ["Bearer ", "bearer ", "Basic ", "basic ", "token "] {
                if value[index..].starts_with(scheme) {
                    index += scheme.len();
                    break;
                }
            }
            let value_end = index
                + value[index..]
                    .find(|c: char| {
                        c.is_whitespace() || c == '"' || c == ',' || c == ';' || c == '}'
                    })
                    .unwrap_or(value.len() - index);
            if value_end == index {
                out.push_str(&value[cursor..key_end]);
                cursor = key_end;
                continue;
            }
            out.push_str(&value[cursor..key_end]);
            out.push_str("=[REDACTED]");
            cursor = value_end;
        }
        out.push_str(&value[cursor..]);
        out
    }

    /// The end offset of a credential key starting at or after `from`.
    ///
    /// The next byte must be a separator, which is what keeps `monkey` out: the
    /// key has to *be* `monkey` minus nothing, and `key` inside it is preceded
    /// by an alphanumeric.
    fn find_credential_key(lowered: &str, from: usize, bytes: &[u8]) -> Option<usize> {
        let mut search = from;
        while search < lowered.len() {
            let rest = &lowered[search..];
            let hit = CREDENTIAL_KEYS
                .iter()
                .filter_map(|key| rest.find(key).map(|at| (at, key.len())))
                .min_by_key(|(at, _)| *at);
            let Some((at, length)) = hit else {
                return None;
            };
            let start = search + at;
            let end = start + length;
            let boundary = start == 0
                || !lowered[..start]
                    .chars()
                    .next_back()
                    .map(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    .unwrap_or(false);
            let next = bytes.get(end).copied().unwrap_or(b' ');
            if boundary && (next == b'=' || next == b':' || (next as char).is_whitespace()) {
                return Some(end);
            }
            // Resume just past this occurrence, so a longer key containing a
            // shorter one (`api_key` also contains `key`) is still found.
            search = start + 1;
        }
        None
    }

    fn redact_bearer(value: &str) -> String {
        let lowered = value.to_ascii_lowercase();
        let mut out = String::with_capacity(value.len());
        let mut cursor = 0;
        while let Some(offset) = lowered[cursor..].find("bearer") {
            let start = cursor + offset;
            let after = &value[start + "bearer".len()..];
            let trimmed = after.trim_start();
            if trimmed.is_empty() || !trimmed.starts_with(|c: char| c.is_alphanumeric() || c == '-') {
                cursor = start + "bearer".len();
                continue;
            }
            let token_len = trimmed
                .find(|c: char| c.is_whitespace() || "\"',;}]".contains(c))
                .unwrap_or(trimmed.len());
            if token_len < 4 {
                cursor = start + "bearer".len();
                continue;
            }
            out.push_str(&value[cursor..start]);
            out.push_str("Bearer [REDACTED]");
            cursor = start + "bearer".len() + after.len() - trimmed.len() + token_len;
        }
        out.push_str(&value[cursor..]);
        out
    }

    /// Split into tokens while keeping every separator character, so a
    /// redaction can rebuild the original spacing exactly.
    #[cfg(test)]
    fn split_keeping_separators(value: &str) -> Vec<&str> {
        let mut tokens = Vec::new();
        let mut start = 0;
        let mut in_separator = false;
        for (index, ch) in value.char_indices() {
            let separator = ch.is_whitespace() || "\"'`,;{}[]()".contains(ch);
            if separator != in_separator {
                if index > start {
                    tokens.push(&value[start..index]);
                }
                start = index;
                in_separator = separator;
            }
        }
        if start < value.len() {
            tokens.push(&value[start..]);
        }
        tokens
    }

    /// Collapse an internal path to its basename, so a diagnostic can still
    /// name a file without publishing where the user's disk is.
    ///
    /// Word-at-a-time rather than character-at-a-time: a path is delimited by
    /// whitespace in every message this has to scrub, and scanning *inside* a
    /// word is how `/home/tester/notes.md` turns into nonsense.
    fn strip_internal_paths(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for (index, word) in value.split(' ').enumerate() {
            if index > 0 {
                out.push(' ');
            }
            out.push_str(&basename_word(word));
        }
        out
    }

    /// A URL is not a filesystem path, and its host is exactly what a reader
    /// needs in order to diagnose the problem, so it is left alone.
    const URL_SCHEMES: [&str; 6] = [
        "http://",
        "https://",
        "s3://",
        "gs://",
        "opencot://",
        "file://",
    ];

    fn basename_word(word: &str) -> String {
        if URL_SCHEMES
            .iter()
            .any(|scheme| word.to_ascii_lowercase().starts_with(scheme))
        {
            return word.to_string();
        }
        let Some(start) = path_start_in_word(word) else {
            return word.to_string();
        };
        let (prefix, rest) = word.split_at(start);
        let end = rest
            .find(|c: char| "\"'`,;)]}>".contains(c))
            .unwrap_or(rest.len());
        format!("{prefix}{}", basename(&rest[..end]))
    }

    /// Where a filesystem path starts inside a word, tolerating a leading quote
    /// or a `File:"C:\…"` prefix.
    fn path_start_in_word(word: &str) -> Option<usize> {
        for prefix in ["\\\\", "/", "./", "../", "~/"] {
            if word.starts_with(prefix) {
                return Some(0);
            }
        }
        // A drive letter, anywhere in the word, so `File:"C:\x` is found too.
        let lowered = word.to_ascii_lowercase();
        lowered
            .char_indices()
            .find(|(index, ch)| {
                ch.is_ascii_alphabetic()
                    && word
                        .get(*index + 1..)
                        .and_then(|rest| rest.chars().next())
                        .map(|next| next == ':')
                        .unwrap_or(false)
                    && word
                        .get(*index + 2..)
                        .and_then(|rest| rest.chars().next())
                        .map(|next| next == '\\' || next == '/')
                        .unwrap_or(false)
            })
            .map(|(index, _)| index)
    }

    fn basename(path: &str) -> String {
        let trimmed = path.trim_end_matches(['\\', '/']);
        trimmed
            .rsplit(['\\', '/'])
            .find(|part| !part.is_empty() && *part != ":")
            .map(str::to_string)
            .unwrap_or_else(|| "[path]".to_string())
    }

    /// Whether a uri is a *remote* location rather than a local reference. A
    /// remote path may never be adopted as a local artifact uri.
    pub fn is_remote_path(uri: &str) -> bool {
        let trimmed = uri.trim();
        if trimmed.starts_with("opencot://") {
            return false;
        }
        for scheme in ["file://", "s3://", "gs://", "https://", "http://", "ssh://"] {
            if trimmed.starts_with(scheme) {
                return scheme != "file://";
            }
        }
        trimmed.starts_with('/')
            || (trimmed.starts_with(|c: char| c.is_ascii_alphabetic())
                && trimmed
                    .get(1..2)
                    .map(|next| next.starts_with([':', '\\', '/']))
                    .unwrap_or(false))
    }

    /* -------------------------------------------------------------------- */
    /* The store port                                                        */
    /* -------------------------------------------------------------------- */

    /// Everything the crew runner and the RPC layer may ask the A2A state for.
    ///
    /// A trait rather than free functions so the executor can be tested without
    /// SQLite, and so "there is no state store" stays expressible as `None` —
    /// an honest refusal — rather than a silently empty one.
    pub trait A2AStateStore: Send + Sync {
        fn endpoint(&self, endpoint_id: &A2AEndpointId) -> Result<Option<A2AEndpointHealth>>;
        fn list_endpoints(&self) -> Result<Vec<A2AEndpointHealth>>;
        /// Persist an endpoint's identity *and* its latest health in one write,
        /// so a configured endpoint can never be stored without a status.
        fn record_endpoint(
            &self,
            endpoint: &opencot_protocol::a2a::A2AEndpoint,
            health: &A2AEndpointHealth,
        ) -> Result<()>;
        /// Update only what the remote last said. The identity is never
        /// rewritten by a health report, and an unknown endpoint is refused
        /// rather than invented from a status alone.
        fn record_health(&self, health: &A2AEndpointHealth) -> Result<()>;
        /// The endpoint's configured protocol version, which is what a session
        /// is opened against before a negotiation narrows it.
        fn endpoint_protocol_version(&self, endpoint_id: &A2AEndpointId) -> Result<String>;
        fn session(
            &self,
            remote_session_id: &RemoteSessionId,
        ) -> Result<Option<RemoteSessionRecord>>;
        fn list_sessions(&self, endpoint_id: &A2AEndpointId) -> Result<Vec<RemoteSessionRecord>>;
        /// Resume the endpoint's live session or open exactly one.
        fn open_remote_session(
            &self,
            remote_session_id: &str,
            endpoint_id: &A2AEndpointId,
            protocol_version: &str,
            now: i64,
        ) -> Result<RemoteSessionRecord>;
        fn record_run(&self, run: &A2ARemoteRunState) -> Result<()>;
        fn run(&self, run_id: &CrewRunId, step_id: &CrewStepId) -> Result<Option<A2ARemoteRunState>>;
        fn runs_for_run(&self, run_id: &CrewRunId) -> Result<Vec<A2ARemoteRunState>>;
        /// Everything a restarted process needs, in one read.
        fn replay(&self) -> Result<A2AReplayState>;
    }

    /* -------------------------------------------------------------------- */
    /* The SQLite store                                                      */
    /* -------------------------------------------------------------------- */

    /// The production store. Holds the connection by `Arc<Mutex<…>>` so a crew
    /// executor can own an `'static` handle to it.
    #[derive(Clone)]
    pub struct SqliteA2AStateStore {
        conn: Arc<Mutex<Connection>>,
    }

    impl SqliteA2AStateStore {
        pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
            Self { conn }
        }

        pub(crate) fn with<T>(&self, body: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
            let conn = self.conn.lock().expect("a2a state mutex");
            body(&conn)
        }
    }

    impl A2AStateStore for SqliteA2AStateStore {
        fn endpoint(&self, endpoint_id: &A2AEndpointId) -> Result<Option<A2AEndpointHealth>> {
            self.with(|conn| read_endpoint(conn, endpoint_id))
        }

        fn list_endpoints(&self) -> Result<Vec<A2AEndpointHealth>> {
            self.with(read_all_endpoints)
        }

        fn record_endpoint(
            &self,
            endpoint: &opencot_protocol::a2a::A2AEndpoint,
            health: &A2AEndpointHealth,
        ) -> Result<()> {
            self.with(|conn| write_endpoint(conn, endpoint, health))
        }

        fn record_health(&self, health: &A2AEndpointHealth) -> Result<()> {
            self.with(|conn| {
                let endpoint = read_endpoint_identity(conn, &health.endpoint_id)?;
                write_endpoint(
                    conn,
                    &opencot_protocol::a2a::A2AEndpoint {
                        capabilities: health.capabilities.clone(),
                        status: health.status,
                        ..endpoint
                    },
                    health,
                )
            })
        }

        fn endpoint_protocol_version(&self, endpoint_id: &A2AEndpointId) -> Result<String> {
            self.with(|conn| {
                Ok(read_endpoint_identity(conn, endpoint_id)?.protocol_version)
            })
        }

        fn session(
            &self,
            remote_session_id: &RemoteSessionId,
        ) -> Result<Option<RemoteSessionRecord>> {
            self.with(|conn| {
                // The read side of the guard: an id the local store claims is
                // definitively not a remote session, so it resolves to nothing.
                if local_session_claims(conn, remote_session_id.as_str())? {
                    return Ok(None);
                }
                read_session(conn, remote_session_id)
            })
        }

        fn list_sessions(&self, endpoint_id: &A2AEndpointId) -> Result<Vec<RemoteSessionRecord>> {
            self.with(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT remote_session_id, endpoint_id, protocol_version, status, created_at,
                            last_used_at
                     FROM a2a_remote_sessions WHERE endpoint_id = ?1
                     ORDER BY last_used_at DESC, remote_session_id ASC",
                )?;
                let rows = stmt.query_map(params![endpoint_id.as_str()], row_to_session)?;
                let mut out = Vec::new();
                for row in rows {
                    let record = row?;
                    if local_session_claims(conn, record.remote_session_id.as_str())? {
                        continue;
                    }
                    out.push(record);
                }
                Ok(out)
            })
        }

        fn open_remote_session(
            &self,
            remote_session_id: &str,
            endpoint_id: &A2AEndpointId,
            protocol_version: &str,
            now: i64,
        ) -> Result<RemoteSessionRecord> {
            self.with(|conn| {
                a2a::open_remote_session(
                    conn,
                    remote_session_id,
                    endpoint_id,
                    protocol_version,
                    now,
                )
            })
        }

        fn record_run(&self, run: &A2ARemoteRunState) -> Result<()> {
            self.with(|conn| write_run(conn, run))
        }

        fn run(&self, run_id: &CrewRunId, step_id: &CrewStepId) -> Result<Option<A2ARemoteRunState>> {
            self.with(|conn| read_run(conn, run_id, step_id))
        }

        fn runs_for_run(&self, run_id: &CrewRunId) -> Result<Vec<A2ARemoteRunState>> {
            self.with(|conn| {
                let mut stmt = conn.prepare(&run_select("WHERE run_id = ?1 ORDER BY updated_at ASC, step_id ASC"))?;
                let rows = stmt.query_map(params![run_id.as_str()], row_to_run)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
        }

        fn replay(&self) -> Result<A2AReplayState> {
            self.with(|conn| {
                let mut runs = BTreeMap::new();
                {
                    let mut stmt = conn.prepare(
                        "SELECT run_id, step_id, member_id, endpoint_id, remote_session_id, status,
                                stop_reason, remote_stop_reason, diagnostics_json, artifacts_json,
                                final_text, cursor, updated_at
                         FROM a2a_remote_runs ORDER BY updated_at ASC, step_id ASC",
                    )?;
                    let rows = stmt.query_map([], row_to_run)?;
                    for row in rows {
                        let run = row?;
                        runs.insert(run.step_id.as_str().to_string(), run);
                    }
                }
                let mut sessions = Vec::new();
                {
                    let mut stmt = conn.prepare(
                        "SELECT remote_session_id, endpoint_id, protocol_version, status,
                                created_at, last_used_at
                         FROM a2a_remote_sessions ORDER BY last_used_at DESC, remote_session_id ASC",
                    )?;
                    let rows = stmt.query_map([], row_to_session)?;
                    for row in rows {
                        let record = row?;
                        if local_session_claims(conn, record.remote_session_id.as_str())? {
                            continue;
                        }
                        sessions.push(record);
                    }
                }
                Ok(A2AReplayState {
                    endpoints: read_all_endpoints(conn)?,
                    sessions,
                    runs,
                })
            })
        }
    }

    /* -------------------------------------------------------------------- */
    /* Row mapping                                                           */
    /* -------------------------------------------------------------------- */

    const RUN_COLUMNS: &str = "run_id, step_id, member_id, endpoint_id, remote_session_id, status, \
                              stop_reason, remote_stop_reason, diagnostics_json, artifacts_json, \
                              final_text, cursor, updated_at";

    fn run_select(where_clause: &str) -> String {
        format!(
            "SELECT {RUN_COLUMNS} FROM a2a_remote_runs {where_clause}"
        )
    }

    fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<RemoteSessionRecord> {
        Ok(RemoteSessionRecord {
            remote_session_id: RemoteSessionId::new(row.get::<_, String>(0)?),
            endpoint_id: A2AEndpointId::new(row.get::<_, String>(1)?),
            protocol_version: row.get::<_, String>(2)?,
            status: session_status_from_wire(&row.get::<_, String>(3)?),
            created_at: row.get::<_, i64>(4)?,
            last_used_at: row.get::<_, i64>(5)?,
        })
    }

    fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<A2ARemoteRunState> {
        let diagnostics: String = row.get(8)?;
        let artifacts: String = row.get(9)?;
        Ok(A2ARemoteRunState {
            run_id: CrewRunId::new(row.get::<_, String>(0)?),
            step_id: CrewStepId::new(row.get::<_, String>(1)?),
            member_id: row.get::<_, String>(2)?,
            endpoint_id: A2AEndpointId::new(row.get::<_, String>(3)?),
            remote_session_id: RemoteSessionId::new(row.get::<_, String>(4)?),
            status: run_status_from_wire(&row.get::<_, String>(5)?),
            stop_reason: A2AStopReasonKind::from_wire(&row.get::<_, String>(6)?),
            remote_stop_reason: row.get::<_, Option<String>>(7)?,
            // A row that cannot be parsed yields no diagnostics rather than a
            // crash: an unreadable note is not a fabricated one.
            safety_diagnostics: serde_json::from_str(&diagnostics).unwrap_or_default(),
            structured_artifacts: serde_json::from_str(&artifacts).unwrap_or_default(),
            final_text: row.get::<_, Option<String>>(10)?,
            cursor: row.get::<_, Option<String>>(11)?,
            updated_at: row.get::<_, i64>(12)?,
        })
    }

    /* -------------------------------------------------------------------- */
    /* Reads and writes                                                      */
    /* -------------------------------------------------------------------- */

    fn read_endpoint(
        conn: &Connection,
        endpoint_id: &A2AEndpointId,
    ) -> Result<Option<A2AEndpointHealth>> {
        let row = conn
            .query_row(
                "SELECT capabilities_json, status, reason, cursor, updated_at
                 FROM a2a_endpoints WHERE id = ?1",
                params![endpoint_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((capabilities, status, reason, cursor, updated_at)) = row else {
            return Ok(None);
        };
        Ok(Some(A2AEndpointHealth {
            endpoint_id: endpoint_id.clone(),
            status: status_from_wire(&status),
            capabilities: capabilities
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok()),
            reason,
            cursor,
            checked_at: updated_at,
        }))
    }

    fn read_endpoint_identity(
        conn: &Connection,
        endpoint_id: &A2AEndpointId,
    ) -> Result<opencot_protocol::a2a::A2AEndpoint> {
        let row = conn
            .query_row(
                "SELECT display_name, url, protocol_version, auth_ref, created_at
                 FROM a2a_endpoints WHERE id = ?1",
                params![endpoint_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let (display_name, url, protocol_version, auth_ref, created_at) =
            row.ok_or_else(|| anyhow!("a2a endpoint not found: {endpoint_id}"))?;
        Ok(opencot_protocol::a2a::A2AEndpoint {
            id: endpoint_id.clone(),
            display_name,
            url,
            protocol_version,
            auth_ref,
            capabilities: None,
            status: A2AStatus::Configured,
            created_at,
        })
    }

    fn read_all_endpoints(conn: &Connection) -> Result<Vec<A2AEndpointHealth>> {
        let mut stmt = conn.prepare(
            "SELECT id, capabilities_json, status, reason, cursor, updated_at
             FROM a2a_endpoints ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let capabilities: Option<String> = row.get(1)?;
            Ok(A2AEndpointHealth {
                endpoint_id: A2AEndpointId::new(&id),
                status: status_from_wire(&row.get::<_, String>(2)?),
                capabilities: capabilities
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok()),
                reason: row.get::<_, Option<String>>(3)?,
                cursor: row.get::<_, Option<String>>(4)?,
                checked_at: row.get::<_, i64>(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn read_session(
        conn: &Connection,
        remote_session_id: &RemoteSessionId,
    ) -> Result<Option<RemoteSessionRecord>> {
        conn.query_row(
            "SELECT remote_session_id, endpoint_id, protocol_version, status, created_at,
                    last_used_at
             FROM a2a_remote_sessions WHERE remote_session_id = ?1",
            params![remote_session_id.as_str()],
            row_to_session,
        )
        .optional()
        .map_err(Into::into)
    }

    fn write_session(
        conn: &Connection,
        record: &RemoteSessionRecord,
        cursor: Option<&str>,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO a2a_remote_sessions (
               remote_session_id, endpoint_id, protocol_version, status, cursor,
               created_at, last_used_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(remote_session_id) DO UPDATE SET
               status = excluded.status,
               cursor = COALESCE(excluded.cursor, a2a_remote_sessions.cursor),
               last_used_at = excluded.last_used_at",
            params![
                record.remote_session_id.as_str(),
                record.endpoint_id.as_str(),
                record.protocol_version,
                session_status_str(record.status),
                cursor,
                record.created_at,
                record.last_used_at,
            ],
        )?;
        Ok(())
    }

    fn touch_session(
        conn: &Connection,
        remote_session_id: &RemoteSessionId,
        status: RemoteSessionStatus,
        now: i64,
    ) -> Result<RemoteSessionRecord> {
        conn.execute(
            "UPDATE a2a_remote_sessions SET status = ?2, last_used_at = ?3
             WHERE remote_session_id = ?1",
            params![remote_session_id.as_str(), session_status_str(status), now],
        )?;
        let mut record = read_session(conn, remote_session_id)?
            .ok_or_else(|| anyhow!("remote session vanished while being touched"))?;
        record.status = status;
        record.last_used_at = now;
        Ok(record)
    }

    /// Resume the endpoint's live session, or open exactly one.
    ///
    /// Two submits to the same endpoint therefore converge on **one** remote
    /// conversation: the second call finds the first call's row and touches it
    /// rather than inserting a sibling. A session that belongs to a different
    /// endpoint is refused rather than reused — the same remote id cannot serve
    /// two endpoints, and quietly re-pointing it would be a lie about what the
    /// run talked to.
    pub fn open_remote_session(
        conn: &Connection,
        remote_session_id: &str,
        endpoint_id: &A2AEndpointId,
        protocol_version: &str,
        now: i64,
    ) -> Result<RemoteSessionRecord> {
        let remote_id = assert_not_local_session_id(conn, remote_session_id)?;
        if let Some(existing) = read_session(conn, &remote_id)? {
            if existing.endpoint_id != *endpoint_id {
                return Err(anyhow!(
                    "A2A_REMOTE_SESSION_BOUNDARY: remote session \"{remote_id}\" belongs to \
                     endpoint {}, not {}",
                    existing.endpoint_id,
                    endpoint_id
                ));
            }
            return touch_session(conn, &remote_id, RemoteSessionStatus::Active, now);
        }
        let record = RemoteSessionRecord {
            remote_session_id: remote_id,
            endpoint_id: endpoint_id.clone(),
            protocol_version: protocol_version.to_string(),
            created_at: now,
            last_used_at: now,
            status: RemoteSessionStatus::Active,
        };
        write_session(conn, &record, None)?;
        Ok(record)
    }

    /// The endpoint's live session, if one is resumable.
    pub fn resumable_session(
        conn: &Connection,
        endpoint_id: &A2AEndpointId,
    ) -> Result<Option<RemoteSessionRecord>> {
        let mut stmt = conn.prepare(
            "SELECT remote_session_id, endpoint_id, protocol_version, status, created_at,
                    last_used_at
             FROM a2a_remote_sessions WHERE endpoint_id = ?1
             ORDER BY last_used_at DESC, remote_session_id ASC",
        )?;
        let rows = stmt.query_map(params![endpoint_id.as_str()], row_to_session)?;
        for row in rows {
            let record = row?;
            if local_session_claims(conn, record.remote_session_id.as_str())? {
                continue;
            }
            if resumable(&record) {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    /// The one write path for a remote run.
    ///
    /// Four refusals happen here rather than at the call sites, so no caller can
    /// skip them: an id the local store claims, a `block` diagnostic that
    /// arrived with artifacts, an artifact `uri` that is really a remote path,
    /// and any text that had not been sanitised — it is sanitised here, so a
    /// caller cannot forget.
    fn write_run(conn: &Connection, run: &A2ARemoteRunState) -> Result<()> {
        assert_not_local_session_id(conn, run.remote_session_id.as_str())?;
        let mut diagnostics: Vec<RemoteSafetyDiagnostic> = run
            .safety_diagnostics
            .iter()
            .map(|diagnostic| RemoteSafetyDiagnostic {
                code: sanitise(&diagnostic.code),
                severity: diagnostic.severity,
                message: sanitise(&diagnostic.message),
            })
            .collect();
        let blocked = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Block);
        let mut artifacts: Vec<RemoteStructuredArtifact> = if blocked {
            // A `block` verdict withdraws the artifacts rather than hiding them
            // further downstream, and the withdrawal is itself a diagnostic.
            diagnostics.push(RemoteSafetyDiagnostic {
                code: "local.gate.withheld_artifacts".into(),
                severity: DiagnosticSeverity::Block,
                message: "the local safety gate withheld every remote artifact".into(),
            });
            Vec::new()
        } else {
            run.structured_artifacts
                .iter()
                // A remote path is never adopted as a local artifact uri.
                .filter(|artifact| {
                    let uri = artifact.uri.trim();
                    !uri.is_empty() && !is_remote_path(uri)
                })
                .map(|artifact| RemoteStructuredArtifact {
                    name: sanitise(&artifact.name),
                    mime_type: artifact.mime_type.clone(),
                    uri: artifact.uri.clone(),
                })
                .collect()
        };
        // An unsupported run is a refusal, not a run that produced nothing: it
        // keeps its stop reason and gains no final text.
        if run.stop_reason == A2AStopReasonKind::UnsupportedCapability {
            artifacts.clear();
        }
        // Validated on the *stored* projection rather than on the caller's
        // payload: the protocol rule is about what actually lands on disk, and
        // the store is where a blocked run's artifacts are withdrawn.
        let stored = A2ARemoteRunState {
            safety_diagnostics: diagnostics.clone(),
            structured_artifacts: artifacts.clone(),
            ..run.clone()
        };
        stored.validate().map_err(|error| anyhow!("{error}"))?;
        conn.execute(
            "INSERT INTO a2a_remote_runs (
               run_id, step_id, member_id, endpoint_id, remote_session_id, status, stop_reason,
               remote_stop_reason, diagnostics_json, artifacts_json, final_text, cursor, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(run_id, step_id) DO UPDATE SET
               member_id = excluded.member_id,
               endpoint_id = excluded.endpoint_id,
               remote_session_id = excluded.remote_session_id,
               status = excluded.status,
               stop_reason = excluded.stop_reason,
               remote_stop_reason = excluded.remote_stop_reason,
               diagnostics_json = excluded.diagnostics_json,
               artifacts_json = excluded.artifacts_json,
               final_text = excluded.final_text,
               cursor = excluded.cursor,
               updated_at = excluded.updated_at",
            params![
                run.run_id.as_str(),
                run.step_id.as_str(),
                sanitise(&run.member_id),
                run.endpoint_id.as_str(),
                run.remote_session_id.as_str(),
                run_status_str(run.status),
                run.stop_reason.as_str(),
                run.remote_stop_reason.as_deref().map(sanitise),
                serde_json::to_string(&diagnostics)?,
                serde_json::to_string(&artifacts)?,
                run.final_text.as_deref().map(sanitise),
                run.cursor.as_deref().map(sanitise),
                run.updated_at,
            ],
        )?;
        Ok(())
    }

    fn read_run(
        conn: &Connection,
        run_id: &CrewRunId,
        step_id: &CrewStepId,
    ) -> Result<Option<A2ARemoteRunState>> {
        conn.query_row(
            &run_select("WHERE run_id = ?1 AND step_id = ?2"),
            params![run_id.as_str(), step_id.as_str()],
            row_to_run,
        )
        .optional()
        .map_err(Into::into)
    }

    /* -------------------------------------------------------------------- */
    /* The RPC surface                                                       */
    /* -------------------------------------------------------------------- */

    /// `a2a.*` methods. Returns `None` for a method that is not one, so the
    /// router's `or_else` chain keeps its shape.
    ///
    /// Every handler works directly against the host connection rather than a
    /// store handle: the router owns the connection, and handing it a
    /// `&Connection` keeps the lock scope inside one call.
    pub fn route(
        state: &mut HostState,
        method: &str,
        params: &Value,
    ) -> Option<std::result::Result<Value, Value>> {
        if !method.starts_with("a2a.") {
            return None;
        }
        let now = crate::now_ms_public();
        Some(match method {
            A2A_ENDPOINT_UPSERT_METHOD => upsert_endpoint(&state.runtime, params, now),
            A2A_ENDPOINT_GET_METHOD => get_endpoint(&state.runtime, params),
            A2A_ENDPOINT_LIST_METHOD => list_endpoints(&state.runtime),
            A2A_ENDPOINT_HEALTH_METHOD => record_health(&state.runtime, params),
            A2A_SESSION_GET_METHOD => get_session(&state.runtime, params),
            A2A_SESSION_LIST_METHOD => list_sessions(&state.runtime, params),
            A2A_SESSION_OPEN_METHOD => open_session(&state.runtime, params, now),
            A2A_RUN_RECORD_METHOD => record_run(&state.runtime, params),
            A2A_RUN_GET_METHOD => get_run(&state.runtime, params),
            A2A_STATE_REPLAY_METHOD => replay(&state.runtime),
            _ => {
                return None;
            }
        })
    }

    fn storage_error(error: impl std::fmt::Display) -> Value {
        json!({ "code": -32001, "errorCode": "STORAGE_ERROR", "message": sanitise(&error.to_string()) })
    }

    fn invalid_params(error: impl std::fmt::Display) -> Value {
        let message = error.to_string();
        let error_code = if message.starts_with("A2A_REMOTE_SESSION_BOUNDARY") {
            "A2A_REMOTE_SESSION_BOUNDARY"
        } else if message.starts_with("A2A_ENDPOINT_MISMATCH") {
            "A2A_ENDPOINT_MISMATCH"
        } else {
            "INVALID_ARGUMENT"
        };
        json!({ "code": -32602, "errorCode": error_code, "message": sanitise(&message) })
    }

    fn not_found(detail: impl std::fmt::Display) -> Value {
        json!({ "code": -32004, "errorCode": "NOT_FOUND", "message": sanitise(&detail.to_string()) })
    }

    fn required_str(params: &Value, key: &str) -> std::result::Result<String, Value> {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| invalid_params(format!("{key} is required")))
    }

    fn parse<T: serde::de::DeserializeOwned>(params: &Value) -> std::result::Result<T, Value> {
        serde_json::from_value(params.clone()).map_err(invalid_params)
    }

    fn read_optional_string(params: &Value, key: &str) -> Option<String> {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// Store an endpoint and its health in one write, so a configured endpoint
    /// can never be persisted without a status.
    pub fn write_endpoint(
        conn: &Connection,
        endpoint: &opencot_protocol::a2a::A2AEndpoint,
        health: &A2AEndpointHealth,
    ) -> Result<()> {
        endpoint.validate().map_err(|error| anyhow!("{error}"))?;
        health.validate().map_err(|error| anyhow!("{error}"))?;
        if endpoint.id != health.endpoint_id {
            return Err(anyhow!(
                "A2A_ENDPOINT_MISMATCH: the endpoint and its health name different endpoints"
            ));
        }
        conn.execute(
            "INSERT INTO a2a_endpoints (
               id, display_name, url, protocol_version, auth_ref, capabilities_json,
               status, reason, cursor, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
               display_name = excluded.display_name,
               url = excluded.url,
               protocol_version = excluded.protocol_version,
               auth_ref = excluded.auth_ref,
               capabilities_json = excluded.capabilities_json,
               status = excluded.status,
               reason = excluded.reason,
               cursor = excluded.cursor,
               updated_at = excluded.updated_at",
            params![
                endpoint.id.as_str(),
                endpoint.display_name,
                endpoint.url,
                endpoint.protocol_version,
                endpoint.auth_ref,
                endpoint
                    .capabilities
                    .as_ref()
                    .map(|capabilities| serde_json::to_string(capabilities))
                    .transpose()?,
                status_str(health.status),
                health.reason.as_deref().map(sanitise),
                health.cursor.as_deref().map(sanitise),
                endpoint.created_at,
                health.checked_at,
            ],
        )?;
        Ok(())
    }

    fn upsert_endpoint(
        conn: &Connection,
        params: &Value,
        now: i64,
    ) -> std::result::Result<Value, Value> {
        let endpoint: opencot_protocol::a2a::A2AEndpoint = parse(params)?;
        let health = A2AEndpointHealth {
            endpoint_id: endpoint.id.clone(),
            status: endpoint.status,
            capabilities: endpoint.capabilities.clone(),
            reason: read_optional_string(params, "reason").map(|value| sanitise(&value)),
            cursor: read_optional_string(params, "cursor").map(|value| sanitise(&value)),
            checked_at: params
                .get("checkedAt")
                .and_then(Value::as_i64)
                .unwrap_or(now),
        };
        write_endpoint(conn, &endpoint, &health).map_err(invalid_params)?;
        Ok(json!({ "endpoint": endpoint, "health": health }))
    }

    fn get_endpoint(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let endpoint_id = A2AEndpointId::new(required_str(params, "endpointId")?);
        let Some(health) = read_endpoint(conn, &endpoint_id).map_err(storage_error)? else {
            return Err(not_found(format!("a2a endpoint not found: {endpoint_id}")));
        };
        Ok(json!({ "health": health }))
    }

    fn list_endpoints(conn: &Connection) -> std::result::Result<Value, Value> {
        let endpoints = read_all_endpoints(conn).map_err(storage_error)?;
        Ok(json!({ "endpoints": endpoints }))
    }

    fn record_health(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let reported: A2AEndpointHealth = parse(params)?;
        // Identity is never rewritten by a health report: only what the remote
        // last said changes. An unknown endpoint is refused rather than
        // invented from a status alone.
        let endpoint =
            read_endpoint_identity(conn, &reported.endpoint_id).map_err(|_| {
                not_found(format!("a2a endpoint not found: {}", reported.endpoint_id))
            })?;
        let mut health = reported;
        health.reason = health.reason.as_deref().map(sanitise);
        health.cursor = health.cursor.as_deref().map(sanitise);
        write_endpoint(
            conn,
            &opencot_protocol::a2a::A2AEndpoint {
                capabilities: health.capabilities.clone(),
                status: health.status,
                ..endpoint
            },
            &health,
        )
        .map_err(invalid_params)?;
        Ok(json!({ "health": health }))
    }

    fn get_session(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let remote_session_id = RemoteSessionId::new(required_str(params, "remoteSessionId")?);
        // The read side of the guard: an id the local store claims resolves to
        // nothing rather than to a remote record.
        if local_session_claims(conn, remote_session_id.as_str()).map_err(storage_error)? {
            return Err(not_found(format!(
                "a remote session is not in the remote namespace: {remote_session_id}"
            )));
        }
        let Some(record) = read_session(conn, &remote_session_id).map_err(storage_error)? else {
            return Err(not_found(format!(
                "a remote session is not in the remote namespace: {remote_session_id}"
            )));
        };
        Ok(json!({ "session": record }))
    }

    fn list_sessions(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let endpoint_id = A2AEndpointId::new(required_str(params, "endpointId")?);
        let mut stmt = conn
            .prepare(
                "SELECT remote_session_id, endpoint_id, protocol_version, status, created_at,
                        last_used_at
                 FROM a2a_remote_sessions WHERE endpoint_id = ?1
                 ORDER BY last_used_at DESC, remote_session_id ASC",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map(params![endpoint_id.as_str()], row_to_session)
            .map_err(storage_error)?;
        let mut sessions = Vec::new();
        for row in rows {
            let record = row.map_err(storage_error)?;
            // A row whose id the local store claims is not a remote session, so
            // it is not listed as one either.
            if local_session_claims(conn, record.remote_session_id.as_str())
                .map_err(storage_error)?
            {
                continue;
            }
            sessions.push(record);
        }
        Ok(json!({ "sessions": sessions }))
    }

    fn open_session(
        conn: &Connection,
        params: &Value,
        now: i64,
    ) -> std::result::Result<Value, Value> {
        let remote_session_id = required_str(params, "remoteSessionId")?;
        let endpoint_id = A2AEndpointId::new(required_str(params, "endpointId")?);
        let protocol_version = required_str(params, "protocolVersion")?;
        let record = open_remote_session(
            conn,
            &remote_session_id,
            &endpoint_id,
            &protocol_version,
            now,
        )
        .map_err(invalid_params)?;
        Ok(json!({ "session": record }))
    }

    fn record_run(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let run: A2ARemoteRunState = parse(params)?;
        write_run(conn, &run).map_err(invalid_params)?;
        Ok(json!({ "recorded": true }))
    }

    fn get_run(conn: &Connection, params: &Value) -> std::result::Result<Value, Value> {
        let run_id = CrewRunId::new(required_str(params, "runId")?);
        let step_id = CrewStepId::new(required_str(params, "stepId")?);
        let Some(run) = read_run(conn, &run_id, &step_id).map_err(storage_error)? else {
            return Err(not_found(format!(
                "no remote run recorded for {run_id}/{step_id}"
            )));
        };
        Ok(json!({ "run": run }))
    }

    fn replay(conn: &Connection) -> std::result::Result<Value, Value> {
        let mut runs = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare(&run_select("ORDER BY updated_at ASC, step_id ASC"))
                .map_err(storage_error)?;
            let rows = stmt.query_map([], row_to_run).map_err(storage_error)?;
            for row in rows {
                let run = row.map_err(storage_error)?;
                runs.insert(run.step_id.as_str().to_string(), run);
            }
        }
        let mut sessions = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT remote_session_id, endpoint_id, protocol_version, status, created_at,
                            last_used_at
                     FROM a2a_remote_sessions ORDER BY last_used_at DESC, remote_session_id ASC",
                )
                .map_err(storage_error)?;
            let rows = stmt.query_map([], row_to_session).map_err(storage_error)?;
            for row in rows {
                let record = row.map_err(storage_error)?;
                if local_session_claims(conn, record.remote_session_id.as_str())
                    .map_err(storage_error)?
                {
                    continue;
                }
                sessions.push(record);
            }
        }
        let state = A2AReplayState {
            endpoints: read_all_endpoints(conn).map_err(storage_error)?,
            sessions,
            runs,
        };
        Ok(json!({ "state": state }))
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;
    use serde_json::json;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn install_in(root: &std::path::Path, extra: Value) -> Value {
        let mut params = json!({ "name": "explore", "workspaceRoot": root.to_string_lossy() });
        if let Value::Object(map) = extra {
            for (key, value) in map {
                params[key] = value;
            }
        }
        install(&params).expect("install")
    }

    #[test]
    fn a_first_install_writes_the_file_and_remembers_what_it_wrote() {
        let root = workspace();
        let result = install_in(root.path(), json!({}));
        assert_eq!(result["outcome"], "created");
        let file = root.path().join("agents/explore.md");
        assert!(file.exists(), "the definition is on disk");
        let baseline = root.path().join("agents/.baselines/explore.md");
        assert_eq!(
            std::fs::read_to_string(&file).expect("file"),
            std::fs::read_to_string(&baseline).expect("baseline"),
            "what we shipped is what we remember shipping"
        );
    }

    #[test]
    fn an_edited_file_keeps_the_users_section() {
        let root = workspace();
        install_in(root.path(), json!({}));
        let file = root.path().join("agents/explore.md");
        let mut edited = std::fs::read_to_string(&file).expect("file");
        edited.push_str("\n## 本项目的补充\n先读 src/session。\n");
        std::fs::write(&file, &edited).expect("edit");

        let result = install_in(root.path(), json!({}));
        assert_eq!(result["outcome"], "merged", "{result}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("file"),
            edited,
            "nothing shipped changed, so the merged file is the user's file"
        );
    }

    #[test]
    fn a_conflict_keeps_the_local_copy_and_writes_the_new_one_beside_it() {
        let root = workspace();
        install_in(root.path(), json!({}));
        let file = root.path().join("agents/explore.md");
        let baseline_path = root.path().join("agents/.baselines/explore.md");
        let shipped = std::fs::read_to_string(&file).expect("file");

        // A baseline that agrees with neither side on one line: the incoming
        // text (what we ship) and the local copy both changed it, differently.
        let base = shipped.replace("name: explore", "name: explore-v1");
        std::fs::write(&baseline_path, &base).expect("baseline");
        let local = base.replace("name: explore-v1", "name: explore-local");
        std::fs::write(&file, &local).expect("local");

        let result = install_in(root.path(), json!({}));
        assert_eq!(result["outcome"], "conflict", "{result}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("file"),
            local,
            "a conflict never overwrites the user's copy"
        );
        assert!(
            root.path().join("agents/explore.md.new").exists(),
            "the shipped version is written beside it instead"
        );
    }

    #[test]
    fn force_puts_the_shipped_version_back() {
        let root = workspace();
        install_in(root.path(), json!({}));
        let file = root.path().join("agents/explore.md");
        std::fs::write(&file, "hand written\n").expect("overwrite");
        let result = install_in(root.path(), json!({ "force": true }));
        assert_eq!(result["outcome"], "updated");
        assert!(
            std::fs::read_to_string(&file).expect("file").contains("name: explore"),
            "force means the shipped text is what remains"
        );
    }
}

#[cfg(test)]
mod definition_tests {
    use super::*;

    const SAMPLE: &str = "---\nname: db-review\ndescription: 数据库迁移审查\ntools: [read_file, search_text]\nreadOnly: true\n---\n\n你审查迁移脚本。\n先看 schema。\n";

    #[test]
    fn frontmatter_is_parsed_and_the_body_becomes_the_prompt() {
        let definition = parse_definition(SAMPLE, "agents/db-review.md").expect("parsed");
        assert_eq!(definition.name, "db-review");
        assert_eq!(definition.description, "数据库迁移审查");
        assert_eq!(definition.tools, vec!["read_file", "search_text"]);
        assert!(definition.read_only);
        // The body keeps its newlines: it is a prompt, not a label.
        assert!(definition.instructions.starts_with("你审查迁移脚本。"));
        assert!(definition.instructions.contains("先看 schema。"));
        assert_eq!(definition.source, "agents/db-review.md");
    }

    #[test]
    fn a_file_without_frontmatter_is_not_a_definition() {
        // No name means no identity; inventing one from the filename would turn
        // a typo in the file into a silently different subagent.
        assert!(parse_definition("只有正文，没有 name。", "agents/x.md").is_none());
    }

    #[test]
    fn missing_optional_fields_fall_back_to_safe_defaults() {
        let definition = parse_definition("---\nname: tiny\n---\n正文", "agents/tiny.md").unwrap();
        assert_eq!(definition.tools.len(), 0, "no tools declared means no tools");
        assert!(definition.read_only, "read-only unless stated otherwise");
        assert!(definition.model.is_none());
    }

    #[test]
    fn a_workspace_file_overrides_the_builtin_of_the_same_name() {
        let directory = tempfile::tempdir().unwrap();
        let agents = directory.path().join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("explore.md"),
            "---\nname: explore\ndescription: 我们自己的探索\n---\n自定义正文",
        )
        .unwrap();
        // A second file that is broken: one bad markdown must not hide the rest.
        std::fs::write(agents.join("broken.md"), "没有 frontmatter").unwrap();

        let merged = merged_definitions(Some(directory.path()));
        let explore = merged.iter().find(|item| item.name == "explore").unwrap();
        assert_eq!(explore.description, "我们自己的探索");
        assert_eq!(explore.source, "agents/explore.md");
        assert!(merged.iter().any(|item| item.name == "lint-review"));
        assert_eq!(merged.iter().filter(|item| item.name == "broken").count(), 0);
    }

    #[test]
    fn without_a_root_only_the_builtins_are_listed() {
        let merged = merged_definitions(None);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().all(|item| item.source == "builtin"));
    }
}
