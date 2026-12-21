// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! [`PluginIntentHandler`] — host-side wrapper around
//! [`opencot_tool_broker::plugins::sandbox::SandboxRunner`] that
//! implements [`opencot_agent_core::ports::IntentPluginPort`].
//!
//! The [`IntentDispatcher`] (Task 5) routes every
//! [`opencot_protocol::intents::IntentSource::Plugin`] contribution
//! through an `IntentPluginPort`. Task 8's contribution is to make the
//! host-core side of that contract real:
//!
//! 1. Hold a per-plugin [`SandboxRunner`] (Task 7's multiplexed JSONL
//!    runner) and the per-plugin [`IntentDescriptor`] map.
//! 2. Validate that the requested `intent_id` was declared by this
//!    plugin AND that the registry's current generation hasn't fenced
//!    this handler (stale-generation rejection).
//! 3. Forward to the runner, run output-schema validation, and wrap
//!    the result with the `IntentContribution` pointer.
//!
//! Process liveness / fence / recovery state lives in the sibling
//! [`super::process_registry::PluginProcessRegistry`].

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use opencot_agent_core::error::AgentError;
use opencot_agent_core::ports::IntentPluginPort;
use opencot_protocol::intents::{
    IntentContribution, IntentDescriptor, IntentInvocation, IntentResult,
};
use opencot_protocol::{InvocationId, PluginGeneration, PluginId};
use opencot_tool_broker::plugins::sandbox::{validate_intent_output, SandboxRunner};
use opencot_tool_broker::ToolError;
use tokio_util::sync::CancellationToken;

use crate::plugin_gateway::process_registry::PluginProcessRegistry;

/// Per-plugin host-side wrapper. One instance per live plugin process.
///
/// The `generation` field is the generation this handler was registered
/// against — `PluginProcessRegistry::fence_generation` updates this when
/// a newer generation arrives so subsequent `invoke_intent` calls reject
/// stale invocations with [`PluginIntentError::StaleGeneration`].
pub struct PluginIntentHandler {
    plugin_id: PluginId,
    runner: Arc<SandboxRunner>,
    descriptors: HashMap<String, IntentDescriptor>,
    registry: Arc<PluginProcessRegistry>,
}

impl std::fmt::Debug for PluginIntentHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginIntentHandler")
            .field("plugin_id", &self.plugin_id)
            .field("generation", &self.generation())
            .field("intent_count", &self.descriptors.len())
            .finish_non_exhaustive()
    }
}

/// Errors that surface from `PluginIntentHandler::invoke_intent`.
///
/// The host maps each variant to a typed event / wire error code. The
/// dispatcher in agent-core sees them as plain
/// [`opencot_agent_core::error::AgentError::Message`] so we don't leak
/// broker internals into agent-core.
#[derive(Debug)]
pub enum PluginIntentError {
    UnknownIntent(String, PluginId),
    StaleGeneration {
        plugin_id: PluginId,
        handler: PluginGeneration,
        registry: PluginGeneration,
    },
    Fenced(PluginId),
    Crashed(PluginId),
    SchemaViolation(PluginId, String),
    Execution(PluginId, String),
}

impl std::fmt::Display for PluginIntentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownIntent(intent, plugin) => {
                write!(
                    formatter,
                    "intent `{intent}` is not declared by plugin `{plugin}`"
                )
            }
            Self::StaleGeneration {
                plugin_id,
                handler,
                registry,
            } => write!(
                formatter,
                "plugin `{plugin_id}` generation is stale: handler={handler}, registry={registry}"
            ),
            Self::Fenced(plugin) => write!(
                formatter,
                "plugin `{plugin}` process has fenced in-flight invocations"
            ),
            Self::Crashed(plugin) => {
                write!(formatter, "plugin `{plugin}` process has crashed")
            }
            Self::SchemaViolation(plugin, message) => write!(
                formatter,
                "plugin `{plugin}` output violated schema: {message}"
            ),
            Self::Execution(plugin, message) => {
                write!(formatter, "plugin `{plugin}` execution error: {message}")
            }
        }
    }
}

impl std::error::Error for PluginIntentError {}

