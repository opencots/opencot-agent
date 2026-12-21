// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Moving memories out of a namespace that used to be shared.
//!
//! ## What went wrong
//!
//! An agent's memory namespace used to be `agent_<agentId>`. That was fine
//! while an agent id named one agent on the machine, and stopped being fine
//! the moment two workspaces could hold the same id — which they can, because
//! every workspace's first agent is `agent.ws-reviewer`. The two agents then
//! shared one namespace: an agent-scoped fact learned in one repository was
//! recalled in the other, and the candidate list showed both repositories'
//! candidates side by side.
//!
//! The namespace is now `agent_<workspaceId>_<agentId>`, and this module
//! moves the rows that were written under the old shape into the right one.
//!
//! ## How a row is attributed
//!
//! The namespace itself no longer says which workspace a row came from, but
//! three other columns do:
//!
//! - `memory_candidates.workspace_id` — recorded when the candidate was added.
//! - `memory_items.source_session_id` — the session that produced the fact.
//! - `memory_episodes.session_id` — the session the episode belongs to.
//!
//! A session knows its workspace (`logical_sessions.workspace_id`), so every
//! row that carries one can be placed exactly.
//!
//! ## What is left behind
//!
//! A row with no session and no workspace — written by a caller that named
//! neither — cannot be attributed, and **is not guessed**. It stays in the old
//! namespace, where nothing reads it, and it is counted in the report. A fact
//! that would otherwise be attributed to the wrong repository is worse than
//! one that is plainly not there.

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

/// One row's move, or the reason it stayed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Rows moved into a workspace's own namespace.
    pub moved: usize,
    /// Rows that could not be attributed and were left alone.
    pub unattributed: usize,
    /// The legacy namespaces that were found, and the rows in them.
    pub namespaces: Vec<String>,
}

/// The namespace an agent's memory lives in. Same shape as
/// [`super::service::agent_namespace`]; repeated here so this module does not
/// depend on the RPC layer.
fn derived_namespace(workspace_id: &str, agent_id: &str) -> String {
    format!("agent_{workspace_id}_{agent_id}")
}

/// The workspace a session belongs to.
fn workspace_of_session(runtime: &Connection, session_id: &str) -> Option<String> {
    runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id = ?1",
            params![session_id],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Move the rows of every legacy `agent_<agentId>` namespace into the
/// workspace each row belongs to.
///
/// Safe to call more than once: a namespace that has already been emptied
/// simply has nothing to move.
pub fn migrate_agent_namespaces(
    runtime: &Connection,
    memory: &Connection,
) -> Result<MigrationReport> {
    let mut report = MigrationReport::default();
    let workspaces: Vec<String> = {
        let mut statement = runtime.prepare("SELECT id FROM workspaces")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.filter_map(Result::ok)
            .collect()
    };

    for legacy in legacy_namespaces(memory, &workspaces)? {
        report.namespaces.push(legacy.clone());
        let Some(agent_id) = legacy.strip_prefix("agent_") else {
            continue;
        };
        let agent_id = agent_id.to_string();
        for table in ["memory_items", "memory_candidates", "memory_episodes"] {
            let rows = rows_in(memory, table, &legacy)?;
            for (id, session_id, workspace_id) in rows {
                let attributed = workspace_id
                    .or_else(|| {
                        session_id
                            .as_deref()
                            .and_then(|session| workspace_of_session(runtime, session))
                    })
                    .filter(|value| !value.is_empty());
                let Some(workspace_id) = attributed else {
                    report.unattributed += 1;
                    continue;
                };
                let target = derived_namespace(&workspace_id, &agent_id);
                move_row(memory, table, &id, &target)
                    .with_context(|| format!("move {table} row {id} into {target}"))?;
                report.moved += 1;
            }
        }
    }
    Ok(report)
}

/// Every namespace that looks like the old `agent_<agentId>` shape.
///
/// A namespace in the new shape always starts with `agent_<workspaceId>_`, and
/// a workspace id is a UUID — so "starts with the prefix of some known
/// workspace" tells the two apart without a second naming scheme.
fn legacy_namespaces(memory: &Connection, workspaces: &[String]) -> Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    for table in ["memory_items", "memory_candidates", "memory_episodes"] {
        let mut statement = memory.prepare(&format!("SELECT DISTINCT namespace FROM {table}"))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        for namespace in rows.filter_map(Result::ok) {
            if !namespace.starts_with("agent_") {
                continue;
            }
            let is_derived = workspaces.iter().any(|workspace| {
                namespace.starts_with(&format!("agent_{workspace}_"))
            });
            if is_derived {
                continue;
            }
            if !found.contains(&namespace) {
                found.push(namespace);
            }
        }
    }
    Ok(found)
}

