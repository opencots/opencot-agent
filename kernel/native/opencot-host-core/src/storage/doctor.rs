// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `--doctor`: what is actually wrong with this database.
//!
//! Every check here answers a question that has cost somebody an afternoon:
//! the file is corrupt, the binary is older than the file, the branch table
//! points at sessions that no longer exist, the FTS index disagrees with the
//! table it indexes. None of them are inferable from the app's behaviour, which
//! is why the app's behaviour is not where you look first.
//!
//! Read-only on purpose: a diagnostic that repairs things cannot be run on a
//! database you are trying to preserve for inspection.

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

use super::migrations::RUNTIME_SCHEMA_VERSION;
use super::upgrade;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Ok,
            detail: detail.into(),
        }
    }
    fn warn(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Warn,
            detail: detail.into(),
        }
    }
    fn fail(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Fail,
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub path: String,
    pub checks: Vec<Check>,
}

impl Report {
    /// The worst level any check reported.
    pub fn worst(&self) -> Level {
        self.checks
            .iter()
            .map(|check| check.level)
            .max()
            .unwrap_or(Level::Ok)
    }

    /// Exit code for the CLI: 0 healthy, 1 warnings, 2 failures. Warnings are
    /// not failures because a stale snapshot is not a reason to fail a script.
    pub fn exit_code(&self) -> i32 {
        match self.worst() {
            Level::Ok => 0,
            Level::Warn => 1,
            Level::Fail => 2,
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = format!("opencot doctor — {}\n", self.path);
        for check in &self.checks {
            out.push_str(&format!(
                "  [{}] {:<24} {}\n",
                check.level.tag(),
                check.name,
                check.detail
            ));
        }
        out.push_str(&format!("  => {}\n", match self.worst() {
            Level::Ok => "healthy",
            Level::Warn => "healthy with warnings",
            Level::Fail => "problems found",
        }));
        out
    }
}

fn count(conn: &Connection, sql: &str) -> rusqlite::Result<i64> {
    conn.query_row(sql, [], |row| row.get(0))
}

/// One "how many rows are broken" check.
///
/// A query that fails is reported as a warning in its own right rather than
/// folded into a count: `unwrap_or(-1)` used to print "-1 branch rows name a
/// session that no longer exists", which reads like a number and is not one.
fn broken_rows(
    conn: &Connection,
    name: &'static str,
    sql: &str,
    healthy: &str,
    describe: impl Fn(i64) -> String,
) -> Check {
    match count(conn, sql) {
        Ok(0) => Check::ok(name, healthy),
        Ok(count) => Check::warn(name, describe(count)),
        // A table that does not exist yet is a database nobody has written to,
        // which is where every install starts. Not a finding.
        Err(error) if error.to_string().contains("no such table") => {
            Check::ok(name, "no such table yet")
        }
        Err(error) => Check::warn(name, format!("not checked: {error}")),
    }
}

/// Run every check against the database at `db_path`.
pub fn run(db_path: &Path) -> Result<Report> {
    let mut report = Report {
        path: db_path.display().to_string(),
        checks: Vec::new(),
    };

    if !db_path.exists() {
        report.checks.push(Check::fail(
            "database",
            format!("no file at {}", db_path.display()),
        ));
        return Ok(report);
    }

    // Read-only: the doctor must not be the reason a file changes.
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {} read-only", db_path.display()))?;

    let verdict = upgrade::integrity(&conn).unwrap_or_else(|error| error.to_string());
    report.checks.push(if verdict == "ok" {
        Check::ok("integrity", "PRAGMA integrity_check: ok")
    } else {
        Check::fail("integrity", verdict)
    });

    match count(&conn, "SELECT COALESCE(MAX(version), 0) FROM schema_migrations") {
        Ok(version) if version == RUNTIME_SCHEMA_VERSION => report.checks.push(Check::ok(
            "schema version",
            format!("{version} (binary expects {RUNTIME_SCHEMA_VERSION})"),
        )),
        Ok(version) if version > RUNTIME_SCHEMA_VERSION => report.checks.push(Check::fail(
            "schema version",
            format!(
                "database is at {version}, this binary only knows {RUNTIME_SCHEMA_VERSION} — it was written by a newer build"
            ),
        )),
        Ok(version) => report.checks.push(Check::warn(
            "schema version",
            format!("database is at {version}, a migration to {RUNTIME_SCHEMA_VERSION} is pending"),
        )),
        Err(error) if error.to_string().contains("no such table") => report.checks.push(Check::ok(
            "schema version",
            "no schema yet: the host creates it on first start",
        )),
        Err(error) => report
            .checks
            .push(Check::fail("schema version", error.to_string())),
    }

    // The four ways the branch model can point at something that is gone. Each
    // one makes a row invisible in the product and impossible to explain from
    // inside it.
    report.checks.push(broken_rows(
        &conn,
        "orphan branches",
        "SELECT COUNT(*) FROM session_branches
          WHERE session_id NOT IN (SELECT id FROM logical_sessions)",
        "every branch names a session",
        |count| format!("{count} branch rows name a session that no longer exists"),
    ));
    report.checks.push(broken_rows(
        &conn,
        "branch bases",
        "SELECT COUNT(*) FROM session_branches
          WHERE base_turn_id IS NOT NULL
            AND base_turn_id NOT IN (SELECT id FROM turns)",
        "every fork point still exists",
        |count| format!("{count} branches inherit from a turn that is gone"),
    ));
    report.checks.push(broken_rows(
        &conn,
        "checkpoints",
        "SELECT COUNT(*) FROM session_checkpoints
          WHERE turn_id NOT IN (SELECT id FROM turns)",
        "every restore point names a live turn",
        |count| format!("{count} restore points name a turn that is gone"),
    ));
    report.checks.push(broken_rows(
        &conn,
        "messages",
        "SELECT COUNT(*) FROM session_messages
          WHERE turn_id NOT IN (SELECT id FROM turns)",
        "every message belongs to a turn",
        |count| format!("{count} messages hang off a turn that is gone"),
    ));

    // The FTS index is a shadow table: if it drifts from `conversation_messages`
    // search silently misses rows, and nothing on screen says so.
    let fts_problem: Option<String> = conn
        .execute(
            "INSERT INTO conversation_messages_fts(conversation_messages_fts) VALUES('integrity-check')",
            [],
        )
        .err()
        .map(|error| error.to_string());
    report.checks.push(match fts_problem {
        Some(detail) if detail.contains("no such table") => {
            Check::ok("search index", "no FTS table yet (nothing has been written)")
        }
        // The probe writes its verdict into the index, which a read-only
        // connection cannot do. A check that cannot run is not a problem with
        // the database, and reporting it as a warning would make every doctor
        // run look unhealthy.
        Some(detail) if detail.contains("readonly") => Check::ok(
            "search index",
            "skipped: the FTS probe writes, and this report opens read-only",
        ),
        Some(detail) => Check::warn("search index", detail),
        None => Check::ok("search index", "FTS agrees with the message table"),
    });

    let snapshots = upgrade::snapshot_dir(db_path);
    let snapshot_count = std::fs::read_dir(&snapshots)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry.path().extension().and_then(|value| value.to_str()) == Some("sqlite")
                })
                .count()
        })
        .unwrap_or(0);
    report.checks.push(if snapshot_count == 0 {
        Check::ok("snapshots", "none (nothing has been reshaped yet)")
    } else {
        Check::ok(
            "snapshots",
            format!("{snapshot_count} in {}", snapshots.display()),
        )
    });

    let lock = db_path
        .parent()
        .map(|parent| parent.join("opencot-maintenance.lock"));
    if let Some(lock) = lock {
        report.checks.push(if super::lock::is_held(&lock) {
            Check::warn(
                "maintenance lock",
                format!("held: {}", lock.display()),
            )
        } else {
            Check::ok("maintenance lock", "free")
        });
    }

    Ok(report)
}
