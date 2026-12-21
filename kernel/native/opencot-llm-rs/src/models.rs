// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::types::Model;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderMetadata {
    pub id: String,
    pub name: String,
    pub base_url: Option<String>,
    pub apis: Vec<String>,
    pub auth: AuthPolicy,
}

struct ProviderEntry {
    metadata: ProviderMetadata,
    models: Vec<Model>,
}

#[derive(Default)]
pub struct ModelRegistry {
    order: Vec<String>,
    providers: HashMap<String, ProviderEntry>,
}

impl ModelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        metadata: ProviderMetadata,
        models: Vec<Model>,
    ) -> Result<(), LlmError> {
        let mut seen = HashMap::new();
        for model in &models {
            if model.provider != metadata.id {
                return Err(LlmError::InvalidRequest(format!(
                    "model \"{}\" belongs to provider \"{}\", expected \"{}\"",
                    model.id, model.provider, metadata.id
                )));
            }
            if seen.insert(model.id.clone(), ()).is_some() {
                return Err(LlmError::InvalidRequest(format!(
                    "duplicate model id \"{}\" for provider \"{}\"",
                    model.id, metadata.id
                )));
            }
        }

        if !self.providers.contains_key(&metadata.id) {
            self.order.push(metadata.id.clone());
        }
        let provider_id = metadata.id.clone();
        self.providers
            .insert(provider_id, ProviderEntry { metadata, models });
        Ok(())
    }

    pub fn get_provider(&self, id: &str) -> Option<&ProviderMetadata> {
        self.providers.get(id).map(|entry| &entry.metadata)
    }

    pub fn get_model(&self, provider: &str, id: &str) -> Option<&Model> {
        self.providers
            .get(provider)?
            .models
            .iter()
            .find(|model| model.id == id)
    }

    pub fn list_providers(&self) -> Vec<&ProviderMetadata> {
        self.order
            .iter()
            .filter_map(|id| self.get_provider(id))
            .collect()
    }

    pub fn list_models(&self, provider: Option<&str>) -> Vec<&Model> {
        match provider {
            Some(provider) => self
                .providers
                .get(provider)
                .map(|entry| entry.models.iter().collect())
                .unwrap_or_default(),
            None => self
                .order
                .iter()
                .flat_map(|id| {
                    self.providers
                        .get(id)
                        .into_iter()
                        .flat_map(|entry| &entry.models)
                })
                .collect(),
        }
    }
}
