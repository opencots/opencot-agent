// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Wire protocol for sandboxed plugins.
//!
//! The wire shape is line-delimited JSON. The single source of truth
//! lives in `opencot_protocol::plugins` — this module re-exports the
//! canonical [`PluginRequestFrame`] / [`PluginResponseFrame`] types and
//! keeps only the broker-local add-ons:
//!
//! * [`PluginError`] — a tagged enum used as a *local* error payload
//!   inside legacy plugin responses. The canonical wire equivalent is
//!   [`PluginResponseFrame::Error`] with `code` / `message` strings, but
//!   existing plugins (and the existing echo example) still emit a
//!   nested `{ "kind": ..., "error": PluginError }` shape; the compat
//!   helpers below translate between the two forms.
//! * [`parse_request_compat`] / [`parse_response_compat`] — accept the
//!   pre-v2 line shapes so existing plugins (and fixtures) round-trip
//!   unchanged.
//!
//! New plugins SHOULD adopt the canonical frame types directly. The
//! compat helpers exist solely to keep older plugins working during the
//! transition.

use opencot_protocol::plugins::{PluginRequestFrame, PluginResponseFrame};
use opencot_protocol::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Re-export the canonical request frame so existing call sites keep
/// importing it via the broker module path.
pub use opencot_protocol::plugins::PluginRequestFrame as PluginRequest;
/// Re-export the canonical response frame so existing call sites keep
/// importing it via the broker module path.
pub use opencot_protocol::plugins::PluginResponseFrame as PluginResponse;

/// Local error payload carried in legacy `PluginResponse::Invoked {
/// result }` / `PluginResponse::Error { error }` shapes. Maps onto the
/// canonical `Error { code, message }` frame via [`PluginError::code`].
#[derive(Debug, Clone, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PluginError {
    #[error("tool not found: {0}")]
    ToolNotFound(String),
    #[error("io error: {message}")]
    Io { message: String },
    #[error("invalid arguments: {message}")]
    InvalidArguments { message: String },
    #[error("internal error: {message}")]
    Internal { message: String },
}

impl PluginError {
    /// Stable wire code for this error (matches the canonical
    /// `Error { code }` shape).
    pub fn code(&self) -> &'static str {
        match self {
            Self::ToolNotFound(_) => "tool_not_found",
            Self::Io { .. } => "io",
            Self::InvalidArguments { .. } => "invalid_arguments",
            Self::Internal { .. } => "internal",
        }
    }

    pub fn message(&self) -> String {
        self.to_string()
    }
}

/// The protocol version this broker advertises in `Hello`. Pulled from
/// `opencot_protocol::PROTOCOL_VERSION` so the wire authority stays
/// single-sourced.
pub fn protocol_version() -> String {
    PROTOCOL_VERSION.to_string()
}

/// Translate a `PluginError` into the legacy `ToolError` surface.
pub fn map_plugin_error(error: PluginError) -> crate::error::ToolError {
    use crate::error::ToolError;
    match error {
        PluginError::ToolNotFound(name) => ToolError::ToolNotFound(name),
        PluginError::Io { message } => ToolError::ExecutorUnavailable(message),
        PluginError::InvalidArguments { message } => ToolError::InvalidArguments(message),
        PluginError::Internal { message } => ToolError::ExecutorUnavailable(message),
    }
}

/// Translate a canonical `Error { code, message }` frame into a
/// `ToolError`.
pub fn map_plugin_frame_error(code: &str, message: &str) -> crate::error::ToolError {
    use crate::error::ToolError;
    match code {
        "tool_not_found" => ToolError::ToolNotFound(message.to_string()),
        "invalid_arguments" => ToolError::InvalidArguments(message.to_string()),
        "io" => ToolError::ExecutorUnavailable(message.to_string()),
        // Unknown codes are treated as executor availability errors.
        _ => ToolError::ExecutorUnavailable(format!("{code}: {message}")),
    }
}

