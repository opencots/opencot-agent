// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::types::Model;
use crate::error::LlmError;

pub async fn fetch_models(provider: &str, api_key: &str) -> Result<Vec<Model>, LlmError> {
    // Placeholder for dynamic model discovery
    // Real implementation would call provider catalog endpoint
    Ok(vec![])
}
