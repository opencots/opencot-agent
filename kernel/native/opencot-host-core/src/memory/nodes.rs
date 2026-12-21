// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The memory tree: root / branch / leaf over the entities.
//!
//! Entities alone are a flat list, which is fine at twenty rows and useless at
//! two hundred. The tree is how a large library stays browsable: group facts
//! under a project, projects under an area.
//!
//! A leaf points at exactly one memory (`atom_id`) rather than being one itself
//! — the row in `memory_items` stays the single source of truth for what a
//! memory says, and the tree only says where it lives. That way renaming a
//! branch during a rethink never rewrites a fact.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::store::{normalize_namespace, now_ms, sha256_hex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeRow {
    pub id: String,
    pub parent_id: Option<String>,
    pub level: String,
    pub name: String,
    pub atom_id: Option<String>,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

pub struct MemoryNodes<'a> {
    connection: &'a Connection,
    namespace: String,
}

impl<'a> MemoryNodes<'a> {
    pub fn new(connection: &'a Connection, namespace: &str) -> Self {
        Self {
            connection,
            namespace: normalize_namespace(namespace),
        }
    }

    /// Create or find a node.
    ///
    /// Identity is `(namespace, parent, name, atom_id)` rather than a random id:
    /// calling this twice for the same place returns the same node, so a caller
    /// that retries after a crash does not grow a second copy of the tree.
    pub fn upsert(
        &self,
        parent_id: Option<&str>,
        name: &str,
        level: &str,
        atom_id: Option<&str>,
    ) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("node name must not be empty");
        }
        let level = match level.trim() {
            "root" => "root",
            "leaf" => "leaf",
            _ => "branch",
        };
        // A leaf must point at something; a branch must not.
        let atom_id = if level == "leaf" { atom_id } else { None };
        if level == "leaf" && atom_id.is_none() {
            anyhow::bail!("a leaf node must reference a memory");
        }
        let existing: Option<String> = self
            .connection
            .query_row(
                "SELECT id FROM memory_nodes
                 WHERE namespace = ?1 AND COALESCE(parent_id, '') = ?2 AND name = ?3
                   AND COALESCE(atom_id, '') = ?4",
                params![
                    self.namespace,
                    parent_id.unwrap_or(""),
                    name,
                    atom_id.unwrap_or("")
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let now = now_ms();
        let id = format!(
            "nod-{}",
            &sha256_hex(&format!(
                "{}|{}|{}|{}",
                self.namespace,
                parent_id.unwrap_or(""),
                name,
                atom_id.unwrap_or("")
            ))[..24]
        );
        let sort: i64 = self.connection.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM memory_nodes
             WHERE namespace = ?1 AND COALESCE(parent_id, '') = ?2",
            params![self.namespace, parent_id.unwrap_or("")],
            |row| row.get(0),
        )?;
        self.connection.execute(
            "INSERT INTO memory_nodes
               (id, namespace, parent_id, level, name, atom_id, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![id, self.namespace, parent_id, level, name, atom_id, sort, now],
        )?;
        Ok(id)
    }

    /// The whole tree, flat and ordered. The caller assembles it — a flat list
    /// survives a cycle in the data where a recursive builder would not.
    pub fn tree(&self) -> Result<Vec<NodeRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, parent_id, level, name, atom_id, sort_order, created_at, updated_at
             FROM memory_nodes WHERE namespace = ?1
             ORDER BY sort_order ASC, name ASC",
        )?;
        let rows = statement
            .query_map([&self.namespace], |row| {
                Ok(NodeRow {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    level: row.get(2)?,
                    name: row.get(3)?,
                    atom_id: row.get(4)?,
                    sort_order: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<bool> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("node name must not be empty");
        }
        let changed = self.connection.execute(
            "UPDATE memory_nodes SET name = ?3, updated_at = ?4
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, id, name, now_ms()],
        )?;
        Ok(changed == 1)
    }

    /// Delete a node and everything under it.
    ///
    /// Explicit recursion rather than `ON DELETE CASCADE`: the schema has no
    /// foreign key on `parent_id` (SQLite cannot cascade on a nullable
    /// self-reference reliably), and a delete that silently orphans a subtree is
    /// worse than one that walks it.
    pub fn delete(&self, id: &str) -> Result<i64> {
        let mut removed = 0i64;
        let mut frontier = vec![id.to_owned()];
        while let Some(current) = frontier.pop() {
            let children: Vec<String> = {
                let mut statement = self.connection.prepare(
                    "SELECT id FROM memory_nodes WHERE namespace = ?1 AND parent_id = ?2",
                )?;
                let rows = statement.query_map(params![self.namespace, current], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            frontier.extend(children);
            removed += self.connection.execute(
                "DELETE FROM memory_nodes WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, current],
            )? as i64;
        }
        Ok(removed)
    }

    /// Where a memory sits, for showing "this lives under 项目/OpenCoT".
    pub fn path_of(&self, atom_id: &str) -> Result<Option<String>> {
        let mut parts: Vec<String> = Vec::new();
        let mut current: Option<String> = self
            .connection
            .query_row(
                "SELECT id FROM memory_nodes WHERE namespace = ?1 AND atom_id = ?2 LIMIT 1",
                params![self.namespace, atom_id],
                |row| row.get(0),
            )
            .optional()?;
        // Bounded: a cycle in hand-edited data must not hang a request.
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 32 {
                break;
            }
            let row: Option<(String, Option<String>)> = self
                .connection
                .query_row(
                    "SELECT name, parent_id FROM memory_nodes WHERE namespace = ?1 AND id = ?2",
                    params![self.namespace, id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((name, parent)) = row else {
                break;
            };
            parts.push(name);
            current = parent;
        }
        if parts.is_empty() {
            return Ok(None);
        }
        parts.reverse();
        Ok(Some(parts.join(" / ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_state<T>(run: impl FnOnce(&crate::HostState) -> T) -> T {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        run(&state)
    }

    #[test]
    fn the_tree_is_idempotent_and_a_leaf_needs_a_memory() {
        with_state(|state| {
            let nodes = MemoryNodes::new(&state.memory, "agent_test");
            let root = nodes.upsert(None, "项目", "root", None).unwrap();
            // Same call twice is the same node: a retry after a crash must not
            // grow a second 项目.
            assert_eq!(nodes.upsert(None, "项目", "root", None).unwrap(), root);

            let branch = nodes.upsert(Some(&root), "OpenCoT", "branch", None).unwrap();
            let leaf = nodes.upsert(Some(&branch), "提交署名", "leaf", Some("mem-1")).unwrap();
            assert_eq!(nodes.tree().unwrap().len(), 3);
            assert_eq!(nodes.path_of("mem-1").unwrap().as_deref(), Some("项目 / OpenCoT / 提交署名"));

            // A leaf with nothing to point at is a category error, not a node.
            assert!(nodes.upsert(Some(&branch), "空叶子", "leaf", None).is_err());
            // A branch silently drops the atom id rather than half-claiming one.
            let branch_with_atom = nodes.upsert(None, "伪分支", "branch", Some("mem-2")).unwrap();
            let row = nodes
                .tree()
                .unwrap()
                .into_iter()
                .find(|node| node.id == branch_with_atom)
                .unwrap();
            assert!(row.atom_id.is_none());
            assert!(leaf.starts_with("nod-"));
        });
    }

    #[test]
    fn deleting_a_branch_takes_its_subtree() {
        with_state(|state| {
            let nodes = MemoryNodes::new(&state.memory, "agent_test");
            let root = nodes.upsert(None, "项目", "root", None).unwrap();
            let branch = nodes.upsert(Some(&root), "A", "branch", None).unwrap();
            nodes.upsert(Some(&branch), "a1", "leaf", Some("mem-1")).unwrap();
            nodes.upsert(Some(&branch), "a2", "leaf", Some("mem-2")).unwrap();
            nodes.upsert(None, "另一个根", "root", None).unwrap();

            assert_eq!(nodes.delete(&branch).unwrap(), 3);
            let left = nodes.tree().unwrap();
            assert_eq!(left.len(), 2, "the sibling root survives");
            assert!(left.iter().all(|node| node.level != "leaf"));
        });
    }

    #[test]
    fn a_cycle_does_not_hang_the_path_lookup() {
        with_state(|state| {
            let nodes = MemoryNodes::new(&state.memory, "agent_test");
            let leaf = nodes.upsert(None, "叶子", "leaf", Some("mem-1")).unwrap();
            // Hand-made cycle: the leaf becomes its own parent.
            state
                .memory
                .execute(
                    "UPDATE memory_nodes SET parent_id = ?2 WHERE namespace = ?1 AND id = ?2",
                    params!["agent_test", leaf],
                )
                .unwrap();
            // Returns something rather than spinning forever.
            assert!(nodes.path_of("mem-1").unwrap().is_some());
        });
    }
}
