// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! [`PluginIntentRouter`] — host-internal [`IntentPluginPort`] that
//! dispatches an [`IntentInvocation`] to the right
//! [`PluginIntentHandler`] based on `invocation.contribution.plugin_id`.
//!
//! The agent-core [`IntentDispatcher`] only knows about the abstract
//! [`IntentPluginPort`]. The host wires a [`PluginIntentRouter`] into
//! the dispatcher at construction time; the router then owns the
//! [`PluginProcessRegistry`] lookup so per-plugin handler selection
//! stays a host-side concern.

use std::sync::Arc;

use async_trait::async_trait;
use opencot_agent_core::error::AgentError;
use opencot_agent_core::ports::IntentPluginPort;
use opencot_protocol::intents::IntentInvocation;
use opencot_protocol::IntentResult;
use opencot_protocol::InvocationId;
use tokio_util::sync::CancellationToken;

use crate::plugin_gateway::intent_handler::PluginIntentHandler;
use crate::plugin_gateway::process_registry::PluginProcessRegistry;

pub struct PluginIntentRouter {
    registry: Arc<PluginProcessRegistry>,
}

impl std::fmt::Debug for PluginIntentRouter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginIntentRouter")
            .field("plugins", &self.registry.plugins())
            .finish()
    }
}

impl PluginIntentRouter {
    pub fn new(registry: Arc<PluginProcessRegistry>) -> Self {
        Self { registry }
    }

    pub fn registry(&self) -> Arc<PluginProcessRegistry> {
        self.registry.clone()
    }

    fn handler_for_invocation(
        &self,
        invocation: &IntentInvocation,
    ) -> Result<Arc<PluginIntentHandler>, AgentError> {
        let contribution = invocation
            .contribution
            .as_ref()
            .ok_or_else(|| {
                AgentError::Message(format!(
                    "plugin intent `{}` requires a contribution pointer on the wire",
                    invocation.intent_id.as_str()
                ))
            })?
            .clone();
        self.registry
            .handler(&contribution.plugin_id)
            .ok_or_else(|| {
                AgentError::Message(format!(
                    "no plugin handler registered for `{}`",
                    contribution.plugin_id.as_str()
                ))
            })
    }
}

#[async_trait]
impl IntentPluginPort for PluginIntentRouter {
    async fn invoke_intent(
        &self,
        invocation: IntentInvocation,
        cancel: CancellationToken,
    ) -> Result<IntentResult, AgentError> {
        let handler = self.handler_for_invocation(&invocation)?;
        handler.invoke_intent(invocation, cancel).await
    }

    async fn cancel_intent(&self, invocation_id: &InvocationId) -> Result<(), AgentError> {
        // InvocationId is the protocol correlation authority. Resolve its
        // owner before sending a cancel frame so a dead/unrelated plugin
        // cannot turn a valid cancellation into an error.
        let Some(plugin_id) = self.registry.plugin_for_invocation(invocation_id) else {
            return Ok(());
        };
        let Some(handler) = self.registry.handler(&plugin_id) else {
            return Ok(());
        };
        handler.cancel_intent(invocation_id).await
    }
}
