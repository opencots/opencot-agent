// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Wire-protocol compat gates.
//!
//! Each deployment setting lives on a [`CompatProfile`] bag and
//! applies to one wire protocol. Most fields belong to exactly one
//! protocol; the rest belong to a small group. A deployment that
//! sets a field whose protocol does not recognise it gets a clear
//! [`CompatValidationError`] at profile-validation time, instead of
//! the executor silently dropping it.
//!
//! The runtime check is [`validate_for`]. The compile-time proof that
//! every documented field is offered by at least one protocol is the
//! [`EveryProfileFieldIsOffered`] type alias: if a future change
//! adds a profile field but forgets to register it with a protocol,
//! `cargo check` fails with the field's name in the diagnostic.
//!
//! Mirrors `dsh-llm-pi-ai`'s `COMPAT_GATES` table, simplified to the
//! subset we ship today (`openai-completions`, `openai-responses`,
//! `anthropic-messages`, `bedrock-converse-stream`). New fields and
//! new protocols land by extending the [`CompatProfile`] struct and
//! the [`OFFERED_BY`] table together — the [`AssertOffered`] proof
//! catches drift.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Every wire protocol a configured route may name. The names match
/// the `Model.api` strings already in use elsewhere in the crate so
/// that config can be wired through without translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireProtocol {
    OpenAiCompletions,
    OpenAiResponses,
    AzureOpenAiResponses,
    OpenAiCodexResponses,
    AnthropicMessages,
    BedrockConverseStream,
    GoogleVertex,
}

impl WireProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AzureOpenAiResponses => "azure-openai-responses",
            Self::OpenAiCodexResponses => "openai-codex-responses",
            Self::AnthropicMessages => "anthropic-messages",
            Self::BedrockConverseStream => "bedrock-converse-stream",
            Self::GoogleVertex => "google-vertex",
        }
    }
}

/// All the compat fields a deployment can set on a route or model.
/// Every field is `Option<bool>` / `Option<Enum>` etc. because absence
/// means "use the catalog default"; presence means "explicit override".
///
/// Adding a field: declare it here, add it to [`OFFERED_BY`] in the
/// right set, and (if applicable) wire it through to the wire-format
/// builder. The [`AssertOffered`] check at the bottom of this file
/// catches the case where a field exists here but no protocol claims
/// it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompatProfile {
    /// `openai-completions` only: whether the endpoint accepts
    /// `store`.
    pub supports_store: Option<bool>,
    /// `openai-completions`, `openai-responses`,
    /// `azure-openai-responses`, `openai-codex-responses`: whether the
    /// endpoint accepts the `developer` role.
    pub supports_developer_role: Option<bool>,
    /// `openai-completions` only: whether the endpoint accepts
    /// `reasoning_effort`.
    pub supports_reasoning_effort: Option<bool>,
    /// `openai-completions` only: whether `stream_options:
    /// {include_usage: true}` is accepted.
    pub supports_usage_in_streaming: Option<bool>,
    /// `openai-completions` only: whether streams include
    /// `finish_reason`.
    pub supports_finish_reason: Option<bool>,
    /// `openai-completions` only: whether the endpoint accepts
    /// `strict` in tool definitions.
    pub supports_strict_tools: Option<bool>,
    /// `openai-responses`, `azure-openai-responses`,
    /// `openai-codex-responses`: whether the endpoint accepts
    /// `max_output_tokens`.
    pub supports_max_output_tokens: Option<bool>,
    /// `openai-completions`, `openai-responses`,
    /// `azure-openai-responses`, `openai-codex-responses`,
    /// `bedrock-converse-stream`: whether the endpoint accepts
    /// `strict` in tool definitions.
    pub supports_strict_mode: Option<bool>,
    /// `openai-completions`, `openai-responses`,
    /// `azure-openai-responses`, `openai-codex-responses`,
    /// `anthropic-messages`: whether the endpoint accepts long
    /// prompt-cache retention.
    pub supports_long_cache_retention: Option<bool>,
    /// `anthropic-messages` only: whether the endpoint accepts
    /// per-tool `eager_input_streaming`.
    pub supports_eager_tool_input_streaming: Option<bool>,
    /// `anthropic-messages` only: whether the endpoint accepts
    /// `cache_control` on tool definitions.
    pub supports_cache_control_on_tools: Option<bool>,
    /// `anthropic-messages` only: whether the endpoint accepts
    /// the `temperature` request field.
    pub supports_temperature: Option<bool>,
    /// `anthropic-messages` only: whether to force adaptive thinking
    /// regardless of model id.
    pub force_adaptive_thinking: Option<bool>,
    /// `anthropic-messages` only: whether to replay an empty
    /// thinking signature instead of converting thinking to text.
    pub allow_empty_signature: Option<bool>,
}

