// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use super::Provider;
use crate::error::LlmError;
use crate::types::Model;
use std::sync::Arc;

#[derive(Default)]
pub struct ProviderRegistry {
    order: Vec<String>,
    providers: std::collections::HashMap<String, Arc<dyn Provider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn Provider>) -> Result<(), LlmError> {
        let id = provider.id().to_string();
        if !self.providers.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.providers.insert(id, provider);
        Ok(())
    }

    pub fn list_providers(&self) -> Vec<Arc<dyn Provider>> {
        self.order
            .iter()
            .filter_map(|id| self.providers.get(id).cloned())
            .collect()
    }

    pub fn resolve_model(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<(Arc<dyn Provider>, Model), LlmError> {
        let provider = self.providers.get(provider_id).cloned().ok_or_else(|| {
            LlmError::UnsupportedProvider {
                provider: provider_id.to_string(),
            }
        })?;
        let model = provider
            .models()
            .iter()
            .find(|model| model.id == model_id)
            .cloned()
            .ok_or_else(|| {
                LlmError::InvalidRequest(format!(
                    "unknown model \"{model_id}\" for provider \"{provider_id}\""
                ))
            })?;
        Ok((provider, model))
    }

    pub fn resolve_api(&self, provider_id: &str, api: &str) -> Result<Arc<dyn Provider>, LlmError> {
        let provider = self.providers.get(provider_id).cloned().ok_or_else(|| {
            LlmError::UnsupportedProvider {
                provider: provider_id.to_string(),
            }
        })?;
        if provider.models().iter().any(|model| model.api == api) {
            Ok(provider)
        } else {
            Err(LlmError::UnsupportedApi {
                api: api.to_string(),
            })
        }
    }
}
