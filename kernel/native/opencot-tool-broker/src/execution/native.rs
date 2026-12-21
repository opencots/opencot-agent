// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! In-process tool dispatcher.
//!
//! The native executor holds a `name → Arc<dyn ToolExecutor>` map and
//! routes each invocation to the registered handler. This is the path
//! that built-in tools (read_file, list_dir, grep_search, etc.) use
//! when the host is connected directly to the broker. External tools
//! routed over IPC go through [`ExternalToolExecutor`](super::external.rs)
//! instead — see [`ToolBroker::register_executor`](crate::broker::ToolBroker::register_executor)
//! for per-tool overrides.

use super::executor::ToolExecutor;
use crate::{error::ToolError, invocation::ToolInvocation, invocation::ToolResult};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct NativeExecutor {
    tools: RwLock<HashMap<String, Arc<dyn ToolExecutor>>>,
}

impl NativeExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool implementation. Replaces any previous handler
    /// with the same `name`; tool identity is not currently exposed
    /// through plugin manifests (P1 work).
    pub fn register(&self, name: impl Into<String>, executor: Arc<dyn ToolExecutor>) {
        self.tools.write().unwrap().insert(name.into(), executor);
    }

    /// Look up a registered executor by tool name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn ToolExecutor>> {
        self.tools.read().unwrap().get(name).cloned()
    }

    /// Unregister a previously registered handler. Returns the removed
    /// executor so callers can decide whether to re-register it under
    /// a different name.
    pub fn unregister(&self, name: &str) -> Option<Arc<dyn ToolExecutor>> {
        self.tools.write().unwrap().remove(name)
    }

    /// List the names of every registered tool.
    pub fn registered(&self) -> Vec<String> {
        self.tools.read().unwrap().keys().cloned().collect()
    }
}

#[async_trait]
impl ToolExecutor for NativeExecutor {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let tool = {
            let guard = self.tools.read().unwrap();
            guard.get(&request.tool_name).cloned()
        };
        let tool = tool.ok_or_else(|| {
            ToolError::ExecutorUnavailable(format!(
                "native tool {} not registered",
                request.tool_name
            ))
        })?;
        tool.invoke(request, cancel).await
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        // The broker owns per-tool cancellation: when a call is
        // cancelled, the broker drops its `active` map entry and the
        // downstream tool's `cancel` runs from there. The executor
        // itself only sees the child token; cancellation propagates
        // through that channel.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invocation::ToolInvocation;
    use async_trait::async_trait;
    use opencot_protocol::ToolInvocationId;
    use serde_json::json;

    struct CountingEcho(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl ToolExecutor for CountingEcho {
        async fn invoke(
            &self,
            request: ToolInvocation,
            _: CancellationToken,
        ) -> Result<ToolResult, ToolError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolResult::json(json!({"echo": request.arguments})))
        }
        async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn dispatch_routes_to_the_named_handler() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let exec = NativeExecutor::new();
        exec.register("echo", Arc::new(CountingEcho(count.clone())));
        let result = exec
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i-1"), "echo", json!({"text": "hi"})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output, json!({"echo": {"text": "hi"}}));
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_tool_yields_executor_unavailable() {
        let exec = NativeExecutor::new();
        let err = exec
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i-1"), "ghost", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::ExecutorUnavailable(_)));
    }

    #[test]
    fn unregister_drops_the_handler() {
        let exec = NativeExecutor::new();
        exec.register("a", Arc::new(CountingEcho(Arc::new(Default::default()))));
        assert_eq!(exec.registered(), vec!["a".to_string()]);
        let removed = exec.unregister("a");
        assert!(removed.is_some());
        assert!(exec.registered().is_empty());
    }
}
