// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Provider-neutral response error classification and bounded retry policy.
//!
//! The runner owns execution and checkpointing; this module only turns an
//! `AgentError` into a stable decision so provider adapters and the UI can
//! share the same retry semantics.

use crate::{agent::types::LlmRequest, context::messages::AgentMessage, error::AgentError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    RateLimit,
    QuotaExceeded,
    Server,
    Transport,
    Timeout,
    ContextOverflow,
    EmptyResponse,
    Auth,
    InvalidRequest,
    Cancelled,
    Other,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RateLimit => "RATE_LIMIT",
            Self::QuotaExceeded => "QUOTA_EXCEEDED",
            Self::Server => "SERVER",
            Self::Transport => "TRANSPORT",
            Self::Timeout => "TIMEOUT",
            Self::ContextOverflow => "CONTEXT_OVERFLOW",
            Self::EmptyResponse => "EMPTY_RESPONSE",
            Self::Auth => "AUTH",
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::Cancelled => "CANCELLED",
            Self::Other => "OTHER",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifiedError {
    pub code: ErrorCode,
    pub category: String,
    pub message: String,
    pub retryable: bool,
    pub repairable: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub response_id: Option<String>,
    pub diagnostics: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorAction {
    Retry { delay_ms: u64 },
    Repair,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetryBudget {
    pub attempts: u32,
    pub repaired: bool,
}

impl RetryBudget {
    pub const fn new() -> Self {
        Self {
            attempts: 0,
            repaired: false,
        }
    }

    pub const fn with_attempts(self, attempts: u32) -> Self {
        Self { attempts, ..self }
    }

    pub const fn with_repaired(self) -> Self {
        Self {
            repaired: true,
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for ErrorPolicy {
    fn default() -> Self {
        Self::new(3, 250, 10_000)
    }
}

impl ErrorPolicy {
    pub const fn new(max_attempts: u32, base_delay_ms: u64, max_delay_ms: u64) -> Self {
        Self {
            max_attempts,
            base_delay_ms,
            max_delay_ms,
        }
    }

    pub fn classify(&self, error: &AgentError) -> ClassifiedError {
        let message = error.to_string();
        let (code, repairable) = match error {
            AgentError::Cancelled => (ErrorCode::Cancelled, false),
            _ => classify_message(&message),
        };
        let retryable = matches!(
            code,
            ErrorCode::RateLimit
                | ErrorCode::QuotaExceeded
                | ErrorCode::Server
                | ErrorCode::Transport
                | ErrorCode::Timeout
                | ErrorCode::ContextOverflow
                | ErrorCode::EmptyResponse
        );
        let mut diagnostics = BTreeMap::new();
        if let Some(status) = embedded_status(&message) {
            diagnostics.insert("httpStatus".to_string(), status.to_string());
        }
        ClassifiedError {
            code,
            category: code.as_str().to_string(),
            message,
            retryable,
            repairable,
            provider: None,
            model: None,
            response_id: None,
            diagnostics,
        }
    }

    pub fn should_retry(&self, error: &ClassifiedError, budget: &RetryBudget) -> ErrorAction {
        if error.repairable && !budget.repaired {
            return ErrorAction::Repair;
        }
        if !error.retryable || budget.attempts >= self.max_attempts {
            return ErrorAction::Fail;
        }
        ErrorAction::Retry {
            delay_ms: exponential_backoff_ms(
                budget.attempts,
                self.base_delay_ms,
                self.max_delay_ms,
            ),
        }
    }

    /// Add a short-lived system instruction for one opaque 400/422 repair.
    /// The caller should keep the original durable transcript unchanged.
    pub fn repair_request(
        &self,
        error: &ClassifiedError,
        request: &LlmRequest,
    ) -> Option<LlmRequest> {
        if !error.repairable {
            return None;
        }
        let mut repaired = request.clone();
        repaired.messages.push(AgentMessage::System {
            content: "The previous request was rejected. Retry with valid structured content and preserve the user's intent.".to_string(),
        });
        Some(repaired)
    }
}

fn classify_message(message: &str) -> (ErrorCode, bool) {
    let lower = message.to_ascii_lowercase();
    if has_status(&lower, 401) || has_status(&lower, 403) || lower.contains("unauthorized") {
        return (ErrorCode::Auth, false);
    }
    if has_status(&lower, 429) || lower.contains("rate limit") || lower.contains("rate-limit") {
        return (ErrorCode::RateLimit, false);
    }
    if lower.contains("quota") || lower.contains("billing") || lower.contains("insufficient credit")
    {
        return (ErrorCode::QuotaExceeded, false);
    }
    if lower.contains("context window")
        || lower.contains("context length")
        || lower.contains("too many tokens")
        || lower.contains("maximum context")
    {
        return (ErrorCode::ContextOverflow, false);
    }
    if lower.contains("empty model response") || lower.contains("empty response") {
        return (ErrorCode::EmptyResponse, false);
    }
    if (500..=599).any(|status| has_status(&lower, status))
        || lower.contains("server unavailable")
        || lower.contains("internal server error")
    {
        return (ErrorCode::Server, false);
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return (ErrorCode::Timeout, false);
    }
    if lower.contains("network")
        || lower.contains("connection")
        || lower.contains("stream dropped")
        || lower.contains("stream closed")
        || lower.contains("eof")
        || lower.contains("broken pipe")
    {
        return (ErrorCode::Transport, false);
    }
    if has_status(&lower, 400) || has_status(&lower, 422) {
        return (ErrorCode::InvalidRequest, true);
    }
    if lower.contains("invalid request") || lower.contains("malformed") {
        return (ErrorCode::InvalidRequest, false);
    }
    (ErrorCode::Other, false)
}

fn has_status(message: &str, expected: u16) -> bool {
    embedded_status(message) == Some(expected)
}

fn embedded_status(message: &str) -> Option<u16> {
    message
        .split(|character: char| !character.is_ascii_digit())
        .filter(|token| token.len() == 3)
        .filter_map(|token| token.parse::<u16>().ok())
        .find(|status| (400..=599).contains(status))
}

fn exponential_backoff_ms(attempt: u32, base_ms: u64, max_ms: u64) -> u64 {
    let multiplier = 1u64.checked_shl(attempt.min(63)).unwrap_or(u64::MAX);
    base_ms.saturating_mul(multiplier).min(max_ms)
}