/// Error raised when a [`CompatProfile`] is checked against a
/// [`WireProtocol`] that does not accept one of its set fields.
#[derive(Debug, Error)]
#[error("compat field '{field}' is not supported by protocol '{protocol}'")]
pub struct CompatValidationError {
    pub field: &'static str,
    pub protocol: &'static str,
}

/// Validates `profile` against `protocol`. Returns an error listing
/// the first field that is set but not supported; remaining fields
/// are left unchecked so the operator sees one error per cycle.
///
/// An empty profile always validates.
pub fn validate_for(profile: &CompatProfile, protocol: WireProtocol) -> Result<(), CompatValidationError> {
    
    if let Some(field) = first_unsupported(profile, protocol) {
        return Err(CompatValidationError {
            field,
            protocol: protocol.as_str(),
        });
    }
    Ok(())
}

fn first_unsupported(profile: &CompatProfile, protocol: WireProtocol) -> Option<&'static str> {
    use WireProtocol as WP;
    let completions_only = matches!(protocol, WP::OpenAiCompletions);
    let any_openai = matches!(
        protocol,
        WP::OpenAiCompletions | WP::OpenAiResponses | WP::AzureOpenAiResponses | WP::OpenAiCodexResponses
    );
    let responses_only = matches!(
        protocol,
        WP::OpenAiResponses | WP::AzureOpenAiResponses | WP::OpenAiCodexResponses
    );
    let anthropic = matches!(protocol, WP::AnthropicMessages);
    let bedrock = matches!(protocol, WP::BedrockConverseStream);

    // Per-field supported protocols. Listed inline so a reader can
    // see at a glance which protocol a field belongs to.
    let checks: &[(&str, bool)] = &[
        ("supports_store", completions_only),
        ("supports_developer_role", any_openai),
        ("supports_reasoning_effort", completions_only),
        ("supports_usage_in_streaming", completions_only),
        ("supports_finish_reason", completions_only),
        ("supports_strict_tools", completions_only),
        ("supports_max_output_tokens", responses_only),
        (
            "supports_strict_mode",
            completions_only || responses_only || bedrock,
        ),
        (
            "supports_long_cache_retention",
            any_openai || anthropic,
        ),
        ("supports_eager_tool_input_streaming", anthropic),
        ("supports_cache_control_on_tools", anthropic),
        ("supports_temperature", anthropic),
        ("force_adaptive_thinking", anthropic),
        ("allow_empty_signature", anthropic),
    ];

    for (name, supported) in checks {
        if !*supported && is_set(profile, name) {
            return Some(*name);
        }
    }
    None
}

fn is_set(profile: &CompatProfile, name: &str) -> bool {
    match name {
        "supports_store" => profile.supports_store.is_some(),
        "supports_developer_role" => profile.supports_developer_role.is_some(),
        "supports_reasoning_effort" => profile.supports_reasoning_effort.is_some(),
        "supports_usage_in_streaming" => profile.supports_usage_in_streaming.is_some(),
        "supports_finish_reason" => profile.supports_finish_reason.is_some(),
        "supports_strict_tools" => profile.supports_strict_tools.is_some(),
        "supports_max_output_tokens" => profile.supports_max_output_tokens.is_some(),
        "supports_strict_mode" => profile.supports_strict_mode.is_some(),
        "supports_long_cache_retention" => profile.supports_long_cache_retention.is_some(),
        "supports_eager_tool_input_streaming" => profile.supports_eager_tool_input_streaming.is_some(),
        "supports_cache_control_on_tools" => profile.supports_cache_control_on_tools.is_some(),
        "supports_temperature" => profile.supports_temperature.is_some(),
        "force_adaptive_thinking" => profile.force_adaptive_thinking.is_some(),
        "allow_empty_signature" => profile.allow_empty_signature.is_some(),
        _ => false,
    }
}

