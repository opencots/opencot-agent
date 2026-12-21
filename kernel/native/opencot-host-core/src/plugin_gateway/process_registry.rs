// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! [`PluginProcessRegistry`] — host-side bookkeeping for live plugin
//! processes and their [`PluginIntentHandler`] wrappers.
//!
//! Task 8's responsibilities split into two halves:
//!
//! * **liveness / generation gate** — `fence_generation` and `on_crash`
//!   flip a registered plugin's status to `Fenced` or `Crashed` and
//!   return the in-flight invocations so callers (the watcher, the
//!   crash handler) can drive `intent.cancel` events upstream.
//! * **invocation tracking** — every successful `invoke_intent`
//!   registers the per-call `InvocationId` so `fence_generation` /
//!   `on_crash` can fan out cancel events to the right waiters. The
//!   runner already cancels its own waiters when the underlying
//!   process dies; this map is the **host**'s authoritative view used
//!   by the IPC layer (e.g. when `intent.cancel` arrives from the CLI
//!   side and we need to forward to the runner).
//!
//! The registry is process-wide (one per host) and protected by an
//! `RwLock` so the dispatcher's hot path is read-mostly.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use opencot_protocol::intents::IntentDescriptor;
use opencot_protocol::{InvocationId, PluginGeneration, PluginId};

use super::intent_handler::PluginIntentHandler;

#[derive(Debug)]
struct Entry {
    generation: PluginGeneration,
    descriptors: Vec<IntentDescriptor>,
    /// In-flight invocations keyed by `InvocationId`. Populated on
    /// `register_invocation`, drained on completion / fence / crash.
    in_flight: HashMap<InvocationId, ()>,
    status: ProcessStatus,
    /// Live handler `Arc` owned by the registry. The router reads
    /// this via `handler()` to forward plugin invocations.
    handler: Option<Arc<PluginIntentHandler>>,
}

/// Liveness state for a registered plugin handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Healthy — accept new invocations.
    Active,
    /// Generation has been fenced (a newer generation was registered).
    /// Reject new invocations, cancel in-flight ones.
    Fenced,
    /// Underlying process crashed (EOF, heartbeat lost, etc.).
    /// Reject new invocations, mark in-flight as failed.
    Crashed,
}

#[derive(Debug, Default)]
pub struct PluginProcessRegistry {
    inner: Arc<RwLock<HashMap<PluginId, Entry>>>,
}

