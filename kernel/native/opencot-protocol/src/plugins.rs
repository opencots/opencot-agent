// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Canonical Plugin JSONL frames.
//!
//! This module is the **single wire authority** for the plugin-host
//! JSONL stream. Every host-side frame that crosses the plugin boundary
//! — both host→plugin requests and plugin→host responses — round-trips
//! through these types. The broker's `ToolDefinition` is a *local*
//! execution type that projects onto [`crate::tools::ToolDescriptor`]
//! for wire emission (Task 7); it never appears on the JSONL stream
//! directly.
//!
//! Correlation rule (Task 0):
//! - Each frame carries a `correlationId` field. Older plugins that
//!   omit it deserialize as `None`, in which case the host falls back
//!   to FIFO ordering on the JSONL stream.
//! - Per-kind surface: only intent-scoped frames
//!   (`invoke_intent` / `cancel_intent` request, `intent_result` /
//!   `progress` / `cancelled` response) expose a *non-empty*
//!   `correlation_id()` for routing. Connection-scoped frames
//!   (`hello`, `heartbeat`, `shutdown`, `error`) may carry the field
//!   but it is not surfaced as the intent correlation.

use crate::{
    errors::ProtocolResult,
    ids::InvocationId,
    intents::{IntentDescriptor, IntentInvocation, IntentProgressWrapper, IntentResult},
    tools::ToolDescriptor,
};
use serde::{Deserialize, Serialize};

/// Frames the host writes to the plugin's stdin (one JSON object per
/// line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginRequestFrame {
    /// Initial handshake: advertise tools + intents + protocol version.
    Hello {
        #[serde(default)]
        tools: Vec<ToolDescriptor>,
        #[serde(default)]
        intents: Vec<IntentDescriptor>,
        #[serde(default, rename = "protocolVersion")]
        protocol_version: Option<String>,
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
    },
    /// Run an intent inside the plugin.
    InvokeIntent {
        #[serde(rename = "correlationId")]
        correlation_id: InvocationId,
        /// Boxed to keep the enum size close to its smaller variants
        /// (clippy::large_enum_variant).
        invocation: Box<IntentInvocation>,
    },
    /// Cancel an in-flight intent invocation.
    CancelIntent {
        #[serde(rename = "correlationId")]
        correlation_id: InvocationId,
        #[serde(rename = "invocationId")]
        invocation_id: InvocationId,
    },
    /// Liveness ping. `correlation_id` is optional because heartbeats
    /// are not intent-scoped.
    Heartbeat {
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
    },
    /// Polite close. `correlation_id` is optional.
    Shutdown {
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
    },
}

impl PluginRequestFrame {
    /// The intent correlation this frame participates in, if any.
    ///
    /// Returns `Some` for `InvokeIntent` / `CancelIntent`. Returns
    /// `None` for connection-scoped traffic (`Hello`, `Heartbeat`,
    /// `Shutdown`) — host code must NOT treat those as intent
    /// correlations, even when a stale `correlationId` is present.
    pub fn correlation_id(&self) -> Option<&InvocationId> {
        match self {
            Self::InvokeIntent { correlation_id, .. }
            | Self::CancelIntent { correlation_id, .. } => Some(correlation_id),
            Self::Hello { .. } | Self::Heartbeat { .. } | Self::Shutdown { .. } => None,
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Hello { intents, .. } => {
                for descriptor in intents {
                    descriptor.validate()?;
                }
                Ok(())
            }
            Self::InvokeIntent { invocation, .. } => invocation.validate(),
            Self::CancelIntent { .. } | Self::Heartbeat { .. } | Self::Shutdown { .. } => Ok(()),
        }
    }
}

/// Frames the plugin writes to the host's stdin (one JSON object per
/// line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginResponseFrame {
    /// Host acknowledges `hello`. Carries the resolved descriptor set
    /// (typically the same as the request, possibly filtered).
    HelloAck {
        #[serde(default)]
        tools: Vec<ToolDescriptor>,
        #[serde(default)]
        intents: Vec<IntentDescriptor>,
        #[serde(default, rename = "protocolVersion")]
        protocol_version: Option<String>,
    },
    /// Terminal result for an intent invocation.
    IntentResult {
        #[serde(rename = "correlationId")]
        correlation_id: InvocationId,
        /// Boxed to keep the enum size close to its smaller variants
        /// (clippy::large_enum_variant).
        result: Box<IntentResult>,
    },
    /// Streaming progress for an in-flight intent.
    Progress {
        #[serde(rename = "correlationId")]
        correlation_id: InvocationId,
        event: Box<IntentProgressWrapper>,
    },
    /// Plugin acknowledges a cancel.
    Cancelled {
        #[serde(rename = "correlationId")]
        correlation_id: InvocationId,
        #[serde(rename = "invocationId")]
        invocation_id: InvocationId,
    },
    /// Liveness ack.
    HeartbeatAck {
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
    },
    /// Shutdown ack.
    ShutdownAck {
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
    },
    /// Plugin-side error (terminal for the affected invocation).
    Error {
        #[serde(
            default,
            rename = "correlationId",
            skip_serializing_if = "Option::is_none"
        )]
        correlation_id: Option<InvocationId>,
        code: String,
        message: String,
    },
}

