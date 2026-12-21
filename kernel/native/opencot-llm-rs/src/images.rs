// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::types::{Content, Model, Usage};
use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRequest {
    pub model: Model,
    pub input: Vec<Content>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedImages {
    pub api: String,
    pub provider: String,
    pub model: String,
    pub output: Vec<Content>,
    pub response_id: Option<String>,
    pub usage: Option<Usage>,
    pub stop_reason: ImageStopReason,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageStopReason {
    Stop,
    Error,
    Aborted,
}

#[async_trait]
pub trait ImageProvider: Send + Sync {
    fn id(&self) -> &str;
    fn models(&self) -> &[Model];
    async fn generate(&self, request: ImageRequest) -> Result<GeneratedImages, LlmError>;
}