impl PluginIntentHandler {
    /// Build a new handler. `descriptors` is the per-intent descriptor
    /// set contributed by this plugin (carries `outputSchema`,
    /// `generation`, etc.). `registry` is the shared process registry —
    /// the handler queries it for fence / crash state on every call.
    pub fn new(
        plugin_id: PluginId,
        runner: Arc<SandboxRunner>,
        descriptors: Vec<IntentDescriptor>,
        registry: Arc<PluginProcessRegistry>,
    ) -> Self {
        let mut map = HashMap::with_capacity(descriptors.len());
        for descriptor in descriptors {
            map.insert(descriptor.intent_id.as_str().to_owned(), descriptor);
        }
        Self {
            plugin_id,
            runner,
            descriptors: map,
            registry,
        }
    }

    /// Current generation this handler was registered against.
    pub fn generation(&self) -> PluginGeneration {
        self.registry
            .handler_generation(&self.plugin_id)
            .unwrap_or_else(|| PluginGeneration::new(0))
    }

    /// All descriptors the handler knows about — exposed for tests.
    pub fn descriptors(&self) -> Vec<IntentDescriptor> {
        let mut descriptors: Vec<_> = self.descriptors.values().cloned().collect();
        descriptors.sort_by(|a, b| a.intent_id.as_str().cmp(b.intent_id.as_str()));
        descriptors
    }

    /// Plugin id this handler is bound to.
    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    fn check_status(&self) -> Result<(), PluginIntentError> {
        match self.registry.status(&self.plugin_id) {
            Some(crate::plugin_gateway::process_registry::ProcessStatus::Active) => Ok(()),
            Some(crate::plugin_gateway::process_registry::ProcessStatus::Fenced) => {
                Err(PluginIntentError::Fenced(self.plugin_id.clone()))
            }
            Some(crate::plugin_gateway::process_registry::ProcessStatus::Crashed) => {
                Err(PluginIntentError::Crashed(self.plugin_id.clone()))
            }
            None => Ok(()),
        }
    }

    fn check_generation(&self, descriptor: &IntentDescriptor) -> Result<(), PluginIntentError> {
        let registry_generation = descriptor.generation;
        let handler_generation = self.generation();
        if handler_generation.value() < registry_generation.value() {
            return Err(PluginIntentError::StaleGeneration {
                plugin_id: self.plugin_id.clone(),
                handler: handler_generation,
                registry: registry_generation,
            });
        }
        Ok(())
    }

    fn record_invocation_started(&self, invocation_id: InvocationId) {
        self.registry
            .register_invocation(&self.plugin_id, invocation_id);
    }

    fn record_invocation_finished(&self, invocation_id: &InvocationId) {
        self.registry
            .unregister_invocation(&self.plugin_id, invocation_id);
    }
}

#[async_trait]
impl IntentPluginPort for PluginIntentHandler {
    async fn invoke_intent(
        &self,
        invocation: IntentInvocation,
        cancel: CancellationToken,
    ) -> Result<IntentResult, AgentError> {
        let intent_id = invocation.intent_id.as_str().to_owned();
        let descriptor = self.descriptors.get(&intent_id).cloned().ok_or_else(|| {
            AgentError::Message(format!(
                "{}: {}",
                PluginIntentError::UnknownIntent(intent_id.clone(), self.plugin_id.clone()),
                "ToolError::ToolNotFound"
            ))
        })?;

        self.check_status()
            .map_err(|error| AgentError::Message(error.to_string()))?;
        self.check_generation(&descriptor)
            .map_err(|error| AgentError::Message(error.to_string()))?;

        // The protocol invocation id is also the host registry key. Keeping
        // one identity across dispatcher, JSONL, cancel, and fencing avoids
        // collisions when the same intent runs concurrently.
        let invocation_id = invocation.invocation_id.clone();
        self.record_invocation_started(invocation_id.clone());

        let outcome = self.runner.invoke_intent(invocation.clone(), cancel).await;

        // A runner-level unavailable error means the child process died or
        // was fenced by its cancellation deadline. Mark the host-side entry
        // crashed before dropping this invocation so subsequent requests are
        // rejected until the process is explicitly re-registered/revived.
        if matches!(&outcome, Err(ToolError::ExecutorUnavailable(_))) {
            self.registry.on_crash(&self.plugin_id);
        }

        // Result / Err path: drop the registry tracker regardless of the
        // outcome so crashed/killed processes don't leak entries.
        self.record_invocation_finished(&invocation_id);

        match outcome {
            Ok(result) => {
                // Output schema validation — fail closed if the plugin
                // returned something that doesn't match its declared
                // outputSchema.
                if let Err(error) = validate_intent_output(&descriptor, &result) {
                    let message = match &error {
                        ToolError::InvalidArguments(message) => message.clone(),
                        _ => error.to_string(),
                    };
                    return Err(AgentError::Message(
                        PluginIntentError::SchemaViolation(self.plugin_id.clone(), message)
                            .to_string(),
                    ));
                }

                // Stamp the contribution so the result round-trips the
                // plugin identity + generation it was served from.
                let stamped = IntentResult {
                    contribution: Some(IntentContribution {
                        plugin_id: self.plugin_id.clone(),
                        generation: descriptor.generation,
                    }),
                    ..result
                };
                Ok(stamped)
            }
            Err(error) => Err(AgentError::Message(
                PluginIntentError::Execution(self.plugin_id.clone(), error.to_string()).to_string(),
            )),
        }
    }

