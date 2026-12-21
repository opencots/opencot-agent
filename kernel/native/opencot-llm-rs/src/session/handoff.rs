// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::types::{AssistantMessage, LlmRequest, Model};
use crate::error::LlmError;

pub struct HandoffContext {
    pub messages: Vec<AssistantMessage>,
    pub current_model: Model,
}

impl HandoffContext {
    pub fn new(model: Model) -> Self {
        Self { messages: vec![], current_model: model }
    }
    pub fn append(&mut self, msg: AssistantMessage) {
        self.messages.push(msg);
    }
    pub fn to_request(&self, next_model: &Model) -> LlmRequest {
        LlmRequest {
            model: next_model.clone(),
            messages: vec![], // simplified
            tools: None,
            options: Default::default(),
        }
    }
}
