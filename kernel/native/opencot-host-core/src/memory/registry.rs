// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use async_trait::async_trait;
use opencot_protocol::{PluginGeneration, TrustLevel, TrustPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCapability {
    Search,
    Store,
    Delete,
    Health,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDescriptor {
    pub id: String,
    pub provider: String,
    pub capabilities: Vec<MemoryCapability>,
    pub trust: TrustLevel,
    pub generation: PluginGeneration,
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MemorySearchRequest {
    pub query: String,
    pub scope_type: Option<String>,
    pub scope_id: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, Default)]
pub struct MemorySearchResult {
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryStoreRequest {
    pub content: String,
    pub scope_type: Option<String>,
    pub scope_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryStoreResult {
    pub reference: Value,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryDeleteRequest {
    pub reference: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryHealth {
    Healthy,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    InvalidRequest(String),
    Unavailable(String),
    PermissionDenied,
    Cancelled,
    Backend(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(message) => write!(formatter, "invalid memory request: {message}"),
            Self::Unavailable(message) => {
                write!(formatter, "memory provider unavailable: {message}")
            }
            Self::PermissionDenied => formatter.write_str("memory permission denied"),
            Self::Cancelled => formatter.write_str("memory operation cancelled"),
            Self::Backend(message) => write!(formatter, "memory backend error: {message}"),
        }
    }
}

impl std::error::Error for MemoryError {}

#[async_trait]
pub trait MemoryBridge: Send + Sync {
    async fn search(
        &self,
        request: MemorySearchRequest,
        cancel: CancellationToken,
    ) -> Result<MemorySearchResult, MemoryError>;

    async fn store(
        &self,
        request: MemoryStoreRequest,
        cancel: CancellationToken,
    ) -> Result<MemoryStoreResult, MemoryError>;

    async fn delete(
        &self,
        request: MemoryDeleteRequest,
        cancel: CancellationToken,
    ) -> Result<MemoryDeleteResult, MemoryError>;

    async fn health(&self, cancel: CancellationToken) -> Result<MemoryHealth, MemoryError>;
}

pub trait MemoryBridgeFactory: Send + Sync {
    fn provider_type(&self) -> &str;

    fn create(&self, descriptor: &MemoryDescriptor) -> Result<Arc<dyn MemoryBridge>, MemoryError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryFactoryError {
    InvalidProviderType,
    DuplicateProviderType(String),
    UnknownProvider { provider: String },
    ProviderMismatch { expected: String, actual: String },
    Build(MemoryError),
}

impl fmt::Display for MemoryFactoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProviderType => {
                formatter.write_str("memory provider type must not be empty")
            }
            Self::DuplicateProviderType(provider) => {
                write!(
                    formatter,
                    "memory provider factory already registered: {provider}"
                )
            }
            Self::UnknownProvider { provider } => {
                write!(formatter, "unknown memory provider type: {provider}")
            }
            Self::ProviderMismatch { expected, actual } => write!(
                formatter,
                "memory factory provider mismatch: expected {expected}, got {actual}"
            ),
            Self::Build(error) => write!(formatter, "failed to create memory provider: {error}"),
        }
    }
}

impl std::error::Error for MemoryFactoryError {}

#[derive(Clone, Default)]
pub struct MemoryFactoryRegistry {
    factories: Arc<RwLock<BTreeMap<String, Arc<dyn MemoryBridgeFactory>>>>,
}

impl MemoryFactoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        factory: Arc<dyn MemoryBridgeFactory>,
    ) -> Result<(), MemoryFactoryError> {
        let provider = factory.provider_type().trim().to_owned();
        if provider.is_empty() {
            return Err(MemoryFactoryError::InvalidProviderType);
        }
        let mut factories = self
            .factories
            .write()
            .expect("memory factory registry poisoned");
        if factories.contains_key(&provider) {
            return Err(MemoryFactoryError::DuplicateProviderType(provider));
        }
        factories.insert(provider, factory);
        Ok(())
    }

    pub fn create(
        &self,
        descriptor: &MemoryDescriptor,
    ) -> Result<Arc<dyn MemoryBridge>, MemoryFactoryError> {
        let factories = self
            .factories
            .read()
            .expect("memory factory registry poisoned");
        let factory = factories.get(&descriptor.provider).ok_or_else(|| {
            MemoryFactoryError::UnknownProvider {
                provider: descriptor.provider.clone(),
            }
        })?;
        if factory.provider_type() != descriptor.provider {
            return Err(MemoryFactoryError::ProviderMismatch {
                expected: descriptor.provider.clone(),
                actual: factory.provider_type().to_owned(),
            });
        }
        factory
            .create(descriptor)
            .map_err(MemoryFactoryError::Build)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryRegistryError {
    InvalidId,
    Duplicate(String),
    Unknown(String),
    StaleGeneration {
        id: String,
        expected: PluginGeneration,
        actual: PluginGeneration,
    },
    Inactive {
        id: String,
        generation: PluginGeneration,
    },
    TrustDenied {
        id: String,
        trust: TrustLevel,
    },
}

impl fmt::Display for MemoryRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId => formatter.write_str("memory provider id must not be empty"),
            Self::Duplicate(id) => write!(formatter, "memory provider already registered: {id}"),
            Self::Unknown(id) => write!(formatter, "unknown memory provider: {id}"),
            Self::StaleGeneration { id, expected, actual } => write!(
                formatter,
                "stale memory provider generation for {id}: expected at least {expected}, got {actual}"
            ),
            Self::Inactive { id, generation } => {
                write!(formatter, "memory provider {id} generation {generation} is inactive")
            }
            Self::TrustDenied { id, trust } => {
                write!(formatter, "memory provider {id} trust level {trust:?} is not allowed")
            }
        }
    }
}

