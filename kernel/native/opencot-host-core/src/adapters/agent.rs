// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use async_trait::async_trait;
use opencot_agent_core::{
    agent::{
        state::RunStatus as AgentRunStatus,
        types::{PendingAgentEvent, RunSnapshot},
    },
    error::{AgentError, AgentResult},
    ports::{EventSink, RunStore},
    runtime::checkpoint::RunCheckpoint as AgentCheckpoint,
};
use opencot_protocol::{EventEnvelope, EventId, RunId};
use opencot_protocol::events::EventType;
use rusqlite::OptionalExtension;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

use crate::{
    event_log::{EventStore, PendingEvent},
    run::{
        checkpoint::RunCheckpoint as HostCheckpoint, repository::RunStore as HostRunStore,
        transitions::RunStatus as HostRunStatus,
    },
    HostState,
};

pub type SharedHostState = Arc<Mutex<HostState>>;

pub struct SqliteRunStore {
    state: SharedHostState,
}

impl SqliteRunStore {
    pub fn new(state: SharedHostState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl RunStore for SqliteRunStore {
    async fn load(&self, run_id: &RunId) -> AgentResult<RunSnapshot> {
        let state = self.state.lock().map_err(|_| lock_error())?;
        let record = HostRunStore::get(&state.runtime, run_id)
            .map_err(db_error)?
            .ok_or_else(|| AgentError::RunNotFound(run_id.as_str().to_string()))?;
        let checkpoint = HostRunStore::get_checkpoint(&state.runtime, run_id)
            .map_err(db_error)?
            .map(|checkpoint| {
                serde_json::from_value::<AgentCheckpoint>(checkpoint.state_json)
                    .map_err(AgentError::from)
            })
            .transpose()?;
        Ok(RunSnapshot {
            run_id: record.id,
            status: to_agent_status(record.status),
            checkpoint,
        })
    }

    async fn save_checkpoint(&self, checkpoint: AgentCheckpoint) -> AgentResult<()> {
        let event_id = checkpoint
            .last_event_id
            .clone()
            .ok_or_else(|| AgentError::Message("checkpoint is missing last_event_id".into()))?;
        let state_json = serde_json::to_value(&checkpoint)?;
        let mut state = self.state.lock().map_err(|_| lock_error())?;
        let session_seq: i64 = state
            .runtime
            .query_row(
                "SELECT session_seq FROM agent_events WHERE event_id = ?1",
                [event_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| {
                AgentError::Message(format!("checkpoint event not found: {event_id}"))
            })?;
        HostRunStore::checkpoint(
            &mut state.runtime,
            HostCheckpoint::new(
                checkpoint.run_id,
                event_id,
                u64::try_from(session_seq)
                    .map_err(|_| AgentError::Message("negative session sequence".into()))?,
                state_json,
            ),
        )
        .map_err(db_error)
    }

    async fn transition(&self, run_id: &RunId, next: AgentRunStatus) -> AgentResult<()> {
        let mut state = self.state.lock().map_err(|_| lock_error())?;
        HostRunStore::transition(&mut state.runtime, run_id, to_host_status(next))
            .map(|_| ())
            .map_err(db_error)
    }
}

pub struct SqliteEventSink {
    state: SharedHostState,
}

impl SqliteEventSink {
    pub fn new(state: SharedHostState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl EventSink for SqliteEventSink {
    async fn emit(&self, event: PendingAgentEvent) -> AgentResult<EventEnvelope> {
        let mut state = self.state.lock().map_err(|_| lock_error())?;
        let run = HostRunStore::get(&state.runtime, &event.run_id)
            .map_err(db_error)?
            .ok_or_else(|| AgentError::RunNotFound(event.run_id.as_str().to_owned()))?;
        if run.status.is_terminal() {
            return Err(AgentError::Message(format!(
                "RUN_TERMINAL: {} rejected {:?}",
                event.run_id.as_str(),
                event.event_type
            )));
        }
        let envelope = EventStore::append(
            &mut state.runtime,
            PendingEvent {
                event_id: EventId::new(Uuid::new_v4().to_string()),
                session_id: event.session_id,
                run_id: event.run_id,
                lane_id: event.lane_id,
                operation_id: event.operation_id,
                event_type: event.event_type,
                payload: event.payload,
                occurred_at_ms: if event.occurred_at_ms == 0 {
                    now_ms()
                } else {
                    event.occurred_at_ms
                },
            },
        )
        .map_err(db_error)?;
        crate::event_log::projection::project_run_event(&state.runtime, &envelope)
            .map_err(db_error)?;

        // Fold the same event into the transcript. This runs *after* the
        // append so a fold failure can never cost us the event itself, and
        // before returning so the renderer's `run-completed` → re-hydrate
        // always reads a transcript that already contains the run.
        //
        // The prompt is read back from the run row because it is the one piece
        // of a request that is not on the event payload.
        let prompt: String = state
            .runtime
            .query_row(
                "SELECT prompt FROM runs WHERE id = ?1",
                [envelope.run_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
            .unwrap_or_default();
        crate::session::agent_capture::fold_event(
            &state.runtime,
            envelope.session_id.as_str(),
            envelope.run_id.as_str(),
            &prompt,
            envelope.event_type,
            &envelope.payload,
            envelope.occurred_at_ms,
        )
        .map_err(db_error)?;
        // Persist the compaction mark. The runner folded this run's window into a
        // summary; without a durable pointer the next turn rebuilds the window
        // from scratch and pays for the same summary again, every turn, forever.
        if envelope.event_type == EventType::ContextCompacted {
            record_context_mark(&state.runtime, &envelope).map_err(db_error)?;
        }
        Ok(envelope)
    }
}

/// Where the model's view was cut, and what replaced it.
///
/// The cutoff comes from the run's request metadata, not from the event: the
/// runner knows which *messages* it folded, but only the host knows which
/// transcript rows those messages came from. `start_run_with_id` records
/// `contextThroughMessageId` when it assembles the window, and that is the id a
/// summary produced during the run stands for.
fn record_context_mark(conn: &rusqlite::Connection, envelope: &EventEnvelope) -> anyhow::Result<()> {
    let summary = envelope
        .payload
        .get("summary")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|summary| !summary.is_empty());
    // A trim produces no summary; there is nothing to remember, and recording an
    // empty one would make the next turn send a summary that says nothing.
    let Some(summary) = summary else {
        return Ok(());
    };
    let through: Option<String> = conn
        .query_row(
            "SELECT request_metadata_json FROM runs WHERE id = ?1",
            [envelope.run_id.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|metadata| {
            metadata
                .get("contextThroughMessageId")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let Some(through) = through else {
        return Ok(());
    };
    let count = |key: &str| {
        envelope
            .payload
            .get(key)
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    let mark = crate::session::history::ContextMark {
        through_message_id: through,
        summary: summary.to_owned(),
        model_id: envelope
            .payload
            .get("modelId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        tokens_before: count("originalTokens"),
        tokens_after: count("compactedTokens"),
    };
    crate::session::history::save_mark(
        conn,
        envelope.session_id.as_str(),
        &mark,
        envelope.occurred_at_ms,
    )
}

fn to_agent_status(status: HostRunStatus) -> AgentRunStatus {
    match status {
        HostRunStatus::Accepted => AgentRunStatus::Accepted,
        HostRunStatus::Running => AgentRunStatus::Running,
        HostRunStatus::WaitingTool => AgentRunStatus::WaitingTool,
        HostRunStatus::WaitingApproval => AgentRunStatus::WaitingApproval,
        HostRunStatus::WaitingQuestion => AgentRunStatus::WaitingQuestion,
        HostRunStatus::Completed => AgentRunStatus::Completed,
        HostRunStatus::Failed => AgentRunStatus::Failed,
        HostRunStatus::Cancelled => AgentRunStatus::Cancelled,
        HostRunStatus::Interrupted => AgentRunStatus::Interrupted,
    }
}

fn to_host_status(status: AgentRunStatus) -> HostRunStatus {
    match status {
        AgentRunStatus::Accepted => HostRunStatus::Accepted,
        AgentRunStatus::Running => HostRunStatus::Running,
        AgentRunStatus::WaitingTool => HostRunStatus::WaitingTool,
        AgentRunStatus::WaitingApproval => HostRunStatus::WaitingApproval,
        AgentRunStatus::WaitingQuestion => HostRunStatus::WaitingQuestion,
        AgentRunStatus::Completed => HostRunStatus::Completed,
        AgentRunStatus::Failed => HostRunStatus::Failed,
        AgentRunStatus::Cancelled => HostRunStatus::Cancelled,
        AgentRunStatus::Interrupted => HostRunStatus::Interrupted,
    }
}

fn lock_error() -> AgentError {
    AgentError::Message("host state lock poisoned".into())
}

fn db_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::Message(error.to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
