// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::types::{Api, Model};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelStoreEntry {
    pub models: Vec<Model>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

#[async_trait]
pub trait ModelStore: Send + Sync {
    async fn read(&self, provider_id: &str) -> Result<Option<ModelStoreEntry>, LlmError>;
    async fn write(&self, provider_id: &str, entry: ModelStoreEntry) -> Result<(), LlmError>;
    async fn delete(&self, provider_id: &str) -> Result<(), LlmError>;
}

#[derive(Clone, Default)]
pub struct InMemoryModelStore {
    entries: Arc<RwLock<BTreeMap<String, ModelStoreEntry>>>,
}

#[async_trait]
impl ModelStore for InMemoryModelStore {
    async fn read(&self, provider_id: &str) -> Result<Option<ModelStoreEntry>, LlmError> {
        Ok(self.entries.read().await.get(provider_id).cloned())
    }

    async fn write(&self, provider_id: &str, entry: ModelStoreEntry) -> Result<(), LlmError> {
        if entry
            .models
            .iter()
            .any(|model| model.provider != provider_id)
        {
            return Err(LlmError::InvalidRequest(format!(
                "model store entry contains a model for another provider: {provider_id}"
            )));
        }
        self.entries
            .write()
            .await
            .insert(provider_id.to_string(), entry);
        Ok(())
    }

    async fn delete(&self, provider_id: &str) -> Result<(), LlmError> {
        self.entries.write().await.remove(provider_id);
        Ok(())
    }
}

impl ModelStoreEntry {
    pub fn new(models: Vec<Model>) -> Self {
        Self {
            models,
            last_modified: None,
            checked_at: None,
            etag: None,
        }
    }

    pub fn api_ids(&self) -> Vec<Api> {
        self.models.iter().map(|model| model.api.clone()).collect()
    }
}
