// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::api::anthropic_messages_full::stream_anthropic_messages;
use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::providers::Provider;
use crate::types::{EmbeddingRequest, EmbeddingResponse, LlmRequest, Model, StreamOptions};
use crate::utils::stream::LlmStream;
use std::collections::BTreeMap;
use std::time::Duration;

pub struct AnthropicProvider {
    models: Vec<Model>,
    auth: AuthPolicy,
}

impl AnthropicProvider {
    pub fn new() -> Self {
        let mut model = Model::test("anthropic", "claude-3-5-sonnet-20241022", "anthropic-messages");
        model.reasoning = true;
        // base_url kept from `Model::test`; for the live API the model
        // catalogue can override it.
        let models = vec![model];
        Self {
            models,
            auth: AuthPolicy::api_key("ANTHROPIC_API_KEY"),
        }
    }
}

impl Default for AnthropicProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for AnthropicProvider {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn name(&self) -> &str {
        "Anthropic"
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
        stream_anthropic_messages(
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