// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use opencot_protocol::{
    events::EventType,
    ids::{EventId, LaneId, RunId, SessionId},
};
use rusqlite::params;
use uuid::Uuid;

use crate::{
    adapters::SharedHostState,
    event_log::{EventStore, PendingEvent},
};

pub fn mark_orphan_runs(state: &SharedHostState) -> Result<usize> {
    let mut state = state.lock().expect("host state poisoned");
    let mut statement = state.runtime.prepare(
        "SELECT id, session_id, lane_id
         FROM runs
         WHERE status IN ('running', 'waiting_tool')",
    )?;
    let runs = statement
        .query_map([], |row| {
            Ok((
                RunId::new(row.get::<_, String>(0)?),
                SessionId::new(row.get::<_, String>(1)?),
                LaneId::new(row.get::<_, String>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);

    for (run_id, session_id, lane_id) in &runs {
        let event = EventStore::append(
            &mut state.runtime,
            PendingEvent {
                event_id: EventId::new(Uuid::new_v4().to_string()),
                session_id: session_id.clone(),
                run_id: run_id.clone(),
                lane_id: lane_id.clone(),
                operation_id: None,
                event_type: EventType::RunInterrupted,
                payload: serde_json::json!({"reason": "host_restart"}),
                occurred_at_ms: now_ms(),
            },
        )?;
        crate::event_log::projection::project_run_event(&state.runtime, &event)?;
    }
    Ok(runs.len())
}

pub fn mark_run_interrupted_directly(state: &SharedHostState, run_id: &RunId) -> Result<bool> {
    let state = state.lock().expect("host state poisoned");
    Ok(state.runtime.execute(
        "UPDATE runs SET status='interrupted', updated_at=?2
             WHERE id=?1 AND status IN ('running', 'waiting_tool')",
        params![run_id.as_str(), now_ms()],
    )? > 0)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
