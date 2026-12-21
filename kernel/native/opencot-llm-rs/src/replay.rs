// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Provider-native replay envelope.
//!
//! pi-ai and the DeepSeek adapter persist two things between requests:
//!
//! * the assistant message's **content blocks** (text, thinking,
//!   tool-call) — owned by the host, opaque to providers, and edited
//!   freely;
//! * a **replay envelope** carrying the provider's response metadata
//!   — `api`, `provider`, `model`, `responseModel`, `responseId`,
//!   `providerThinkingLevel`, `stopReason` — plus per-block
//!   *signatures* (`text_signature`, `thinking_signature`,
//!   `thought_signature`) the provider needs to maintain its
//!   cross-turn internal state (Anthropic thinking blocks, OpenAI
//!   reasoning ids).
//!
//! Sending only the content blocks would cause the provider to reject
//! the replay ("missing signature") or, worse, treat it as fresh
//! output and re-charge the model's cost. Sending only the envelope
//! would lose the user's edits. The split is necessary because the
//! host owns the content and the provider owns the metadata.
//!
//! This module mirrors `dsh-llm-pi-ai`'s `replay.ts`: a single versioned
//! JSON shape, a [`to_replay_envelope`] projection from a
//! [`crate::types::AssistantMessage`], and a [`replayed_message`]
//! builder that recomposes the two halves.

use crate::error::LlmError;
use crate::types::{AssistantMessage, AssistantRole, Content, StopReason, Usage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The replay envelope persisted alongside an assistant message.
///
/// Two halves:
///
/// * [`ReplayResponse`] — provider-level metadata for the response
///   (api, model, id, thinking level, stop reason);
/// * [`ReplayBlock`] — per-block signature so the provider can
///   continue its own internal accounting on a later request.
///
/// Wire-stable: the `version` field lets future implementations
/// detect older envelopes and either upgrade or degrade gracefully.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayEnvelope {
    pub response: ReplayResponse,
    pub blocks: Vec<ReplayBlock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayResponse {
    /// Marker for future-format detection; today this is always `1`.
    pub version: u32,
    /// Wire protocol the response was produced under (`anthropic-messages`,
    /// `openai-completions`, `openai-responses`, …).
    pub api: String,
    /// Catalog provider id (`anthropic`, `openai`, …).
    pub provider: String,
    /// The model id requested by the caller.
    pub model: String,
    /// The model id the provider reported (`response.model`); absent
    /// when the provider did not report one. Anthropic reports aliases
    /// here, so a replay uses this in preference to `model` on
    /// Anthropic routes.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub response_model: Option<String>,
    /// Provider's response id (when the protocol supplies one).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub response_id: Option<String>,
    /// The thinking level the provider actually used; may differ from
    /// what the caller requested when the model's range did not
    /// include it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provider_thinking_level: Option<String>,
    pub stop_reason: StopReason,
}

/// One entry per assistant content block. The block's `type` must
/// match the durable [`Content`] entry at the same index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ReplayBlock {
    /// Matches a [`Content::Text`] entry.
    Text {
        #[serde(rename = "textSignature", skip_serializing_if = "Option::is_none", default)]
        text_signature: Option<String>,
    },
    /// Matches a [`Content::Thinking`] entry.
    Thinking {
        #[serde(rename = "thinkingSignature", skip_serializing_if = "Option::is_none", default)]
        thinking_signature: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        redacted: Option<bool>,
    },
    /// Matches a [`Content::ToolCall`] entry.
    ToolCall {
        #[serde(rename = "thoughtSignature", skip_serializing_if = "Option::is_none", default)]
        thought_signature: Option<String>,
    },
}

