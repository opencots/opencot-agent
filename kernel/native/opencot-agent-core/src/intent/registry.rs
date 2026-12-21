// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The execution registry for [`IntentExpert`]s.
//!
//! [`IntentRegistry`] is the **single source of truth** for every
//! `Arc<dyn IntentExpert>` OpenCoT resolves at runtime. The host-core
//! `RegistryService` is a pure projection — it stores descriptors only,
//! never handlers. Bootstrap, hot-reload, and precedence resolution
//! all funnel through [`IntentRegistry::register_contribution`].

use crate::intent::expert::{IntentError, IntentExpert, IntentResult};
use opencot_protocol::intents::IntentSource;
use opencot_protocol::permissions::TrustLevel;
use opencot_protocol::{IntentDescriptor, PluginGeneration, PluginId};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

/// One contribution stored in the registry.
///
/// A contribution is everything we need to **both** resolve an
/// `Arc<dyn IntentExpert>` at execution time **and** project a
/// descriptor onto the wire for L1 consumers.
///
/// `generation` is monotonic per-id: a re-registration with a lower
/// generation is rejected with [`IntentError::Invalid("stale
/// generation")`]. Same-generation re-registrations are accepted and
/// atomically replace the previous contribution (so
/// [`IntentRegistry::resolve`] returns the new expert and the previous
/// `Arc`'s drop counter increments).
#[derive(Clone)]
pub struct IntentContributionRecord {
    /// Wire descriptor — includes `source`, `generation`, `trust`, and
    /// `mount_scope` so it can be projected onto L1 without consulting
    /// the expert again.
    pub descriptor: IntentDescriptor,
    /// Execution handler — `None` for plugin contributions whose host
    /// dispatcher hasn't been wired yet (Task 8 replaces these with the
    /// real handler; until then, the registry exposes a
    /// [`UnresolvedPluginIntent`] stub).
    pub expert: Arc<dyn IntentExpert>,
    /// Monotonic counter — newer contributions overwrite older ones
    /// for the same id, never the reverse.
    pub generation: u64,
    /// Trust level required to mount this contribution.
    pub trust: TrustLevel,
}

/// In-memory registry of all known intents (built-in + filesystem +
/// skill + expert + plugin). Thread-safe; clone freely — the inner
/// state is `Arc<RwLock<…>>`.
#[derive(Clone, Default)]
pub struct IntentRegistry {
    /// Backing store keyed by stable intent id.
    contributions: Arc<RwLock<HashMap<String, IntentContributionRecord>>>,
    /// Filesystem/bootstrap candidates that are currently shadowed by a
    /// higher-precedence contribution. Kept separately from the active map so
    /// removing the winner can restore the next candidate without rescanning
    /// every root.
    scoped: Arc<RwLock<HashMap<(String, String), ScopedContribution>>>,
    active_scoped: Arc<RwLock<HashMap<String, String>>>,
}

#[derive(Clone)]
struct ScopedContribution {
    record: IntentContributionRecord,
    priority: u32,
}

/// The registry is a `Send + Sync` map of `Arc<dyn IntentExpert>`; the
/// handlers themselves are not `Debug`, so the projection is over ids and
/// generations. Anything holding a registry (`NativeExpertExecutor`, host
/// `HostState`) can then be `Debug` without a blanket bound.
impl fmt::Debug for IntentRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .contributions
            .read()
            .map_err(|_| fmt::Error)?;
        let mut entries: Vec<(&str, u64)> = guard
            .iter()
            .map(|(id, record)| (id.as_str(), record.generation))
            .collect();
        entries.sort_unstable();
        formatter
            .debug_struct("IntentRegistry")
            .field("contributions", &entries)
            .finish()
    }
}

