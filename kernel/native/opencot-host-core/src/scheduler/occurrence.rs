// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The only retryable state is `pending`: no session creation, hooks or model
//! calls have started. A stale `dispatching` row is evidence to reconcile,
//! never a lease another host can reclaim.

use super::store::{self, Job, JobRun};
use crate::run::transitions::RunStatus;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use uuid::Uuid;

const RECEIPT_GRACE_MS: i64 = 60_000;
const RUN_TIMEOUT_MS: i64 = 6 * 60 * 60_000;

/// Both hosts can see the same due list. Lock before checking the current
/// version, then commit the receipt and next fire time as one operation.
pub(super) fn claim(conn: &Connection, job: &Job, now: i64, next: i64) -> Result<bool> {
    if !job.enabled || job.next_run_at > now {
        return Ok(false);
    }
    ensure!(next > now, "next fire time must be in the future");
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let Some(current) = store::load(&tx, &job.id)? else {
        return Ok(false);
    };
    if !current.enabled
        || current.next_run_at != job.next_run_at
        || current.created_at != job.created_at
        || current.cron != job.cron
        || current.params != job.params
    {
        return Ok(false);
    }

    // Before occurrence keys, the host could die after creating a history row
    // and before advancing the timer. Adopt that receipt instead of replaying
    // it on the first upgraded tick. Never infer a due time from manual runs.
    let adopted = tx.execute(
        "UPDATE OR IGNORE job_runs SET scheduled_at=?2
         WHERE id=(SELECT id FROM job_runs
                   WHERE job_id=?1 AND trigger='schedule' AND scheduled_at IS NULL
                     AND started_at>=?2 ORDER BY started_at DESC, id DESC LIMIT 1)",
        params![job.id, job.next_run_at],
    )?;
    let claimed = adopted == 0
        && tx.execute(
            "INSERT INTO job_runs(job_id, trigger, status, run_id, scheduled_at, started_at)
             VALUES(?1, 'schedule', 'pending', ?2, ?3, ?4)
             ON CONFLICT(job_id, scheduled_at) WHERE scheduled_at IS NOT NULL DO NOTHING",
            params![
                job.id,
                format!("run-{}", Uuid::new_v4()),
                job.next_run_at,
                now
            ],
        )? == 1;
    // Also move past a previously recorded occurrence if a clock change or
    // re-save put the timer back on the same minute.
    store::mark_ran(&tx, &job.id, now, next)?;
    tx.commit()?;
    Ok(claimed)
}

pub(super) fn pending(conn: &Connection) -> Result<Vec<i64>> {
    let mut statement = conn.prepare(
        "SELECT id FROM job_runs WHERE scheduled_at IS NOT NULL AND finished_at IS NULL
         AND status='pending' ORDER BY id LIMIT 100",
    )?;
    let ids = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Win the dispatch once, even if a second process is draining the same queue.
/// The durable run ID is chosen *before* any call that can have side effects.
pub(super) fn take(conn: &Connection, id: i64, now: i64) -> Result<Option<(Job, JobRun)>> {
    let tx = conn.unchecked_transaction()?;
    let changed = tx.execute(
        "UPDATE job_runs SET status='dispatching', started_at=?2
         WHERE id=?1 AND scheduled_at IS NOT NULL AND status='pending' AND finished_at IS NULL",
        params![id, now],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let run = store::load_run(&tx, id)?.context("missing scheduler dispatch record")?;
    let Some(job) = store::load(&tx, &run.job_id)?.filter(|job| job.enabled) else {
        store::finish_run(&tx, id, "cancelled", now, Some("job removed or disabled"))?;
        tx.commit()?;
        return Ok(None);
    };
    ensure!(run.run_id.is_some(), "scheduled execution has no run ID");
    tx.commit()?;
    Ok(Some((job, run)))
}

/// Refresh history after a lost monitor or a crash between host acceptance
/// and the scheduler receiving its response. A late receipt can still resolve
/// a needs_review row. It cannot make an occurrence dispatchable again.
pub(super) fn reconcile(conn: &Connection, now: i64) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT j.id FROM job_runs j WHERE j.scheduled_at IS NOT NULL
         AND j.finished_at IS NULL AND j.status<>'pending'",
    )?;
    let ids = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for id in ids {
        observe(conn, id, now)?;
    }
    Ok(())
}

