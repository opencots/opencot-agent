// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The host's scheduled-job loop: reads the `jobs` table, fires each due job
//! once, and computes the next `next_run_at` from its cron expression.
//!
//! The loop is a detached tokio task spawned in [`crate::runtime::HostRuntime::new`].
//! It holds the host's ports directly (rather than a `&HostRuntime`, which a
//! spawned task cannot borrow) and rebuilds a host per run via
//! [`crate::runtime::host::run_job_with_ports`], so a scheduled run goes
//! through the same `start_run` path a desktop run does.

pub(crate) mod cron;
mod occurrence;
pub(crate) mod store;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use opencot_agent_core::agent::config::AgentConfig;
use opencot_agent_core::ports::{LlmPort, ToolPort};
use opencot_protocol::commands::RunStart;
use opencot_protocol::events::EventEnvelope;
use opencot_protocol::ids::{RunId, SessionId};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::adapters::{LlmPortFactory, SharedHostState};
use crate::run::transitions::RunStatus;
use crate::runtime::cancellation::CancellationRegistry;

/// How often the loop wakes to look for due jobs.
const TICK_INTERVAL: Duration = Duration::from_secs(60);

/// The pieces of the host the scheduler needs to start a run.
///
/// All are `Arc` / `Sender` clones, so a run started here cancels and emits
/// through the same objects a desktop run does. Captured in
/// [`crate::runtime::HostRuntime::new`] *before* the bootstrap attaches the
/// process intent registry, which is why the loop carries the ports directly.
#[derive(Clone)]
pub(crate) struct Handle {
    pub(crate) state: SharedHostState,
    pub(crate) llm: Arc<dyn LlmPort>,
    pub(crate) tools: Arc<dyn ToolPort>,
    pub(crate) hub: broadcast::Sender<EventEnvelope>,
    pub(crate) cancellation: Arc<CancellationRegistry>,
    pub(crate) config: AgentConfig,
    /// Shared with the host, so a scheduled run resolves a model through the
    /// same factory the desktop attached *after* the loop was spawned.
    pub(crate) provider_factory: Arc<std::sync::RwLock<Option<Arc<dyn LlmPortFactory>>>>,
}

pub(crate) async fn run_loop(handle: Handle) {
    let mut ticker = tokio::time::interval(TICK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        if let Err(error) = tick(&handle).await {
            tracing::warn!(error = %error, "scheduled job tick failed");
        }
    }
}

async fn tick(handle: &Handle) -> Result<()> {
    let now = now_ms();
    let due = {
        let state = handle
            .state
            .lock()
            .map_err(|_| anyhow!("host state poisoned"))?;
        occurrence::reconcile(&state.runtime, now)?;
        store::due_jobs(&state.runtime, now, 100)?
    };
    for job in due {
        let next = match cron::CronExpr::parse(&job.cron) {
            Ok(expr) => match expr.next_run(now) {
                Some(next) => next,
                None => {
                    tracing::warn!(job_id = %job.id, cron = %job.cron, "job cron never fires");
                    continue;
                }
            },
            Err(error) => {
                tracing::warn!(job_id = %job.id, cron = %job.cron, error = %error, "job cron is invalid");
                continue;
            }
        };
        let state = handle
            .state
            .lock()
            .map_err(|_| anyhow!("host state poisoned"))?;
        if !occurrence::claim(&state.runtime, &job, now, next)
            .with_context(|| format!("claim scheduled occurrence {}", job.id))?
        {
            tracing::debug!(job_id = %job.id, scheduled_at = job.next_run_at, "skipped stale or claimed occurrence");
        }
    }
    // Include pending rows from a previous process even when no new job is due.
    let pending = {
        let state = handle.state.lock().map_err(|_| anyhow!("host state poisoned"))?;
        occurrence::pending(&state.runtime)?
    };
    for id in pending {
        let dispatch = {
            let state = handle.state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            occurrence::take(&state.runtime, id, now_ms())?
        };
        let Some((job, run)) = dispatch else { continue };
        if let Err(error) = run_job(handle, &job, "schedule", Some(run)).await {
            tracing::warn!(job_id = %job.id, job_run_id=id, error = %error, "scheduled job run failed");
        }
    }
    Ok(())
}

