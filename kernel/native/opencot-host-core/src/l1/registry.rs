// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use opencot_protocol::{
    hooks::HookDescriptor, intents::IntentDescriptor, registry::RegistrySnapshot, HookId, IntentId,
    ProtocolError, ProtocolResult,
};
use opencot_tool_broker::ToolBroker;

use crate::adapters::{ProviderRegistry, SharedHostState};

use super::hash::{snapshot_hash, sort_collections};

/// Projects the existing runtime sources without owning a second broker or
/// provider registry. All source guards are dropped before validation or I/O.
pub struct RegistryService {
    state: SharedHostState,
    broker: Arc<ToolBroker>,
    providers: Arc<ProviderRegistry>,
    intents: RwLock<BTreeMap<IntentId, IntentDescriptor>>,
    hooks: RwLock<BTreeMap<HookId, HookDescriptor>>,
    cache: RwLock<Option<RegistrySnapshot>>,
    // Serializes publication, so concurrent rebuilds cannot reorder DB/cache.
    publication: Mutex<()>,
}

impl RegistryService {
    pub fn new(
        state: SharedHostState,
        broker: Arc<ToolBroker>,
        providers: Arc<ProviderRegistry>,
    ) -> Self {
        Self {
            state,
            broker,
            providers,
            intents: RwLock::new(BTreeMap::new()),
            hooks: RwLock::new(BTreeMap::new()),
            cache: RwLock::new(None),
            publication: Mutex::new(()),
        }
    }

    /// Rebuild and validate before atomically replacing the persisted singleton.
    /// Lock order: publication -> individual source locks (released), DB
    /// (released), cache. DB and source/cache guards never overlap.
    pub fn snapshot(&self) -> ProtocolResult<RegistrySnapshot> {
        let _publication = self
            .publication
            .lock()
            .map_err(|_| ProtocolError::internal("registry publication unavailable"))?;
        let snapshot = self.build_snapshot()?;
        // Detect poison before committing, without holding the cache during I/O.
        drop(
            self.cache
                .read()
                .map_err(|_| ProtocolError::internal("registry cache unavailable"))?,
        );
        self.persist_snapshot(&snapshot)?;
        // No user code runs while holding this guard. Publication excludes every
        // other writer; poison cannot arise between preflight and assignment.
        *self
            .cache
            .write()
            .map_err(|_| ProtocolError::internal("registry cache unavailable"))? =
            Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Last successfully published snapshot, including after a failed rebuild.
    pub fn cached_snapshot(&self) -> ProtocolResult<Option<RegistrySnapshot>> {
        let _publication = self
            .publication
            .lock()
            .map_err(|_| ProtocolError::internal("registry publication unavailable"))?;
        Ok(self
            .cache
            .read()
            .map_err(|_| ProtocolError::internal("registry cache unavailable"))?
            .clone())
    }

    /// Insert / replace an intent descriptor in the L1 projection.
    ///
    /// **Projection only.** This entry point stores the descriptor so
    /// the wire can surface it via `intent.list` / `registry.snapshot`;
    /// it does NOT register an execution handler. The execution
    /// registry is [`opencot_agent_core::intent::IntentRegistry`] in
    /// agent-core, which holds the `Arc<dyn IntentExpert>` instances
    /// the agent loop dispatches.
    ///
    /// Callers (the stdio bootstrap pipeline, the hot-reload watcher)
    /// are expected to validate the descriptor before passing it
    /// here; `validate()` is invoked again as a safety net.
    pub fn upsert_intent(&self, descriptor: IntentDescriptor) -> ProtocolResult<()> {
        descriptor.validate()?;
        self.intents
            .write()
            .map_err(|_| ProtocolError::internal("intent registry unavailable"))?
            .insert(descriptor.intent_id.clone(), descriptor);
        Ok(())
    }

    /// Remove an intent descriptor from the L1 projection. Returns
    /// `true` if a descriptor was removed. Pure projection; the
    /// agent-core execution registry is untouched by this call.
    pub fn remove_intent(&self, intent_id: &IntentId) -> bool {
        self.intents
            .write()
            .map_err(|_| ProtocolError::internal("intent registry unavailable"))
            .ok()
            .map(|mut intents| intents.remove(intent_id).is_some())
            .unwrap_or(false)
    }

    /// Clear all intent descriptors from the L1 projection. Used by
    /// the bootstrap pipeline before re-projecting every contribution
    /// from the agent-core registry.
    pub fn clear_intents(&self) {
        if let Ok(mut intents) = self.intents.write() {
            intents.clear();
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "internal hook contributions are deferred")
    )]
    pub(crate) fn upsert_hook(&self, descriptor: HookDescriptor) -> ProtocolResult<()> {
        descriptor.validate()?;
        self.hooks
            .write()
            .map_err(|_| ProtocolError::internal("hook registry unavailable"))?
            .insert(descriptor.hook_id.clone(), descriptor);
        Ok(())
    }

