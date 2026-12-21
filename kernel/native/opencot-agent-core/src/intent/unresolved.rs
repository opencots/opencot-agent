// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Stub [`IntentExpert`] for plugin contributions whose host
//! dispatcher isn't wired yet.
//!
//! Task 3 lands the bootstrap / reload / projection pipeline; Task 8
//! replaces every [`UnresolvedPluginIntent`] with the real
//! `IntentPluginPort`-backed handler. Until then, every attempt to
//! `build_prompt` on these stubs returns
//! [`IntentError::Invalid("plugin intent requires host dispatcher")`].
//! That failure surfaces cleanly in the agent loop instead of silently
//! dispatching to nothing.

use crate::intent::expert::{
    IntentContext, IntentError, IntentExpert, IntentRequest, IntentResult,
};
use async_trait::async_trait;

/// Marker expert stored for `source: Plugin` contributions whose
/// dispatcher hasn't been registered. The registry keeps an Arc to
/// one of these so `resolve()` always returns `Some(...)`; Task 8
/// re-`register_contribution`s the same id with the real expert.
#[derive(Debug)]
pub struct UnresolvedPluginIntent {
    id: String,
}

impl UnresolvedPluginIntent {
    /// Build a stub for the given intent id.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

#[async_trait]
impl IntentExpert for UnresolvedPluginIntent {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.id
    }

    fn description(&self) -> &str {
        "plugin intent pending host dispatcher (Task 8)"
    }

    fn system_prompt(&self) -> &str {
        ""
    }

    fn allowed_tools(&self) -> &[String] {
        &[]
    }

    async fn build_prompt(
        &self,
        _base: crate::agent::types::LlmRequest,
        _req: &IntentRequest,
        _ctx: &IntentContext,
    ) -> IntentResult<crate::agent::types::LlmRequest> {
        Err(IntentError::Invalid(
            "plugin intent requires host dispatcher".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, LlmRequest};
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn unresolved_build_prompt_returns_dispatcher_error() {
        let stub = UnresolvedPluginIntent::new("plugin:foo");
        assert_eq!(stub.id(), "plugin:foo");
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("go".into()),
        };
        let ctx = IntentContext {
            cancel: CancellationToken::new(),
        };
        let base = LlmRequest {
            session_id: SessionId::new("s"),
            lane_id: LaneId::new("l"),
            run_id: RunId::new("r"),
            messages: Vec::new(),
            tools: Vec::new(),
            model: None,
            settings: AgentRunSettings::default(),
        };
        let err = stub.build_prompt(base, &req, &ctx).await.unwrap_err();
        match err {
            IntentError::Invalid(msg) => {
                assert!(msg.contains("plugin intent requires host dispatcher"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }
}
