// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::types::ToolCallRequest;

#[derive(Debug, Default, Clone)]
pub struct ToolQueue(Vec<ToolCallRequest>);

impl ToolQueue {
    pub fn push(&mut self, request: ToolCallRequest) {
        self.0.push(request);
    }
    pub fn pop(&mut self) -> Option<ToolCallRequest> {
        self.0.pop()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
