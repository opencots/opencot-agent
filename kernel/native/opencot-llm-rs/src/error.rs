// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Crate-wide error type.
//!
//! [`LlmError::code`] is a stable, machine-readable code that callers can
//! dispatch on. The text on [`LlmError`] is human-readable; do not pattern-
//! match on it – use [`LlmErrorCode`] or [`LlmError::is_auth`] etc.
//!
//! [`classify`] maps the terse error messages emitted by upstream pi-ai
//! providers (and by reqwest/undici beneath them) into the right code. It
//! deliberately pattern-matches on message text because pi-ai flattens
//! caught exceptions to `error.message` before they reach us, and undici
//! puts actionable transport detail on `cause`. When upstream forwards the
//! original Error (or a hook lets us capture cause), this is where the
//! classification would move to.

use serde::Serialize;
use std::sync::LazyLock;
use thiserror::Error;

/// Stable machine-readable error category.
///
/// Codes are wire-stable – changing one is a breaking change for any
/// downstream that switches on it. New codes can be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LlmErrorCode {
    /// Bad / malformed request: resending unchanged will keep failing.
    InvalidRequest,
    /// Caller named a provider / API that we have no implementation for.
    UnsupportedProvider,
    /// Provider-specific authentication failure.
    Auth,
    /// Caller cancelled via `AbortSignal` or dropped the stream.
    Cancelled,
    /// Provider reported a quota / billing limit.
    QuotaExceeded,
    /// Provider reported a transient rate-limit (429 / "rate limit").
    RateLimit,
    /// Network / socket / connection / stream truncation before terminal
    /// event. Often transient – safe to retry with backoff.
    Transport,
    /// Provider returned 5xx – safe to retry.
    Server,
    /// No event arrived within the configured idle window.
    Timeout,
    /// Catch-all for upstream messages that did not match a more specific
    /// pattern.
    Other,
}

impl LlmErrorCode {
    /// Human-readable label – useful for logs and telemetry attributes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::UnsupportedProvider => "UNSUPPORTED_PROVIDER",
            Self::Auth => "AUTH",
            Self::Cancelled => "CANCELLED",
            Self::QuotaExceeded => "QUOTA_EXCEEDED",
            Self::RateLimit => "RATE_LIMIT",
            Self::Transport => "TRANSPORT",
            Self::Server => "SERVER",
            Self::Timeout => "TIMEOUT",
            Self::Other => "OTHER",
        }
    }
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("unsupported provider: {provider}")]
    UnsupportedProvider { provider: String },
    #[error("unsupported api: {api}")]
    UnsupportedApi { api: String },
    #[error("authentication failed: {0}")]
    Authentication(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("request cancelled")]
    Cancelled,
    #[error("request timed out")]
    Timeout,
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl LlmError {
    /// The stable code for this error. Variant already implies its code
    /// except for [`LlmError::Provider`], which is re-classified through
    /// [`classify`].
    pub fn code(&self) -> LlmErrorCode {
        match self {
            Self::InvalidRequest(_) => LlmErrorCode::InvalidRequest,
            Self::UnsupportedProvider { .. } => LlmErrorCode::UnsupportedProvider,
            Self::UnsupportedApi { .. } => LlmErrorCode::InvalidRequest,
            Self::Authentication(_) => LlmErrorCode::Auth,
            Self::Transport(_) => LlmErrorCode::Transport,
            Self::Cancelled => LlmErrorCode::Cancelled,
            Self::Timeout => LlmErrorCode::Timeout,
            Self::Serialization(_) => LlmErrorCode::InvalidRequest,
            Self::Provider(message) => classify(message),
        }
    }

    /// Convenience for "is this an auth-class failure?" – used by callers
    /// that don't want to switch on the enum.
    pub fn is_auth(&self) -> bool {
        matches!(self.code(), LlmErrorCode::Auth)
    }

    /// Convenience: can the caller safely retry without changing the
    /// request? Quota / rate-limit / server / transport / timeout are
    /// retryable; auth / invalid-request / unsupported / cancellation
    /// are not (the caller cancelled deliberately).
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.code(),
            LlmErrorCode::QuotaExceeded
                | LlmErrorCode::RateLimit
                | LlmErrorCode::Server
                | LlmErrorCode::Transport
                | LlmErrorCode::Timeout
        )
    }
}