/// Project a successful pi-ai response into a [`ReplayEnvelope`].
///
/// Per-block entries are index-aligned with the message's content so
/// [`replayed_message`] can match them up one-to-one.
pub fn to_replay_envelope(message: &AssistantMessage) -> ReplayEnvelope {
    let response = ReplayResponse {
        version: 1,
        api: message.api.clone(),
        provider: message.provider.clone(),
        model: message.model.clone(),
        response_model: message.response_model.clone(),
        response_id: message.response_id.clone(),
        provider_thinking_level: message.provider_thinking_level.clone(),
        stop_reason: message.stop_reason.clone(),
    };
    let blocks = message
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text_signature, .. } => Some(ReplayBlock::Text {
                text_signature: text_signature.clone(),
            }),
            Content::Thinking {
                thinking_signature,
                redacted,
                ..
            } => Some(ReplayBlock::Thinking {
                thinking_signature: thinking_signature.clone(),
                redacted: *redacted,
            }),
            Content::ToolCall {
                thought_signature, ..
            } => Some(ReplayBlock::ToolCall {
                thought_signature: thought_signature.clone(),
            }),
            // `Content::Image` is provider-neutral content (no
            // signature the host cares about), so the replay envelope
            // omits it; the durable content is enough for replays.
            Content::Image { .. } => None,
        })
        .collect();
    ReplayEnvelope { response, blocks }
}

/// Merge a [`ReplayEnvelope`] with durable content blocks to produce
/// a replayed [`AssistantMessage`]. The envelope's `blocks` array
/// must be the same length as `content` and each entry must agree on
/// its variant; a mismatch raises [`LlmError::InvalidRequest`] so
/// the caller can choose to drop the envelope and re-send as
/// provider-neutral content.
///
/// `content` is authoritative — the envelope only restores native
/// fidelity. The merged message keeps `stop_reason` from the envelope
/// (not from `content`); usage is reset to zeros because the replay
/// is being done from history.
pub fn replayed_message(
    response_id: &str,
    model: &str,
    provider: &str,
    api: &str,
    content: Vec<Content>,
    envelope: ReplayEnvelope,
) -> Result<AssistantMessage, LlmError> {
    let _ = (response_id, provider, api); // currently unused: model identity comes from the envelope
    // `Image` blocks are content-only and do not participate in the
    // replay envelope, so count / kind checks ignore them.
    let replayable: Vec<&Content> = content
        .iter()
        .filter(|block| !matches!(block, Content::Image { .. }))
        .collect();
    if envelope.blocks.len() != replayable.len() {
        return Err(LlmError::InvalidRequest(format!(
            "replay envelope block count ({}) does not match content ({})",
            envelope.blocks.len(),
            replayable.len()
        )));
    }
    for (index, (block, replay)) in replayable.iter().zip(envelope.blocks.iter()).enumerate() {
        let kind_ok = matches!(
            (block, replay),
            (Content::Text { .. }, ReplayBlock::Text { .. })
                | (Content::Thinking { .. }, ReplayBlock::Thinking { .. })
                | (Content::ToolCall { .. }, ReplayBlock::ToolCall { .. })
        );
        if !kind_ok {
            return Err(LlmError::InvalidRequest(format!(
                "replay block {index} kind does not match content kind"
            )));
        }
    }
    // Walk the full content list and consume the envelope's blocks in
    // lock-step; `Image` blocks have no envelope entry, so we copy
    // them through unchanged and do NOT advance the envelope
    // iterator for them.
    let mut block_iter = envelope.blocks.into_iter();
    let merged_content: Vec<Content> = content
        .into_iter()
        .map(|block| match block {
            Content::Image { data, mime_type } => Content::Image { data, mime_type },
            Content::Text { text, .. } => {
                let replay = block_iter.next();
                match replay {
                    Some(ReplayBlock::Text { text_signature }) => Content::Text {
                        text,
                        text_signature,
                    },
                    _ => unreachable!("kind mismatch already rejected"),
                }
            }
            Content::Thinking {
                thinking,
                thinking_signature: _,
                redacted: _,
            } => {
                let replay = block_iter.next();
                match replay {
                    Some(ReplayBlock::Thinking {
                        thinking_signature,
                        redacted,
                    }) => Content::Thinking {
                        thinking,
                        thinking_signature,
                        redacted,
                    },
                    _ => unreachable!("kind mismatch already rejected"),
                }
            }
            Content::ToolCall {
                id,
                name,
                arguments,
                thought_signature: _,
                namespace,
            } => {
                let replay = block_iter.next();
                match replay {
                    Some(ReplayBlock::ToolCall { thought_signature }) => Content::ToolCall {
                        id,
                        name,
                        arguments,
                        thought_signature,
                        namespace,
                    },
                    _ => unreachable!("kind mismatch already rejected"),
                }
            }
        })
        .collect();

    let response_model = envelope.response.response_model.clone().unwrap_or_else(|| model.to_string());
    Ok(AssistantMessage {
        role: AssistantRole::Assistant,
        content: merged_content,
        api: envelope.response.api.clone(),
        provider: envelope.response.provider.clone(),
        model: envelope.response.model.clone(),
        response_model: Some(response_model),
        response_id: envelope.response.response_id.clone(),
        provider_thinking_level: envelope.response.provider_thinking_level.clone(),
        diagnostics: None,
        usage: Usage::default(),
        stop_reason: envelope.response.stop_reason.clone(),
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    })
}

