// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

pub mod faux;
pub mod registry;
pub mod amazon_bedrock;
pub mod ant_ling;
pub mod anthropic;
pub mod azure_openai_responses;
pub mod baseten;
pub mod cerebras;
pub mod cloudflare_ai_gateway;
pub mod cloudflare_workers_ai;
pub mod deepseek;
pub mod fireworks;
pub mod github_copilot;
pub mod google;
pub mod google_vertex;
pub mod groq;
pub mod huggingface;
pub mod kimi_coding;
pub mod minimax;
pub mod minimax_cn;
pub mod mistral;
pub mod moonshotai;
pub mod moonshotai_cn;
pub mod nvidia;
pub mod openai;
pub mod openai_codex;
pub mod opencode;
pub mod opencode_go;
pub mod openrouter;
pub mod qwen_token_plan;
pub mod qwen_token_plan_cn;
pub mod qwen_token_plan_individual;
pub mod radius;
pub mod together;
pub mod vercel_ai_gateway;
pub mod xai;
pub mod xiaomi;
pub mod xiaomi_token_plan_ams;
pub mod xiaomi_token_plan_cn;
pub mod xiaomi_token_plan_sgp;
pub mod zai;
pub mod zai_coding_cn;

use crate::auth::types::AuthPolicy;
use crate::error::LlmError;
use crate::types::{
    EmbeddingRequest, EmbeddingResponse, LlmRequest, Model, StreamEvent, StreamOptions,
};
use crate::utils::stream::LlmStream;

pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn models(&self) -> &[Model];
    fn auth(&self) -> &AuthPolicy;
    /// Begin a streaming request.
    ///
    /// Implementations MUST capture everything the executor needs
    /// (model, request, API key, headers, timeouts, …) **before** the
    /// returned [`LlmStream`] produces its first event. From that
    /// point on, the executor must not re-read the provider's
    /// mutable state — a settings change that arrives mid-stream
    /// affects only the next request. The
    /// [`crate::api::snapshot::RequestSnapshot`] type documents the
    /// contract; built-in providers build one implicitly via clone.
    fn stream(
        &self,
        model: &Model,
        request: LlmRequest,
        options: StreamOptions,
    ) -> Result<LlmStream, LlmError>;
    /// Compute vector embeddings for the given input. The default
    /// implementation rejects with UnsupportedApi so chat-only
    /// providers keep compiling; embedding-capable providers
    /// (FauxProvider, OpenAI-compatible, ...) override it.
    fn embed(&self, _request: EmbeddingRequest) -> Result<EmbeddingResponse, LlmError> {
        Err(LlmError::UnsupportedApi {
            api: "embeddings".to_string(),
        })
    }
}

pub fn event_kind(event: &StreamEvent) -> &'static str {
    event.kind()
}