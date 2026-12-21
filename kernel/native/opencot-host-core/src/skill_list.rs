// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `skill_list` — the installed skills, on demand.
//!
//! An agent on `skills: auto` used to be handed the id, name and description of
//! every installed skill in its system prompt. Thirty of them is five kilobytes
//! on every request of every turn, whether or not the turn was about to use one,
//! and an agent that is told "here is everything you can do" reads it as a menu
//! to work through instead of a place to look when stuck.
//!
//! The prompt now says how many are installed and names this tool; the list is
//! paid for only by a turn that asks. `skill_load` is unchanged — it still reads
//! one skill's body by id, which is the step after finding the id here.
//!
//! The catalog is the same `skill_packages` table the prompt was built from, so
//! the two cannot disagree about what is installed. A second read-only
//! connection, for the reason `skill_load` documents: the host's connection sits
//! behind a mutex that a tool running mid-turn must not queue on.

use crate::skill_store;
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolError, ToolInvocation, ToolResult};
use serde_json::json;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// How many rows one call returns when the caller does not say.
const DEFAULT_LIMIT: usize = 40;
/// Ceiling, because a listing is a cost the model pays in its own context.
const MAX_LIMIT: usize = 200;

pub const SKILL_LIST_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {
            "type": "string",
            "description": "Optional case-insensitive filter over id, name, description and tags."
        },
        "limit": {
            "type": "integer",
            "minimum": 1,
            "maximum": 200,
            "default": 40
        }
    },
    "additionalProperties": false
}"#;

pub struct SkillListTool {
    runtime_path: PathBuf,
}

impl SkillListTool {
    pub fn new(runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_path: runtime_path.into(),
        }
    }
}

