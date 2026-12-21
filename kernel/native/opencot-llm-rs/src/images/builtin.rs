// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::images::{ImageProvider, ImageRequest, GeneratedImages};
use crate::types::Model;
use async_trait::async_trait;

pub struct OpenAIImageProvider;

#[async_trait]
impl ImageProvider for OpenAIImageProvider {
    fn id(&self) -> &str { "openai_images" }
    fn models(&self) -> &[Model] { &[] }
    async fn generate(&self, _request: ImageRequest) -> Result<GeneratedImages, crate::error::LlmError> {
        unimplemented!("OpenAI images generation")
    }
}