impl std::error::Error for MemoryRegistryError {}

pub struct RegisteredMemoryBridge {
    pub descriptor: MemoryDescriptor,
    pub bridge: Arc<dyn MemoryBridge>,
}

#[derive(Clone, Default)]
pub struct MemoryRegistry {
    entries: Arc<RwLock<BTreeMap<String, Arc<RegisteredMemoryBridge>>>>,
}

impl MemoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        mut descriptor: MemoryDescriptor,
        bridge: Arc<dyn MemoryBridge>,
    ) -> Result<(), MemoryRegistryError> {
        validate_descriptor(&descriptor)?;
        descriptor.active = true;
        let mut entries = self.entries.write().expect("memory registry poisoned");
        if let Some(existing) = entries.get(&descriptor.id) {
            if descriptor.generation < existing.descriptor.generation {
                return Err(MemoryRegistryError::StaleGeneration {
                    id: descriptor.id,
                    expected: existing.descriptor.generation,
                    actual: descriptor.generation,
                });
            }
            return Err(MemoryRegistryError::Duplicate(descriptor.id));
        }
        entries.insert(
            descriptor.id.clone(),
            Arc::new(RegisteredMemoryBridge { descriptor, bridge }),
        );
        Ok(())
    }

    pub fn replace_generation(
        &self,
        mut descriptor: MemoryDescriptor,
        bridge: Arc<dyn MemoryBridge>,
    ) -> Result<(), MemoryRegistryError> {
        validate_descriptor(&descriptor)?;
        descriptor.active = true;
        let mut entries = self.entries.write().expect("memory registry poisoned");
        if let Some(existing) = entries.get(&descriptor.id) {
            if descriptor.generation <= existing.descriptor.generation {
                return Err(MemoryRegistryError::StaleGeneration {
                    id: descriptor.id,
                    expected: PluginGeneration::new(existing.descriptor.generation.value() + 1),
                    actual: descriptor.generation,
                });
            }
        }
        entries.insert(
            descriptor.id.clone(),
            Arc::new(RegisteredMemoryBridge { descriptor, bridge }),
        );
        Ok(())
    }

    pub fn unregister(
        &self,
        id: &str,
        generation: PluginGeneration,
    ) -> Result<(), MemoryRegistryError> {
        let mut entries = self.entries.write().expect("memory registry poisoned");
        let existing = entries
            .get(id)
            .ok_or_else(|| MemoryRegistryError::Unknown(id.to_owned()))?;
        if existing.descriptor.generation != generation {
            return Err(MemoryRegistryError::StaleGeneration {
                id: id.to_owned(),
                expected: existing.descriptor.generation,
                actual: generation,
            });
        }
        let mut descriptor = existing.descriptor.clone();
        descriptor.active = false;
        let bridge = Arc::clone(&existing.bridge);
        entries.insert(
            id.to_owned(),
            Arc::new(RegisteredMemoryBridge { descriptor, bridge }),
        );
        Ok(())
    }

    pub fn resolve(&self, id: &str) -> Result<Arc<RegisteredMemoryBridge>, MemoryRegistryError> {
        let entries = self.entries.read().expect("memory registry poisoned");
        let entry = entries
            .get(id)
            .ok_or_else(|| MemoryRegistryError::Unknown(id.to_owned()))?;
        if !entry.descriptor.active {
            return Err(MemoryRegistryError::Inactive {
                id: id.to_owned(),
                generation: entry.descriptor.generation,
            });
        }
        Ok(Arc::clone(entry))
    }

    pub fn list(&self) -> Vec<Arc<RegisteredMemoryBridge>> {
        self.entries
            .read()
            .expect("memory registry poisoned")
            .values()
            .filter(|entry| entry.descriptor.active)
            .cloned()
            .collect()
    }

    pub fn check_generation(
        &self,
        id: &str,
        generation: PluginGeneration,
    ) -> Result<(), MemoryRegistryError> {
        let entry = self.resolve(id)?;
        if entry.descriptor.generation != generation {
            return Err(MemoryRegistryError::StaleGeneration {
                id: id.to_owned(),
                expected: entry.descriptor.generation,
                actual: generation,
            });
        }
        Ok(())
    }

    pub fn resolve_with_policy(
        &self,
        id: &str,
        policy: &TrustPolicy,
    ) -> Result<Arc<RegisteredMemoryBridge>, MemoryRegistryError> {
        let entry = self.resolve(id)?;
        if !policy.allows(entry.descriptor.trust, policy.default_trust) {
            return Err(MemoryRegistryError::TrustDenied {
                id: id.to_owned(),
                trust: entry.descriptor.trust,
            });
        }
        Ok(entry)
    }
}

