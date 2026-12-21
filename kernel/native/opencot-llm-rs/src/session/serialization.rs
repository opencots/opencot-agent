// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::session::handoff::HandoffContext;
use crate::error::LlmError;
use serde_json;

impl HandoffContext {
    pub fn serialize(&self) -> Result<String, LlmError> {
        serde_json::to_string(self).map_err(|e| LlmError::Serialization(e.to_string()))
    }
    pub fn deserialize(s: &str) -> Result<Self, LlmError> {
        serde_json::from_str(s).map_err(|e| LlmError::Serialization(e.to_string()))
    }
}