/// True when the fast monitor can stop. The periodic tick remains responsible
/// for late receipts. Consult the host's existing effect ledger before calling
/// a run complete; a tool without a final receipt needs human verification.
pub(super) fn observe(conn: &Connection, id: i64, now: i64) -> Result<bool> {
    let Some(run) = store::load_run(conn, id)? else {
        return Ok(true);
    };
    if run.finished_at.is_some() || run.status == "pending" {
        return Ok(true);
    }
    let (status, uncertain): (Option<String>, bool) = conn.query_row(
        "SELECT (SELECT status FROM runs WHERE id=?1),
                EXISTS(SELECT 1 FROM effect_ledger WHERE run_id=?1
                       AND status NOT IN ('completed','failed'))",
        [&run.run_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let elapsed = now.saturating_sub(run.started_at);
    let status = status.as_deref().map(RunStatus::parse).transpose()?;
    let reason = match status {
        Some(status) if status.is_terminal() && !uncertain => {
            let error = (status != RunStatus::Completed).then(|| format!("run {status}"));
            store::finish_run(conn, id, status.as_str(), now, error.as_deref())?;
            return Ok(true);
        }
        Some(status) if status.is_terminal() => "unconfirmed operation receipt",
        Some(RunStatus::Interrupted) => "interrupted run",
        None | Some(RunStatus::Accepted) if elapsed >= RECEIPT_GRACE_MS => "unconfirmed dispatch",
        Some(_) if elapsed >= RUN_TIMEOUT_MS => "run timed out",
        _ if run.status == "needs_review" => return Ok(true),
        Some(status) if status != RunStatus::Accepted => {
            if status.as_str() != run.status {
                store::set_run_status(conn, id, status.as_str())?;
            }
            return Ok(false);
        }
        _ => return Ok(false),
    };
    if run.status != "needs_review" {
        conn.execute(
            "UPDATE job_runs SET status='needs_review', error=?2
             WHERE id=?1 AND finished_at IS NULL AND status=?3",
            params![id, reason, run.status],
        )?;
        tracing::warn!(
            job_run_id = id,
            reason,
            "scheduled execution needs review; not retrying"
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::apply_runtime_migrations;
    use serde_json::json;
    use std::{sync::Barrier, thread};

    const DUE: i64 = 1_700_000_040_000;
    const MINUTE: i64 = 60_000;

    fn seed(conn: &Connection) -> Job {
        apply_runtime_migrations(conn).unwrap();
        let job = Job {
            id: "review".into(),
            cron: "* * * * *".into(),
            enabled: true,
            next_run_at: DUE,
            last_run_at: None,
            params: json!({"prompt": "review"}),
            created_at: DUE - MINUTE,
            updated_at: DUE - MINUTE,
        };
        store::save(conn, &job).unwrap();
        job
    }

    fn race<T: Send>(
        a: &mut Connection,
        b: &mut Connection,
        action: impl Fn(&Connection) -> T + Sync,
    ) -> [T; 2] {
        let ready = Barrier::new(2);
        thread::scope(|scope| {
            let gate = &ready;
            let invoke = &action;
            let first = scope.spawn(move || {
                gate.wait();
                invoke(a)
            });
            ready.wait();
            let second = action(b);
            [first.join().unwrap(), second]
        })
    }

    #[test]
    fn two_hosts_race_one_hundred_original_due_times() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.sqlite");
        let mut a = Connection::open(&path).unwrap();
        a.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
            .unwrap();
        seed(&a);
        let mut b = Connection::open(&path).unwrap();
        b.execute_batch("PRAGMA synchronous=NORMAL;").unwrap();
        let mut dispatches = std::collections::HashSet::new();
        for n in 0..100 {
            let due = DUE + n * MINUTE;
            let snapshot = store::due_jobs(&a, due, 1).unwrap().remove(0);
            let claimed = race(&mut a, &mut b, |conn| {
                claim(conn, &snapshot, due + 500, due + MINUTE).unwrap()
            });
            assert_ne!(
                claimed[0], claimed[1],
                "both hosts acted the same on tick {n}"
            );
            let ids = pending(&b).unwrap();
            assert_eq!(ids.len(), 1);
            let results = race(&mut a, &mut b, |conn| {
                take(conn, ids[0], due + 1000).unwrap()
            });
            let mut winners = results.into_iter().flatten();
            let (_, run) = winners.next().unwrap();
            assert!(winners.next().is_none());
            assert_eq!(run.scheduled_at, Some(due));
            assert!(dispatches.insert(run.run_id.unwrap()));
            store::finish_run(&a, run.id, "completed", due + 2000, None).unwrap();
        }
        assert_eq!(dispatches.len(), 100);
        assert_eq!(store::list_runs(&b, "review", 200).unwrap().len(), 100);
    }

    #[test]
    fn no_partial_claim_on_abort_and_no_redispatch_on_clock_rewind() {
        let conn = Connection::open_in_memory().unwrap();
        let job = seed(&conn);
        assert!(!claim(&conn, &job, DUE - 1, DUE + MINUTE).unwrap());
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_after_insert BEFORE UPDATE ON jobs
             BEGIN SELECT RAISE(ABORT,'simulated crash'); END;",
        )
        .unwrap();
        assert!(claim(&conn, &job, DUE, DUE + MINUTE).is_err());
        assert!(pending(&conn).unwrap().is_empty());
        assert_eq!(
            store::load(&conn, &job.id).unwrap().unwrap().next_run_at,
            DUE
        );
        conn.execute_batch("DROP TRIGGER fail_after_insert")
            .unwrap();
        let late = DUE + 5 * MINUTE;
        assert!(claim(&conn, &job, late, late + MINUTE).unwrap());
        let id = pending(&conn).unwrap()[0];
        take(&conn, id, late).unwrap().unwrap();
        store::finish_run(&conn, id, "completed", late, None).unwrap();
        store::save(&conn, &job).unwrap();
        assert!(!claim(&conn, &job, DUE, DUE + MINUTE).unwrap());
        assert!(pending(&conn).unwrap().is_empty());
        assert_eq!(
            store::load(&conn, &job.id).unwrap().unwrap().next_run_at,
            DUE + MINUTE
        );
        assert_eq!(store::list_runs(&conn, &job.id, 20).unwrap().len(), 1);
    }

    #[test]
    fn edit_or_disable_cannot_dispatch_an_obsolete_snapshot() {
        let conn = Connection::open_in_memory().unwrap();
        let original = seed(&conn);
        let mut updated = original.clone();
        updated.params["workspaceId"] = json!("another");
        store::save(&conn, &updated).unwrap();
        assert!(!claim(&conn, &original, DUE, DUE + MINUTE).unwrap());
        assert!(claim(&conn, &updated, DUE, DUE + MINUTE).unwrap());
        let id = pending(&conn).unwrap()[0];
        updated.enabled = false;
        store::save(&conn, &updated).unwrap();
        assert!(take(&conn, id, DUE + 1).unwrap().is_none());
        assert_eq!(
            store::load_run(&conn, id).unwrap().unwrap().status,
            "cancelled"
        );
    }

    #[test]
    fn crash_after_dispatch_requires_review_until_run_and_effect_receipts_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime.sqlite");
        let conn = Connection::open(&path).unwrap();
        let job = seed(&conn);
        assert!(claim(&conn, &job, DUE, DUE + MINUTE).unwrap());
        let id = pending(&conn).unwrap()[0];
        let key = store::load_run(&conn, id).unwrap().unwrap().run_id.unwrap();
        drop(conn);
        let conn = Connection::open(&path).unwrap();
        assert_eq!(pending(&conn).unwrap(), vec![id]);
        let (_, run) = take(&conn, id, DUE).unwrap().unwrap();
        assert_eq!(run.run_id.as_ref(), Some(&key));
        drop(conn);
        let conn = Connection::open(&path).unwrap();
        let status = || store::load_run(&conn, id).unwrap().unwrap().status;
        reconcile(&conn, DUE + 1).unwrap();
        assert_eq!(status(), "dispatching");
        reconcile(&conn, DUE + RECEIPT_GRACE_MS).unwrap();
        assert_eq!(status(), "needs_review");
        assert!(pending(&conn).unwrap().is_empty());
        assert!(take(&conn, id, DUE + 2 * MINUTE).unwrap().is_none());
        conn.execute(
            "INSERT INTO runs(id, session_id, lane_id, status, prompt, created_at, updated_at)
             VALUES (?1,'sess','main','completed','test',1,2)",
            [&key],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO effect_ledger(idempotency_key,run_id,operation_id,effect_type,status,
             request_json,created_at,updated_at) VALUES('op',?1,'op','tool','manual_intervention','{}',1,2)",
            [&key],
        ).unwrap();
        reconcile(&conn, DUE + 3 * MINUTE).unwrap();
        assert_eq!(status(), "needs_review");
        conn.execute(
            "UPDATE effect_ledger SET status='completed' WHERE run_id=?1",
            [&key],
        )
        .unwrap();
        reconcile(&conn, DUE + 4 * MINUTE).unwrap();
        assert_eq!(status(), "completed");
        let finished = store::load_run(&conn, id).unwrap().unwrap().finished_at;
        reconcile(&conn, DUE + 5 * MINUTE).unwrap();
        assert_eq!(
            store::load_run(&conn, id).unwrap().unwrap().finished_at,
            finished
        );
        assert!(take(&conn, id, DUE + 6 * MINUTE).unwrap().is_none());
    }

    #[test]
    fn upgrade_preserves_manual_history_and_adopts_old_unadvanced_fire() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE job_runs(id INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT NOT NULL,
             status TEXT NOT NULL, session_id TEXT, run_id TEXT, trigger TEXT NOT NULL,
             started_at INTEGER NOT NULL, finished_at INTEGER, error TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO job_runs(job_id,status,trigger,started_at) VALUES('review','running','schedule',?1)",
            [DUE],
        ).unwrap();
        let job = seed(&conn);
        apply_runtime_migrations(&conn).unwrap();
        for _ in 0..2 {
            let manual = store::insert_run(&conn, &job.id, "manual", None, DUE + 1).unwrap();
            assert!(manual.scheduled_at.is_none());
        }
        assert!(!claim(&conn, &job, DUE + 2, DUE + MINUTE).unwrap());
        reconcile(&conn, DUE + RECEIPT_GRACE_MS).unwrap();
        let history = store::list_runs(&conn, &job.id, 10).unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[2].scheduled_at, Some(DUE));
        assert_eq!(history[2].status, "needs_review");
        assert!(pending(&conn).unwrap().is_empty());
    }
}