#[async_trait]
impl ToolExecutor for SkillListTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let query = request
            .arguments
            .get("query")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let limit = request
            .arguments
            .get("limit")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).clamp(1, MAX_LIMIT))
            .unwrap_or(DEFAULT_LIMIT);

        let runtime_path = self.runtime_path.clone();
        let entries = tokio::task::spawn_blocking(move || list(runtime_path, query))
            .await
            .map_err(|error| {
                ToolError::Io(std::io::Error::other(format!(
                    "skill_list task failed: {error}"
                )))
            })??;

        let total = entries.len();
        let truncated = total > limit;
        let shown: Vec<_> = entries.into_iter().take(limit).collect();
        Ok(ToolResult {
            output: json!({
                "count": total,
                "truncated": truncated,
                "skills": shown,
            }),
            operation_id: None,
        })
    }

    /// A catalog read has nothing to abort half-way; the trait requires the
    /// member and a no-op is the honest implementation.
    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn list(
    runtime_path: PathBuf,
    query: Option<String>,
) -> Result<Vec<serde_json::Value>, ToolError> {
    use rusqlite::{Connection, OpenFlags};

    let conn = Connection::open_with_flags(&runtime_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| {
            ToolError::Io(std::io::Error::other(format!(
                "open skill catalog {}: {error}",
                runtime_path.display()
            )))
        })?;
    let records = skill_store::list_records(&conn).map_err(|error| {
        ToolError::Io(std::io::Error::other(format!(
            "read skill catalog {}: {error:#}",
            runtime_path.display()
        )))
    })?;

    // Sorted by id so two calls with the same arguments answer the same way: a
    // listing whose order depends on insertion history is a listing the model
    // cannot refer back to.
    let mut entries: Vec<_> = records
        .into_iter()
        .filter(|record| {
            let Some(query) = query.as_deref() else {
                return true;
            };
            let needle = query.to_lowercase();
            let haystack = [
                record.id.as_str().to_owned(),
                record.display_name.clone(),
                record.description.clone().unwrap_or_default(),
                record.tags.join(" "),
            ]
            .join(" ")
            .to_lowercase();
            haystack.contains(&needle)
        })
        .map(|record| {
            json!({
                "skillId": record.id.as_str(),
                "name": record.display_name,
                // Absent when the package shipped none; the caller renders the
                // id alone rather than an empty dash.
                "description": record.description,
                "tags": record.tags,
                "intent": record.intent,
            })
        })
        .collect();
    entries.sort_by(|left, right| {
        left["skillId"]
            .as_str()
            .unwrap_or_default()
            .cmp(right["skillId"].as_str().unwrap_or_default())
    });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::skills::SkillOrigin;
    use rusqlite::{params, Connection};
    use serde_json::json;

    fn database(path: &std::path::Path) -> Connection {
        let connection = Connection::open(path).unwrap();
        crate::storage::migrations::apply_runtime_migrations(&connection).unwrap();
        connection
    }

    /// `skill_packages` stores the wire record as JSON beside the columns it
    /// indexes, so a fixture is one row — not thirty columns.
    fn install(db: &Connection, id: &str, description: &str, tags: &[&str]) {
        let record = json!({
            "id": id,
            "displayName": id.to_uppercase(),
            "description": description,
            "tags": tags,
            "sourceFormat": "opencot",
            "installState": "installed",
            "integrity": { "digest": "", "state": "unverified" },
            "health": { "status": "ok" },
            "capabilityRef": { "capabilityId": id, "version": "0" },
            "mode": "direct",
            "origin": SkillOrigin::Builtin.as_str(),
            "scopeKey": "",
            "sourceDir": null,
        });
        db.execute(
            "INSERT INTO skill_packages (id, record_json, install_state, origin, scope_key, installed_at, updated_at)
             VALUES (?1, ?2, 'installed', 'builtin', '', 0, 0)",
            params![id, record.to_string()],
        )
        .unwrap();
    }

    fn invocation(arguments: serde_json::Value) -> ToolInvocation {
        ToolInvocation::new(ToolInvocationId::new("inv-1"), "skill_list", arguments)
    }

    #[tokio::test]
    async fn lists_the_installed_catalog_by_id() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("runtime.sqlite");
        let db = database(&db_path);
        install(&db, "review", "review a diff", &["quality"]);
        install(&db, "commit", "write a commit", &[]);
        drop(db);

        let result = SkillListTool::new(&db_path)
            .invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect("a listing");
        assert_eq!(result.output["count"], 2);
        assert_eq!(result.output["truncated"], false);
        let ids: Vec<&str> = result.output["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["skillId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["commit", "review"], "stable, sorted by id");
        assert_eq!(result.output["skills"][1]["description"], "review a diff");
    }

    #[tokio::test]
    async fn a_query_filters_across_id_description_and_tags() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("runtime.sqlite");
        let db = database(&db_path);
        install(&db, "review", "review a diff", &["quality"]);
        install(&db, "commit", "write a commit", &[]);
        install(&db, "summarize", "shorten text", &["writing"]);
        drop(db);

        let tool = SkillListTool::new(&db_path);
        let by_id = tool
            .invoke(invocation(json!({ "query": "comm" })), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(by_id.output["count"], 1);
        assert_eq!(by_id.output["skills"][0]["skillId"], "commit");

        let by_tag = tool
            .invoke(invocation(json!({ "query": "QUALITY" })), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(by_tag.output["skills"][0]["skillId"], "review");
    }

    #[tokio::test]
    async fn the_limit_caps_the_rows_and_says_it_did() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("runtime.sqlite");
        let db = database(&db_path);
        for id in ["a", "b", "c"] {
            install(&db, id, "x", &[]);
        }
        drop(db);

        let result = SkillListTool::new(&db_path)
            .invoke(invocation(json!({ "limit": 2 })), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.output["count"], 3, "the count is the catalog, not the page");
        assert_eq!(result.output["truncated"], true);
        assert_eq!(result.output["skills"].as_array().unwrap().len(), 2);
    }
}