/// Parse a plugin→host response line, accepting both the canonical v2
/// shape (`{"kind":"hello_ack", ...}`) and the legacy shapes used by
/// pre-v2 plugins.
///
/// The legacy `{"kind":"hello_ack"}` becomes `HelloAck { tools: [],
/// intents: [], protocol_version: None }`; legacy
/// `{"kind":"invoked", "result": {...}}` is surfaced via the
/// [`PluginResponse::Error`] variant with a synthetic internal error.
/// Use [`parse_response_compat`] when you need to interoperate with
/// older plugins while still exposing the canonical shape internally.
pub fn parse_response_compat(line: &str) -> Result<PluginResponseFrame, serde_json::Error> {
    // Try canonical first.
    match serde_json::from_str::<PluginResponseFrame>(line) {
        Ok(frame) => Ok(frame),
        Err(canonical_error) => {
            // Try the legacy discriminator.
            #[derive(Deserialize)]
            #[serde(tag = "kind", rename_all = "snake_case")]
            enum Legacy {
                HelloAck,
                HeartbeatAck,
                Invoked {
                    #[serde(default)]
                    result: Option<serde_json::Value>,
                },
                Error {
                    error: PluginError,
                },
                ShutdownAck,
            }
            match serde_json::from_str::<Legacy>(line) {
                Ok(Legacy::HelloAck) => Ok(PluginResponseFrame::HelloAck {
                    tools: Vec::new(),
                    intents: Vec::new(),
                    protocol_version: None,
                }),
                Ok(Legacy::HeartbeatAck) => Ok(PluginResponseFrame::HeartbeatAck {
                    correlation_id: None,
                }),
                Ok(Legacy::ShutdownAck) => Ok(PluginResponseFrame::ShutdownAck {
                    correlation_id: None,
                }),
                Ok(Legacy::Invoked {
                    result: Some(value),
                }) => {
                    // Legacy tool invocations don't carry an intent
                    // correlation — surface as a generic Error so the
                    // multiplexer can route it to FIFO / legacy
                    // handlers. The original payload is preserved in
                    // the message.
                    Ok(PluginResponseFrame::Error {
                        correlation_id: None,
                        code: "invoked".to_string(),
                        message: value.to_string(),
                    })
                }
                Ok(Legacy::Invoked { result: None }) => Ok(PluginResponseFrame::Error {
                    correlation_id: None,
                    code: "invoked".to_string(),
                    message: "legacy invoked with no result".to_string(),
                }),
                Ok(Legacy::Error { error }) => Ok(PluginResponseFrame::Error {
                    correlation_id: None,
                    code: error.code().to_string(),
                    message: error.message(),
                }),
                Err(_) => Err(canonical_error),
            }
        }
    }
}

