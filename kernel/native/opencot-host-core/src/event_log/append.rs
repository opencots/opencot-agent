// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Durable append for both event families.
//!
//! There is **one** event log: the `agent_events` table. Agent runs and crew
//! runs share it, its cursor discipline and its idempotency rule, and they do
//! not share an event *model* -- a crew row carries an
//! [`opencot_protocol::events::CrewEvent`], an agent row an
//! [`opencot_protocol::events::EventEnvelope`]. A second crew-specific table
//! would be exactly the "second authority" this design forbids.
//!
//! How the two share one table without colliding:
//!
//! * `session_id` is namespaced `crew:<runId>`, a lane that is never an agent
//!   session, so `ReplayStore::replay` for a real session cannot return a crew
//!   row and vice versa;
//! * `event_id` is `crew-evt:<runId>:<sequence>`, which is what makes a
//!   duplicate event a no-op rather than an error: the id is a function of the
//!   per-run sequence, so redelivery collides on the primary key exactly the way
//!   [`EventStore::append`] already treats redelivery;
//! * `session_seq` *is* the crew run's per-run `sequence`.
//!
//! Everything in one transaction: the event row, the sequence check that keeps a
//! gap from ever entering the log, and the `crew_run_artifacts` index row.

pub use super::store::{EventStore, PendingEvent};

use anyhow::{anyhow, bail, Context, Result};
use opencot_protocol::crews::CrewArtifactRef;
use opencot_protocol::events::{CrewEvent, CrewEventType};
use opencot_protocol::ids::{CrewRunId, EventId, RunId, SessionId};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

/// The lane id every crew event is appended under.
pub const CREW_EVENT_LANE: &str = "crew";

/// Prefix of the synthetic session id a crew run's events live under.
const CREW_SESSION_PREFIX: &str = "crew:";

/// The event-log session that owns one crew run's events.
///
/// Distinct from any agent session by construction: the id is derived from the
/// crew run id and carries a prefix the session layer never mints, so the two
/// families cannot interleave in one sequence space.
pub fn crew_event_session_id(run_id: &CrewRunId) -> SessionId {
    SessionId::new(format!("{CREW_SESSION_PREFIX}{}", run_id.as_str()))
}

/// Deterministic event id for `(run, sequence)`.
///
/// The identity of a crew event *is* its position in its run's log, so redelivery
/// of the same event is the same primary key rather than a second row.
pub fn crew_event_id(run_id: &CrewRunId, sequence: u64) -> EventId {
    EventId::new(format!("crew-evt:{}:{sequence}", run_id.as_str()))
}

/// Append one crew event, or return the event already stored at that sequence.
///
/// The three outcomes, all deliberate:
///
/// * **new** -- the sequence is the next one for this run; the row lands.
/// * **duplicate** -- `(run, sequence)` was already stored; the stored event is
///   returned unchanged. Not an error: a replaying consumer or a retried RPC must
///   not be able to corrupt a run by delivering the same event twice.
/// * **gap / rewrite** -- refused loudly. A sequence that is neither stored nor
///   next would put a hole in the log, and replay
///   ([`first_crew_event_sequence_break`](opencot_protocol::events::first_crew_event_sequence_break))
///   treats a hole as corruption.
pub fn append_crew_event(connection: &mut rusqlite::Connection, event: &CrewEvent) -> Result<CrewEvent> {
    event
        .validate()
        .map_err(|error| anyhow!("refusing to append an invalid crew event: {error}"))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(stored) = read_crew_event_at(&transaction, &event.run_id, event.sequence)? {
        transaction.commit()?;
        return Ok(stored);
    }
    let next = next_crew_sequence(&transaction, &event.run_id)?;
    if event.sequence != next {
        bail!(
            "crew run {} expected sequence {next} but got {}; the log cannot be gapped or rewritten",
            event.run_id,
            event.sequence
        );
    }

    let session_id = crew_event_session_id(&event.run_id);
    transaction.execute(
        "INSERT INTO agent_events
            (event_id, session_id, run_id, lane_id, operation_id, session_seq,
             event_type, payload_json, occurred_at)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8)",
        params![
            crew_event_id(&event.run_id, event.sequence).as_str(),
            session_id.as_str(),
            RunId::new(event.run_id.as_str()).as_str(),
            CREW_EVENT_LANE,
            i64::try_from(event.sequence)?,
            // `event_type` holds the crew wire string rather than an agent
            // `EventType`: these two families never share a session lane, so the
            // column is read back by the crew reader only.
            serde_json::to_string(&event.event_type)?,
            serde_json::to_string(event)?,
            event.timestamp,
        ],
    )?;
    if event.event_type == CrewEventType::ArtifactProduced {
        index_artifacts(&transaction, event)?;
    }
    transaction.commit()?;
    Ok(event.clone())
}

/// The sequence the next appended event for this run will get.
pub fn next_crew_sequence(
    connection: &rusqlite::Connection,
    run_id: &CrewRunId,
) -> Result<u64> {
    let session_id = crew_event_session_id(run_id);
    let next: i64 = connection.query_row(
        "SELECT COALESCE(MAX(session_seq), 0) + 1 FROM agent_events WHERE session_id = ?1",
        params![session_id.as_str()],
        |row| row.get(0),
    )?;
    u64::try_from(next).context("negative crew event sequence")
}

/// One row of a crew run's log, or `None` when the sequence is not stored.
pub(crate) fn read_crew_event_at(
    connection: &rusqlite::Connection,
    run_id: &CrewRunId,
    sequence: u64,
) -> Result<Option<CrewEvent>> {
    let session_id = crew_event_session_id(run_id);
    connection
        .query_row(
            "SELECT payload_json FROM agent_events
             WHERE session_id = ?1 AND session_seq = ?2",
            params![session_id.as_str(), i64::try_from(sequence)?],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| {
            serde_json::from_str::<CrewEvent>(&raw)
                .with_context(|| format!("parse stored crew event {raw}"))
        })
        .transpose()
}

/// Index the artifacts a step reported, in the same transaction as the event.
///
/// Mirrors `progress_parts`: the index exists so an artifact is findable by uri
/// without folding the log, and it can never disagree with the log because
/// neither is ever written without the other.
fn index_artifacts(transaction: &Transaction<'_>, event: &CrewEvent) -> Result<()> {
    let artifacts: Vec<CrewArtifactRef> = event
        .payload
        .as_ref()
        .and_then(|payload| payload.get("artifacts"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    let step_id = event
        .step_id
        .as_ref()
        .ok_or_else(|| anyhow!("an artifact-produced event must name its step"))?;
    for artifact in artifacts {
        transaction.execute(
            "INSERT OR REPLACE INTO crew_run_artifacts
                (run_id, artifact_id, step_id, kind, uri, mime_type, source_member_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event.run_id.as_str(),
                artifact.artifact_id,
                step_id.as_str(),
                serde_json::to_string(&artifact.kind)?,
                artifact.uri,
                artifact.mime_type,
                artifact.source_member_id,
                artifact.created_at,
            ],
        )?;
    }
    Ok(())
}
