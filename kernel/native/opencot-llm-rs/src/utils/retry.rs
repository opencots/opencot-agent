// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::{LlmError, LlmErrorCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryDecision {
    Retry,
    /// Retry once after repairing the request/context. This is reserved for
    /// opaque client errors (400/422); callers must track whether repair was
    /// already attempted so a malformed request cannot loop forever.
    Repair,
    Fail,
}

impl RetryDecision {
    pub fn from_status(status: u16) -> Self {
        match status {
            400 | 422 => Self::Repair,
            408 | 409 | 425 | 429 | 500..=599 => Self::Retry,
            _ => Self::Fail,
        }
    }

    /// Classify an error into a retry action without inspecting provider
    /// adapter details. Embedded HTTP status codes take precedence over the
    /// broad error category so opaque 400/422 responses can be repaired once.
    pub fn from_error(error: &LlmError) -> Self {
        if let Some(status) = embedded_status(error) {
            return Self::from_status(status);
        }

        match error.code() {
            LlmErrorCode::QuotaExceeded
            | LlmErrorCode::RateLimit
            | LlmErrorCode::Server
            | LlmErrorCode::Transport
            | LlmErrorCode::Timeout => Self::Retry,
            _ => Self::Fail,
        }
    }
}

/// Retry budget and backoff settings for one provider response sequence.
/// `max_attempts` includes the initial request. A repair is tracked separately
/// because it is a request rewrite, not a transport retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl RetryPolicy {
    pub const fn new(max_attempts: u32, base_delay_ms: u64, max_delay_ms: u64) -> Self {
        Self {
            max_attempts,
            base_delay_ms,
            max_delay_ms,
        }
    }

    /// Return the delay for a retry attempt, or `None` when the error is
    /// terminal, a repair action, or the retry budget is exhausted.
    pub fn delay_ms(&self, error: &LlmError, attempt: u32) -> Option<u64> {
        if !matches!(RetryDecision::from_error(error), RetryDecision::Retry)
            || attempt >= self.max_attempts
        {
            return None;
        }
        Some(exponential_backoff_ms(
            attempt,
            self.base_delay_ms,
            self.max_delay_ms,
        ))
    }

    /// Prefer a provider's numeric `Retry-After` hint, while preserving the
    /// same retry budget and local maximum delay as exponential backoff.
    pub fn delay_ms_with_retry_after(
        &self,
        error: &LlmError,
        attempt: u32,
        retry_after: Option<&str>,
    ) -> Option<u64> {
        let fallback = self.delay_ms(error, attempt)?;
        Some(
            retry_after
                .and_then(retry_after_ms)
                .unwrap_or(fallback)
                .min(self.max_delay_ms),
        )
    }

    pub fn should_repair(&self, error: &LlmError, already_repaired: bool) -> bool {
        !already_repaired && matches!(RetryDecision::from_error(error), RetryDecision::Repair)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(3, 250, 10_000)
    }
}

fn embedded_status(error: &LlmError) -> Option<u16> {
    let message = match error {
        LlmError::Provider(message) | LlmError::InvalidRequest(message) => message,
        _ => return None,
    };
    message
        .split(|character: char| !character.is_ascii_digit())
        .filter(|token| token.len() == 3)
        .filter_map(|token| token.parse::<u16>().ok())
        .find(|status| (400..=599).contains(status))
}

pub fn retry_after_ms(value: &str) -> Option<u64> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .map(|seconds| seconds.saturating_mul(1_000))
}

pub fn exponential_backoff_ms(attempt: u32, base_ms: u64, max_ms: u64) -> u64 {
    let multiplier = 1u64.checked_shl(attempt.min(63)).unwrap_or(u64::MAX);
    base_ms.saturating_mul(multiplier).min(max_ms)
}
