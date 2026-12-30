// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use async_trait::async_trait;
use opencot_agent_core::{
    agent::{
        state::RunStatus as AgentRunStatus,
        types::{PendingAgentEvent, RunSnapshot},
    },
    error::{AgentError, AgentResult},
    ports::{BUDGET_GROUPS, BUDGET_WINDOW, BudgetGroup, BudgetSample, EventSink, RunStore},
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
    fn budget_window(
        &self,
        group: BudgetGroup,
        kind: &'static str,
        append: Option<BudgetSample>,
    ) -> Option<Vec<BudgetSample>> {
        let mut state = self.state.lock().ok()?;
        let key = &group.provider_model[..];
        if let Some(sample) = append {
            let tx = state.runtime.transaction().ok()?;
            tx.execute(
                "INSERT INTO context_budget_samples
                 (route,kind,raw,baseline,calibrated,actual,over_limit)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                rusqlite::params![key, kind, i64::try_from(sample.raw).ok()?,
                    i64::try_from(sample.baseline).ok()?, i64::try_from(sample.calibrated).ok()?,
                    i64::try_from(sample.actual).ok()?, sample.over_limit],
            ).ok()?;
            tx.execute(
                "DELETE FROM context_budget_samples WHERE id IN
                 (SELECT id FROM context_budget_samples WHERE route=?1 AND kind=?2
                  ORDER BY id DESC LIMIT -1 OFFSET ?3)",
                rusqlite::params![key, kind, BUDGET_WINDOW as i64],
            ).ok()?;
            // Only a new route can grow the global set. Keep the most recently used groups.
            let new_group: bool = tx.query_row(
                "SELECT count(*)=1 FROM context_budget_samples WHERE route=?1 AND kind=?2",
                rusqlite::params![key, kind], |row| row.get(0),
            ).ok()?;
            if new_group {
                tx.execute(
                    "DELETE FROM context_budget_samples WHERE (route,kind) IN
                     (SELECT route,kind FROM context_budget_samples
                      GROUP BY route,kind ORDER BY max(id) DESC LIMIT -1 OFFSET ?1)",
                    [BUDGET_GROUPS as i64],
                ).ok()?;
            }
            tx.commit().ok()?;
        }
        let mut query = state.runtime.prepare_cached(
            "SELECT raw,baseline,calibrated,actual,over_limit FROM context_budget_samples
             WHERE route=?1 AND kind=?2 ORDER BY id DESC LIMIT ?3",
        ).ok()?;
        let mut window = query.query_map(rusqlite::params![key, kind, BUDGET_WINDOW as i64], |row| {
            Ok(BudgetSample {
                raw: row.get::<_, u32>(0)?.into(),
                baseline: row.get::<_, u32>(1)?.into(),
                calibrated: row.get::<_, u32>(2)?.into(),
                actual: row.get::<_, u32>(3)?.into(),
                over_limit: row.get(4)?,
            })
        }).ok()?.collect::<rusqlite::Result<Vec<_>>>().ok()?;
        window.reverse();
        Some(window)
    }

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
        crate::session::active_work::fold_event(
            &state.runtime,
            envelope.session_id.as_str(),
            envelope.run_id.as_str(),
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
/// The runner counts source messages actually folded. The host binds this to
/// the original rows, never the end of the window (which includes the tail
/// retained verbatim). A lossy or stale projection is usable in-run only.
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
    let Some(index) = envelope
        .payload
        .get("historyMessageCount")
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| n.checked_sub(1))
    else {
        return Ok(());
    };
    let sid = envelope.session_id.as_str();
    let run_id = envelope.run_id.as_str();
    let tx = conn.unchecked_transaction()?;
    if crate::session::active_work::stopped(&tx, sid, run_id)?
        || crate::session::lifecycle::retired(&tx, sid)?
    {
        return Ok(());
    }
    let metadata = tx
        .query_row(
            "SELECT request_metadata_json FROM runs
             WHERE id = ?1 AND session_id = ?2 AND status = 'running'",
            [run_id, sid],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let Some(metadata) = metadata else {
        return Ok(());
    };
    let Some(ids) = metadata["contextMessageIds"].as_array() else {
        return Ok(());
    };
    let Some(through) = ids.get(index).and_then(serde_json::Value::as_str) else {
        return Ok(());
    };
    let branch = crate::session::store::current_branch(&tx, sid)?;
    if metadata["contextBranchId"].as_str() != Some(branch.branch_id.as_str())
        || branch.head_turn_id != Some(crate::session::agent_capture::turn_id_for(run_id))
    {
        return Ok(());
    }
    // Another fold, a replaced branch or a late callback must not advance a
    // different prefix. Only this run's own new rows may follow the snapshot.
    let window = crate::session::history::assemble(&tx, sid, 0)?;
    if !ids.iter().map(serde_json::Value::as_str).eq(
        window.message_ids.iter().take(ids.len()).map(|id| Some(id.as_str())),
    ) || window.message_ids.get(ids.len()) != Some(&format!("msg:{run_id}:user"))
    {
        return Ok(());
    }
    let count = |key: &str| {
        envelope
            .payload
            .get(key)
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    let mark = crate::session::history::ContextMark {
        through_message_id: through.to_owned(),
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
        &tx,
        envelope.session_id.as_str(),
        &mark,
        envelope.occurred_at_ms,
    )?;
    tx.commit()?;
    Ok(())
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

#[cfg(test)]
mod compaction_tests {
    use super::*;
    use crate::session::{agent_capture, history};
    use serde_json::json;

    #[test]
    fn budget_windows_are_bounded_isolated_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.sqlite");
        let open = || {
            SqliteRunStore::new(Arc::new(Mutex::new(HostState::open(&path).unwrap())))
        };
        let group = |id| BudgetGroup { provider_model: [id; 32], cache_is_additive: false };
        let sample = |actual| BudgetSample {
            raw: 100, actual, baseline: 90, calibrated: 120, over_limit: None,
        };
        {
            let store = open();
            for i in 0..=BUDGET_WINDOW {
                let rows = store.budget_window(group(0), "text", Some(sample(100 + i as u64))).unwrap();
                assert_eq!(rows.len(), (i + 1).min(BUDGET_WINDOW));
            }
            assert!(store.budget_window(group(1), "text", None).unwrap().is_empty());
            assert!(store.budget_window(group(0), "tools", None).unwrap().is_empty());
        }
        let store = open();
        let rows = store.budget_window(group(0), "text", None).unwrap();
        assert_eq!(rows.len(), BUDGET_WINDOW);
        assert_eq!(rows[0], sample(101));
        assert_eq!(rows.last().copied(), Some(sample(100 + BUDGET_WINDOW as u64)));
        for i in 1..=BUDGET_GROUPS {
            store.budget_window(group(i as u8), "tools", Some(sample(120))).unwrap();
        }
        assert!(store.budget_window(group(0), "text", None).unwrap().is_empty());
        assert_eq!(store.budget_window(group(1), "tools", None).unwrap(), vec![sample(120)]);
    }

    #[test]
    fn automatic_mark_covers_only_the_summarised_prefix_and_rejects_late_callbacks() {
        let directory = tempfile::tempdir().unwrap();
        let state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let db = &state.runtime;
        for (i, run) in ["a", "b", "c"].into_iter().enumerate() {
            agent_capture::fold_event(
                db, "s", run, "task", EventType::RunStarted, &json!({}), i as i64 + 1,
            ).unwrap();
        }
        let window = history::assemble(db, "s", 0).unwrap();
        assert_eq!(window.message_ids.len(), 3);
        agent_capture::fold_event(
            db, "s", "current", "next", EventType::RunStarted, &json!({}), 4,
        ).unwrap();
        let metadata = json!({
            "contextBranchId": window.branch_id,
            "contextMessageIds": window.message_ids,
        });
        db.execute(
            "INSERT INTO runs(id,session_id,lane_id,status,prompt,created_at,updated_at,request_metadata_json)
             VALUES ('current','s','l','running','next',4,4,?1)",
            [metadata.to_string()],
        ).unwrap();
        let event = EventEnvelope {
            event_id: EventId::new("e"),
            session_id: "s".into(),
            run_id: "current".into(),
            lane_id: "l".into(),
            operation_id: None,
            cursor: None,
            aggregate_id: None,
            generation: None,
            session_seq: 1,
            occurred_at_ms: 5,
            event_type: EventType::ContextCompacted,
            payload: json!({
                "summary": "# Conversation summary so far\n\nfirst two",
                "historyMessageCount": 2,
            }),
        };
        let write = || record_context_mark(db, &event).unwrap();
        let update = |status: &str, metadata: serde_json::Value| {
            db.execute(
                "UPDATE runs SET status=?1, request_metadata_json=?2 WHERE id='current'",
                rusqlite::params![status, metadata.to_string()],
            ).unwrap();
        };
        update("cancelled", metadata.clone());
        write();
        let mut mismatched = metadata.clone();
        mismatched["contextBranchId"] = json!("elsewhere");
        update("running", mismatched);
        write();
        assert!(history::load_mark(db, "s").unwrap().is_none());

        update("running", metadata);
        write();
        write();
        assert_eq!(history::load_marks(db, "s").unwrap().len(), 1);
        let next = history::assemble(db, "s", 0).unwrap();
        assert_eq!(next.message_ids, ["msg:c:user", "msg:current:user"]);
        assert_eq!(next.messages.len(), 3);
        assert!(matches!(&next.messages[0],
            opencot_agent_core::context::messages::AgentMessage::System { content }
            if content == "# Conversation summary so far\n\nfirst two"
        ));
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
