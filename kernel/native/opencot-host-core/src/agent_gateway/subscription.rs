// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::commands::{EventReplay, EventSubscribe};

use crate::runtime::host::{EventSubscription, HostRuntime};

pub fn subscribe(runtime: &HostRuntime, input: EventSubscribe) -> Result<EventSubscription> {
    input
        .validate()
        .map_err(|error| anyhow!(error.to_string()))?;
    ensure_session_exists(runtime, &input.session_id)?;
    runtime.subscribe_from(input)
}

pub fn replay(
    runtime: &HostRuntime,
    input: EventReplay,
) -> Result<crate::event_log::replay::ReplayPage> {
    input
        .validate()
        .map_err(|error| anyhow!(error.to_string()))?;
    ensure_session_exists(runtime, &input.session_id)?;
    runtime.replay(input)
}

fn ensure_session_exists(
    runtime: &HostRuntime,
    session_id: &opencot_protocol::SessionId,
) -> Result<()> {
    let state_handle = runtime.state();
    let state = state_handle
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let exists: i64 = state.runtime.query_row(
        "SELECT count(*) FROM logical_sessions WHERE id=?1",
        [session_id.as_str()],
        |row| row.get(0),
    )?;
    if exists == 0 {
        return Err(crate::agent_gateway::errors::session_not_found(
            session_id.as_str(),
        ));
    }
    Ok(())
}
