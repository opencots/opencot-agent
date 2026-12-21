// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! Background workers for embedding_jobs and ask_inputs.
//!
//! Until this module landed the JSON-RPC surface accepted
//! embedding.job.enqueue and ask.send calls and wrote rows to the
//! matching tables, but nothing actually claimed and processed those
//! rows. This module introduces:
//!
//! - [Worker]: a thread that periodically claims and processes one
//!   embedding job and one task input per tick.
//! - [EmbeddingProvider] / [TaskAgent] traits for the actual work.
//!   The default [NoopProvider] / [NoopAgent] log the job and report
//!   success, which is enough to exercise the lease / claim / complete
//!   cycle without standing up an LLM dependency inside host-core.
//!
//! A real deployment swaps the no-op providers for ones that call into
//! the embedding model and the agent runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use tracing::{debug, warn};

use crate::HostState;

#[derive(Debug, Clone)]
pub struct ProcessOutcome {
    pub ok: bool,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

pub trait EmbeddingProvider: Send + Sync + 'static {
    fn compute(
        &self,
        resource_kind: &str,
        resource_id: &str,
        content: &str,
        content_hash: &str,
    ) -> ProcessOutcome;
}

pub trait TaskAgent: Send + Sync + 'static {
    fn step(&self, task_id: &str, input_id: &str, content: &str) -> ProcessOutcome;
}

pub struct NoopProvider;

impl EmbeddingProvider for NoopProvider {
    fn compute(
        &self,
        resource_kind: &str,
        resource_id: &str,
        _content: &str,
        _content_hash: &str,
    ) -> ProcessOutcome {
        eprintln!(
            "[host-core.worker] NoopProvider: would embed {} {}",
            resource_kind, resource_id
        );
        ProcessOutcome {
            ok: true,
            error_code: None,
            error_message: None,
        }
    }
}

pub struct NoopAgent;

impl TaskAgent for NoopAgent {
    fn step(&self, task_id: &str, input_id: &str, _content: &str) -> ProcessOutcome {
        eprintln!(
            "[host-core.worker] NoopAgent: would run task {} input {}",
            task_id, input_id
        );
        ProcessOutcome {
            ok: true,
            error_code: None,
            error_message: None,
        }
    }
}

#[derive(Clone)]
pub struct WorkerHandle {
    stop: Arc<AtomicBool>,
    /// Held to keep the worker thread alive for the lifetime of the handle.
    /// Not read directly today; the [`Clone`] impl carries the
    /// `JoinHandle` so callers can stop / drop without detaching. Reserved
    /// for a future explicit-shutdown path.
    #[allow(dead_code)]
    join: Arc<Option<JoinHandle<()>>>,
}

impl WorkerHandle {
    pub fn stop(&self) {
        debug!(target: "opencot_host_core::worker", "stop requested");
        self.stop.store(true, Ordering::SeqCst);
    }
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::SeqCst)
    }
}

pub struct Worker<P: EmbeddingProvider, A: TaskAgent> {
    pub state: HostState,
    pub provider: P,
    pub agent: A,
    pub poll_interval: Duration,
}

impl<P: EmbeddingProvider, A: TaskAgent> Worker<P, A> {
    pub fn start(mut self) -> WorkerHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_signal = stop.clone();
        let join = thread::Builder::new()
            .name("host-core.worker".to_string())
            .spawn(move || {
                while !stop_signal.load(Ordering::SeqCst) {
                    if let Err(e) = self.tick() {
                        warn!(target: "opencot_host_core::worker", "tick error: {e}");
                    }
                    thread::sleep(self.poll_interval);
                }
            })
            .expect("spawn worker thread");
        WorkerHandle {
            stop,
            join: Arc::new(Some(join)),
        }
    }

    fn tick(&mut self) -> anyhow::Result<()> {
        self.process_one_embedding_job()?;
        self.process_one_task_input()?;
        Ok(())
    }

    fn process_one_embedding_job(&mut self) -> anyhow::Result<()> {
        let path = self.state.runtime.path().unwrap_or(".");
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let claim: Option<(String, String, String, String, String)> = conn
            .query_row(
                "SELECT id, resource_kind, resource_id, content, content_hash FROM embedding_jobs WHERE status='pending' ORDER BY created_at ASC LIMIT 1",
                [],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                )),
            )
            .optional()?;
        let Some((job_id, kind, resource_id, content, content_hash)) = claim else {
            return Ok(());
        };
        let now = now_ms_internal();
        conn.execute(
            "UPDATE embedding_jobs SET status='running', attempt=attempt+1, lease_until=?2, started_at=COALESCE(started_at,?3), updated_at=?3 WHERE id=?1",
            params![&job_id, now + 60_000, now],
        )?;
        let outcome = self
            .provider
            .compute(&kind, &resource_id, &content, &content_hash);
        let status = if outcome.ok { "done" } else { "failed" };
        conn.execute(
            "UPDATE embedding_jobs SET status=?2, lease_until=NULL, error_code=?3, error_message=?4, completed_at=CASE WHEN ?2='pending' THEN NULL ELSE ?5 END, updated_at=?5 WHERE id=?1",
            params![&job_id, status, outcome.error_code, outcome.error_message, now],
        )?;
        Ok(())
    }

    fn process_one_task_input(&mut self) -> anyhow::Result<()> {
        let path = self.state.runtime.path().unwrap_or(".");
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let claim: Option<(String, String, String)> = conn
            .query_row(
                "SELECT ti.id, ti.task_id, COALESCE(ti.content, '') FROM task_inputs ti WHERE ti.status='pending' ORDER BY ti.created_at ASC LIMIT 1",
                [],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                )),
            )
            .optional()?;
        let Some((input_id, task_id, content)) = claim else {
            return Ok(());
        };
        let now = now_ms_internal();
        conn.execute(
            "UPDATE task_inputs SET status='claimed', updated_at=?2 WHERE id=?1",
            params![&input_id, now],
        )?;
        let outcome = self.agent.step(&task_id, &input_id, &content);
        let final_status = if outcome.ok { "consumed" } else { "failed" };
        conn.execute(
            "UPDATE task_inputs SET status=?2, consumed_at=?3, error_code=?4, error_message=?5, updated_at=?3 WHERE id=?1",
            params![&input_id, final_status, now, outcome.error_code, outcome.error_message],
        )?;
        Ok(())
    }
}

// Mirror of crate::now_ms so the worker doesn't reach into the parent
// module's private helper.
pub(crate) fn now_ms_internal() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
