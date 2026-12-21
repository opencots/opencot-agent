// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use super::types::Credential;
use crate::error::LlmError;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialInfo {
    pub provider_id: String,
    pub kind: &'static str,
}

#[async_trait]
pub trait CredentialStore: Send + Sync {
    async fn read(&self, provider_id: &str) -> Result<Option<Credential>, LlmError>;
    async fn set(&self, provider_id: &str, credential: Credential) -> Result<(), LlmError>;
    async fn list(&self) -> Result<Vec<CredentialInfo>, LlmError>;
    async fn delete(&self, provider_id: &str) -> Result<(), LlmError>;
}

#[derive(Clone, Default)]
pub struct InMemoryCredentialStore {
    credentials: Arc<RwLock<BTreeMap<String, Credential>>>,
}

#[async_trait]
impl CredentialStore for InMemoryCredentialStore {
    async fn read(&self, provider_id: &str) -> Result<Option<Credential>, LlmError> {
        Ok(self.credentials.read().await.get(provider_id).cloned())
    }

    async fn set(&self, provider_id: &str, credential: Credential) -> Result<(), LlmError> {
        self.credentials
            .write()
            .await
            .insert(provider_id.to_string(), credential);
        Ok(())
    }

    async fn list(&self) -> Result<Vec<CredentialInfo>, LlmError> {
        Ok(self
            .credentials
            .read()
            .await
            .iter()
            .map(|(provider_id, credential)| CredentialInfo {
                provider_id: provider_id.clone(),
                kind: match credential {
                    Credential::ApiKey { .. } => "api_key",
                    Credential::OAuth { .. } => "oauth",
                },
            })
            .collect())
    }

    async fn delete(&self, provider_id: &str) -> Result<(), LlmError> {
        self.credentials.write().await.remove(provider_id);
        Ok(())
    }
}