impl IntentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a legacy-style intent with default
    /// [`IntentSource::Builtin`], `generation: 0`, and
    /// [`TrustLevel::Trusted`]. Used by Task 6's built-ins.
    ///
    /// Same-id re-registration atomically **replaces** the old
    /// contribution.
    pub fn register(&self, expert: Arc<dyn IntentExpert>) -> IntentResult<()> {
        self.register_with_source(expert, IntentSource::Builtin)
    }

    /// Like [`IntentRegistry::register`] but with an explicit source
    /// label. Same-id re-registration atomically **replaces** the old
    /// contribution.
    pub fn register_with_source(
        &self,
        expert: Arc<dyn IntentExpert>,
        source: IntentSource,
    ) -> IntentResult<()> {
        let id = expert.id().to_owned();
        let descriptor = build_descriptor(expert.as_ref(), source, 0, TrustLevel::Trusted);
        let record = IntentContributionRecord {
            descriptor,
            expert,
            generation: 0,
            trust: TrustLevel::Trusted,
        };
        self.contributions.write().unwrap().insert(id, record);
        Ok(())
    }

    /// Register a full [`IntentContributionRecord`]. Used by the
    /// bootstrap pipeline (filesystem roots, skill/expert bundles,
    /// plugin descriptors).
    ///
    /// Semantics:
    /// - **Same id, higher generation** → atomic replacement. Old
    ///   `Arc` is dropped when this call returns.
    /// - **Same id, equal generation** → atomic replacement (treat as
    ///   "latest write wins" so watchers can re-publish without bumping
    ///   the counter).
    /// - **Same id, lower generation** → rejected with
    ///   [`IntentError::Invalid("stale generation")`]; existing record
    ///   untouched.
    pub fn register_contribution(&self, record: IntentContributionRecord) -> IntentResult<()> {
        let id = record.descriptor.intent_id.as_str().to_owned();
        let mut guard = self.contributions.write().unwrap();
        if let Some(existing) = guard.get(&id) {
            if record.generation < existing.generation {
                return Err(IntentError::Invalid(format!(
                    "stale generation: intent `{id}` already at generation {}, refusing {}",
                    existing.generation, record.generation
                )));
            }
        }
        guard.insert(id, record);
        Ok(())
    }

    /// Register a filesystem/bootstrap candidate, retaining it even when a
    /// higher-precedence contribution currently wins the id.
    pub fn register_scoped_contribution(
        &self,
        origin: String,
        priority: u32,
        record: IntentContributionRecord,
    ) -> IntentResult<bool> {
        let id = record.descriptor.intent_id.as_str().to_owned();
        self.scoped
            .write()
            .unwrap()
            .insert((id.clone(), origin.clone()), ScopedContribution { record, priority });

        let active = self.contribution(&id);
        let active_priority = active
            .as_ref()
            .map(|r| descriptor_priority(&r.descriptor))
            .unwrap_or(u32::MAX);
        if active_priority < priority {
            return Ok(false);
        }

        let best = self.best_scoped(&id);
        let Some((best_origin, best_record)) = best else { return Ok(false) };
        self.contributions
            .write()
            .unwrap()
            .insert(id.clone(), best_record);
        self.active_scoped.write().unwrap().insert(id, best_origin);
        Ok(true)
    }

    /// Remove one scoped candidate only if its origin and generation match,
    /// then restore the next highest-precedence candidate when necessary.
    pub fn remove_scoped_contribution(
        &self,
        id: &str,
        origin: &str,
        source: IntentSource,
        generation: u64,
    ) -> bool {
        let key = (id.to_owned(), origin.to_owned());
        let removed = self.scoped.write().unwrap().remove(&key);
        let Some(candidate) = removed else { return false };
        if candidate.record.generation != generation || candidate.record.descriptor.source != source {
            self.scoped.write().unwrap().insert(key, candidate);
            return false;
        }

        let is_active = self
            .active_scoped
            .read()
            .unwrap()
            .get(id)
            .map(|value| value == origin)
            .unwrap_or(false);
        if !is_active {
            return true;
        }

        if let Some((next_origin, next_record)) = self.best_scoped(id) {
            self.contributions
                .write()
                .unwrap()
                .insert(id.to_owned(), next_record);
            self.active_scoped
                .write()
                .unwrap()
                .insert(id.to_owned(), next_origin);
        } else {
            self.contributions.write().unwrap().remove(id);
            self.active_scoped.write().unwrap().remove(id);
        }
        true
    }

    fn best_scoped(&self, id: &str) -> Option<(String, IntentContributionRecord)> {
        self.scoped
            .read()
            .unwrap()
            .iter()
            .filter(|((candidate_id, _), _)| candidate_id == id)
            .min_by_key(|(_, candidate)| (candidate.priority, std::cmp::Reverse(candidate.record.generation)))
            .map(|((_, origin), candidate)| (origin.clone(), candidate.record.clone()))
    }

    /// Remove an intent. Returns the previous expert, if any.
    pub fn unregister(&self, id: &str) -> Option<Arc<dyn IntentExpert>> {
        self.contributions
            .write()
            .unwrap()
            .remove(id)
            .map(|record| record.expert)
    }

    /// Resolve an intent by id. Returns the registered expert (or
    /// `None` if absent).
    pub fn resolve(&self, id: &str) -> Option<Arc<dyn IntentExpert>> {
        self.contributions
            .read()
            .unwrap()
            .get(id)
            .map(|record| record.expert.clone())
    }

    /// Return the full contribution record for an id (descriptor +
    /// generation + trust). Used by bootstrap and host surfaces.
    pub fn contribution(&self, id: &str) -> Option<IntentContributionRecord> {
        self.contributions.read().unwrap().get(id).cloned()
    }

    /// All registered intent ids.
    pub fn ids(&self) -> Vec<String> {
        self.contributions.read().unwrap().keys().cloned().collect()
    }

    /// Project every registered contribution onto a wire descriptor,
    /// **sorted alphabetically by id** so consumers see a stable order.
    pub fn descriptors(&self) -> Vec<IntentDescriptor> {
        let guard = self.contributions.read().unwrap();
        let mut descriptors: Vec<IntentDescriptor> =
            guard.values().map(|r| r.descriptor.clone()).collect();
        descriptors.sort_by(|a, b| a.intent_id.as_str().cmp(b.intent_id.as_str()));
        descriptors
    }

    /// Iterate every contribution as `(id, record)` pairs.
    pub fn contributions(&self) -> Vec<(String, IntentContributionRecord)> {
        self.contributions
            .read()
            .unwrap()
            .iter()
            .map(|(id, record)| (id.clone(), record.clone()))
            .collect()
    }
}