fn text_param(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

async fn run_job(
    handle: &Handle,
    job: &store::Job,
    trigger: &str,
    scheduled: Option<store::JobRun>,
) -> Result<store::JobRun> {
    let params = &job.params;
    let prepared = text_param(params, "prompt")
        .ok_or_else(|| anyhow!("job {} has no prompt", job.id))
        .and_then(|prompt| resolve_job_session(handle, job, params).map(|id| (prompt, id)));
    if let (Some(run), Err(error)) = (&scheduled, &prepared) {
        let state = handle.state.lock().map_err(|_| anyhow!("host state poisoned"))?;
        store::finish_run(&state.runtime, run.id, "failed", now_ms(), Some(&error.to_string()))?;
    }
    let (prompt, session_id) = prepared?;
    let started_at = now_ms();
    let mut run = {
        let state = handle
            .state
            .lock()
            .map_err(|_| anyhow!("host state poisoned"))?;
        if let Some(mut run) = scheduled {
            let changed = state.runtime.execute(
                "UPDATE job_runs SET session_id=?2 WHERE id=?1 AND status='dispatching' AND finished_at IS NULL",
                rusqlite::params![run.id, session_id],
            )?;
            anyhow::ensure!(changed == 1, "scheduled occurrence no longer available");
            run.session_id = Some(session_id.clone());
            run
        } else {
            store::insert_run(&state.runtime, &job.id, trigger, Some(&session_id), started_at)?
        }
    };
    let model = text_param(params, "modelId").or_else(|| text_param(params, "model"));
    let input = RunStart {
        session_id: SessionId::new(session_id),
        lane_id: None,
        prompt,
        model,
        metadata: params.get("metadata").cloned(),
    };
    let scheduled_run_id = run.run_id.clone().map(RunId::new);
    match crate::runtime::host::run_job_with_ports(handle.clone(), input, scheduled_run_id).await {
        Ok(record) => {
            {
                let state = handle
                    .state
                    .lock()
                    .map_err(|_| anyhow!("host state poisoned"))?;
                if run.scheduled_at.is_none() {
                    store::attach_run_id(&state.runtime, run.id, record.id.as_str())?;
                    store::set_last_run(&state.runtime, &job.id, started_at)?;
                } else {
                    store::set_run_status(&state.runtime, run.id, "running")?;
                    run.status = "running".to_owned();
                }
            }
            run.run_id = Some(record.id.as_str().to_owned());
            spawn_run_monitor(handle.clone(), run.id, record.id.clone(), run.scheduled_at.is_some());
            Ok(run)
        }
        Err(error) => {
            if let Ok(state) = handle.state.lock() {
                let _ = store::finish_run(
                    &state.runtime,
                    run.id,
                    "failed",
                    now_ms(),
                    Some(&error.to_string()),
                );
            }
            Err(error)
        }
    }
}

/// Resolve which conversation a job fires into.
///
/// `new` creates a fresh session per fire (optionally pinned to an agent in a
/// workspace); `existing` reuses the chosen conversation; jobs written before
/// these fields existed keep their original durable `job:<id>` session.
fn resolve_job_session(handle: &Handle, job: &store::Job, params: &Value) -> Result<String> {
    let mode = params
        .get("sessionMode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let explicit_session = text_param(params, "sessionId");
    match mode {
        "new" => create_job_session(handle, job, params),
        "existing" => {
            let session_id = explicit_session
                .ok_or_else(|| anyhow!("sessionId is required when sessionMode is existing"))?;
            ensure_existing_session(handle, &session_id, text_param(params, "workspaceId").as_deref())?;
            Ok(session_id)
        }
        _ => {
            if let Some(session_id) = explicit_session {
                ensure_existing_session(
                    handle,
                    &session_id,
                    text_param(params, "workspaceId").as_deref(),
                )?;
                Ok(session_id)
            } else {
                let session_id = format!("job:{}", job.id);
                ensure_legacy_session(handle, &session_id, text_param(params, "workspaceId").as_deref())?;
                Ok(session_id)
            }
        }
    }
}

fn ensure_existing_session(handle: &Handle, session_id: &str, workspace_id: Option<&str>) -> Result<()> {
    let state = handle
        .state
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let stored: Option<Option<String>> = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id = ?1",
            [session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(stored_workspace) = stored else {
        return Err(anyhow!("session {session_id} not found"));
    };
    if let Some(expected) = workspace_id {
        if stored_workspace.as_deref() != Some(expected) {
            return Err(anyhow!("session {session_id} is not in workspace {expected}"));
        }
    }
    Ok(())
}

fn ensure_legacy_session(handle: &Handle, session_id: &str, workspace_id: Option<&str>) -> Result<()> {
    let mut state = handle
        .state
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let exists: bool = state.runtime.query_row(
        "SELECT EXISTS(SELECT 1 FROM logical_sessions WHERE id = ?1)",
        [session_id],
        |row| row.get(0),
    )?;
    if !exists {
        let mut params = json!({ "sessionId": session_id, "runtime": "opencot" });
        if let Some(workspace_id) = workspace_id {
            params["workspaceId"] = json!(workspace_id);
        }
        crate::create_session(&mut state, &params)
            .map_err(|error| anyhow!("create job session {session_id}: {error}"))?;
    }
    Ok(())
}

/// Create a fresh session for one fire, optionally pinned to an agent in a
/// workspace so the run gets the same persona/model/tools as a chat session.
fn create_job_session(handle: &Handle, job: &store::Job, params: &Value) -> Result<String> {
    let workspace_id = text_param(params, "workspaceId");
    let agent_id = text_param(params, "agentId");
    if agent_id.is_some() && workspace_id.is_none() {
        return Err(anyhow!("agentId requires workspaceId (choose a project)"));
    }
    let title = text_param(params, "name")
        .or_else(|| {
            text_param(params, "prompt").map(|prompt| prompt.chars().take(40).collect::<String>())
        })
        .unwrap_or_else(|| format!("定时任务 {}", job.id));
    let session_id = format!(
        "job-{}-{}",
        job.id,
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let mut state = handle
        .state
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let mut create_params = json!({
        "sessionId": session_id,
        "runtime": "opencot",
        "title": title,
    });
    if let Some(workspace_id) = workspace_id.as_deref() {
        create_params["workspaceId"] = json!(workspace_id);
    }
    if let Some(agent_id) = agent_id.as_deref() {
        create_params["agentId"] = json!(agent_id);
    }
    crate::create_session(&mut state, &create_params)
        .map_err(|error| anyhow!("create job session {session_id}: {}", error["message"].as_str().unwrap_or("unknown error")))?;
    if agent_id.is_some() {
        if let Some(workspace_id) = workspace_id.as_deref() {
            let permission = crate::session::composition::load(&state.runtime, &session_id)
                .ok()
                .and_then(|stored| stored.snapshot.permission_level);
            if let Some(level) = permission.filter(|level| !level.trim().is_empty()) {
                if let Err(error) = crate::update_session_settings(
                    &mut state,
                    &json!({
                        "sessionId": session_id,
                        "workspaceId": workspace_id,
                        "settings": { "permissionMode": level }
                    }),
                ) {
                    tracing::warn!(session_id = %session_id, error = ?error, "could not seed job session permission mode");
                }
            }
        }
    }
    Ok(session_id)
}

/// Poll the durable run row until it reaches a terminal state, then close the
/// history row. Scheduled runs execute in their own task, so the API can return
/// as soon as the run is accepted.
fn spawn_run_monitor(handle: Handle, job_run_id: i64, run_id: RunId, scheduled: bool) {
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let status = {
                let Ok(state) = handle.state.lock() else {
                    return;
                };
                if scheduled {
                    match occurrence::observe(&state.runtime, job_run_id, now_ms()) {
                        Ok(true) => return,
                        Ok(false) => continue,
                        Err(error) => {
                            tracing::warn!(job_run_id, %error, "scheduled run monitor deferred to next tick");
                            return;
                        }
                    }
                }
                crate::run::repository::RunStore::get(&state.runtime, &run_id)
                    .ok()
                    .flatten()
                    .map(|record| record.status)
            };
            let Some(status) = status else {
                if started.elapsed() > Duration::from_secs(30) {
                    if let Ok(state) = handle.state.lock() {
                        let _ = store::finish_run(
                            &state.runtime,
                            job_run_id,
                            "failed",
                            now_ms(),
                            Some("run record disappeared"),
                        );
                    }
                    return;
                }
                continue;
            };
            if status.is_terminal() || matches!(status, RunStatus::Interrupted) {
                if let Ok(state) = handle.state.lock() {
                    let error = match status {
                        RunStatus::Completed => None,
                        _ => Some(format!("run {}", status.as_str())),
                    };
                    let _ = store::finish_run(
                        &state.runtime,
                        job_run_id,
                        status.as_str(),
                        now_ms(),
                        error.as_deref(),
                    );
                }
                return;
            }
            if let Ok(state) = handle.state.lock() {
                let _ = store::set_run_status(&state.runtime, job_run_id, status.as_str());
            }
            if started.elapsed() > Duration::from_secs(6 * 3600) {
                if let Ok(state) = handle.state.lock() {
                    let _ = store::finish_run(
                        &state.runtime,
                        job_run_id,
                        "failed",
                        now_ms(),
                        Some("run timed out after 6 hours"),
                    );
                }
                return;
            }
        }
    });
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Trigger one job immediately outside the clock. Called from the async stdio
/// path, which has the host ports needed to start a run.
pub(crate) async fn run_job_now(
    handle: &Handle,
    job_id: &str,
    trigger: &str,
) -> Result<Value> {
    let job = {
        let state = handle
            .state
            .lock()
            .map_err(|_| anyhow!("host state poisoned"))?;
        store::load(&state.runtime, job_id)?
            .ok_or_else(|| anyhow!("job {job_id} not found"))?
    };
    let run = run_job(handle, &job, trigger, None).await?;
    Ok(json!({ "run": run }))
}

/* ── the CRUD surface ─────────────────────────────────────────────────────── */

/// The sync half of the scheduler's RPC: `job.list`, `job.upsert`, `job.delete`,
/// `job.runs`. Firing (`job.run`) needs the host ports and lives on the async
/// stdio path via [`run_job_now`].
pub(crate) fn route(
    state: &mut crate::HostState,
    method: &str,
    params: &serde_json::Value,
) -> Option<Result<serde_json::Value, serde_json::Value>> {
    match method {
        "job.list" => Some(list(state)),
        "job.upsert" => Some(upsert(state, params)),
        "job.delete" => Some(remove(state, params)),
        "job.runs" => Some(runs(state, params)),
        _ => None,
    }
}

fn invalid(message: impl Into<String>) -> serde_json::Value {
    json!({"code": -32602, "message": message.into()})
}

fn storage_error(error: impl std::fmt::Display) -> serde_json::Value {
    json!({"code": -32001, "message": error.to_string()})
}

fn list(state: &crate::HostState) -> Result<serde_json::Value, serde_json::Value> {
    let jobs = store::list_jobs(&state.runtime).map_err(storage_error)?;
    Ok(json!({
        "jobs": jobs.into_iter().map(job_json).collect::<Vec<_>>()
    }))
}

/// Normalize and validate the JSON payload a run is built from. Legacy jobs
/// only carried `prompt`; the UI now adds name/agent/model/session/project
/// fields, all validated here so a bad reference is refused at save time.
fn normalize_job_params(
    conn: &rusqlite::Connection,
    raw: &serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let Some(object) = raw.as_object() else {
        return Err(invalid("params must be an object"));
    };
    let prompt = object
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("params.prompt is required"))?
        .to_string();
    if prompt.chars().count() > 8000 {
        return Err(invalid("prompt must be at most 8000 characters"));
    }
    let mut normalized = raw.clone();
    if let Some(map) = normalized.as_object_mut() {
        map.insert("prompt".to_owned(), serde_json::Value::String(prompt));
    }
    if let Some(name_value) = object.get("name") {
        let name = name_value
            .as_str()
            .ok_or_else(|| invalid("name must be a string"))?
            .trim()
            .to_string();
        if name.is_empty() {
            return Err(invalid("name must not be empty"));
        }
        if name.chars().count() > 50 {
            return Err(invalid("name must be at most 50 characters"));
        }
        if let Some(map) = normalized.as_object_mut() {
            map.insert("name".to_owned(), serde_json::Value::String(name));
        }
    }
    let workspace_id = text_param(raw, "workspaceId");
    if let Some(workspace_id) = workspace_id.as_deref() {
        let exists: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id = ?1)",
                [workspace_id],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if exists == 0 {
            return Err(invalid(format!("workspace not found: {workspace_id}")));
        }
    }
    let agent_id = text_param(raw, "agentId");
    if let Some(agent_id) = agent_id.as_deref() {
        let workspace_id = workspace_id
            .as_deref()
            .ok_or_else(|| invalid("workspaceId is required when agentId is set"))?;
        let root: String = conn
            .query_row(
                "SELECT root_path FROM workspaces WHERE id = ?1",
                [workspace_id],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        let agent = crate::agents::get(conn, workspace_id, std::path::Path::new(&root), agent_id)
            .map_err(|error| invalid(format!("agent lookup failed: {error}")))?
            .ok_or_else(|| invalid(format!("agent not found: {agent_id}")))?;
        if agent.model_id.trim().is_empty() {
            return Err(invalid(format!(
                "agent {agent_id} names no model in its AGENT.md"
            )));
        }
    }
    if let Some(model_value) = object.get("modelId") {
        if !model_value.is_null() && !model_value.is_string() {
            return Err(invalid("modelId must be a string"));
        }
    }
    let execution = object
        .get("execution")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("local");
    if execution != "local" {
        return Err(invalid("execution must be local"));
    }
    let session_mode = object
        .get("sessionMode")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(mode) = session_mode {
        if mode != "new" && mode != "existing" {
            return Err(invalid("sessionMode must be new or existing"));
        }
    }
    let session_id = text_param(raw, "sessionId");
    if session_mode == Some("existing") && session_id.is_none() {
        return Err(invalid("sessionId is required when sessionMode is existing"));
    }
    if let Some(session_id) = session_id.as_deref() {
        let stored: Option<Option<String>> = conn
            .query_row(
                "SELECT workspace_id FROM logical_sessions WHERE id = ?1",
                [session_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(storage_error)?;
        match stored {
            None => return Err(invalid(format!("session not found: {session_id}"))),
            Some(stored_workspace) => {
                if let Some(workspace_id) = workspace_id.as_deref() {
                    if stored_workspace.as_deref() != Some(workspace_id) {
                        return Err(invalid("session belongs to another workspace"));
                    }
                }
            }
        }
    }
    if let Some(schedule) = object.get("schedule") {
        if !schedule.is_object() && !schedule.is_null() {
            return Err(invalid("schedule must be an object"));
        }
    }
    Ok(normalized)
}

/// Create or update a job. The cron is parsed up front so a bad expression is
/// refused with a named error rather than stored as a row the loop will only
/// warn about every minute.
fn upsert(
    state: &mut crate::HostState,
    params: &serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let id = params
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("id is required"))?;
    let cron = params
        .get("cron")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|cron| !cron.is_empty())
        .ok_or_else(|| invalid("cron is required"))?;
    let enabled = params
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let raw_params = params.get("params").cloned().unwrap_or_else(|| json!({}));
    let params_json = normalize_job_params(&state.runtime, &raw_params)?;

    let expr = cron::CronExpr::parse(cron)
        .map_err(|error| invalid(format!("invalid cron: {error}")))?;
    let now = now_ms();
    let next_run_at = expr
        .next_run(now)
        .ok_or_else(|| invalid(format!("cron never fires: {cron}")))?;
    let existing = store::load(&state.runtime, id).map_err(storage_error)?;

    let job = store::Job {
        id: id.to_string(),
        cron: cron.to_string(),
        enabled,
        next_run_at,
        last_run_at: existing.as_ref().and_then(|job| job.last_run_at),
        params: params_json,
        created_at: existing.as_ref().map(|job| job.created_at).unwrap_or(now),
        updated_at: now,
    };
    store::save(&state.runtime, &job).map_err(storage_error)?;
    Ok(json!({ "job": job_json(job) }))
}

fn runs(
    state: &crate::HostState,
    params: &serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let id = params
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("id is required"))?;
    let limit = params
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(50);
    let runs = store::list_runs(&state.runtime, id, limit).map_err(storage_error)?;
    Ok(json!({ "runs": runs }))
}