    async fn cancel_intent(&self, invocation_id: &InvocationId) -> Result<(), AgentError> {
        // Best-effort: forward to the runner's cancel channel. The
        // process registry isn't consulted here — the dispatcher calls
        // this from `IntentDispatcher::cancel` and we don't have a
        // snapshot of the original `InvocationId`-to-process mapping.
        // PluginProcessRegistry's `take_invocations_for_plugin` is
        // reserved for crash / fence cleanup paths.
        self.runner
            .cancel_invocation(invocation_id)
            .await
            .map_err(|error| AgentError::Message(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_gateway::process_registry::PluginProcessRegistry;
    use opencot_protocol::permissions::TrustLevel;
    use opencot_protocol::{IntentDescriptor, PluginGeneration, PluginId, RunId};
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn make_descriptor(intent_id: &str, generation: u64) -> IntentDescriptor {
        let mut descriptor = IntentDescriptor::default();
        descriptor.intent_id = intent_id.into();
        descriptor.owner_plugin = PluginId::from("test-plugin");
        descriptor.generation = PluginGeneration::new(generation);
        descriptor.display_name = intent_id.into();
        descriptor.description = format!("test descriptor for {intent_id}");
        descriptor.input_schema = json!({"type": "object"});
        descriptor.output_schema = json!({"type": "object"});
        descriptor.source = opencot_protocol::intents::IntentSource::Plugin;
        descriptor.trust = Some(TrustLevel::Workspace);
        descriptor
    }

    /// Stale-generation rejection only depends on the registry snapshot
    /// + descriptor; the runner can be a dummy (never invoked).
    #[tokio::test]
    async fn stale_generation_is_rejected() {
        let plugin_id = PluginId::from("test-plugin");
        let registry = Arc::new(PluginProcessRegistry::new());
        // Registry records generation 1; the handler we'll build
        // carries a descriptor stamped with generation 2 (newer than
        // the registry record). The generation gate must reject.
        let descriptors_for_handler = vec![make_descriptor("test.jest", 2)];
        let dummy_runner = Arc::new(SandboxRunner::new(
            opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
        ));
        let stale = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            dummy_runner,
            descriptors_for_handler,
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            stale.clone(),
        );
        let result = stale
            .invoke_intent(sample_invocation("test.jest"), CancellationToken::new())
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(
                    message.contains("generation is stale"),
                    "expected stale-generation error, got: {message}"
                );
            }
            other => panic!("expected Err(AgentError::Message), got {other:?}"),
        }
    }