fn descriptor_priority(descriptor: &IntentDescriptor) -> u32 {
    match descriptor.source {
        IntentSource::Builtin => 0,
        IntentSource::Filesystem => 2,
        IntentSource::Skill | IntentSource::Expert => 4,
        IntentSource::Plugin => 5,
    }
}

/// Helper — project a single expert onto the wire descriptor. Extracted
/// so the legacy [`IntentRegistry::register_with_source`] and the
/// bootstrap pipeline can share the projection logic.
fn build_descriptor(
    expert: &dyn IntentExpert,
    source: IntentSource,
    generation: u64,
    trust: TrustLevel,
) -> IntentDescriptor {
    use opencot_protocol::{IntentDescriptor, IntentId};

    IntentDescriptor {
        intent_id: IntentId::from(expert.id()),
        owner_plugin: PluginId::from("agent-core"),
        generation: PluginGeneration::new(generation),
        display_name: expert.name().to_owned(),
        description: expert.description().to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        output_schema: serde_json::json!({"type": "object"}),
        tags: Vec::new(),
        capabilities: Vec::new(),
        aliases: Vec::new(),
        category: None,
        loop_kind: Some(loop_kind_as_str(expert.loop_kind()).to_owned()),
        max_tool_iterations: Some(expert.max_tool_iterations().max(1)),
        termination_signal: None,
        source,
        trust: Some(trust),
        mount_scope: None,
    }
}

