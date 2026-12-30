// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Rows in the `jobs` table: scheduled tasks the host fires on a cron.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// One scheduled job. `id` is the business key the caller chooses; re-saving
/// the same id updates the row rather than creating a second timer.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub cron: String,
    pub enabled: bool,
    pub next_run_at: i64,
    pub last_run_at: Option<i64>,
    pub params: Value,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLUMNS: &str =
    "id, cron, enabled, next_run_at, last_run_at, params, created_at, updated_at";

impl Job {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let params: String = row.get(5)?;
        Ok(Job {
            id: row.get(0)?,
            cron: row.get(1)?,
            enabled: row.get::<_, i64>(2)? != 0,
            next_run_at: row.get(3)?,
            last_run_at: row.get(4)?,
            params: serde_json::from_str(&params).unwrap_or(Value::Object(Default::default())),
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }
}

/// Insert a job, or update the existing row with the same id.
pub fn save(conn: &Connection, job: &Job) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    // A pending occurrence has not crossed the dispatch boundary. Never run
    // an old occurrence with a different prompt, project or permission set.
    tx.execute(
        "UPDATE job_runs SET status='cancelled', finished_at=?2, error='job changed before dispatch'
         WHERE job_id=?1 AND scheduled_at IS NOT NULL AND status='pending' AND finished_at IS NULL
           AND EXISTS (SELECT 1 FROM jobs WHERE id=?1 AND (?3=0 OR cron<>?4 OR params<>?5))",
        params![job.id, job.updated_at, job.enabled, job.cron, job.params.to_string()],
    )?;
    tx.execute(
        "INSERT INTO jobs (id, cron, enabled, next_run_at, last_run_at, params, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
           cron = excluded.cron,
           enabled = excluded.enabled,
           next_run_at = excluded.next_run_at,
           params = excluded.params,
           updated_at = excluded.updated_at",
        params![
            job.id,
            job.cron,
            job.enabled as i64,
            job.next_run_at,
            job.last_run_at,
            job.params.to_string(),
            job.created_at,
            job.updated_at,
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Load one job by id, or `None` when it does not exist.
pub fn load(conn: &Connection, id: &str) -> Result<Option<Job>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"),
        params![id],
        Job::from_row,
    )
    .optional()
    .context("load job")
}

/// Enabled jobs whose `next_run_at` has arrived, oldest first.
pub fn due_jobs(conn: &Connection, now_ms: i64, limit: usize) -> Result<Vec<Job>> {
    let limit = limit.min(1000) as i64;
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM jobs
         WHERE enabled = 1 AND next_run_at <= ?1
         ORDER BY next_run_at ASC, id ASC
         LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![now_ms, limit], Job::from_row)?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row?);
    }
    Ok(jobs)
}

/// Record that a job fired at `last_run_at` and schedule its next `next_run_at`.
pub fn mark_ran(conn: &Connection, id: &str, last_run_at: i64, next_run_at: i64) -> Result<()> {
    conn.execute(
        "UPDATE jobs SET last_run_at = ?2, next_run_at = ?3, updated_at = ?2 WHERE id = ?1",
        params![id, last_run_at, next_run_at],
    )?;
    Ok(())
}

/// Record the last fire time without touching the schedule (manual runs).
pub fn set_last_run(conn: &Connection, id: &str, last_run_at: i64) -> Result<()> {
    conn.execute(
        "UPDATE jobs SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
        params![id, last_run_at],
    )?;
    Ok(())
}

/// Every job, newest first. Small enough to page nowhere.
pub fn list_jobs(conn: &Connection) -> Result<Vec<Job>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM jobs ORDER BY created_at DESC, id ASC"
    ))?;
    let rows = stmt.query_map([], Job::from_row)?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row?);
    }
    Ok(jobs)
}

/// Remove a job (and its run history). Returns whether a job row was actually
/// deleted, so the caller can distinguish "gone" from "was not there".
pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM job_runs WHERE job_id = ?1", params![id])?;
    let changed = tx.execute("DELETE FROM jobs WHERE id = ?1", params![id])?;
    tx.commit()?;
    Ok(changed > 0)
}

/// One execution record for a scheduled job.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRun {
    pub id: i64,
    pub job_id: String,
    pub status: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<i64>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
}

const RUN_COLUMNS: &str =
    "id, job_id, status, session_id, run_id, trigger, started_at, finished_at, error, scheduled_at";

impl JobRun {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            job_id: row.get(1)?,
            status: row.get(2)?,
            session_id: row.get(3)?,
            run_id: row.get(4)?,
            trigger: row.get(5)?,
            started_at: row.get(6)?,
            finished_at: row.get(7)?,
            error: row.get(8)?,
            scheduled_at: row.get(9)?,
        })
    }
}

