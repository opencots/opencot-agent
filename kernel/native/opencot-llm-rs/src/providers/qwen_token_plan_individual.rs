// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::types::{LlmRequest, Model, StreamOptions};
use crate::providers::Provider;
use crate::utils::stream::LlmStream;

pub struct QwenTokenPlanIndividualProvider {
    id: String,
    name: String,
    auth: AuthPolicy,
    models: Vec<Model>,
}

impl QwenTokenPlanIndividualProvider {
    pub fn new(models: Vec<Model>) -> Self {
        Self {
            id: "qwen-token-plan-individual".to_string(),
            name: "Qwen Token Plan Individual".to_string(),
            auth: AuthPolicy::api_key("QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY"),
            models,
        }
    }
}

impl Provider for QwenTokenPlanIndividualProvider {
    fn id(&self) -> &str { &self.id }
    fn name(&self) -> &str { &self.name }
    fn models(&self) -> &[Model] { &self.models }
    fn auth(&self) -> &AuthPolicy { &self.auth }
    fn stream(&self, model: &Model, request: LlmRequest, options: StreamOptions) -> Result<LlmStream, LlmError> {
        let timeout = options.timeout_ms.map(std::time::Duration::from_millis);
        let empty: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        crate::api::openai_compatible::stream_chat_completion(
            model,
            request,
            options.api_key.as_deref(),
            &empty,
            timeout,
            None,
            None,
        )
    }
}
