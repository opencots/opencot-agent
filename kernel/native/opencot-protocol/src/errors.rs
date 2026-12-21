// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProtocolErrorCode {
    InvalidRequest,
    SessionNotFound,
    RunNotFound,
    InvalidRunTransition,
    Aborted,
    Timeout,
    ToolDenied,
    PluginGenerationStale,
    Conflict,
    NotFound,
    PermissionDenied,
    ProtocolVersionUnsupported,
    DuplicateOperation,
    OperationNotPending,
    CapabilityNotSupported,
    GenerationStale,
    MountStale,
    InvalidState,
    Internal,
    // P0 v2 additions. Existing `PermissionDenied` covers deny flows;
    // `GenerationStale` and `PluginGenerationStale` already overlap, so
    // no new variant is added for stale-generation. The seven additions
    // below fill gaps that P0's editing / intent / tool / hook / summary
    // flows actually produce.
    EditConflict,
    HookRejected,
    IntentNotFound,
    IntentDisabled,
    ToolRateLimited,
    SummaryInProgress,
    EditRejected,
    // Task 0 — emitted when an `IntentDescriptor` / plugin frame fails
    // schema validation on the wire side (bad `loopKind`, blank alias,
    // zero `maxToolIterations`, non-object `output`, etc.).
    IntentSchemaViolation,
}

impl ProtocolErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::SessionNotFound => "SESSION_NOT_FOUND",
            Self::RunNotFound => "RUN_NOT_FOUND",
            Self::InvalidRunTransition => "INVALID_RUN_TRANSITION",
            Self::Aborted => "ABORTED",
            Self::Timeout => "TIMEOUT",
            Self::ToolDenied => "TOOL_DENIED",
            Self::PluginGenerationStale => "PLUGIN_GENERATION_STALE",
            Self::Conflict => "CONFLICT",
            Self::NotFound => "NOT_FOUND",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::ProtocolVersionUnsupported => "PROTOCOL_VERSION_UNSUPPORTED",
            Self::DuplicateOperation => "DUPLICATE_OPERATION",
            Self::OperationNotPending => "OPERATION_NOT_PENDING",
            Self::CapabilityNotSupported => "CAPABILITY_NOT_SUPPORTED",
            Self::GenerationStale => "GENERATION_STALE",
            Self::MountStale => "MOUNT_STALE",
            Self::InvalidState => "INVALID_STATE",
            Self::Internal => "INTERNAL",
            Self::EditConflict => "EDIT_CONFLICT",
            Self::HookRejected => "HOOK_REJECTED",
            Self::IntentNotFound => "INTENT_NOT_FOUND",
            Self::IntentDisabled => "INTENT_DISABLED",
            Self::ToolRateLimited => "TOOL_RATE_LIMITED",
            Self::SummaryInProgress => "SUMMARY_IN_PROGRESS",
            Self::EditRejected => "EDIT_REJECTED",
            Self::IntentSchemaViolation => "INTENT_SCHEMA_VIOLATION",
        }
    }
}

impl fmt::Display for ProtocolErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{code}: {message}")]
pub struct ProtocolError {
    pub code: ProtocolErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl ProtocolError {
    pub fn new(code: ProtocolErrorCode, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code,
            message: message.into(),
            retryable,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ProtocolErrorCode::InvalidRequest, message, false)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ProtocolErrorCode::Internal, message, false)
    }

    /// Convenience constructor for the Task 0 intent-schema rejection
    /// path. Distinct from `invalid_request` so the host can route on
    /// `INTENT_SCHEMA_VIOLATION` without parsing the human-readable
    /// message string.
    pub fn intent_schema_violation(message: impl Into<String>) -> Self {
        Self::new(ProtocolErrorCode::IntentSchemaViolation, message, false)
    }
}

pub type ProtocolResult<T> = Result<T, ProtocolError>;
