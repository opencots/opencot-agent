// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `knowledge_search` — agent-facing retrieval tool over the built-in knowledge
//! base. Fast mode is local BM25; deep mode runs SAG2 and falls back to fast
//! when the decision model is unavailable.

use super::sag2::{self, SearchRequest};
use super::store;
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{ToolError, ToolInvocation, ToolResult};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

pub const TOOL_NAME: &str = "knowledge_search";

pub const KNOWLEDGE_SEARCH_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "query": {"type": "string", "minLength": 1, "description": "Question or keywords to search the knowledge base"},
    "mode": {"type": "string", "enum": ["fast", "deep"], "default": "fast", "description": "fast = local BM25; deep = SAG2 evidence-chain retrieval (uses the configured decision model, falls back to fast)"},
    "limit": {"type": "integer", "minimum": 1, "maximum": 20, "default": 8},
    "sourceIds": {"type": "array", "items": {"type": "string"}, "description": "Optional knowledge source ids to restrict the search"}
  },
  "required": ["query"],
  "additionalProperties": false
}"#;

pub struct KnowledgeSearchTool {
    runtime_path: PathBuf,
}

impl KnowledgeSearchTool {
    pub fn new(runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_path: runtime_path.into(),
        }
    }

    /// 会话 pin 的 agent 在 `AGENT.md` 里声明的知识库来源。
    ///
    /// 会话自己在输入框里勾选的知识库优先；这份列表只在会话没有引用时作为
    /// 默认生效，所以调用方要先判断会话引用是否为空。
    fn resolve_agent_source_ids(
        &self,
        request: &ToolInvocation,
        session_id: &str,
    ) -> Vec<String> {
        let Some(scope) = request.scope.as_ref() else {
            return Vec::new();
        };
        let runtime = match rusqlite::Connection::open_with_flags(
            &self.runtime_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(connection) => connection,
            Err(_) => return Vec::new(),
        };
        let Some(agent_id) = crate::agents::pinned_agent_id(&runtime, session_id) else {
            return Vec::new();
        };
        let workspace_root = scope.workspace_root.clone().or_else(|| {
            let workspace_id = scope.workspace_id.clone()?;
            runtime
                .query_row(
                    "SELECT root_path FROM workspaces WHERE id = ?1",
                    [workspace_id],
                    |row| row.get::<_, String>(0),
                )
                .ok()
        });
        let Some(workspace_root) = workspace_root else {
            return Vec::new();
        };
        crate::agents::read_knowledge_source_ids(
            std::path::Path::new(&workspace_root),
            &agent_id,
        )
    }

    /// The tool invocation normally carries the session scope filled in by
    /// the host; for direct/legacy invocations with only a run id, read the
    /// run row from runtime.sqlite to find the owning session.
    fn resolve_session_id(&self, request: &ToolInvocation) -> Option<String> {
        if let Some(scope) = request.scope.as_ref() {
            if let Some(session_id) = scope
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                return Some(session_id.to_string());
            }
        }
        let run_id = request.run_id.as_ref()?.as_str().to_string();
        let connection = rusqlite::Connection::open(&self.runtime_path).ok()?;
        connection
            .query_row(
                "SELECT session_id FROM runs WHERE id = ?1",
                [run_id],
                |row| row.get::<_, String>(0),
            )
            .ok()
    }
}