/// Drop a malformed envelope and reconstruct a provider-neutral
/// assistant message from the durable content alone. Used when the
/// caller does not trust the envelope (newer version, kind mismatch,
/// …) and would rather degrade the one message than fail the
/// request.
pub fn foreign_message(
    content: Vec<Content>,
    stop_reason: StopReason,
) -> AssistantMessage {
    let stop_reason = if matches!(stop_reason, StopReason::Pending) {
        StopReason::Stop
    } else {
        stop_reason
    };
    AssistantMessage {
        role: AssistantRole::Assistant,
        content,
        api: "dsh-foreign".to_string(),
        provider: "dsh-foreign".to_string(),
        model: "dsh-foreign".to_string(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason,
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        timestamp: 0,
    }
}

// `BTreeMap` is used elsewhere in this module's signature surface but
// not directly; silence the dead-import lint.
#[allow(dead_code)]
fn _keep_btreemap_in_scope(_: &BTreeMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::StopReason;
    use serde_json::json;

    fn sample_message() -> AssistantMessage {
        AssistantMessage {
            role: AssistantRole::Assistant,
            content: vec![
                Content::Text {
                    text: "hi".into(),
                    text_signature: Some("ts-1".into()),
                },
                Content::Thinking {
                    thinking: "thinking".into(),
                    thinking_signature: Some("sig-2".into()),
                    redacted: Some(false),
                },
                Content::ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: BTreeMap::from([("msg".into(), json!("hi"))]),
                    thought_signature: Some("ts-3".into()),
                    namespace: None,
                },
            ],
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4-5".into(),
            response_model: Some("claude-sonnet-4-5".into()),
            response_id: Some("resp-1".into()),
            provider_thinking_level: Some("high".into()),
            diagnostics: None,
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            deferred: None,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            timestamp: 0,
        }
    }

    #[test]
    fn envelope_round_trips_through_serde() {
        let env = to_replay_envelope(&sample_message());
        let json = serde_json::to_string(&env).unwrap();
        let back: ReplayEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(back, env);
    }

    #[test]
    fn envelope_uses_kebab_case_block_tags() {
        let env = to_replay_envelope(&sample_message());
        let json = serde_json::to_string(&env).unwrap();
        assert!(json.contains("\"type\":\"text\""));
        assert!(json.contains("\"type\":\"thinking\""));
        assert!(json.contains("\"type\":\"tool-call\""));
        assert!(json.contains("textSignature"));
    }

    #[test]
    fn envelope_camel_cases_top_level_fields() {
        let env = to_replay_envelope(&sample_message());
        let json = serde_json::to_string(&env).unwrap();
        assert!(json.contains("responseModel"));
        assert!(json.contains("responseId"));
        assert!(json.contains("providerThinkingLevel"));
        assert!(json.contains("stopReason"));
    }

    #[test]
    fn replayed_message_restores_signatures_into_content() {
        let env = to_replay_envelope(&sample_message());
        let content = vec![
            Content::Text {
                text: "edited".into(),
                text_signature: None,
            },
            Content::Thinking {
                thinking: "edited-think".into(),
                thinking_signature: None,
                redacted: None,
            },
            Content::ToolCall {
                id: "call-1".into(),
                name: "echo".into(),
                arguments: BTreeMap::from([("msg".into(), json!("edited"))]),
                thought_signature: None,
                namespace: None,
            },
        ];
        let merged = replayed_message("rid", "claude-sonnet-4-5", "anthropic", "anthropic-messages", content, env).unwrap();
        match &merged.content[0] {
            Content::Text { text, text_signature } => {
                assert_eq!(text, "edited");
                assert_eq!(text_signature.as_deref(), Some("ts-1"));
            }
            _ => panic!("expected text"),
        }
        match &merged.content[1] {
            Content::Thinking {
                thinking,
                thinking_signature,
                redacted,
            } => {
                assert_eq!(thinking, "edited-think");
                assert_eq!(thinking_signature.as_deref(), Some("sig-2"));
                assert_eq!(*redacted, Some(false));
            }
            _ => panic!("expected thinking"),
        }
        match &merged.content[2] {
            Content::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
                ..
            } => {
                assert_eq!(id, "call-1");
                assert_eq!(name, "echo");
                assert_eq!(arguments.get("msg"), Some(&json!("edited")));
                assert_eq!(thought_signature.as_deref(), Some("ts-3"));
            }
            _ => panic!("expected tool call"),
        }
        assert_eq!(merged.api, "anthropic-messages");
        assert_eq!(merged.provider, "anthropic");
        assert_eq!(merged.response_id.as_deref(), Some("resp-1"));
        assert_eq!(merged.provider_thinking_level.as_deref(), Some("high"));
        assert!(matches!(merged.stop_reason, StopReason::ToolUse));
    }

    #[test]
    fn replay_block_count_mismatch_is_an_error() {
        let env = to_replay_envelope(&sample_message());
        let content = vec![Content::Text {
            text: "only one".into(),
            text_signature: None,
        }];
        let err = replayed_message("rid", "claude-sonnet-4-5", "anthropic", "anthropic-messages", content, env).unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest(_)));
    }

    #[test]
    fn replay_block_kind_mismatch_is_an_error() {
        // Envelope was built from a Text + Thinking + ToolCall
        // message; we now supply content with the same length but a
        // different ordering (Text + Text + Text).
        let env = to_replay_envelope(&sample_message());
        let content = vec![
            Content::Text {
                text: "a".into(),
                text_signature: None,
            },
            Content::Text {
                text: "b".into(),
                text_signature: None,
            },
            Content::Text {
                text: "c".into(),
                text_signature: None,
            },
        ];
        let err = replayed_message("rid", "claude-sonnet-4-5", "anthropic", "anthropic-messages", content, env).unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest(_)));
    }

    #[test]
    fn foreign_message_marks_api_as_dsh_foreign() {
        let merged = foreign_message(
            vec![Content::Text {
                text: "x".into(),
                text_signature: None,
            }],
            StopReason::Stop,
        );
        assert_eq!(merged.api, "dsh-foreign");
        assert_eq!(merged.provider, "dsh-foreign");
        assert!(matches!(merged.stop_reason, StopReason::Stop));
    }

    #[test]
    fn foreign_message_promotes_pending_to_stop() {
        let merged = foreign_message(vec![], StopReason::Pending);
        assert!(matches!(merged.stop_reason, StopReason::Stop));
    }

    #[test]
    fn envelope_optional_fields_are_omitted_when_none() {
        let mut msg = sample_message();
        msg.response_model = None;
        msg.response_id = None;
        msg.provider_thinking_level = None;
        let env = to_replay_envelope(&msg);
        let json = serde_json::to_string(&env).unwrap();
        assert!(!json.contains("responseModel"));
        assert!(!json.contains("responseId"));
        assert!(!json.contains("providerThinkingLevel"));
    }

    #[test]
    fn replayed_message_with_no_response_model_uses_requested_model() {
        // Build a 1-block message so the content and envelope counts
        // match: this test isolates the response_model fallback, not
        // the count check.
        let mut msg = sample_message();
        msg.content = vec![Content::Text {
            text: "x".into(),
            text_signature: None,
        }];
        let mut env = to_replay_envelope(&msg);
        env.response.response_model = None;
        let content = vec![Content::Text {
            text: "x".into(),
            text_signature: None,
        }];
        let merged = replayed_message("rid", "claude-sonnet-4-5", "anthropic", "anthropic-messages", content, env).unwrap();
        // With response_model absent, the replay falls back to the
        // caller-supplied requested model id.
        assert_eq!(merged.response_model.as_deref(), Some("claude-sonnet-4-5"));
    }
}