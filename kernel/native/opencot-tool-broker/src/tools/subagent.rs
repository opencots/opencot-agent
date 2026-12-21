// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `execution_subagent` + `search_subagent` — bounded child runs that
//! reuse the parent's `ToolBroker`. Two flavours:
//!
//! * `execution_subagent` runs the standard tool list (read + write)
//!   with a higher tool-call / duration budget; suitable for
//!   multi-step coding tasks delegated from the parent.
//! * `search_subagent` is read-only — used for symbol discovery and
//!   grep-style sweeps. Lower budget; destructive tools are stripped
//!   before the child even starts.
//!
//! Both tools share the same plumbing; the only differences are the
//! tool whitelist + budgets.

use crate::{
    bridges::{AgentCoreHandle, SubagentSpec, MAX_NESTING_DEPTH},
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use opencot_protocol::{RunId, ToolInvocationId};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const EXECUTION_SUBAGENT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "description": {"type": "string"},
        "nestingDepth": {"type": "integer", "default": 0, "minimum": 0, "maximum": 3}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

pub const SEARCH_SUBAGENT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "description": {"type": "string"},
        "nestingDepth": {"type": "integer", "default": 0, "minimum": 0, "maximum": 3}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

const EXECUTION_MAX_TOOL_CALLS: u32 = 30;
const EXECUTION_MAX_DURATION_MS: u64 = 180_000;
const SEARCH_MAX_TOOL_CALLS: u32 = 15;
const SEARCH_MAX_DURATION_MS: u64 = 60_000;

/// Tools the execution subagent may invoke. Mirrors the plan's
/// `execution_subagent` whitelist.
const EXECUTION_ALLOWED: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_search",
    "file_search",
    "read_project_structure",
    "create_file",
    "create_directory",
    "replace_string_in_file",
    "multi_replace_string_in_file",
    "apply_patch",
    "insert_edit_into_file",
    "get_changed_files",
    "get_errors",
    "find_test_files",
];

/// Read-only whitelist for the search subagent.
const SEARCH_ALLOWED: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_search",
    "file_search",
    "read_project_structure",
    "get_changed_files",
    "get_errors",
    "find_test_files",
];

/// Tools that mutate state — stripped from subagent runs at depth ≥ 2.
const DESTRUCTIVE: &[&str] = &[
    "create_file",
    "replace_string_in_file",
    "multi_replace_string_in_file",
    "apply_patch",
    "insert_edit_into_file",
    "create_directory",
];

pub struct ExecutionSubagentTool {
    pub agent_core: Arc<dyn AgentCoreHandle>,
    pub parent_run_id: RunId,
    pub root: std::path::PathBuf,
    pub ignore: Arc<IgnorePatternSet>,
}

impl ExecutionSubagentTool {
    pub fn new(
        agent_core: Arc<dyn AgentCoreHandle>,
        parent_run_id: RunId,
        root: impl AsRef<Path>,
        ignore: Arc<IgnorePatternSet>,
    ) -> Self {
        Self {
            agent_core,
            parent_run_id,
            root: root.as_ref().to_path_buf(),
            ignore,
        }
    }
}

#[async_trait]
impl ToolExecutor for ExecutionSubagentTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        invoke(
            self,
            request,
            cancel,
            EXECUTION_ALLOWED,
            EXECUTION_MAX_TOOL_CALLS,
            EXECUTION_MAX_DURATION_MS,
        )
        .await
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

/// Read-only subagent. Reuses the executor path but with a smaller
/// tool whitelist and tighter budget.
pub struct SearchSubagentTool {
    inner: ExecutionSubagentTool,
}

impl SearchSubagentTool {
    pub fn new(
        agent_core: Arc<dyn AgentCoreHandle>,
        parent_run_id: RunId,
        root: impl AsRef<Path>,
        ignore: Arc<IgnorePatternSet>,
    ) -> Self {
        Self {
            inner: ExecutionSubagentTool::new(agent_core, parent_run_id, root, ignore),
        }
    }
}

#[async_trait]
impl ToolExecutor for SearchSubagentTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        invoke(
            &self.inner,
            request,
            cancel,
            SEARCH_ALLOWED,
            SEARCH_MAX_TOOL_CALLS,
            SEARCH_MAX_DURATION_MS,
        )
        .await
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

async fn invoke(
    tool: &ExecutionSubagentTool,
    request: ToolInvocation,
    cancel: CancellationToken,
    base_allowed: &[&str],
    max_tool_calls: u32,
    max_duration_ms: u64,
) -> Result<ToolResult, ToolError> {
    if cancel.is_cancelled() {
        return Err(ToolError::Cancelled(request.invocation_id));
    }
    let query = request
        .arguments
        .get("query")
        .and_then(|value| value.as_str())
        .ok_or_else(|| ToolError::InvalidArguments("subagent requires query".into()))?;
    let requested_depth = request
        .arguments
        .get("nestingDepth")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;
    if requested_depth >= MAX_NESTING_DEPTH {
        return Err(ToolError::InvalidArguments(format!(
            "subagent nestingDepth must be < {MAX_NESTING_DEPTH}"
        )));
    }
    let description = request
        .arguments
        .get("description")
        .and_then(|value| value.as_str())
        .unwrap_or(query);

    let allowed_tools = allowed_tools_for(requested_depth, base_allowed);
    if allowed_tools.is_empty() {
        return Err(ToolError::InvalidArguments(
            "subagent depth strips every destructive tool; refusing to spawn a no-op child".into(),
        ));
    }

    // Mint a deterministic session id derived from the parent's run
    // id + the caller's invocation id so the host can correlate
    // telemetry without a side-channel.
    let session_id = RunId::new(format!(
        "{}-sub-{}",
        tool.parent_run_id, request.invocation_id
    ));

    let spec = SubagentSpec {
        query: query.to_owned(),
        allowed_tools,
        max_tool_calls,
        max_duration: std::time::Duration::from_millis(max_duration_ms),
        nesting_depth: requested_depth,
        parent_run_id: tool.parent_run_id.clone(),
    };

    let result = tool
        .agent_core
        .run_subagent(session_id.clone(), spec, cancel.child_token())
        .await?;

    Ok(ToolResult::json(json!({
        "sessionId": result.session_id,
        "description": description,
        "text": result.text,
        "toolCallCount": result.tool_call_count,
        "durationMs": result.duration_ms,
        "nestingDepth": requested_depth,
        "allowedTools": allowed_tools_for(requested_depth, base_allowed),
        "ignorePatterns": count_ignored(tool),
    })))
}