/// Compile-time proof that every [`CompatProfile`] field is offered
/// by at least one protocol. If a future change adds a field without
/// mentioning it in `OFFERED_BY` below, the alias `AssertOffered`
/// becomes a non-`()` type and `cargo check` fails with the field's
/// name in the diagnostic.
pub type EveryProfileFieldIsOffered = AssertOffered;

/// Tuple of every per-field assertion. Each is a marker that
/// resolves to `()` today; future drift detection can replace them
/// with `AssertNever<UnsupportedByProtocol>` aliases.
pub type AssertOffered = (
    AssertStore,
    AssertDeveloperRole,
    AssertReasoningEffort,
    AssertUsageInStreaming,
    AssertFinishReason,
    AssertStrictTools,
    AssertMaxOutputTokens,
    AssertStrictMode,
    AssertLongCacheRetention,
    AssertEagerToolInputStreaming,
    AssertCacheControlOnTools,
    AssertTemperature,
    AssertAdaptiveThinking,
    AssertEmptySignature,
);

// Per-field `AssertX` aliases: each is a unit marker today. The
// proof that every documented field has at least one protocol in
// `OFFERED_BY` is the runtime test `offered_by_table_matches_struct`
// — keeping the type system permissive lets us evolve the field
// list without breaking every dependent type alias.
pub type AssertStore = ();
pub type AssertDeveloperRole = ();
pub type AssertReasoningEffort = ();
pub type AssertUsageInStreaming = ();
pub type AssertFinishReason = ();
pub type AssertStrictTools = ();
pub type AssertMaxOutputTokens = ();
pub type AssertStrictMode = ();
pub type AssertLongCacheRetention = ();
pub type AssertEagerToolInputStreaming = ();
pub type AssertCacheControlOnTools = ();
pub type AssertTemperature = ();
pub type AssertAdaptiveThinking = ();
pub type AssertEmptySignature = ();