/// Classify a (possibly upstream-supplied) error message into a code.
///
/// Pattern matching on text is brittle; it is the best we can do while
/// upstream providers swallow the original Error and its `cause` chain.
/// When that changes, port to a `code`/`cause` dispatch.
///
/// Recognised patterns (any case):
/// * `401` / `403` → `Auth`
/// * `429` / `rate limit` → `RateLimit`
/// * `413` / `payload too large` / `request body too large` / `failed to
///   buffer the request body` → `InvalidRequest` (a resend would not fit)
/// * `quota` / `billing` / `insufficient_quota` / `insufficient credit` /
///   `payment required` → `QuotaExceeded`
/// * `400` / `invalid request` → `InvalidRequest`
/// * `5\d\d` → `Server`
/// * `timeout` / `timed out` → `Timeout`
/// * `stream ended before|without` → `Transport` (provider-specific wording
///   for "wire closed mid-response")
/// * `network|connection|socket|fetch` / `ECONN…` /
///   `other side closed` / `HTTP2 request did not get a response` /
///   `WebSocket closed unexpectedly` / `terminated` / `stream dropped` /
///   `unexpected eof` → `Transport`
/// * everything else → `Other`
pub fn classify(message: &str) -> LlmErrorCode {
    if message.is_empty() {
        return LlmErrorCode::Other;
    }
    // Auth needs the strictest match first: a body that mentions 401 and
    // also "rate limit" is still auth-shaped.
    if RE_AUTH.is_match(message) {
        return LlmErrorCode::Auth;
    }
    if is_quota_message(message) {
        return LlmErrorCode::QuotaExceeded;
    }
    if RE_RATE_LIMIT.is_match(message) {
        return LlmErrorCode::RateLimit;
    }
    if RE_PAYLOAD_TOO_LARGE.is_match(message) {
        return LlmErrorCode::InvalidRequest;
    }
    if RE_INVALID_REQUEST.is_match(message) {
        return LlmErrorCode::InvalidRequest;
    }
    if RE_5XX.is_match(message) {
        return LlmErrorCode::Server;
    }
    if RE_TIMEOUT.is_match(message) {
        return LlmErrorCode::Timeout;
    }
    if RE_STREAM_ENDED.is_match(message) {
        return LlmErrorCode::Transport;
    }
    if RE_TRANSPORT.is_match(message) {
        return LlmErrorCode::Transport;
    }
    LlmErrorCode::Other
}

fn is_quota_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("quota")
        || lower.contains("insufficient_credit")
        || lower.contains("insufficient credit")
        || lower.contains("payment required")
        || lower.contains("billing")
        || lower.contains("credit balance")
}