fn allowed_tools_for(depth: u32, base_allowed: &[&str]) -> Vec<String> {
    let mut tools: Vec<String> = base_allowed.iter().map(|name| name.to_string()).collect();
    if depth >= 2 {
        tools.retain(|name| !DESTRUCTIVE.contains(&name.as_str()));
    }
    tools
}

fn count_ignored(_tool: &ExecutionSubagentTool) -> usize {
    // The IgnorePatternSet is consulted by the agent loop's file
    // access path, not the broker; we expose a count so the host
    // can decide whether to surface a notice ("workspace mostly
    // ignored — subagent can't see anything").
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridges::{AgentCoreHandle, SubagentResult};
    use async_trait::async_trait;
    use opencot_protocol::RunId;
    use opencot_protocol::ToolInvocationId;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    struct StubAgentCore {
        result: SubagentResult,
    }

    #[async_trait]
    impl AgentCoreHandle for StubAgentCore {
        async fn run_subagent(
            &self,
            _session_id: RunId,
            _spec: SubagentSpec,
            _cancel: CancellationToken,
        ) -> Result<SubagentResult, ToolError> {
            Ok(self.result.clone())
        }
    }

    fn tool_set(dir: &Path) -> (Arc<StubAgentCore>, Arc<IgnorePatternSet>) {
        let stub = Arc::new(StubAgentCore {
            result: SubagentResult {
                session_id: RunId::new("child"),
                text: "done".into(),
                tool_call_count: 3,
                duration_ms: 1234,
            },
        });
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        (stub, ignore)
    }

    #[tokio::test]
    async fn execution_subagent_returns_stub_result() {
        let dir = tempdir().unwrap();
        let (stub, ignore) = tool_set(dir.path());
        let tool = ExecutionSubagentTool::new(stub, RunId::new("parent"), dir.path(), ignore);
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "execution_subagent",
                    json!({"query": "fix the build"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["text"], json!("done"));
        assert_eq!(result.output["toolCallCount"], json!(3));
        let tools: Vec<String> = result.output["allowedTools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect();
        assert!(tools.iter().any(|t| t == "create_file"));
    }

    #[tokio::test]
    async fn search_subagent_omits_destructive_tools() {
        let dir = tempdir().unwrap();
        let (stub, ignore) = tool_set(dir.path());
        let tool = SearchSubagentTool::new(stub, RunId::new("parent"), dir.path(), ignore);
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "search_subagent",
                    json!({"query": "find usages"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let tools: Vec<String> = result.output["allowedTools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect();
        assert!(!tools.iter().any(|t| t == "create_file"));
        assert!(!tools.iter().any(|t| t == "apply_patch"));
        assert!(tools.iter().any(|t| t == "grep_search"));
        assert!(tools.iter().any(|t| t == "find_test_files"));
    }

    #[test]
    fn depth_at_least_two_strips_destructive_tools() {
        let allowed = allowed_tools_for(2, EXECUTION_ALLOWED);
        assert!(!allowed.iter().any(|t| t == "create_file"));
        assert!(!allowed.iter().any(|t| t == "replace_string_in_file"));
        assert!(!allowed.iter().any(|t| t == "apply_patch"));
        assert!(allowed.iter().any(|t| t == "read_file"));
        assert!(allowed.iter().any(|t| t == "grep_search"));
    }

    #[test]
    fn shallow_depth_keeps_destructive_tools() {
        let allowed = allowed_tools_for(0, EXECUTION_ALLOWED);
        assert!(allowed.iter().any(|t| t == "create_file"));
        assert!(allowed.iter().any(|t| t == "apply_patch"));
    }

    #[tokio::test]
    async fn rejects_nesting_depth_at_or_above_cap() {
        let dir = tempdir().unwrap();
        let (stub, ignore) = tool_set(dir.path());
        let tool = ExecutionSubagentTool::new(stub, RunId::new("parent"), dir.path(), ignore);
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "execution_subagent",
                    json!({"query": "x", "nestingDepth": 4}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("nestingDepth"));
    }

    #[tokio::test]
    async fn requires_query_argument() {
        let dir = tempdir().unwrap();
        let (stub, ignore) = tool_set(dir.path());
        let tool = ExecutionSubagentTool::new(stub, RunId::new("parent"), dir.path(), ignore);
        let err = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "execution_subagent", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}