pub fn insert_run(
    conn: &Connection,
    job_id: &str,
    trigger: &str,
    session_id: Option<&str>,
    started_at: i64,
) -> Result<JobRun> {
    conn.execute(
        "INSERT INTO job_runs(job_id, status, session_id, trigger, started_at)
         VALUES(?1, 'running', ?2, ?3, ?4)",
        params![job_id, session_id, trigger, started_at],
    )?;
    let id = conn.last_insert_rowid();
    load_run(conn, id)?.ok_or_else(|| anyhow::anyhow!("job run disappeared after insert"))
}

pub fn load_run(conn: &Connection, id: i64) -> Result<Option<JobRun>> {
    conn.query_row(
        &format!("SELECT {RUN_COLUMNS} FROM job_runs WHERE id = ?1"),
        params![id],
        JobRun::from_row,
    )
    .optional()
    .context("load job run")
}

pub fn attach_run_id(conn: &Connection, id: i64, run_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE job_runs SET run_id = ?2 WHERE id = ?1",
        params![id, run_id],
    )?;
    Ok(())
}

pub fn set_run_status(conn: &Connection, id: i64, status: &str) -> Result<()> {
    conn.execute(
        "UPDATE job_runs SET status = ?2, error = NULL WHERE id = ?1 AND finished_at IS NULL",
        params![id, status],
    )?;
    Ok(())
}

pub fn finish_run(
    conn: &Connection,
    id: i64,
    status: &str,
    finished_at: i64,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE job_runs SET status = ?2, finished_at = ?3, error = ?4 WHERE id = ?1 AND finished_at IS NULL",
        params![id, status, finished_at, error],
    )?;
    Ok(())
}

pub fn list_runs(conn: &Connection, job_id: &str, limit: usize) -> Result<Vec<JobRun>> {
    let limit = limit.clamp(1, 500) as i64;
    let mut stmt = conn.prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM job_runs WHERE job_id = ?1
         ORDER BY started_at DESC, id DESC LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![job_id, limit], JobRun::from_row)?;
    let mut runs = Vec::new();
    for row in rows {
        runs.push(row?);
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::apply_runtime_migrations;
    use serde_json::json;

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        apply_runtime_migrations(&conn).unwrap();
        conn
    }

    #[test]
    fn save_load_and_mark_ran_advance_next_run_at() {
        let conn = conn();
        let now = 1_700_000_000_000_i64;

        save(
            &conn,
            &Job {
                id: "daily-check".into(),
                cron: "0 9 * * *".into(),
                enabled: true,
                next_run_at: now,
                last_run_at: None,
                params: json!({ "prompt": "run the daily check" }),
                created_at: now,
                updated_at: now,
            },
        )
        .unwrap();

        let loaded = load(&conn, "daily-check").unwrap().expect("job exists");
        assert_eq!(loaded.id, "daily-check");
        assert!(loaded.enabled);
        assert_eq!(loaded.params["prompt"], "run the daily check");

        // Due exactly at `now` (next_run_at <= now).
        let due = due_jobs(&conn, now, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "daily-check");

        // Re-saving the same id updates rather than duplicating.
        save(
            &conn,
            &Job {
                id: "daily-check".into(),
                cron: "0 10 * * *".into(),
                enabled: true,
                next_run_at: now,
                last_run_at: None,
                params: json!({}),
                created_at: now,
                updated_at: now,
            },
        )
        .unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(load(&conn, "daily-check").unwrap().unwrap().cron, "0 10 * * *");

        // mark_ran records the fire and advances the schedule.
        let next = now + 3_600_000;
        mark_ran(&conn, "daily-check", now, next).unwrap();
        let after = load(&conn, "daily-check").unwrap().unwrap();
        assert_eq!(after.last_run_at, Some(now));
        assert_eq!(after.next_run_at, next);

        // No longer due at `now`, due again at `next`.
        assert!(due_jobs(&conn, now, 10).unwrap().is_empty());
        assert_eq!(due_jobs(&conn, next, 10).unwrap()[0].id, "daily-check");
    }

    #[test]
    fn due_jobs_skips_disabled_jobs() {
        let conn = conn();
        let now = 1_700_000_000_000_i64;
        save(
            &conn,
            &Job {
                id: "disabled".into(),
                cron: "* * * * *".into(),
                enabled: false,
                next_run_at: now - 1,
                last_run_at: None,
                params: json!({}),
                created_at: now,
                updated_at: now,
            },
        )
        .unwrap();
        assert!(due_jobs(&conn, now, 10).unwrap().is_empty());
    }
}