fn validate_descriptor(descriptor: &MemoryDescriptor) -> Result<(), MemoryRegistryError> {
    if descriptor.id.trim().is_empty() || descriptor.provider.trim().is_empty() {
        return Err(MemoryRegistryError::InvalidId);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use opencot_protocol::{PluginGeneration, TrustLevel};
    use serde_json::json;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    struct TestBridge;

    #[async_trait]
    impl MemoryBridge for TestBridge {
        async fn search(
            &self,
            _request: MemorySearchRequest,
            _cancel: CancellationToken,
        ) -> Result<MemorySearchResult, MemoryError> {
            Ok(MemorySearchResult { items: vec![] })
        }

        async fn store(
            &self,
            _request: MemoryStoreRequest,
            _cancel: CancellationToken,
        ) -> Result<MemoryStoreResult, MemoryError> {
            Ok(MemoryStoreResult {
                reference: json!({}),
            })
        }

        async fn delete(
            &self,
            _request: MemoryDeleteRequest,
            _cancel: CancellationToken,
        ) -> Result<MemoryDeleteResult, MemoryError> {
            Ok(MemoryDeleteResult { deleted: false })
        }

        async fn health(&self, _cancel: CancellationToken) -> Result<MemoryHealth, MemoryError> {
            Ok(MemoryHealth::Healthy)
        }
    }

    fn descriptor(id: &str, generation: u64) -> MemoryDescriptor {
        MemoryDescriptor {
            id: id.into(),
            provider: "test".into(),
            capabilities: vec![MemoryCapability::Search, MemoryCapability::Store],
            trust: TrustLevel::Trusted,
            generation: PluginGeneration::new(generation),
            active: true,
        }
    }

    #[test]
    fn registers_and_resolves_bridge_by_id() {
        let registry = MemoryRegistry::new();
        registry
            .register(descriptor("sqlite", 1), Arc::new(TestBridge))
            .unwrap();

        let registered = registry.resolve("sqlite").unwrap();
        assert_eq!(registered.descriptor.id, "sqlite");
        assert_eq!(registered.descriptor.generation, PluginGeneration::new(1));
    }

    #[test]
    fn rejects_stale_generation_and_replaces_new_generation_atomically() {
        let registry = MemoryRegistry::new();
        registry
            .register(descriptor("openviking", 2), Arc::new(TestBridge))
            .unwrap();

        let stale = registry.register(descriptor("openviking", 1), Arc::new(TestBridge));
        assert!(matches!(
            stale,
            Err(MemoryRegistryError::StaleGeneration { .. })
        ));

        registry
            .replace_generation(descriptor("openviking", 3), Arc::new(TestBridge))
            .unwrap();
        assert_eq!(
            registry
                .resolve("openviking")
                .unwrap()
                .descriptor
                .generation,
            PluginGeneration::new(3)
        );
    }

    #[test]
    fn unregister_requires_current_generation_and_marks_bridge_inactive() {
        let registry = MemoryRegistry::new();
        registry
            .register(descriptor("sqlite", 4), Arc::new(TestBridge))
            .unwrap();

        let stale = registry.unregister("sqlite", PluginGeneration::new(3));
        assert!(matches!(
            stale,
            Err(MemoryRegistryError::StaleGeneration { .. })
        ));

        registry
            .unregister("sqlite", PluginGeneration::new(4))
            .unwrap();
        assert!(matches!(
            registry.resolve("sqlite"),
            Err(MemoryRegistryError::Inactive { .. })
        ));
    }

    #[test]
    fn list_is_sorted_by_id_and_hides_inactive_entries() {
        let registry = MemoryRegistry::new();
        registry
            .register(descriptor("zeta", 1), Arc::new(TestBridge))
            .unwrap();
        registry
            .register(descriptor("alpha", 1), Arc::new(TestBridge))
            .unwrap();
        registry
            .register(descriptor("middle", 1), Arc::new(TestBridge))
            .unwrap();
        registry
            .unregister("middle", PluginGeneration::new(1))
            .unwrap();

        let ids = registry
            .list()
            .into_iter()
            .map(|entry| entry.descriptor.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["alpha", "zeta"]);
    }

    #[test]
    fn policy_aware_resolution_rejects_untrusted_provider() {
        let registry = MemoryRegistry::new();
        let mut provider = descriptor("remote", 1);
        provider.trust = TrustLevel::Untrusted;
        registry.register(provider, Arc::new(TestBridge)).unwrap();

        assert!(matches!(
            registry.resolve_with_policy("remote", &TrustPolicy::default()),
            Err(MemoryRegistryError::TrustDenied { .. })
        ));
    }

    struct TestFactory;

    impl MemoryBridgeFactory for TestFactory {
        fn provider_type(&self) -> &str {
            "test"
        }

        fn create(
            &self,
            _descriptor: &MemoryDescriptor,
        ) -> Result<Arc<dyn MemoryBridge>, MemoryError> {
            Ok(Arc::new(TestBridge))
        }
    }

    #[tokio::test]
    async fn factory_registry_creates_bridge_by_provider_type() {
        let factories = MemoryFactoryRegistry::new();
        factories.register(Arc::new(TestFactory)).unwrap();

        let bridge = factories
            .create(&descriptor("test-1", 1))
            .expect("factory should create a bridge");
        let result = bridge
            .health(CancellationToken::new())
            .await
            .expect("bridge health should work");
        assert_eq!(result, MemoryHealth::Healthy);
    }

    #[test]
    fn factory_registry_rejects_unknown_provider_type() {
        let factories = MemoryFactoryRegistry::new();
        let error = match factories.create(&descriptor("missing", 1)) {
            Ok(_) => panic!("unknown provider type must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, MemoryFactoryError::UnknownProvider { .. }));
    }
}
