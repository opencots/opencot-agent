// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::errors::{ProtocolError, ProtocolResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub session: Value,
    pub runs: Vec<Value>,
    pub messages: Vec<Value>,
    /// Durable request/response history projected from runs, messages and the
    /// existing agent event log. This is additive so older clients can keep
    /// consuming the legacy arrays while ChatPanel uses the canonical model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_history: Vec<Value>,
    /// The branch this snapshot was read on.
    ///
    /// `messages` is not "everything this session ever said" — it is what the
    /// session's **current** branch says. A consumer that renders it without
    /// knowing the branch cannot tell a shortened conversation from a
    /// truncated read, and cannot tell which branch a later `session.fork`
    /// would be relative to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    pub pending_operations: Vec<Value>,
    /// Current activity, with the same session event cursor as the transcript.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub recovery: Value,
    pub last_cursor: u64,
    pub revision: u64,
}

impl SessionSnapshot {
    pub fn validate(&self) -> ProtocolResult<()> {
        if self.revision == 0 {
            return Err(ProtocolError::invalid_request(
                "revision must be greater than zero",
            ));
        }
        Ok(())
    }
}
