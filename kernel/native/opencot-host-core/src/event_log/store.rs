// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::{progress::ProgressStore, projection::event_to_progress};
use anyhow::{Context, Result};
use opencot_protocol::{
    events::{EventEnvelope, EventType},
    ids::{EventId, LaneId, OperationId, RunId, SessionId},
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct PendingEvent {
    pub event_id: EventId,
    pub session_id: SessionId,
    pub run_id: RunId,
    pub lane_id: LaneId,
    pub operation_id: Option<OperationId>,
    pub event_type: EventType,
    pub payload: Value,
    pub occurred_at_ms: i64,
}

pub struct EventStore;

impl EventStore {
    pub fn append(connection: &mut Connection, event: PendingEvent) -> Result<EventEnvelope> {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = transaction
            .query_row(
                "SELECT event_id, session_id, run_id, lane_id, operation_id, session_seq,
                        event_type, payload_json, occurred_at
                 FROM agent_events WHERE event_id = ?1",
                params![event.event_id.as_str()],
                row_to_event,
            )
            .optional()?
        {
            transaction.commit()?;
            return Ok(existing);
        }

        let next_seq: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(session_seq), 0) + 1 FROM agent_events WHERE session_id = ?1",
            params![event.session_id.as_str()],
            |row| row.get(0),
        )?;
        let event_type = serde_json::to_string(&event.event_type)?;
        let payload = serde_json::to_string(&event.payload)?;

        transaction.execute(
            "INSERT INTO agent_events
                (event_id, session_id, run_id, lane_id, operation_id, session_seq,
                 event_type, payload_json, occurred_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event.event_id.as_str(),
                event.session_id.as_str(),
                event.run_id.as_str(),
                event.lane_id.as_str(),
                event.operation_id.as_ref().map(OperationId::as_str),
                next_seq,
                event_type,
                payload,
                event.occurred_at_ms,
            ],
        )?;
        let stored = transaction
            .query_row(
                "SELECT event_id, session_id, run_id, lane_id, operation_id, session_seq,
                        event_type, payload_json, occurred_at
                 FROM agent_events WHERE event_id = ?1",
                params![event.event_id.as_str()],
                row_to_event,
            )
            .context("read durable event after append")?;
        if let Some(part) = event_to_progress(&stored)? {
            ProgressStore::append_in_transaction(&transaction, &stored, part)?;
        }
        transaction.commit()?;
        Ok(stored)
    }
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventEnvelope> {
    let event_type_json: String = row.get(6)?;
    let payload_json: String = row.get(7)?;
    let event_type = serde_json::from_str(&event_type_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let payload = serde_json::from_str(&payload_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let session_seq: i64 = row.get(5)?;
    let session_seq = u64::try_from(session_seq).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Integer,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "negative session sequence",
            )),
        )
    })?;
    Ok(EventEnvelope {
        event_id: EventId::new(row.get::<_, String>(0)?),
        session_id: SessionId::new(row.get::<_, String>(1)?),
        run_id: RunId::new(row.get::<_, String>(2)?),
        lane_id: LaneId::new(row.get::<_, String>(3)?),
        operation_id: row.get::<_, Option<String>>(4)?.map(OperationId::new),
        cursor: Some(session_seq),
        aggregate_id: None,
        generation: None,
        session_seq,
        occurred_at_ms: row.get(8)?,
        event_type,
        payload,
    })
}

pub(crate) fn read_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventEnvelope> {
    row_to_event(row)
}