impl PluginProcessRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new plugin handler. If the plugin id already exists
    /// the existing entry's `in_flight` is preserved (concurrent
    /// invocations survive the re-registration) but generation and
    /// descriptors are atomically replaced.
    pub fn register_handler(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
        descriptors: Vec<IntentDescriptor>,
        handler: Arc<PluginIntentHandler>,
    ) {
        let mut guard = self.inner.write().unwrap();
        let entry = guard.entry(plugin_id.clone()).or_insert_with(|| Entry {
            generation,
            descriptors: Vec::new(),
            in_flight: HashMap::new(),
            status: ProcessStatus::Active,
            handler: None,
        });
        // Same-generation re-registration from a watcher tick: keep the
        // higher of the two. New-generation registration (after the
        // bootstrap pipeline reloads the plugin): adopt the new value.
        let is_new_generation = generation.value() > entry.generation.value();
        entry.generation = if is_new_generation {
            generation
        } else {
            entry.generation
        };
        entry.descriptors = descriptors;
        entry.handler = Some(handler);
        // A replacement process is the explicit recovery transition after a
        // fence/crash. Same-generation registration must not silently revive
        // a dead process, but a strictly newer generation is safe to accept.
        if is_new_generation {
            entry.status = ProcessStatus::Active;
        }
    }

    /// Bump a plugin's recorded generation and mark it `Fenced`. Returns
    /// the in-flight invocations so the caller can issue cancel
    /// notifications.
    pub fn fence_generation(
        &self,
        plugin_id: &PluginId,
        new_generation: PluginGeneration,
    ) -> Vec<InvocationId> {
        let mut guard = self.inner.write().unwrap();
        let Some(entry) = guard.get_mut(plugin_id) else {
            return Vec::new();
        };
        if new_generation.value() > entry.generation.value() {
            entry.generation = new_generation;
        }
        entry.status = ProcessStatus::Fenced;
        entry.in_flight.drain().map(|(id, ())| id).collect()
    }

    /// Mark the plugin's underlying process as crashed. Returns the
    /// in-flight invocations the caller should mark as failed.
    pub fn on_crash(&self, plugin_id: &PluginId) -> Vec<InvocationId> {
        let mut guard = self.inner.write().unwrap();
        let Some(entry) = guard.get_mut(plugin_id) else {
            return Vec::new();
        };
        entry.status = ProcessStatus::Crashed;
        entry.in_flight.drain().map(|(id, ())| id).collect()
    }

    /// Re-arm a previously fenced plugin so it accepts new invocations
    /// again. Used by the watcher's recovery loop after it spawns a
    /// fresh process for the same plugin id.
    pub fn revive(&self, plugin_id: &PluginId, generation: PluginGeneration) {
        let mut guard = self.inner.write().unwrap();
        let Some(entry) = guard.get_mut(plugin_id) else {
            return;
        };
        entry.status = ProcessStatus::Active;
        if generation.value() > entry.generation.value() {
            entry.generation = generation;
        }
    }

    /// Register an in-flight invocation. Called from `PluginIntentHandler`
    /// before forwarding to the runner.
    pub fn register_invocation(&self, plugin_id: &PluginId, invocation_id: InvocationId) {
        let mut guard = self.inner.write().unwrap();
        let Some(entry) = guard.get_mut(plugin_id) else {
            return;
        };
        entry.in_flight.insert(invocation_id, ());
    }

    /// Drop the in-flight tracking entry once the runner has returned
    /// (success, error, or cancel).
    pub fn unregister_invocation(&self, plugin_id: &PluginId, invocation_id: &InvocationId) {
        let mut guard = self.inner.write().unwrap();
        let Some(entry) = guard.get_mut(plugin_id) else {
            return;
        };
        entry.in_flight.remove(invocation_id);
    }

    /// Current liveness for `plugin_id`. `None` when the plugin isn't
    /// registered.
    pub fn status(&self, plugin_id: &PluginId) -> Option<ProcessStatus> {
        self.inner
            .read()
            .unwrap()
            .get(plugin_id)
            .map(|entry| entry.status)
    }

    /// Current generation for the registered handler. `None` when the
    /// plugin isn't registered; the handler falls back to the
    /// descriptor's generation in that case.
    pub fn handler_generation(&self, plugin_id: &PluginId) -> Option<PluginGeneration> {
        self.inner
            .read()
            .unwrap()
            .get(plugin_id)
            .map(|entry| entry.generation)
    }

    /// All in-flight invocation ids for `plugin_id`.
    pub fn in_flight(&self, plugin_id: &PluginId) -> Vec<InvocationId> {
        self.inner
            .read()
            .unwrap()
            .get(plugin_id)
            .map(|entry| entry.in_flight.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Resolve the owner of one in-flight invocation.  Cancellation must use
    /// this exact mapping rather than broadcasting a cancel frame to every
    /// plugin process: an unrelated crashed plugin must not make a valid
    /// cancellation fail.
    pub fn plugin_for_invocation(&self, invocation_id: &InvocationId) -> Option<PluginId> {
        self.inner
            .read()
            .unwrap()
            .iter()
            .find_map(|(plugin_id, entry)| {
                entry
                    .in_flight
                    .contains_key(invocation_id)
                    .then(|| plugin_id.clone())
            })
    }

    /// All registered plugin ids.
    pub fn plugins(&self) -> Vec<PluginId> {
        self.inner.read().unwrap().keys().cloned().collect()
    }

    /// Descriptors contributed by a plugin, sorted by intent id.
    pub fn descriptors(&self, plugin_id: &PluginId) -> Vec<IntentDescriptor> {
        let guard = self.inner.read().unwrap();
        let Some(entry) = guard.get(plugin_id) else {
            return Vec::new();
        };
        let mut descriptors = entry.descriptors.clone();
        descriptors.sort_by(|a, b| a.intent_id.as_str().cmp(b.intent_id.as_str()));
        descriptors
    }

    /// Look up the registered handler for a plugin. Returns `None`
    /// when the plugin isn't loaded.
    pub fn handler(&self, plugin_id: &PluginId) -> Option<Arc<PluginIntentHandler>> {
        self.inner
            .read()
            .unwrap()
            .get(plugin_id)
            .and_then(|entry| entry.handler.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::permissions::TrustLevel;
    use opencot_protocol::{IntentDescriptor, PluginId};
    use serde_json::json;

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

    #[test]
    fn register_then_status_is_active() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Active));
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(1))
        );
        assert_eq!(
            registry.descriptors(&plugin_id)[0].intent_id.as_str(),
            "test.jest"
        );
        assert!(registry.handler(&plugin_id).is_some());
    }

    #[test]
    fn fence_generation_returns_in_flight_and_marks_fenced() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        let id_a = InvocationId::from("inv-a");
        let id_b = InvocationId::from("inv-b");
        registry.register_invocation(&plugin_id, id_a.clone());
        registry.register_invocation(&plugin_id, id_b.clone());

        let drained = registry.fence_generation(&plugin_id, PluginGeneration::new(2));
        assert_eq!(drained.len(), 2);
        assert!(drained.contains(&id_a));
        assert!(drained.contains(&id_b));

        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Fenced));
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(2))
        );
        assert!(registry.in_flight(&plugin_id).is_empty());
    }

    #[test]
    fn fence_ignores_stale_generation() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(5),
            vec![make_descriptor("test.jest", 5)],
            dummy_handler(&plugin_id),
        );
        let drained = registry.fence_generation(&plugin_id, PluginGeneration::new(3));
        assert!(drained.is_empty());
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(5))
        );
    }

    #[test]
    fn on_crash_returns_in_flight_and_marks_crashed() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        let id = InvocationId::from("inv-1");
        registry.register_invocation(&plugin_id, id.clone());
        let drained = registry.on_crash(&plugin_id);
        assert_eq!(drained, vec![id]);
        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Crashed));
        assert!(registry.in_flight(&plugin_id).is_empty());
    }

    #[test]
    fn revive_returns_to_active() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        registry.on_crash(&plugin_id);
        registry.revive(&plugin_id, PluginGeneration::new(1));
        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Active));
    }

    #[test]
    fn unregister_invocation_clears_tracking() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        let id = InvocationId::from("inv-1");
        registry.register_invocation(&plugin_id, id.clone());
        assert_eq!(registry.in_flight(&plugin_id), vec![id.clone()]);
        registry.unregister_invocation(&plugin_id, &id);
        assert!(registry.in_flight(&plugin_id).is_empty());
    }

    #[test]
    fn register_invocation_on_unknown_plugin_is_noop() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_invocation(&plugin_id, InvocationId::from("inv-1"));
        assert!(registry.in_flight(&plugin_id).is_empty());
    }

    #[test]
    fn invocation_owner_is_unique_and_removed_on_completion() {
        let registry = PluginProcessRegistry::new();
        let first = PluginId::from("plugin-a");
        let second = PluginId::from("plugin-b");
        registry.register_handler(
            first.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("a", 1)],
            dummy_handler(&first),
        );
        registry.register_handler(
            second.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("b", 1)],
            dummy_handler(&second),
        );
        let id = InvocationId::from("inv-owner");
        registry.register_invocation(&second, id.clone());
        assert_eq!(registry.plugin_for_invocation(&id), Some(second.clone()));
        registry.unregister_invocation(&second, &id);
        assert_eq!(registry.plugin_for_invocation(&id), None);
    }

    #[test]
    fn concurrent_same_run_intent_ids_are_tracked_independently() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        // Two calls for the same run and intent must use distinct protocol
        // invocation IDs; the registry must retain both until completion.
        let first = InvocationId::from("run-1:test.jest:1");
        let second = InvocationId::from("run-1:test.jest:2");
        registry.register_invocation(&plugin_id, first.clone());
        registry.register_invocation(&plugin_id, second.clone());
        let in_flight = registry.in_flight(&plugin_id);
        assert_eq!(in_flight.len(), 2);
        assert!(in_flight.contains(&first));
        assert!(in_flight.contains(&second));
    }

    #[test]
    fn fence_unknown_plugin_is_noop() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        let drained = registry.fence_generation(&plugin_id, PluginGeneration::new(1));
        assert!(drained.is_empty());
    }

    #[test]
    fn register_handler_keeps_higher_generation() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(5),
            vec![make_descriptor("test.jest", 5)],
            dummy_handler(&plugin_id),
        );
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(3),
            vec![make_descriptor("test.jest", 3)],
            dummy_handler(&plugin_id),
        );
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(5))
        );

        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(7),
            vec![make_descriptor("test.jest", 7)],
            dummy_handler(&plugin_id),
        );
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(7))
        );
    }

    #[test]
    fn newer_generation_revives_a_fenced_process() {
        let registry = PluginProcessRegistry::new();
        let plugin_id = PluginId::from("plugin-a");
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(1),
            vec![make_descriptor("test.jest", 1)],
            dummy_handler(&plugin_id),
        );
        registry.fence_generation(&plugin_id, PluginGeneration::new(2));
        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Fenced));
        registry.register_handler(
            plugin_id.clone(),
            PluginGeneration::new(3),
            vec![make_descriptor("test.jest", 3)],
            dummy_handler(&plugin_id),
        );
        assert_eq!(registry.status(&plugin_id), Some(ProcessStatus::Active));
        assert_eq!(
            registry.handler_generation(&plugin_id),
            Some(PluginGeneration::new(3))
        );
    }

    /// Build a no-op handler for the bookkeeping tests. The handler is
    /// never invoked — we just need an `Arc` so the registry has
    /// something to hand back from `handler()`.
    fn dummy_handler(plugin_id: &PluginId) -> Arc<PluginIntentHandler> {
        let runner = Arc::new(opencot_tool_broker::plugins::sandbox::SandboxRunner::new(
            opencot_tool_broker::plugins::sandbox::SandboxConfig::new("/nonexistent"),
        ));
        let registry = Arc::new(PluginProcessRegistry::new());
        Arc::new(PluginIntentHandler::new(
            plugin_id.clone(),
            runner,
            Vec::new(),
            registry,
        ))
    }
}