    fn build_snapshot(&self) -> ProtocolResult<RegistrySnapshot> {
        let intents = self
            .intents
            .read()
            .map_err(|_| ProtocolError::internal("intent registry unavailable"))?
            .values()
            .cloned()
            .collect();
        let hooks = self
            .hooks
            .read()
            .map_err(|_| ProtocolError::internal("hook registry unavailable"))?
            .values()
            .cloned()
            .collect();
        let definitions = self.broker.list();
        let providers = self.providers.snapshot();
        // All source guards have been released before conversion/hash/validation.
        let tools = definitions
            .iter()
            .map(|definition| {
                definition.to_descriptor().map_err(|_| {
                    ProtocolError::invalid_request("tool cannot be represented as an L1 descriptor")
                })
            })
            .collect::<ProtocolResult<Vec<_>>>()?;
        let endpoints = providers
            .iter()
            .map(|record| record.to_endpoint_descriptor())
            .collect::<ProtocolResult<Vec<_>>>()?;
        let mut snapshot = RegistrySnapshot {
            intents,
            tools,
            endpoints,
            hooks,
            ..RegistrySnapshot::empty(crate::now_ms(), "pending")
        };
        sort_collections(&mut snapshot);
        snapshot.hash = snapshot_hash(&snapshot)?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    fn persist_snapshot(&self, snapshot: &RegistrySnapshot) -> ProtocolResult<()> {
        let serialized = serde_json::to_string(snapshot)
            .map_err(|_| ProtocolError::internal("registry serialization failed"))?;
        let state = self
            .state
            .lock()
            .map_err(|_| ProtocolError::internal("registry storage unavailable"))?;
        state.runtime.execute(
            "INSERT INTO l1_registry_snapshots (singleton_id, captured_at_ms, hash, snapshot_json)
             VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(singleton_id) DO UPDATE SET captured_at_ms=excluded.captured_at_ms,
                 hash=excluded.hash, snapshot_json=excluded.snapshot_json",
            rusqlite::params![snapshot.capture_time_ms, snapshot.hash, serialized],
        ).map_err(|_| ProtocolError::internal("registry snapshot persistence failed"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HostState;

    fn fixture() -> RegistrySnapshot {
        serde_json::from_str(include_str!(
            "../../../opencot-protocol/tests/fixtures/v2/registry-snapshot.json"
        ))
        .unwrap()
    }

    #[test]
    fn internal_contributions_are_validated_before_replacing_and_reach_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(Mutex::new(
            HostState::open(dir.path().join("host.sqlite")).unwrap(),
        ));
        let broker = Arc::new(ToolBroker::new());
        let providers = Arc::new(ProviderRegistry::new());
        let service = RegistryService::new(state.clone(), broker.clone(), providers.clone());
        let fixture = fixture();
        let intent = fixture.intents[0].clone();
        let hook = fixture.hooks[0].clone();
        service.upsert_intent(intent.clone()).unwrap();
        service.upsert_hook(hook.clone()).unwrap();
        broker
            .register(opencot_tool_broker::ToolDefinition::native(
                "read",
                "Read",
                serde_json::json!({}),
                opencot_tool_broker::ToolCapability::Read,
            ))
            .unwrap();
        providers.register(
            crate::adapters::ProviderRecord::from_rpc(
                &serde_json::json!({"id":"provider-1", "vendorKey":"vendor"}),
            )
            .unwrap(),
        );
        let previous = service.snapshot().unwrap();
        assert_eq!(previous.intents, std::slice::from_ref(&intent));
        assert_eq!(previous.hooks, std::slice::from_ref(&hook));
        assert_eq!(previous.tools.len(), 1);
        assert_eq!(previous.endpoints.len(), 1);
        let mut invalid = intent;
        invalid.input_schema = serde_json::Value::Null;
        assert!(service.upsert_intent(invalid).is_err());
        let mut invalid = hook;
        invalid.display_name.clear();
        assert!(service.upsert_hook(invalid).is_err());
        assert_eq!(service.cached_snapshot().unwrap(), Some(previous.clone()));
        assert_eq!(service.snapshot().unwrap().hash, previous.hash);
        let state = state.lock().unwrap();
        let persisted: String = state
            .runtime
            .query_row(
                "SELECT snapshot_json FROM l1_registry_snapshots WHERE singleton_id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<RegistrySnapshot>(&persisted)
                .unwrap()
                .hash,
            previous.hash
        );
    }

    #[test]
    fn source_build_and_persistence_do_not_overlap_database_and_map_locks() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(Mutex::new(
            HostState::open(dir.path().join("host.sqlite")).unwrap(),
        ));
        let service = RegistryService::new(
            state.clone(),
            Arc::new(ToolBroker::new()),
            Arc::new(ProviderRegistry::new()),
        );
        // A build must be possible while the caller holds the DB and cache.
        let database = state.lock().unwrap();
        let cache = service.cache.write().unwrap();
        let snapshot = service.build_snapshot().unwrap();
        drop(cache);
        drop(database);
        // Persisting a prepared value cannot reacquire contribution map locks.
        let intents = service.intents.write().unwrap();
        let hooks = service.hooks.write().unwrap();
        service.persist_snapshot(&snapshot).unwrap();
        drop(hooks);
        drop(intents);
        service.snapshot().unwrap();
    }
}
