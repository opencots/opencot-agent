// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("invalid run transition from {from:?} to {to:?}")]
    InvalidTransition {
        from: crate::agent::state::RunStatus,
        to: crate::agent::state::RunStatus,
    },
    #[error("run not found: {0}")]
    RunNotFound(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("agent error: {0}")]
    Message(String),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
}

pub type AgentResult<T> = Result<T, AgentError>;