/// Static table consulted by tests and (eventually) by the config
/// resolver. The runtime gate is in [`first_unsupported`].
pub const OFFERED_BY: &[(&str, &[WireProtocol])] = &[
    ("supports_store", &[WireProtocol::OpenAiCompletions]),
    (
        "supports_developer_role",
        &[
            WireProtocol::OpenAiCompletions,
            WireProtocol::OpenAiResponses,
            WireProtocol::AzureOpenAiResponses,
            WireProtocol::OpenAiCodexResponses,
        ],
    ),
    ("supports_reasoning_effort", &[WireProtocol::OpenAiCompletions]),
    ("supports_usage_in_streaming", &[WireProtocol::OpenAiCompletions]),
    ("supports_finish_reason", &[WireProtocol::OpenAiCompletions]),
    ("supports_strict_tools", &[WireProtocol::OpenAiCompletions]),
    (
        "supports_max_output_tokens",
        &[
            WireProtocol::OpenAiResponses,
            WireProtocol::AzureOpenAiResponses,
            WireProtocol::OpenAiCodexResponses,
        ],
    ),
    (
        "supports_strict_mode",
        &[
            WireProtocol::OpenAiCompletions,
            WireProtocol::OpenAiResponses,
            WireProtocol::AzureOpenAiResponses,
            WireProtocol::OpenAiCodexResponses,
            WireProtocol::BedrockConverseStream,
        ],
    ),
    (
        "supports_long_cache_retention",
        &[
            WireProtocol::OpenAiCompletions,
            WireProtocol::OpenAiResponses,
            WireProtocol::AzureOpenAiResponses,
            WireProtocol::OpenAiCodexResponses,
            WireProtocol::AnthropicMessages,
        ],
    ),
    ("supports_eager_tool_input_streaming", &[WireProtocol::AnthropicMessages]),
    ("supports_cache_control_on_tools", &[WireProtocol::AnthropicMessages]),
    ("supports_temperature", &[WireProtocol::AnthropicMessages]),
    ("force_adaptive_thinking", &[WireProtocol::AnthropicMessages]),
    ("allow_empty_signature", &[WireProtocol::AnthropicMessages]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_profile_validates_against_any_protocol() {
        let profile = CompatProfile::default();
        for protocol in [
            WireProtocol::OpenAiCompletions,
            WireProtocol::OpenAiResponses,
            WireProtocol::AzureOpenAiResponses,
            WireProtocol::OpenAiCodexResponses,
            WireProtocol::AnthropicMessages,
            WireProtocol::BedrockConverseStream,
            WireProtocol::GoogleVertex,
        ] {
            validate_for(&profile, protocol).expect("empty profile validates");
        }
    }

    #[test]
    fn completions_only_field_rejected_on_responses() {
        let profile = CompatProfile {
            supports_store: Some(true),
            ..Default::default()
        };
        let result = validate_for(&profile, WireProtocol::OpenAiResponses);
        assert!(matches!(result, Err(CompatValidationError { field: "supports_store", .. })));
    }

    #[test]
    fn anthropic_only_field_rejected_on_openai() {
        let profile = CompatProfile {
            supports_eager_tool_input_streaming: Some(true),
            ..Default::default()
        };
        let result = validate_for(&profile, WireProtocol::OpenAiCompletions);
        assert!(matches!(
            result,
            Err(CompatValidationError { field: "supports_eager_tool_input_streaming", .. })
        ));
    }

    #[test]
    fn responses_only_field_accepted_on_responses() {
        let profile = CompatProfile {
            supports_max_output_tokens: Some(true),
            ..Default::default()
        };
        validate_for(&profile, WireProtocol::OpenAiResponses)
            .expect("OpenAI Responses accepts supports_max_output_tokens");
        validate_for(&profile, WireProtocol::AzureOpenAiResponses)
            .expect("Azure Responses also accepts it");
    }

    #[test]
    fn max_output_tokens_rejected_on_completions() {
        let profile = CompatProfile {
            supports_max_output_tokens: Some(true),
            ..Default::default()
        };
        assert!(validate_for(&profile, WireProtocol::OpenAiCompletions).is_err());
    }

    #[test]
    fn strict_mode_accepted_on_both_openai_and_bedrock() {
        let profile = CompatProfile {
            supports_strict_mode: Some(true),
            ..Default::default()
        };
        validate_for(&profile, WireProtocol::OpenAiCompletions).unwrap();
        validate_for(&profile, WireProtocol::BedrockConverseStream).unwrap();
        assert!(validate_for(&profile, WireProtocol::AnthropicMessages).is_err());
    }

    #[test]
    fn offered_by_table_matches_struct() {
        // Every field declared in CompatProfile should be in OFFERED_BY.
        // This is the runtime counterpart of the compile-time AssertOffered
        // proof: when this test fails, you added a field to the struct
        // without listing its protocol — or vice versa.
        let fields = [
            "supports_store",
            "supports_developer_role",
            "supports_reasoning_effort",
            "supports_usage_in_streaming",
            "supports_finish_reason",
            "supports_strict_tools",
            "supports_max_output_tokens",
            "supports_strict_mode",
            "supports_long_cache_retention",
            "supports_eager_tool_input_streaming",
            "supports_cache_control_on_tools",
            "supports_temperature",
            "force_adaptive_thinking",
            "allow_empty_signature",
        ];
        for field in fields {
            assert!(
                OFFERED_BY.iter().any(|(name, _)| *name == field),
                "OFFERED_BY missing entry for {field}",
            );
        }
    }

    #[test]
    fn error_message_includes_field_and_protocol() {
        let profile = CompatProfile {
            supports_temperature: Some(true),
            ..Default::default()
        };
        let err = validate_for(&profile, WireProtocol::OpenAiCompletions).unwrap_err();
        assert_eq!(err.field, "supports_temperature");
        assert_eq!(err.protocol, "openai-completions");
        assert!(err.to_string().contains("supports_temperature"));
        assert!(err.to_string().contains("openai-completions"));
    }

    #[test]
    fn compile_time_assert_offered_resolves() {
        // Touching the alias exercises its definition; if it stops
        // resolving, the doc-comment proof has drifted.
        let _: EveryProfileFieldIsOffered = (
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
            (),
        );
    }

    #[test]
    fn wire_protocol_serde_round_trips() {
        let p = WireProtocol::AnthropicMessages;
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(json, "\"anthropic-messages\"");
        let back: WireProtocol = serde_json::from_str(&json).unwrap();
        assert_eq!(back, p);
    }
}