/// `(id, session_id, workspace_id)` for every row of a table in a namespace.
fn rows_in(
    memory: &Connection,
    table: &str,
    namespace: &str,
) -> Result<Vec<(String, Option<String>, Option<String>)>> {
    // The session and workspace columns live in different tables, so the
    // projection differs per table rather than being one query.
    let (session_column, workspace_column) = match table {
        "memory_items" => ("source_session_id", None),
        "memory_candidates" => ("session_id", Some("workspace_id")),
        "memory_episodes" => ("session_id", None),
        _ => return Ok(Vec::new()),
    };
    let workspace_projection = match workspace_column {
        Some(column) => column.to_string(),
        None => "NULL".to_string(),
    };
    let sql = format!(
        "SELECT id, {session_column}, {workspace_projection} FROM {table} WHERE namespace = ?1"
    );
    let mut statement = memory.prepare(&sql)?;
    let rows = statement.query_map(params![namespace], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

/// Point one row at a new namespace.
///
/// The FTS mirror carries a copy of the namespace, so it is moved too: a row
/// whose mirror disagrees with the row itself is a row two queries disagree
/// about.
///
/// The mirror's key column is **not** the same name in both tables — the items
/// index keys on `memory_id`, the episodes index on `episode_id` — so the
/// column is named per table rather than assumed.
fn move_row(memory: &Connection, table: &str, id: &str, namespace: &str) -> Result<()> {
    memory.execute(
        &format!("UPDATE {table} SET namespace = ?2 WHERE id = ?1"),
        params![id, namespace],
    )?;
    let (fts, key_column) = match table {
        "memory_items" => ("memory_items_fts", "memory_id"),
        "memory_episodes" => ("memory_episodes_fts", "episode_id"),
        _ => return Ok(()),
    };
    memory
        .execute(
            &format!("UPDATE {fts} SET namespace = ?2 WHERE {key_column} = ?1"),
            params![id, namespace],
        )
        .with_context(|| format!("move the {fts} mirror of {id}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE memory_items (
               id TEXT PRIMARY KEY, namespace TEXT NOT NULL, scope_type TEXT,
               scope_id TEXT, source_session_id TEXT);
             CREATE TABLE memory_candidates (
               id TEXT PRIMARY KEY, namespace TEXT NOT NULL, session_id TEXT,
               workspace_id TEXT, assertion TEXT);
             CREATE TABLE memory_episodes (
               id TEXT PRIMARY KEY, namespace TEXT NOT NULL, session_id TEXT,
               summary TEXT);",
        )
        .expect("tables");
    }

    fn fts(conn: &Connection) {
        // The key column differs per table on purpose: the mirror of an item
        // keys on `memory_id`, the mirror of an episode on `episode_id`.
        conn.execute_batch(
            "CREATE TABLE memory_items_fts (memory_id TEXT, namespace TEXT, content TEXT);
             CREATE TABLE memory_episodes_fts (episode_id TEXT, namespace TEXT, summary TEXT);",
        )
        .expect("fts");
    }

    fn fixture() -> (Connection, Connection) {
        let runtime = Connection::open_in_memory().expect("runtime");
        runtime
            .execute_batch(
                "CREATE TABLE workspaces (id TEXT PRIMARY KEY, name TEXT, root_path TEXT);
                 CREATE TABLE logical_sessions (id TEXT PRIMARY KEY, workspace_id TEXT);",
            )
            .expect("runtime tables");
        let memory = Connection::open_in_memory().expect("memory");
        tables(&memory);
        fts(&memory);
        (runtime, memory)
    }

    fn seed(runtime: &Connection, memory: &Connection) {
        runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path) VALUES ('ws-a', 'A', '/a')",
                [],
            )
            .expect("workspace a");
        runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path) VALUES ('ws-b', 'B', '/b')",
                [],
            )
            .expect("workspace b");
        runtime
            .execute(
                "INSERT INTO logical_sessions (id, workspace_id) VALUES ('sess-a', 'ws-a')",
                [],
            )
            .expect("session a");
        runtime
            .execute(
                "INSERT INTO logical_sessions (id, workspace_id) VALUES ('sess-b', 'ws-b')",
                [],
            )
            .expect("session b");
        memory
            .execute_batch(
                "INSERT INTO memory_items (id, namespace, scope_type, scope_id, source_session_id)
                 VALUES ('item-a', 'agent_agent.reviewer', 'agent', 'agent_agent.reviewer', 'sess-a'),
                        ('item-b', 'agent_agent.reviewer', 'agent', 'agent_agent.reviewer', 'sess-b'),
                        ('item-none', 'agent_agent.reviewer', 'agent', 'agent_agent.reviewer', NULL);
                 INSERT INTO memory_candidates (id, namespace, session_id, workspace_id, assertion)
                 VALUES ('cand-a', 'agent_agent.reviewer', 'sess-a', 'ws-a', 'a'),
                        ('cand-b', 'agent_agent.reviewer', 'sess-b', 'ws-b', 'b');
                 INSERT INTO memory_episodes (id, namespace, session_id, summary)
                 VALUES ('epi-a', 'agent_agent.reviewer', 'sess-a', 'a'),
                        ('epi-b', 'agent_agent.reviewer', 'sess-b', 'b');",
            )
            .expect("rows");
    }

    #[test]
    fn each_row_lands_in_the_workspace_that_produced_it() {
        let (runtime, memory) = fixture();
        seed(&runtime, &memory);

        let report = migrate_agent_namespaces(&runtime, &memory).expect("migrate");
        assert_eq!(report.moved, 6, "{report:?}");
        assert_eq!(report.unattributed, 1, "{report:?}");

        let in_a: i64 = memory
            .query_row(
                "SELECT COUNT(*) FROM memory_items WHERE namespace = 'agent_ws-a_agent.reviewer'",
                [],
                |row| row.get(0),
            )
            .expect("count a");
        assert_eq!(in_a, 1);
        let in_b: i64 = memory
            .query_row(
                "SELECT COUNT(*) FROM memory_candidates WHERE namespace = 'agent_ws-b_agent.reviewer'",
                [],
                |row| row.get(0),
            )
            .expect("count b");
        assert_eq!(in_b, 1);
        // The unattributable row stays where it was rather than being guessed
        // into one of the two repositories.
        let left: i64 = memory
            .query_row(
                "SELECT COUNT(*) FROM memory_items WHERE id = 'item-none'
                 AND namespace = 'agent_agent.reviewer'",
                [],
                |row| row.get(0),
            )
            .expect("count left");
        assert_eq!(left, 1);
    }

    #[test]
    fn a_namespace_in_the_new_shape_is_left_alone() {
        let (runtime, memory) = fixture();
        seed(&runtime, &memory);
        memory
            .execute(
                "INSERT INTO memory_items (id, namespace, source_session_id)
                 VALUES ('item-new', 'agent_ws-a_agent.reviewer', 'sess-a')",
                [],
            )
            .expect("new row");

        let report = migrate_agent_namespaces(&runtime, &memory).expect("migrate");
        assert_eq!(report.moved, 6, "{report:?}");
        // The new-shape row was not touched.
        let moved: i64 = memory
            .query_row(
                "SELECT COUNT(*) FROM memory_items WHERE id = 'item-new'
                 AND namespace = 'agent_ws-a_agent.reviewer'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(moved, 1);
    }

    #[test]
    fn running_twice_moves_nothing_the_second_time() {
        let (runtime, memory) = fixture();
        seed(&runtime, &memory);
        let first = migrate_agent_namespaces(&runtime, &memory).expect("first");
        assert_eq!(first.moved, 6);
        let second = migrate_agent_namespaces(&runtime, &memory).expect("second");
        assert_eq!(second.moved, 0, "{second:?}");
    }
}
