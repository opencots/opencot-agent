// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use opencot_protocol::events::{CrewEvent, EventEnvelope};
use opencot_protocol::ids::{CrewRunId, RunId, SessionId};
use rusqlite::{params, Connection};
use serde::Serialize;

use super::append::crew_event_session_id;
use super::store::read_event;

#[derive(Debug, Clone, Serialize)]
pub struct ReplayQuery {
    pub session_id: SessionId,
    pub run_id: Option<RunId>,
    pub after_seq: u64,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplayPage {
    pub events: Vec<EventEnvelope>,
    pub next_cursor: u64,
    pub has_more: bool,
}

/// One page of a crew run's log, in sequence order.
#[derive(Debug, Clone, Default)]
pub struct CrewReplayPage {
    pub events: Vec<CrewEvent>,
    /// The sequence the next append will use, and the cursor a consumer resumes
    /// from. Equal to the last delivered sequence.
    pub next_sequence: u64,
    pub has_more: bool,
}

pub struct ReplayStore;

impl ReplayStore {
    pub fn replay(connection: &Connection, query: ReplayQuery) -> Result<ReplayPage> {
        let limit = i64::from(query.limit.clamp(1, 1_000));
        let after_seq = i64::try_from(query.after_seq)?;
        let mut statement = connection.prepare(
            "SELECT event_id, session_id, run_id, lane_id, operation_id, session_seq,
                    event_type, payload_json, occurred_at
             FROM agent_events
             WHERE session_id = ?1
               AND session_seq > ?2
               AND (?3 IS NULL OR run_id = ?3)
             ORDER BY session_seq ASC
             LIMIT ?4",
        )?;
        let mut events = statement
            .query_map(
                params![
                    query.session_id.as_str(),
                    after_seq,
                    query.run_id.as_ref().map(RunId::as_str),
                    limit + 1
                ],
                read_event,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = events.len() > limit as usize;
        if has_more {
            events.pop();
        }
        let next_cursor = events
            .last()
            .map(|event| event.session_seq)
            .unwrap_or(query.after_seq);
        Ok(ReplayPage {
            events,
            next_cursor,
            has_more,
        })
    }

    /// Every crew event of one run, oldest first.
    ///
    /// Reads the same `agent_events` rows the agent replay reads, through the
    /// crew lane. Deliberately unfiltered by `event_type`: the fold needs the
    /// whole log to rebuild a run, and a `safety-decision` that arrives after the
    /// step it judges must still be applied.
    pub fn replay_crew(
        connection: &Connection,
        run_id: &CrewRunId,
        after_sequence: u64,
        limit: u32,
    ) -> Result<CrewReplayPage> {
        let limit = i64::from(limit.clamp(1, 10_000));
        let session_id = crew_event_session_id(run_id);
        let mut statement = connection.prepare(
            "SELECT payload_json FROM agent_events
             WHERE session_id = ?1 AND session_seq > ?2
             ORDER BY session_seq ASC
             LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![
                session_id.as_str(),
                i64::try_from(after_sequence)?,
                limit + 1
            ],
            |row| row.get::<_, String>(0),
        )?;
        let mut raw = Vec::new();
        for row in rows {
            raw.push(row?);
        }
        let has_more = raw.len() > limit as usize;
        if has_more {
            raw.pop();
        }
        let mut events: Vec<CrewEvent> = Vec::with_capacity(raw.len());
        for payload in raw {
            events.push(serde_json::from_str(&payload)?);
        }
        let next_sequence = events
            .last()
            .map(|event| event.sequence)
            .unwrap_or(after_sequence);
        Ok(CrewReplayPage {
            events,
            next_sequence,
            has_more,
        })
    }

    /// Ids of every crew run that has at least one event.
    pub fn list_crew_run_ids(connection: &Connection) -> Result<Vec<String>> {
        let mut statement = connection.prepare(
            "SELECT DISTINCT run_id FROM agent_events
             WHERE session_id LIKE 'crew:%' ORDER BY run_id ASC",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        Ok(ids)
    }
}
