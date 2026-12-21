// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use opencot_protocol::{
    events::EventEnvelope,
    ids::RunId,
    progress::{ProgressEnvelope, ProgressPage, ProgressPart, ProgressReplayRequest},
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub struct ProgressStore;

impl ProgressStore {
    /// Instance entry point for runtime services sharing the host connection.
    pub fn read(
        &self,
        connection: &Connection,
        request: ProgressReplayRequest,
    ) -> Result<ProgressPage> {
        Self::replay(connection, request)
    }

    pub fn append_in_transaction(
        transaction: &Transaction<'_>,
        event: &EventEnvelope,
        part: ProgressPart,
    ) -> Result<ProgressEnvelope> {
        if let Some(existing) = transaction
            .query_row(
                "SELECT sequence, observed_at_ms, part_json, run_id FROM progress_parts
                 WHERE source_event_id = ?1",
                [event.event_id.as_str()],
                |row| {
                    let run_id = RunId::new(row.get::<_, String>(3)?);
                    read_progress_row(row, &run_id)
                },
            )
            .optional()?
        {
            return Ok(existing);
        }
        let sequence: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM progress_parts WHERE run_id = ?1",
            [event.run_id.as_str()],
            |row| row.get(0),
        )?;
        let envelope = ProgressEnvelope {
            run_id: event.run_id.clone(),
            sequence: u64::try_from(sequence)?,
            part,
            observed_at_ms: event.occurred_at_ms,
        };
        envelope.validate()?;
        transaction.execute(
            "INSERT INTO progress_parts (run_id, sequence, source_event_id, observed_at_ms, part_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![event.run_id.as_str(), sequence, event.event_id.as_str(),
                event.occurred_at_ms, serde_json::to_string(&envelope.part)?],
        )?;
        Ok(envelope)
    }

    pub fn replay(connection: &Connection, request: ProgressReplayRequest) -> Result<ProgressPage> {
        request.validate()?;
        let after = i64::try_from(request.after_sequence.unwrap_or(0))?;
        let mut statement = connection.prepare(
            "SELECT sequence, observed_at_ms, part_json FROM progress_parts
             WHERE run_id = ?1 AND sequence > ?2 ORDER BY sequence ASC LIMIT ?3",
        )?;
        let parts = statement
            .query_map(
                params![request.run_id.as_str(), after, i64::from(request.limit)],
                |row| read_progress_row(row, &request.run_id),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_sequence = parts.last().map(|part| part.sequence);
        let page = ProgressPage::new(parts, next_sequence);
        page.validate_for(&request.run_id)?;
        Ok(page)
    }
}

fn read_progress_row(
    row: &rusqlite::Row<'_>,
    run_id: &RunId,
) -> rusqlite::Result<ProgressEnvelope> {
    let sequence: i64 = row.get(0)?;
    let part_json: String = row.get(2)?;
    let sequence = u64::try_from(sequence).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })?;
    let part = serde_json::from_str(&part_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(ProgressEnvelope {
        run_id: run_id.clone(),
        sequence,
        part,
        observed_at_ms: row.get(1)?,
    })
}
