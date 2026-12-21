// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::images::{GeneratedImages, ImageProvider, ImageRequest};
use crate::types::Model;
use std::sync::Arc;

#[derive(Default)]
pub struct ImageModelRegistry {
    providers: Vec<Arc<dyn ImageProvider>>,
}

impl ImageModelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn ImageProvider>) {
        if let Some(existing) = self
            .providers
            .iter_mut()
            .find(|item| item.id() == provider.id())
        {
            *existing = provider;
        } else {
            self.providers.push(provider);
        }
    }

    pub fn list_providers(&self) -> Vec<Arc<dyn ImageProvider>> {
        self.providers.clone()
    }

    pub fn get_model(&self, provider: &str, id: &str) -> Option<Model> {
        self.providers
            .iter()
            .find(|item| item.id() == provider)?
            .models()
            .iter()
            .find(|model| model.id == id)
            .cloned()
    }

    pub async fn generate(
        &self,
        provider: &str,
        request: ImageRequest,
    ) -> Result<GeneratedImages, LlmError> {
        let provider = self
            .providers
            .iter()
            .find(|item| item.id() == provider)
            .ok_or_else(|| LlmError::UnsupportedProvider {
                provider: provider.to_string(),
            })?;
        provider.generate(request).await
    }
}
