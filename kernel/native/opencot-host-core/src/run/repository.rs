// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{Result, anyhow};
use opencot_protocol::ids::{EventId, LaneId, RunId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    checkpoint::RunCheckpoint,
    context::RunContext,
    transitions::{RunStatus, validate_transition},
};

#[derive(Debug, Clone)]
pub struct NewRun {
    pub id: RunId,
    pub session_id: SessionId,
    pub lane_id: LaneId,
    pub prompt: String,
    pub context: Option<RunContext>,
}

impl NewRun {
    pub fn new(
        id: RunId,
        session_id: SessionId,
        lane_id: LaneId,
        prompt: impl Into<String>,
    ) -> Self {
        Self {
            id,
            session_id,
            lane_id,
            prompt: prompt.into(),
            context: None,
        }
    }

    pub fn with_context(context: RunContext, lane_id: LaneId, prompt: impl Into<String>) -> Self {
        Self {
            id: context.run_id.clone(),
            session_id: context.session_id.clone(),
            lane_id,
            prompt: prompt.into(),
            context: Some(context),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub id: RunId,
    pub session_id: SessionId,
    pub lane_id: LaneId,
    pub status: RunStatus,
    pub prompt: String,
    pub checkpoint_event_id: Option<EventId>,
    pub created_at: i64,
    pub updated_at: i64,
    pub workspace_id: Option<String>,
    pub resource_id: Option<String>,
    pub document_id: Option<String>,
    pub editor_id: Option<String>,
    pub surface_id: Option<String>,
    pub context_id: Option<String>,
    pub generation: Option<i64>,
}

pub struct RunStore;

impl RunStore {
    pub fn create(connection: &mut Connection, run: NewRun) -> Result<RunRecord> {
        if let Some(context) = &run.context {
            context.validate(connection)?;
        }
        let now = now_ms();
        connection.execute(
            "INSERT OR IGNORE INTO runs
                (id, session_id, lane_id, status, prompt, workspace_id, resource_id,
                 document_id, editor_id, surface_id, context_id, generation,
                 created_at, updated_at)
             VALUES (?1, ?2, ?3, 'accepted', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            params![
                run.id.as_str(),
                run.session_id.as_str(),
                run.lane_id.as_str(),
                run.prompt,
                run.context
                    .as_ref()
                    .map(|value| value.workspace_id.as_str()),
                run.context
                    .as_ref()
                    .and_then(|value| value.resource_id.as_deref()),
                run.context
                    .as_ref()
                    .and_then(|value| value.document_id.as_deref()),
                run.context
                    .as_ref()
                    .and_then(|value| value.editor_id.as_deref()),
                run.context
                    .as_ref()
                    .and_then(|value| value.surface_id.as_deref()),
                run.context.as_ref().map(|value| value.context_id.as_str()),
                run.context.as_ref().map(|value| value.generation),
                now
            ],
        )?;
        Self::get(connection, &run.id)?.ok_or_else(|| anyhow!("run was not created"))
    }

    pub fn get(connection: &Connection, run_id: &RunId) -> Result<Option<RunRecord>> {
        connection
            .query_row(
                "SELECT id, session_id, lane_id, status, prompt, checkpoint_event_id,
                        created_at, updated_at, workspace_id, resource_id, document_id,
                        editor_id, surface_id, context_id, generation
                 FROM runs WHERE id = ?1",
                params![run_id.as_str()],
                row_to_run,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Persist the request-side metadata used to reconstruct a ChatModel
    /// request after a restart. The metadata remains JSON so new clients can
    /// add intent/skill/attachment fields without another schema migration.
    pub fn set_request_metadata(
        connection: &mut Connection,
        run_id: &RunId,
        metadata: &serde_json::Value,
    ) -> Result<()> {
        connection.execute(
            "UPDATE runs SET request_metadata_json=?2, updated_at=?3 WHERE id=?1",
            params![run_id.as_str(), serde_json::to_string(metadata)?, now_ms()],
        )?;
        Ok(())
    }

    /// Read back the persisted request metadata for a run. Used to re-derive
    /// run-scoped capabilities (e.g. the MCP policy) after a restart or a
    /// resume, without trusting anything the caller re-sends.
    pub fn request_metadata(
        connection: &rusqlite::Connection,
        run_id: &RunId,
    ) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = connection
            .query_row(
                "SELECT request_metadata_json FROM runs WHERE id=?1",
                params![run_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(raw) => Ok(Some(
                serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({})),
            )),
            None => Ok(None),
        }
    }

    /// Persist the workspace a run belongs to. Tool scope resolution
    /// (`host_scope`) and the workspace-root system prompt both read this
    /// column, so a run created through `run.start` must carry it or every
    /// workspace-scoped capability — MCP included — resolves as "no scope".
    pub fn set_workspace(
        connection: &mut Connection,
        run_id: &RunId,
        workspace_id: Option<&str>,
    ) -> Result<()> {
        let Some(workspace_id) = workspace_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        connection.execute(
            "UPDATE runs SET workspace_id=?2, updated_at=?3 WHERE id=?1",
            params![run_id.as_str(), workspace_id, now_ms()],
        )?;
        Ok(())
    }

    pub fn transition(
        connection: &mut Connection,
        run_id: &RunId,
        next: RunStatus,
    ) -> Result<RunRecord> {
        let current = Self::get(connection, run_id)?
            .ok_or_else(|| anyhow!("RUN_NOT_FOUND: {}", run_id.as_str()))?;
        validate_transition(current.status, next)?;
        connection.execute(
            "UPDATE runs SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![run_id.as_str(), next.as_str(), now_ms()],
        )?;
        Self::get(connection, run_id)?.ok_or_else(|| anyhow!("run disappeared after transition"))
    }

    pub fn checkpoint(connection: &mut Connection, checkpoint: RunCheckpoint) -> Result<()> {
        let state_json = serde_json::to_string(&checkpoint.state_json)?;
        connection.execute(
            "INSERT INTO run_checkpoints
                (run_id, last_event_id, last_session_seq, state_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(run_id) DO UPDATE SET
                last_event_id = excluded.last_event_id,
                last_session_seq = excluded.last_session_seq,
                state_json = excluded.state_json,
                updated_at = excluded.updated_at",
            params![
                checkpoint.run_id.as_str(),
                checkpoint.last_event_id.as_str(),
                i64::try_from(checkpoint.last_session_seq)?,
                state_json,
                now_ms()
            ],
        )?;
        connection.execute(
            "UPDATE runs SET checkpoint_event_id = ?2, updated_at = ?3 WHERE id = ?1",
            params![
                checkpoint.run_id.as_str(),
                checkpoint.last_event_id.as_str(),
                now_ms()
            ],
        )?;
        Ok(())
    }

    pub fn get_checkpoint(
        connection: &Connection,
        run_id: &RunId,
    ) -> Result<Option<RunCheckpoint>> {
        connection
            .query_row(
                "SELECT run_id, last_event_id, last_session_seq, state_json
                 FROM run_checkpoints WHERE run_id = ?1",
                params![run_id.as_str()],
                |row| {
                    let session_seq: i64 = row.get(2)?;
                    let state_json: String = row.get(3)?;
                    Ok(RunCheckpoint::new(
                        RunId::new(row.get::<_, String>(0)?),
                        EventId::new(row.get::<_, String>(1)?),
                        u64::try_from(session_seq).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                2,
                                rusqlite::types::Type::Integer,
                                Box::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    error.to_string(),
                                )),
                            )
                        })?,
                        serde_json::from_str(&state_json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                3,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?,
                    ))
                },
            )
            .optional()
            .map_err(Into::into)
    }
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        id: RunId::new(row.get::<_, String>(0)?),
        session_id: SessionId::new(row.get::<_, String>(1)?),
        lane_id: LaneId::new(row.get::<_, String>(2)?),
        status: RunStatus::parse(&row.get::<_, String>(3)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    error.to_string(),
                )),
            )
        })?,
        prompt: row.get(4)?,
        checkpoint_event_id: row.get::<_, Option<String>>(5)?.map(EventId::new),
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        workspace_id: row.get(8)?,
        resource_id: row.get(9)?,
        document_id: row.get(10)?,
        editor_id: row.get(11)?,
        surface_id: row.get(12)?,
        context_id: row.get(13)?,
        generation: row.get(14)?,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