impl PluginResponseFrame {
    /// The intent correlation this response belongs to, if any.
    ///
    /// Returns `Some` for `IntentResult`, `Progress`, `Cancelled`.
    /// Returns `None` for connection-scoped acks and for `Error` when
    /// the plugin omitted `correlationId` (which is legal: a plugin
    /// may surface an error before it knows which invocation broke).
    pub fn correlation_id(&self) -> Option<&InvocationId> {
        match self {
            Self::IntentResult { correlation_id, .. }
            | Self::Progress { correlation_id, .. }
            | Self::Cancelled { correlation_id, .. } => Some(correlation_id),
            Self::HelloAck { .. }
            | Self::HeartbeatAck { .. }
            | Self::ShutdownAck { .. }
            | Self::Error {
                correlation_id: None,
                ..
            } => None,
            Self::Error {
                correlation_id: Some(id),
                ..
            } => Some(id),
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::HelloAck { intents, .. } => {
                for descriptor in intents {
                    descriptor.validate()?;
                }
                Ok(())
            }
            Self::IntentResult { result, .. } => result.validate(),
            Self::Progress { event, .. } => event.validate(),
            Self::Cancelled { .. }
            | Self::HeartbeatAck { .. }
            | Self::ShutdownAck { .. }
            | Self::Error { .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_is_connection_scoped() {
        let frame: PluginRequestFrame = serde_json::from_str(
            r#"{
                "kind": "hello",
                "tools": [],
                "intents": [],
                "protocolVersion": "2",
                "correlationId": "inv-stale"
            }"#,
        )
        .unwrap();
        assert!(frame.correlation_id().is_none());
        assert!(frame.validate().is_ok());
    }

    #[test]
    fn invoke_intent_surfaces_correlation() {
        let frame: PluginRequestFrame = serde_json::from_str(
            r#"{
                "kind": "invoke_intent",
                "correlationId": "inv-7",
                "invocation": {
                    "invocationId": "inv-7",
                    "intentId": "intent.x",
                    "runId": "run-1",
                    "conversationId": "conv-1",
                    "userMessage": { "role": "user", "content": "do" },
                    "arguments": {}
                }
            }"#,
        )
        .unwrap();
        assert_eq!(frame.correlation_id().unwrap().as_str(), "inv-7");
        assert!(frame.validate().is_ok());
    }

    #[test]
    fn cancel_intent_surfaces_correlation() {
        let frame: PluginRequestFrame = serde_json::from_str(
            r#"{
                "kind": "cancel_intent",
                "correlationId": "inv-7",
                "invocationId": "inv-7"
            }"#,
        )
        .unwrap();
        assert_eq!(frame.correlation_id().unwrap().as_str(), "inv-7");
        assert!(frame.validate().is_ok());
    }

    #[test]
    fn intent_result_validate_rejects_non_object_output() {
        let frame: PluginResponseFrame = serde_json::from_str(
            r#"{
                "kind": "intent_result",
                "correlationId": "inv-1",
                "result": {
                    "intentId": "intent.x",
                    "runId": "run-1",
                    "output": "not an object"
                }
            }"#,
        )
        .unwrap();
        assert!(frame.validate().is_err());
    }

    #[test]
    fn error_without_correlation_is_connection_scoped() {
        let frame: PluginResponseFrame = serde_json::from_str(
            r#"{
                "kind": "error",
                "code": "BOOT_FAILED",
                "message": "spawn failed"
            }"#,
        )
        .unwrap();
        assert!(frame.correlation_id().is_none());
        assert!(frame.validate().is_ok());
    }

    #[test]
    fn error_with_correlation_surfaces_it() {
        let frame: PluginResponseFrame = serde_json::from_str(
            r#"{
                "kind": "error",
                "correlationId": "inv-3",
                "code": "RUNTIME",
                "message": "boom"
            }"#,
        )
        .unwrap();
        assert_eq!(frame.correlation_id().unwrap().as_str(), "inv-3");
    }
}