    /// When the registry records a generation matching the descriptor,
    /// the gate must let the call through (otherwise every plugin would
    /// fail generation). The runner is a dummy; we only assert the
    /// gate semantics, not the runner path.
    #[tokio::test]
    async fn matching_generation_passes_gate() {
        let plugin_id = PluginId::from("test-plugin");
        let registry = Arc::new(PluginProcessRegistry::new());
        let descriptors_for_handler = vec![make_descriptor("test.jest", 3)];
        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            Arc::new(SandboxRunner::new(
                opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
            )),
            descriptors_for_handler,
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(3),
            descriptors(vec![("test.jest", 3)]),
            handler.clone(),
        );
        // Generation accessor matches the registry's record.
        assert_eq!(handler.generation(), PluginGeneration::new(3));
    }

    /// An unknown intent id (not in `descriptors`) must surface as
    /// `ToolNotFound`-style AgentError so the dispatcher can show the
    /// right error code.
    #[tokio::test]
    async fn unknown_intent_surfaces_as_agent_error() {
        let plugin_id = PluginId::from("test-plugin");
        let registry = Arc::new(PluginProcessRegistry::new());
        let descriptors_for_handler = vec![make_descriptor("test.jest", 1)];
        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            Arc::new(SandboxRunner::new(
                opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
            )),
            descriptors_for_handler,
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            handler.clone(),
        );
        let result = handler
            .invoke_intent(
                sample_invocation("test.never_declared"),
                CancellationToken::new(),
            )
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(
                    message.contains("is not declared by plugin"),
                    "got: {message}"
                );
            }
            other => panic!("expected AgentError, got {other:?}"),
        }
    }

    /// Fenced handlers reject every invocation with a typed message.
    #[tokio::test]
    async fn fenced_handler_rejects_invocation() {
        let plugin_id = PluginId::from("test-plugin");
        let registry = Arc::new(PluginProcessRegistry::new());
        let descriptors_for_handler = vec![make_descriptor("test.jest", 1)];
        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            Arc::new(SandboxRunner::new(
                opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
            )),
            descriptors_for_handler,
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            handler.clone(),
        );
        registry.fence_generation(&plugin_id, PluginGeneration::new(2));
        let result = handler
            .invoke_intent(sample_invocation("test.jest"), CancellationToken::new())
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(message.contains("fenced"), "got: {message}");
            }
            other => panic!("expected AgentError, got {other:?}"),
        }
    }

    /// Crashed handlers reject every invocation with a typed message.
    #[tokio::test]
    async fn crashed_handler_rejects_invocation() {
        let plugin_id = PluginId::from("test-plugin");
        let registry = Arc::new(PluginProcessRegistry::new());
        let descriptors_for_handler = vec![make_descriptor("test.jest", 1)];
        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            Arc::new(SandboxRunner::new(
                opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
            )),
            descriptors_for_handler,
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            handler.clone(),
        );
        registry.on_crash(&plugin_id);
        let result = handler
            .invoke_intent(sample_invocation("test.jest"), CancellationToken::new())
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(message.contains("crashed"), "got: {message}");
            }
            other => panic!("expected AgentError, got {other:?}"),
        }
    }

    fn descriptors(pairs: Vec<(&str, u64)>) -> Vec<IntentDescriptor> {
        pairs
            .into_iter()
            .map(|(id, generation)| make_descriptor(id, generation))
            .collect()
    }

    fn sample_invocation(intent_id: &str) -> IntentInvocation {
        use opencot_protocol::requests::{ChatMessage, ChatRole};
        use opencot_protocol::ConversationId;
        IntentInvocation {
            invocation_id: "handler-invocation".into(),
            intent_id: intent_id.into(),
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            user_message: ChatMessage {
                message_id: None,
                role: ChatRole::User,
                content: "go".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: json!({}),
            contribution: None,
        }
    }

    fn example_binary() -> Option<PathBuf> {
        // The example plugin's manifest directory. `cargo build
        // --example opencot-plugin-intent-test -p opencot-tool-broker`
        // emits the artifact under `target/{profile}/examples/`.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = manifest.parent()?.join("target");
        for profile in &["debug", "release"] {
            let candidate = target
                .join(profile)
                .join("examples")
                .join(if cfg!(windows) {
                    "opencot-plugin-intent-test.exe"
                } else {
                    "opencot-plugin-intent-test"
                });
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    /// End-to-end happy-path: invoke a declared intent (`test.jest`)
    /// against the real `opencot-plugin-intent-test` subprocess and
    /// assert the result passes output schema validation.
    #[tokio::test]
    async fn invoke_real_subprocess_happy_path() {
        let Some(binary) = example_binary() else {
            eprintln!(
                "intent_handler test: skipping — opencot-plugin-intent-test binary not found. \
                 Build with `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };
        let plugin_id = PluginId::from("opencot-plugin-intent-test");
        let registry = Arc::new(PluginProcessRegistry::new());

        let mut config = opencot_tool_broker::plugins::sandbox::SandboxConfig::new(&binary);
        config.args = vec!["--sandbox".into()];
        config.hello_timeout = Duration::from_secs(5);
        let runner = Arc::new(opencot_tool_broker::plugins::sandbox::SandboxRunner::new(
            config,
        ));
        runner
            .start_with_manifest(Vec::new(), vec![make_descriptor("test.jest", 1)])
            .await
            .expect("real subprocess must handshake");

        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            runner.clone(),
            vec![make_descriptor("test.jest", 1)],
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            handler.clone(),
        );

        let invocation = {
            let mut inv = sample_invocation("test.jest");
            inv.arguments = json!({"hello": "world"});
            inv
        };
        let result = handler
            .invoke_intent(invocation, CancellationToken::new())
            .await
            .expect("test.jest round-trip must succeed");

        assert_eq!(result.intent_id.as_str(), "test.jest");
        assert_eq!(
            result
                .output
                .get("echo")
                .and_then(|value| value.get("hello"))
                .and_then(|value| value.as_str()),
            Some("world")
        );
        let contribution = result.contribution.expect("contribution must be stamped");
        assert_eq!(contribution.plugin_id, plugin_id);
        assert_eq!(contribution.generation, PluginGeneration::new(1));
    }

    /// End-to-end: invoke an intent that the plugin does NOT declare
    /// (`test.never_declared`) — must surface as an agent error with
    /// "not declared by plugin" so the dispatcher can map to
    /// ToolNotFound on the wire.
    #[tokio::test]
    async fn invoke_real_subprocess_unknown_intent() {
        let Some(binary) = example_binary() else {
            eprintln!(
                "intent_handler test: skipping — opencot-plugin-intent-test binary not found."
            );
            return;
        };
        let plugin_id = PluginId::from("opencot-plugin-intent-test");
        let registry = Arc::new(PluginProcessRegistry::new());

        let mut config = opencot_tool_broker::plugins::sandbox::SandboxConfig::new(&binary);
        config.args = vec!["--sandbox".into()];
        config.hello_timeout = Duration::from_secs(5);
        let runner = Arc::new(opencot_tool_broker::plugins::sandbox::SandboxRunner::new(
            config,
        ));
        let _ = runner
            .start_with_manifest(Vec::new(), vec![make_descriptor("test.jest", 1)])
            .await
            .expect("handshake");

        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            runner,
            vec![make_descriptor("test.jest", 1)],
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            descriptors(vec![("test.jest", 1)]),
            handler.clone(),
        );

        let result = handler
            .invoke_intent(
                sample_invocation("test.never_declared"),
                CancellationToken::new(),
            )
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(
                    message.contains("is not declared by plugin"),
                    "got: {message}"
                );
            }
            other => panic!("expected AgentError, got {other:?}"),
        }
    }

    /// End-to-end: invoke `test.badoutput` against a plugin with a
    /// declared `outputSchema` that the plugin's response violates.
    /// The handler must reject with a schema-violation message —
    /// surfaced as an `AgentError::Message` carrying the violation
    /// description, mapped to `INTENT_SCHEMA_VIOLATION` on the wire.
    #[tokio::test]
    async fn invoke_real_subprocess_schema_violation() {
        let Some(binary) = example_binary() else {
            eprintln!(
                "intent_handler test: skipping — opencot-plugin-intent-test binary not found."
            );
            return;
        };
        let plugin_id = PluginId::from("opencot-plugin-intent-test");
        let registry = Arc::new(PluginProcessRegistry::new());

        let mut config = opencot_tool_broker::plugins::sandbox::SandboxConfig::new(&binary);
        config.args = vec!["--sandbox".into()];
        config.hello_timeout = Duration::from_secs(5);
        let runner = Arc::new(opencot_tool_broker::plugins::sandbox::SandboxRunner::new(
            config,
        ));
        let _ = runner
            .start_with_manifest(Vec::new(), vec![badoutput_descriptor(1)])
            .await
            .expect("handshake");

        let handler = Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            runner,
            vec![badoutput_descriptor(1)],
            registry.clone(),
        ));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![badoutput_descriptor(1)],
            handler.clone(),
        );

        let result = handler
            .invoke_intent(
                sample_invocation("test.badoutput"),
                CancellationToken::new(),
            )
            .await;
        match result {
            Err(AgentError::Message(message)) => {
                assert!(message.contains("violated schema"), "got: {message}");
            }
            other => panic!("expected schema-violation AgentError, got {other:?}"),
        }
    }

    fn badoutput_descriptor(generation: u64) -> IntentDescriptor {
        let mut descriptor = IntentDescriptor::default();
        descriptor.intent_id = "test.badoutput".into();
        descriptor.owner_plugin = PluginId::from("opencot-plugin-intent-test");
        descriptor.generation = PluginGeneration::new(generation);
        descriptor.display_name = "badoutput".into();
        descriptor.description = "intentionally violates outputSchema".into();
        descriptor.input_schema = json!({"type": "object"});
        descriptor.output_schema = json!({
            "type": "object",
            "required": ["ok"],
            "properties": {"ok": {"type": "boolean"}}
        });
        descriptor.source = opencot_protocol::intents::IntentSource::Plugin;
        descriptor.trust = Some(TrustLevel::Workspace);
        descriptor
    }
}