fn loop_kind_as_str(kind: crate::intent::expert::LoopKind) -> &'static str {
    use crate::intent::expert::LoopKind;
    match kind {
        LoopKind::Ask => "ask",
        LoopKind::Edit => "edit",
        LoopKind::Agent => "agent",
        LoopKind::Plan => "plan",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::expert::{IntentContext, IntentRequest, LoopKind};
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio_util::sync::CancellationToken;

    #[derive(Debug)]
    struct StubIntent {
        id: String,
        description: String,
        loop_kind: LoopKind,
        max_iter: u32,
        /// Counts Arc drops so we can verify atomic replacement.
        drop_count: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl IntentExpert for StubIntent {
        fn id(&self) -> &str {
            &self.id
        }
        fn name(&self) -> &str {
            &self.id
        }
        fn description(&self) -> &str {
            &self.description
        }
        fn system_prompt(&self) -> &str {
            "stub"
        }
        fn allowed_tools(&self) -> &[String] {
            &[]
        }
        fn max_tool_iterations(&self) -> u32 {
            self.max_iter
        }
        fn loop_kind(&self) -> LoopKind {
            self.loop_kind
        }
        async fn build_prompt(
            &self,
            base: crate::agent::types::LlmRequest,
            _req: &IntentRequest,
            _ctx: &IntentContext,
        ) -> IntentResult<crate::agent::types::LlmRequest> {
            Ok(base)
        }
    }

    impl Drop for StubIntent {
        fn drop(&mut self) {
            self.drop_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn stub(id: &str, counter: Arc<AtomicUsize>) -> Arc<dyn IntentExpert> {
        Arc::new(StubIntent {
            id: id.into(),
            description: "stub".into(),
            loop_kind: LoopKind::Ask,
            max_iter: 25,
            drop_count: counter,
        })
    }

    fn descriptor_for(id: &str, generation: u64) -> IntentDescriptor {
        IntentDescriptor {
            intent_id: opencot_protocol::IntentId::from(id.to_owned()),
            owner_plugin: PluginId::from("test"),
            generation: PluginGeneration::new(generation),
            display_name: id.into(),
            description: "stub".into(),
            input_schema: json!({"type": "object"}),
            output_schema: json!({"type": "object"}),
            source: IntentSource::Builtin,
            trust: Some(TrustLevel::Trusted),
            ..Default::default()
        }
    }

    fn record(
        id: &str,
        expert: Arc<dyn IntentExpert>,
        generation: u64,
    ) -> IntentContributionRecord {
        IntentContributionRecord {
            descriptor: descriptor_for(id, generation),
            expert,
            generation,
            trust: TrustLevel::Trusted,
        }
    }

    #[test]
    fn register_contribution_atomically_replaces_same_id() {
        let drop_a = Arc::new(AtomicUsize::new(0));
        let drop_b = Arc::new(AtomicUsize::new(0));
        let reg = IntentRegistry::new();
        reg.register_contribution(record("alpha", stub("alpha", drop_a.clone()), 1))
            .unwrap();
        // Re-register with same generation — old Arc must drop.
        reg.register_contribution(record("alpha", stub("alpha", drop_b.clone()), 1))
            .unwrap();
        assert_eq!(drop_a.load(Ordering::SeqCst), 1);
        assert_eq!(drop_b.load(Ordering::SeqCst), 0);
        // Resolved expert is the new one.
        let resolved = reg.resolve("alpha").unwrap();
        assert_eq!(resolved.id(), "alpha");
    }

    #[test]
    fn register_contribution_rejects_stale_generation() {
        let drop_a = Arc::new(AtomicUsize::new(0));
        let drop_b = Arc::new(AtomicUsize::new(0));
        let reg = IntentRegistry::new();
        reg.register_contribution(record("dup", stub("dup", drop_a.clone()), 5))
            .unwrap();
        let err = reg
            .register_contribution(record("dup", stub("dup", drop_b.clone()), 3))
            .unwrap_err();
        assert!(
            matches!(err, IntentError::Invalid(ref msg) if msg.contains("stale generation")),
            "expected stale generation error, got {err:?}"
        );
        // Original record survives — `drop_a` is still 0 (the gen=5
        // expert stays in the HashMap). `drop_b` increments exactly
        // once when the rejected gen=3 record is dropped on its way
        // out of `register_contribution`.
        assert_eq!(drop_a.load(Ordering::SeqCst), 0);
        assert_eq!(drop_b.load(Ordering::SeqCst), 1);
        let resolved = reg.resolve("dup").unwrap();
        assert_eq!(resolved.id(), "dup");
    }

    #[test]
    fn descriptors_returns_alphabetically_sorted_list() {
        let reg = IntentRegistry::new();
        // Insert in non-alphabetical order.
        for id in ["zeta", "alpha", "mu", "beta"] {
            reg.register_contribution(record(id, stub(id, Arc::new(AtomicUsize::new(0))), 1))
                .unwrap();
        }
        let ids: Vec<String> = reg
            .descriptors()
            .into_iter()
            .map(|d| d.intent_id.as_str().to_owned())
            .collect();
        assert_eq!(ids, vec!["alpha", "beta", "mu", "zeta"]);
    }

    #[test]
    fn unregister_returns_removed_expert() {
        let drop_a = Arc::new(AtomicUsize::new(0));
        let reg = IntentRegistry::new();
        reg.register_contribution(record("temp", stub("temp", drop_a.clone()), 1))
            .unwrap();
        let removed = reg.unregister("temp");
        assert!(removed.is_some());
        assert_eq!(removed.unwrap().id(), "temp");
        assert!(reg.resolve("temp").is_none());
    }

    #[test]
    fn contribution_returns_full_record() {
        let reg = IntentRegistry::new();
        reg.register_contribution(record(
            "withmeta",
            stub("withmeta", Arc::new(AtomicUsize::new(0))),
            7,
        ))
        .unwrap();
        let record = reg.contribution("withmeta").unwrap();
        assert_eq!(record.generation, 7);
        assert_eq!(record.trust, TrustLevel::Trusted);
        assert_eq!(record.descriptor.intent_id.as_str(), "withmeta");
        assert_eq!(record.descriptor.generation.value(), 7);
    }

    #[test]
    fn ids_returns_every_registered_intent() {
        let reg = IntentRegistry::new();
        reg.register_contribution(record("a", stub("a", Arc::new(AtomicUsize::new(0))), 1))
            .unwrap();
        reg.register_contribution(record("b", stub("b", Arc::new(AtomicUsize::new(0))), 1))
            .unwrap();
        let mut ids = reg.ids();
        ids.sort();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn legacy_register_uses_default_trust_and_generation_zero() {
        let reg = IntentRegistry::new();
        reg.register(stub("builtin", Arc::new(AtomicUsize::new(0))))
            .unwrap();
        let record = reg.contribution("builtin").unwrap();
        assert_eq!(record.generation, 0);
        assert_eq!(record.trust, TrustLevel::Trusted);
        assert_eq!(record.descriptor.source, IntentSource::Builtin);
        assert_eq!(record.descriptor.generation.value(), 0);
    }

    #[tokio::test]
    async fn build_prompt_round_trip_via_resolve() {
        // Smoke-test that `resolve` returns an Arc<dyn IntentExpert>
        // that still works against the agent loop's contract.
        let reg = IntentRegistry::new();
        reg.register(stub("demo", Arc::new(AtomicUsize::new(0))))
            .unwrap();
        let expert = reg.resolve("demo").unwrap();
        let ctx = IntentContext {
            cancel: CancellationToken::new(),
        };
        let out = expert
            .build_prompt(
                crate::agent::types::LlmRequest {
                    session_id: opencot_protocol::SessionId::new("s"),
                    lane_id: opencot_protocol::LaneId::new("l"),
                    run_id: opencot_protocol::RunId::new("r"),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    model: None,
                    settings: crate::agent::types::AgentRunSettings::default(),
                },
                &IntentRequest {
                    inputs: json!({}),
                    current_turn: Some("hi".into()),
                },
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out.session_id.as_str(), "s");
    }
}