#[async_trait]
impl ToolExecutor for KnowledgeSearchTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let query = request
            .arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ToolError::InvalidArguments("query is required".into()))?
            .to_string();
        let mode = match request
            .arguments
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("fast")
        {
            "deep" => "deep",
            "fast" => "fast",
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "mode must be fast or deep, got {other}"
                )))
            }
        };
        let limit = request
            .arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(8)
            .clamp(1, 20) as usize;
        let source_ids: Vec<String> = request
            .arguments
            .get("sourceIds")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let db_path = store::db_path(&self.runtime_path);
        let session_id = self.resolve_session_id(&request);
        let agent_source_ids = match session_id.as_deref() {
            Some(session_id) => self.resolve_agent_source_ids(&request, session_id),
            None => Vec::new(),
        };
        let mut search_request = SearchRequest {
            query: query.clone(),
            original_query: Some(query),
            limit,
            mode: Some(mode.to_string()),
            source_ids,
            session_id,
            max_hops: None,
            candidate_k: None,
            seed_k: None,
            expansion_terms: None,
            decision: None,
            api_key: None,
        };
        // agent 级知识库：会话自己没有勾选知识库时，用 agent 在 `AGENT.md` 里声明的
        // 来源作为默认范围；调用方传的 sourceIds 只能在它里面继续收窄，不能扩大。
        if !agent_source_ids.is_empty() {
            let (session_has_refs, usable) = {
                let conn = store::open(&db_path).ok();
                let has_refs = match (conn.as_ref(), search_request.session_id.as_deref()) {
                    (Some(conn), Some(session_id)) => store::list_session_refs(conn, session_id)
                        .map(|rows| !rows.is_empty())
                        .unwrap_or(false),
                    _ => false,
                };
                let usable = match conn.as_ref() {
                    Some(conn) => agent_source_ids
                        .iter()
                        .filter(|id| {
                            store::get_source(conn, id)
                                .ok()
                                .flatten()
                                .is_some_and(|source| source.enabled)
                        })
                        .cloned()
                        .collect::<Vec<_>>(),
                    None => Vec::new(),
                };
                (has_refs, usable)
            };
            if !session_has_refs {
                let requested = search_request.source_ids.clone();
                let effective = if requested.is_empty() {
                    usable
                } else {
                    requested
                        .into_iter()
                        .filter(|id| usable.iter().any(|candidate| candidate == id))
                        .collect::<Vec<_>>()
                };
                if effective.is_empty() {
                    let (engine, response_mode) = if mode == "deep" {
                        ("sag2", "deep")
                    } else {
                        ("bm25", "fast")
                    };
                    return Ok(ToolResult::json(json!({
                        "mode": response_mode,
                        "degraded": null,
                        "hits": [],
                        "trace": {"engine": engine, "rounds": 0, "judgments": 0},
                    })));
                }
                search_request.source_ids = effective;
            }
        }
        let outcome = tokio::select! {
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(request.invocation_id.clone())),
            outcome = sag2::search(&db_path, search_request) => outcome,
        }
        .map_err(|message| {
            ToolError::InvalidArguments(format!("knowledge_search failed: {message}"))
        })?;
        Ok(ToolResult::json(outcome))
    }

    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::chunk::chunk_document;
    use opencot_tool_broker::InvocationScope;
    use serde_json::json;
    use std::path::Path;

    fn seed(db: &Path, title: &str, body: &str) -> String {
        let conn = store::open(db).unwrap();
        let source = store::insert_source(
            &conn,
            "text",
            title,
            "",
            &json!({"content": body, "title": title}),
        )
        .unwrap();
        let chunks = chunk_document(body, 400);
        store::replace_document(
            &conn,
            &source.id,
            &format!("text://{}", source.id),
            title,
            Some("text/plain"),
            &format!("hash-{title}"),
            body.len() as i64,
            0,
            &chunks,
        )
        .unwrap();
        source.id
    }

    #[tokio::test]
    async fn tool_uses_the_invocation_session_reference_scope() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_path = dir.path().join("runtime.sqlite");
        let db = store::db_path(&runtime_path);
        let alpha = seed(&db, "Alpha", "shared nebula alpha_marker");
        let beta = seed(&db, "Beta", "shared nebula beta_marker");
        {
            let conn = store::open(&db).unwrap();
            store::attach_session_ref(&conn, "sess-tool", &alpha, None).unwrap();
        }
        let tool = KnowledgeSearchTool::new(&runtime_path);
        let invocation = ToolInvocation::new(
            ToolInvocationId::new("inv-scope"),
            TOOL_NAME,
            json!({"query": "shared nebula", "mode": "fast", "limit": 5}),
        )
        .with_scope(InvocationScope::native().with_host_scope(
            "ws-1",
            "sess-tool",
            "run-1",
        ));
        let result = tool
            .invoke(invocation, CancellationToken::new())
            .await
            .unwrap();
        let hits = result.output["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "unexpected hits: {}", result.output);
        assert_eq!(hits[0]["sourceId"], alpha.as_str());
        assert!(hits.iter().all(|hit| hit["sourceId"] != beta.as_str()));
    }

    fn pin_agent_to_session(runtime_path: &Path, workspace_root: &Path, session_id: &str) {
        let state = crate::HostState::open(runtime_path).unwrap();
        state
            .runtime
            .execute(
                "INSERT OR IGNORE INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('ws-1', 'ws', ?1, 0, 0)",
                [workspace_root.to_string_lossy().to_string()],
            )
            .unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO agent_session_compositions (
                   session_id, agent_id, agent_content_hash, model_id, permission_level,
                   skill_ids_json, skill_mode, captured_at, kind, composition_locked,
                   created_at, updated_at
                 ) VALUES (?1, 'agent.support', 'sha256:x', 'deepseek-chat', 'ask',
                   '[]', 'pinned', 1, 'pinned', 0, 1, 1)",
                [session_id],
            )
            .unwrap();
    }

    #[tokio::test]
    async fn tool_uses_agent_declared_sources_when_session_has_no_refs() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_path = dir.path().join("runtime.sqlite");
        let db = store::db_path(&runtime_path);
        let alpha = seed(&db, "Alpha", "shared nebula alpha_marker");
        let beta = seed(&db, "Beta", "shared nebula beta_marker");
        let gamma = seed(&db, "Gamma", "shared nebula gamma_marker");

        let workspace_root = dir.path().join("workspace");
        let agent_dir = workspace_root.join(".opencot").join("agents").join("agent.support");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("AGENT.md"),
            format!(
                "---\nname: Support\nmodel: deepseek-chat\nknowledge: {alpha}, {beta}\n---\n# Role\nSupport.\n"
            ),
        )
        .unwrap();
        pin_agent_to_session(&runtime_path, &workspace_root, "sess-agent");

        let tool = KnowledgeSearchTool::new(&runtime_path);
        let invocation = ToolInvocation::new(
            ToolInvocationId::new("inv-agent-scope"),
            TOOL_NAME,
            json!({"query": "shared nebula", "mode": "fast", "limit": 10}),
        )
        .with_scope(
            InvocationScope::native()
                .with_host_scope("ws-1", "sess-agent", "run-1")
                .with_workspace_root(Some(workspace_root.to_str().unwrap())),
        );
        let result = tool
            .invoke(invocation, CancellationToken::new())
            .await
            .unwrap();
        let hits = result.output["hits"].as_array().unwrap();
        assert!(!hits.is_empty(), "{}", result.output);
        for hit in hits {
            let source_id = hit["sourceId"].as_str().unwrap();
            assert!(
                source_id == alpha || source_id == beta,
                "agent scope leaked {source_id}: {}",
                result.output
            );
            assert_ne!(source_id, gamma);
        }

        // A session's own references win over the agent's default list.
        pin_agent_to_session(&runtime_path, &workspace_root, "sess-refs");
        {
            let conn = store::open(&db).unwrap();
            store::attach_session_ref(&conn, "sess-refs", &gamma, None).unwrap();
        }
        let invocation = ToolInvocation::new(
            ToolInvocationId::new("inv-session-wins"),
            TOOL_NAME,
            json!({"query": "shared nebula", "mode": "fast", "limit": 10}),
        )
        .with_scope(
            InvocationScope::native()
                .with_host_scope("ws-1", "sess-refs", "run-1")
                .with_workspace_root(Some(workspace_root.to_str().unwrap())),
        );
        let result = tool
            .invoke(invocation, CancellationToken::new())
            .await
            .unwrap();
        let hits = result.output["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{}", result.output);
        assert_eq!(hits[0]["sourceId"], gamma.as_str());
    }
}
