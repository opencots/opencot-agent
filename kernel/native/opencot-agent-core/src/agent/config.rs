// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    pub max_tool_rounds: usize,
    pub max_transcript_messages: usize,
    /// Approximate provider context budget. A zero value disables automatic
    /// compaction for callers that manage context limits themselves.
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: usize,
}

const fn default_max_context_tokens() -> usize {
    12_000
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_tool_rounds: 32,
            max_transcript_messages: 10_000,
            max_context_tokens: default_max_context_tokens(),
        }
    }
}
