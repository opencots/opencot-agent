// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use super::types::Credential;
use crate::error::LlmError;
use super::store::{CredentialStore, CredentialInfo};
use async_trait::async_trait;
use std::path::PathBuf;
use tokio::fs;

#[derive(Clone)]
pub struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    pub fn new<P: Into<PathBuf>>(path: P) -> Self {
        Self { path: path.into() }
    }
}

#[async_trait]
impl CredentialStore for FileCredentialStore {
    async fn read(&self, provider_id: &str) -> Result<Option<Credential>, LlmError> {
        let data = fs::read_to_string(&self.path).await.map_err(|e| LlmError::Io(e.to_string()))?;
        let all: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&data).unwrap_or_default();
        if let Some(v) = all.get(provider_id) {
            let cred: Credential = serde_json::from_value(v.clone()).map_err(|e| LlmError::Serialization(e.to_string()))?;
            Ok(Some(cred))
        } else {
            Ok(None)
        }
    }
    async fn set(&self, provider_id: &str, credential: Credential) -> Result<(), LlmError> {
        let mut data = match fs::read_to_string(&self.path).await {
            Ok(s) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&s).unwrap_or_default(),
            Err(_) => serde_json::Map::new(),
        };
        data.insert(provider_id.to_string(), serde_json::to_value(&credential).map_err(|e| LlmError::Serialization(e.to_string()))?);
        let json = serde_json::to_string_pretty(&data).map_err(|e| LlmError::Serialization(e.to_string()))?;
        fs::write(&self.path, json).await.map_err(|e| LlmError::Io(e.to_string()))?;
        Ok(())
    }
    async fn list(&self) -> Result<Vec<CredentialInfo>, LlmError> {
        Ok(vec![])
    }
    async fn delete(&self, provider_id: &str) -> Result<(), LlmError> {
        let mut data = match fs::read_to_string(&self.path).await {
            Ok(s) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&s).unwrap_or_default(),
            Err(_) => return Ok(()),
        };
        data.remove(provider_id);
        let json = serde_json::to_string_pretty(&data).map_err(|e| LlmError::Serialization(e.to_string()))?;
        fs::write(&self.path, json).await.map_err(|e| LlmError::Io(e.to_string()))?;
        Ok(())
    }
}
