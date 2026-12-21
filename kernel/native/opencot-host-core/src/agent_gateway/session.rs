// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::ids::SessionId;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

use crate::{agent_gateway::errors, HostState};

pub fn session_value(
    state: &mut HostState,
    session_id: &SessionId,
    workspace_id: Option<&str>,
) -> Result<Value> {
    let owner = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            [session_id.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(owner) = owner else {
        return Err(errors::session_not_found(session_id.as_str()));
    };
    if let Some(expected) = workspace_id {
        if owner.as_deref() != Some(expected) {
            return Err(errors::permission_denied(format!(
                "session {} belongs to another workspace",
                session_id.as_str()
            )));
        }
    }

    let response = crate::dispatch(
        state,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session.get",
            "params": {"sessionId": session_id}
        }),
    )?;
    if response.get("error").is_some() {
        return Err(anyhow!(response["error"].to_string()));
    }
    response
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow!("session.get returned no result"))
}