/// Parse a host→plugin request line, accepting both the canonical v2
/// shape and the legacy `{"kind":"hello","tools":[…]}` shape. The
/// legacy shape is normalized into the canonical `Hello { …, intents:
/// [], protocolVersion: None }` so callers downstream see one form.
pub fn parse_request_compat(line: &str) -> Result<PluginRequestFrame, serde_json::Error> {
    match serde_json::from_str::<PluginRequestFrame>(line) {
        Ok(frame) => Ok(frame),
        Err(canonical_error) => {
            #[derive(Deserialize)]
            #[serde(tag = "kind", rename_all = "snake_case")]
            #[allow(dead_code)]
            enum Legacy {
                Hello {
                    #[serde(default)]
                    tools: Vec<crate::definition::ToolDefinition>,
                },
                Heartbeat,
                Invoke {
                    #[serde(rename = "invocation")]
                    invocation: crate::invocation::ToolInvocation,
                },
                Shutdown,
            }
            match serde_json::from_str::<Legacy>(line) {
                Ok(Legacy::Hello { tools }) => {
                    let tools = tools
                        .into_iter()
                        .filter_map(|tool| tool.to_descriptor().ok())
                        .collect();
                    Ok(PluginRequestFrame::Hello {
                        tools,
                        intents: Vec::new(),
                        protocol_version: None,
                        correlation_id: None,
                    })
                }
                Ok(Legacy::Heartbeat) => Ok(PluginRequestFrame::Heartbeat {
                    correlation_id: None,
                }),
                Ok(Legacy::Shutdown) => Ok(PluginRequestFrame::Shutdown {
                    correlation_id: None,
                }),
                Ok(Legacy::Invoke { .. }) => {
                    // Legacy tool invocations are not exposed on the
                    // canonical request surface any more — surface as
                    // an Error frame (compat callers can read the raw
                    // line if they need to keep handling them).
                    Err(serde_json::Error::io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "legacy `invoke` request is no longer supported on the canonical wire; \
                         plugins must publish intents to receive work",
                    )))
                }
                Err(_) => Err(canonical_error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plugin_error_serialises_with_tag() {
        let err = PluginError::InvalidArguments {
            message: "x".into(),
        };
        let json = serde_json::to_string(&err).unwrap();
        assert!(json.contains("invalid_arguments"));
        assert!(json.contains("\"message\":\"x\""));
        assert_eq!(err.code(), "invalid_arguments");
    }

    #[test]
    fn canonical_hello_ack_round_trips() {
        let frame = PluginResponseFrame::HelloAck {
            tools: Vec::new(),
            intents: Vec::new(),
            protocol_version: Some(protocol_version()),
        };
        let line = serde_json::to_string(&frame).unwrap();
        let parsed = parse_response_compat(&line).unwrap();
        match parsed {
            PluginResponseFrame::HelloAck {
                protocol_version, ..
            } => {
                assert_eq!(protocol_version.as_deref(), Some("2"));
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn legacy_hello_ack_parses_to_canonical() {
        let parsed = parse_response_compat(r#"{"kind":"hello_ack"}"#).unwrap();
        match parsed {
            PluginResponseFrame::HelloAck {
                tools,
                intents,
                protocol_version,
            } => {
                assert!(tools.is_empty());
                assert!(intents.is_empty());
                assert!(protocol_version.is_none());
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn legacy_heartbeat_ack_parses_to_canonical() {
        let parsed = parse_response_compat(r#"{"kind":"heartbeat_ack"}"#).unwrap();
        assert!(matches!(parsed, PluginResponseFrame::HeartbeatAck { .. }));
    }

    #[test]
    fn legacy_shutdown_ack_parses_to_canonical() {
        let parsed = parse_response_compat(r#"{"kind":"shutdown_ack"}"#).unwrap();
        assert!(matches!(parsed, PluginResponseFrame::ShutdownAck { .. }));
    }

    #[test]
    fn legacy_hello_parses_to_canonical_with_empty_intents() {
        let parsed =
            parse_request_compat(r#"{"kind":"hello","tools":[],"protocolVersion":"1"}"#).unwrap();
        match parsed {
            PluginRequestFrame::Hello {
                tools,
                intents,
                protocol_version,
                ..
            } => {
                assert!(tools.is_empty());
                assert!(intents.is_empty());
                assert_eq!(protocol_version.as_deref(), Some("1"));
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn new_intent_frames_round_trip() {
        let request = PluginRequestFrame::InvokeIntent {
            correlation_id: "inv-1".into(),
            invocation: Box::new(opencot_protocol::IntentInvocation {
                invocation_id: "inv-1".into(),
                intent_id: "test.jest".into(),
                run_id: "run-1".into(),
                conversation_id: "conv-1".into(),
                user_message: opencot_protocol::requests::ChatMessage {
                    message_id: None,
                    role: opencot_protocol::requests::ChatRole::User,
                    content: "go".into(),
                    tool_call: None,
                    reasoning: None,
                },
                arguments: json!({}),
                contribution: None,
            }),
        };
        let line = serde_json::to_string(&request).unwrap();
        let parsed: PluginRequestFrame = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed.correlation_id().unwrap().as_str(), "inv-1");
    }
}