fn remove(
    state: &mut crate::HostState,
    params: &serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let id = params
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("id is required"))?;
    let deleted = store::delete(&state.runtime, id).map_err(storage_error)?;
    Ok(json!({ "deleted": deleted }))
}

fn job_json(job: store::Job) -> serde_json::Value {
    let name = job
        .params
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            job.params
                .get("prompt")
                .and_then(serde_json::Value::as_str)
                .map(|prompt| prompt.trim().chars().take(30).collect::<String>())
                .unwrap_or_else(|| job.id.clone())
        });
    json!({
        "id": job.id,
        "name": name,
        "cron": job.cron,
        "enabled": job.enabled,
        "nextRunAt": job.next_run_at,
        "lastRunAt": job.last_run_at,
        "params": job.params,
        "createdAt": job.created_at,
        "updatedAt": job.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::host::run_job_with_ports;
    use crate::storage::migrations::apply_runtime_migrations;
    use crate::HostState;
    use opencot_agent_core::agent::types::{LlmEvent, LlmRequest, ToolCallRequest, ToolDefinition, ToolResult, ToolScope};
    use crate::run::transitions::RunStatus;
    use opencot_agent_core::error::AgentError;
    use opencot_agent_core::ports::{LlmPort, LlmStream, ToolPort};
    use opencot_protocol::commands::RunStart;
    use opencot_protocol::events::EventEnvelope;
    use opencot_protocol::ids::SessionId;
    use opencot_protocol::ToolInvocationId;
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    /// A stub that answers one fixed text delta and completes. It exists so the
    /// end-to-end test can drive `start_run` without a network.
    #[derive(Debug)]
    struct StubLlm;

    #[async_trait::async_trait]
    impl LlmPort for StubLlm {
        async fn stream(
            &self,
            _: LlmRequest,
            _: CancellationToken,
        ) -> Result<LlmStream, AgentError> {
            Ok(Box::pin(futures_util::stream::iter(vec![
                Ok(LlmEvent::TextDelta { text: "scheduled answer".to_owned() }),
                Ok(LlmEvent::Completed),
            ])))
        }
    }

    #[derive(Debug)]
    struct StubTools;

    #[async_trait::async_trait]
    impl ToolPort for StubTools {
        async fn list(&self, _: &ToolScope) -> Result<Vec<ToolDefinition>, AgentError> {
            Ok(Vec::new())
        }
        async fn invoke(&self, request: ToolCallRequest, _: CancellationToken) -> Result<ToolResult, AgentError> {
            Ok(ToolResult { invocation_id: request.invocation_id, output: serde_json::json!(null), is_error: false })
        }
        async fn cancel(&self, _: &ToolInvocationId) -> Result<(), AgentError> {
            Ok(())
        }
    }

    fn handle() -> (tempfile::TempDir, Handle) {
        let directory = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(directory.path().join("runtime.sqlite")).unwrap();
        apply_runtime_migrations(&conn).unwrap();
        drop(conn);
        let state = std::sync::Arc::new(Mutex::new(HostState::open(directory.path().join("runtime.sqlite")).unwrap()));
        let (hub, _) = tokio::sync::broadcast::channel::<EventEnvelope>(16);
        let handle = Handle {
            state: state.clone(),
            llm: std::sync::Arc::new(StubLlm),
            tools: std::sync::Arc::new(StubTools),
            hub,
            cancellation: std::sync::Arc::new(crate::runtime::cancellation::CancellationRegistry::default()),
            config: opencot_agent_core::agent::config::AgentConfig::default(),
            provider_factory: std::sync::Arc::new(std::sync::RwLock::new(None)),
        };
        // Create the job's session up front, the same `ensure_session` does.
        let mut state = state.lock().unwrap();
        crate::create_session(&mut state, &serde_json::json!({ "sessionId": "job:probe", "runtime": "opencot" })).unwrap();
        (directory, handle)
    }

    /// A scheduled job actually starts: `run_job_with_ports` rebuilds a host from
    /// the detached ports and drives `start_run`, which is the one hop the unit
    /// tests could not observe. `start_run` is asynchronous — it spawns the run
    /// and returns `Accepted` — so this asserts the wiring got that far: a broken
    /// port or a bad session would return `Err` here, not an accepted run.
    #[test]
    fn upsert_validates_ui_fields_and_runs_endpoint_lists_history() {
        let directory = tempfile::tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("runtime.sqlite")).unwrap();
        let rpc = |state: &mut HostState, method: &str, params: serde_json::Value| {
            crate::dispatch(
                state,
                json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
            )
            .unwrap()
        };
        let cases = [
            json!({"id": "no-prompt", "cron": "0 9 * * *", "params": {}}),
            json!({"id": "long-name", "cron": "0 9 * * *", "params": {"name": "x".repeat(51), "prompt": "go"}}),
            json!({"id": "bad-session", "cron": "0 9 * * *", "params": {"prompt": "go", "sessionMode": "existing"}}),
            json!({"id": "agent-no-ws", "cron": "0 9 * * *", "params": {"prompt": "go", "agentId": "agent.x"}}),
        ];
        for params in cases {
            let response = rpc(&mut state, "job.upsert", params);
            assert!(response.get("error").is_some(), "expected refusal: {response}");
        }
        let saved = rpc(
            &mut state,
            "job.upsert",
            json!({
                "id": "service-night",
                "cron": "*/30 * * * *",
                "params": {
                    "name": "客服夜间巡检",
                    "prompt": "检查待处理工单",
                    "execution": "local",
                    "sessionMode": "new",
                    "schedule": {"kind": "interval", "interval": 30}
                }
            }),
        );
        assert!(saved.get("error").is_none(), "{saved}");
        assert_eq!(saved["result"]["job"]["name"], "客服夜间巡检");
        let runs = rpc(&mut state, "job.runs", json!({"id": "service-night"}));
        assert_eq!(runs["result"]["runs"].as_array().map(Vec::len), Some(0));
    }

    #[tokio::test]
    async fn manual_run_creates_a_fresh_session_and_records_history() {
        let (directory, handle) = handle();
        {
            let state = handle.state.lock().unwrap();
            state
                .runtime
                .execute(
                    "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                     VALUES ('ws-1', 'ws', ?1, 0, 0)",
                    [directory.path().to_string_lossy().to_string()],
                )
                .unwrap();
            let now = now_ms();
            store::save(
                &state.runtime,
                &store::Job {
                    id: "new-each".into(),
                    cron: "0 9 * * *".into(),
                    enabled: true,
                    next_run_at: now + 3_600_000,
                    last_run_at: None,
                    params: json!({
                        "name": "New each time",
                        "prompt": "say hi",
                        "sessionMode": "new",
                        "workspaceId": "ws-1"
                    }),
                    created_at: now,
                    updated_at: now,
                },
            )
            .unwrap();
        }
        let first = run_job_now(&handle, "new-each", "manual").await.unwrap();
        let second = run_job_now(&handle, "new-each", "manual").await.unwrap();
        let first_session = first["run"]["sessionId"].as_str().unwrap().to_string();
        let second_session = second["run"]["sessionId"].as_str().unwrap().to_string();
        assert_ne!(first_session, second_session, "each fire gets a new conversation");
        {
            let state = handle.state.lock().unwrap();
            let sessions: i64 = state
                .runtime
                .query_row(
                    "SELECT count(*) FROM logical_sessions
                     WHERE id IN (?1, ?2) AND workspace_id = 'ws-1'",
                    [&first_session, &second_session],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(sessions, 2);
        }

        // When pointed at an existing session, the run lands in that session.
        {
            let state = handle.state.lock().unwrap();
            let now = now_ms();
            store::save(
                &state.runtime,
                &store::Job {
                    id: "reuse".into(),
                    cron: "0 9 * * *".into(),
                    enabled: true,
                    next_run_at: now + 3_600_000,
                    last_run_at: None,
                    params: json!({
                        "name": "Reuse",
                        "prompt": "follow up",
                        "sessionMode": "existing",
                        "sessionId": first_session,
                        "workspaceId": "ws-1"
                    }),
                    created_at: now,
                    updated_at: now,
                },
            )
            .unwrap();
        }
        let reused = run_job_now(&handle, "reuse", "manual").await.unwrap();
        assert_eq!(reused["run"]["sessionId"], first_session.as_str());

        // Runs complete asynchronously through the stub model; history closes.
        let mut latest = Vec::new();
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let state = handle.state.lock().unwrap();
            latest = store::list_runs(&state.runtime, "new-each", 10).unwrap();
            if latest.len() == 2 && latest.iter().all(|run| run.status == "completed") {
                break;
            }
        }
        assert_eq!(latest.len(), 2);
        assert!(latest.iter().all(|run| run.status == "completed"), "{latest:?}");
        assert!(latest.iter().all(|run| run.finished_at.is_some()));
        {
            let state = handle.state.lock().unwrap();
            let job = store::load(&state.runtime, "new-each").unwrap().unwrap();
            assert!(job.last_run_at.is_some(), "manual run records last_run_at");
        }
    }

    #[tokio::test]
    async fn due_job_fires_through_tick_and_advances_schedule() {
        let (_dir, handle) = handle();
        let now = now_ms();
        {
            let state = handle.state.lock().unwrap();
            store::save(
                &state.runtime,
                &store::Job {
                    id: "due".into(),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                    next_run_at: now - 1,
                    last_run_at: None,
                    params: json!({"name": "Due", "prompt": "say hi"}),
                    created_at: now,
                    updated_at: now,
                },
            )
            .unwrap();
        }
        tick(&handle).await.unwrap();
        let state = handle.state.lock().unwrap();
        let job = store::load(&state.runtime, "due").unwrap().unwrap();
        assert!(job.last_run_at.is_some());
        assert!(job.next_run_at > now);
        let runs = store::list_runs(&state.runtime, "due", 10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].trigger, "schedule");
        assert_eq!(runs[0].scheduled_at, Some(now - 1));
        assert!(runs[0].run_id.is_some());
    }

    #[tokio::test]
    async fn tick_drains_committed_work_once_and_manual_runs_remain_independent() {
        let (_dir, handle) = handle();
        let now = now_ms();
        let scheduled_id = {
            let state = handle.state.lock().unwrap();
            let conn = &state.runtime;
            let job = store::Job {
                id: "restored".into(),
                cron: "*/5 * * * *".into(),
                enabled: true,
                next_run_at: now - 1,
                last_run_at: None,
                params: json!({"prompt": "probe", "sessionMode": "new"}),
                created_at: now - 2,
                updated_at: now - 2,
            };
            store::save(conn, &job).unwrap();
            assert!(occurrence::claim(conn, &job, now, now + 300_000).unwrap());
            store::list_runs(conn, &job.id, 1).unwrap()[0].run_id.clone().unwrap()
        };
        // Simulate a process exiting between the claim commit and dispatch.
        tick(&handle).await.unwrap();
        tick(&handle).await.unwrap();
        let manual = run_job_now(&handle, "restored", "manual").await.unwrap();
        assert!(manual["run"].get("scheduledAt").is_none());
        assert_ne!(manual["run"]["runId"], scheduled_id.as_str());
        let state = handle.state.lock().unwrap();
        let history = store::list_runs(&state.runtime, "restored", 10).unwrap();
        assert_eq!(history.len(), 2);
        let scheduled = history.iter().find(|run| run.trigger == "schedule").unwrap();
        assert_eq!(scheduled.run_id.as_ref(), Some(&scheduled_id));
        let actual_session: String = state.runtime.query_row(
            "SELECT session_id FROM runs WHERE id=?1",
            [&scheduled_id],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(scheduled.session_id.as_ref(), Some(&actual_session));
        assert_eq!(store::load(&state.runtime, "restored").unwrap().unwrap().next_run_at, now + 300_000);
    }

    #[tokio::test]
    async fn a_job_run_starts_through_the_same_start_run_path() {
        let (_dir, handle) = handle();
        let record = run_job_with_ports(
            handle,
            RunStart {
                session_id: SessionId::new("job:probe"),
                lane_id: None,
                prompt: "run the probe".to_owned(),
                model: None,
                metadata: None,
            },
            None,
        )
        .await
        .expect("the scheduled run is accepted");
        assert!(
            matches!(record.status, RunStatus::Accepted),
            "a scheduled run is accepted and spawned, not failed: {:?}",
            record.status
        );
    }
}
