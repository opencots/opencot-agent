// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::api::openai_compatible::stream_chat_completion;
use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::providers::Provider;
use crate::types::{EmbeddingRequest, EmbeddingResponse, LlmRequest, Model, StreamOptions};
use crate::utils::stream::LlmStream;
use std::collections::BTreeMap;
use std::time::Duration;

pub struct OpenAIProvider {
    models: Vec<Model>,
    auth: AuthPolicy,
}

impl OpenAIProvider {
    pub fn new() -> Self {
        let models = vec![
            Model::test("openai", "gpt-4o", "chat_completion"),
            Model::test("openai", "gpt-4o-mini", "chat_completion"),
            Model::test("openai", "gpt-4.1", "chat_completion"),
        ];
        Self {
            models,
            auth: AuthPolicy::api_key("OPENAI_API_KEY"),
        }
    }
}

impl Default for OpenAIProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for OpenAIProvider {
    fn id(&self) -> &str {
        "openai"
    }

    fn name(&self) -> &str {
        "OpenAI"
    }

    fn models(&self) -> &[Model] {
        &self.models
    }

    fn auth(&self) -> &AuthPolicy {
        &self.auth
    }

    fn stream(
        &self,
        model: &Model,
        request: LlmRequest,
        options: StreamOptions,
    ) -> Result<LlmStream, LlmError> {
        let timeout = options.timeout_ms.map(Duration::from_millis);
        let empty: BTreeMap<String, String> = BTreeMap::new();
        stream_chat_completion(
            model,
            request,
            options.api_key.as_deref(),
            &empty,
            timeout,
            None,
            None,
        )
    }

    fn embed(&self, _request: EmbeddingRequest) -> Result<EmbeddingResponse, LlmError> {
        Err(LlmError::UnsupportedApi {
            api: "embeddings".to_string(),
        })
    }
}