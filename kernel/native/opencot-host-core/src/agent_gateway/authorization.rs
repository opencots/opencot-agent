// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::{RunId, SessionId};
use rusqlite::OptionalExtension;

use crate::{agent_gateway::errors, run::repository::RunRecord, runtime::host::HostRuntime};

pub fn session(
    runtime: &HostRuntime,
    session_id: &SessionId,
    workspace_id: Option<&str>,
) -> Result<String> {
    let state_handle = runtime.state();
    let state = state_handle
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let owner: Option<Option<String>> = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(owner) = owner else {
        return Err(errors::session_not_found(session_id.as_str()));
    };
    if let Some(workspace_id) = workspace_id {
        if owner.as_deref() != Some(workspace_id) {
            return Err(errors::permission_denied(format!(
                "session {} is outside workspace {}",
                session_id.as_str(),
                workspace_id
            )));
        }
    }
    Ok(owner.unwrap_or_default())
}

pub fn run(
    runtime: &HostRuntime,
    session_id: &SessionId,
    run_id: &RunId,
    workspace_id: Option<&str>,
) -> Result<RunRecord> {
    session(runtime, session_id, workspace_id)?;
    let record = runtime
        .status(run_id)
        .map_err(|_| errors::run_not_found(run_id.as_str()))?;
    if &record.session_id != session_id {
        return Err(errors::permission_denied(format!(
            "run {} belongs to another session",
            run_id.as_str()
        )));
    }
    if let Some(workspace_id) = workspace_id {
        if record.workspace_id.as_deref() != Some(workspace_id) {
            return Err(errors::permission_denied(format!(
                "run {} is outside workspace {}",
                run_id.as_str(),
                workspace_id
            )));
        }
    }
    Ok(record)
}