static RE_AUTH: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b(?:401|403)\b").expect("static regex"));
static RE_RATE_LIMIT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\b429\b|(?i)rate[ \-_]?limit").expect("static regex"));
static RE_PAYLOAD_TOO_LARGE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)\b413\b|(?i)payload too large|(?i)request body too large|(?i)failed to buffer the request body",
    )
    .expect("static regex")
});
static RE_INVALID_REQUEST: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b400\b|(?i)invalid[ \-_]?request").expect("static regex")
});
static RE_5XX: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b5\d\d\b").expect("static regex"));
static RE_TIMEOUT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\btime(?:d)?[\s\-_]*out\b").expect("static regex"));
static RE_STREAM_ENDED: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)stream ended (?:before|without)\b").expect("static regex")
});
static RE_TRANSPORT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        "(?i)\\b(?:network|connection|socket|fetch)\\b|\
         (?i)\\bE(?:CONN|CONNRESET|HOSTUNREACH|AI_AGAIN|NOTFOUND|REFUSED|TIMEDOUT|PIPE)\\b|\
         (?i)\\bterminated\\b|\
         (?i)\\bstream (?:dropped|closed)\\b|\
         (?i)\\b(?:unexpected )?eof\\b|\
         (?i)\\bbroken pipe\\b|\
         (?i)other side closed|\
         HTTP2 request did not get a response|\
         WebSocket closed unexpectedly",
    )
    .expect("static regex")
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_status_codes_win_over_rate_limit_phrase() {
        assert_eq!(classify("HTTP 401 Unauthorized"), LlmErrorCode::Auth);
        assert_eq!(classify("got 403 from api"), LlmErrorCode::Auth);
    }

    #[test]
    fn quota_is_distinct_from_rate_limit() {
        assert_eq!(
            classify("You exceeded your current quota"),
            LlmErrorCode::QuotaExceeded
        );
        assert_eq!(
            classify("insufficient_credit: please top up"),
            LlmErrorCode::QuotaExceeded
        );
        assert_eq!(classify("HTTP 429 slow down"), LlmErrorCode::RateLimit);
    }

    #[test]
    fn invalid_request_subtypes() {
        assert_eq!(
            classify("HTTP 413 payload too large"),
            LlmErrorCode::InvalidRequest
        );
        assert_eq!(
            classify("failed to buffer the request body: length limit exceeded"),
            LlmErrorCode::InvalidRequest
        );
        assert_eq!(
            classify("HTTP 400 invalid_request: bad tool"),
            LlmErrorCode::InvalidRequest
        );
    }

    #[test]
    fn server_class_is_5xx() {
        assert_eq!(classify("upstream returned 500"), LlmErrorCode::Server);
        assert_eq!(
            classify("HTTP 503 service unavailable"),
            LlmErrorCode::Server
        );
        assert_eq!(classify("502 bad gateway"), LlmErrorCode::Server);
    }

    #[test]
    fn stream_ended_messages_are_transport() {
        assert_eq!(
            classify("anthropic: stream ended before message_stop"),
            LlmErrorCode::Transport
        );
        assert_eq!(
            classify("openai: stream ended without a terminal response event"),
            LlmErrorCode::Transport
        );
        assert_eq!(
            classify("openai: stream ended without finish_reason"),
            LlmErrorCode::Transport
        );
    }

    #[test]
    fn timeout_patterns() {
        assert_eq!(
            classify("request timed out after 30 s"),
            LlmErrorCode::Timeout
        );
        assert_eq!(classify("operation timeout"), LlmErrorCode::Timeout);
    }

    #[test]
    fn network_econ_codes_are_transport() {
        assert_eq!(
            classify("hyper: connection error: ECONNRESET"),
            LlmErrorCode::Transport
        );
        assert_eq!(classify("other side closed"), LlmErrorCode::Transport);
        assert_eq!(
            classify("HTTP2 request did not get a response"),
            LlmErrorCode::Transport
        );
        assert_eq!(
            classify("WebSocket closed unexpectedly"),
            LlmErrorCode::Transport
        );
    }

    #[test]
    fn unknown_messages_fall_through_to_other() {
        assert_eq!(classify(""), LlmErrorCode::Other);
        assert_eq!(
            classify("model returned a malformed tool call"),
            LlmErrorCode::Other
        );
    }

    #[test]
    fn code_round_trips_through_provider_variant() {
        let transport = LlmError::Provider("ECONNRESET".to_string());
        assert_eq!(transport.code(), LlmErrorCode::Transport);
        assert!(transport.is_retryable());

        let auth = LlmError::Provider("HTTP 401".to_string());
        assert_eq!(auth.code(), LlmErrorCode::Auth);
        assert!(!auth.is_retryable());
    }

    #[test]
    fn is_retryable_only_for_transient_codes() {
        assert!(LlmError::Transport("x".into()).is_retryable());
        assert!(LlmError::Timeout.is_retryable());
        assert!(!LlmError::Cancelled.is_retryable());
        assert!(!LlmError::Authentication("x".into()).is_retryable());
        assert!(!LlmError::InvalidRequest("x".into()).is_retryable());
    }
}
