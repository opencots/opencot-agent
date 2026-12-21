// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Wire-protocol dispatch table.
//!
//! Each model declares the wire protocol it speaks via [`Model::api`]
//! (e.g. `"openai-completions"`, `"openai-responses"`,
//! `"anthropic-messages"`, `"bedrock-converse-stream"`). The
//! dispatch table maps each protocol to the streaming executor that
//! drives it.
//!
//! Adding a protocol is a three-step change:
//!
//! 1. add a new `ProviderStream` function for the protocol;
//! 2. add a `pub const` named entry to [`PROTOCOLS`];
//! 3. add the constant to [`supported_protocols`] in the order the
//!    surface should present it.
//!
//! Providers whose models already declare the protocol pick the
//! right executor automatically; providers that point a route at an
//! explicit protocol build the executor through
//! [`build_provider_stream`].

use crate::compat::AbortSignal;
use crate::error::LlmError;
use crate::types::{LlmRequest, Model};
use crate::utils::stream::LlmStream;
use std::collections::BTreeMap;
use std::time::Duration;

/// Identifier for the wire protocols we implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProtocolId(pub &'static str);

impl ProtocolId {
    pub const OPENAI_COMPLETIONS: ProtocolId = ProtocolId("openai-completions");
    pub const OPENAI_RESPONSES: ProtocolId = ProtocolId("openai-responses");
    pub const ANTHROPIC_MESSAGES: ProtocolId = ProtocolId("anthropic-messages");
    pub const BEDROCK_CONVERSE_STREAM: ProtocolId = ProtocolId("bedrock-converse-stream");
    pub const GOOGLE_VERTEX: ProtocolId = ProtocolId("google-vertex");
    pub const MISTRAL_CONVERSATIONS: ProtocolId = ProtocolId("mistral-conversations");

    pub fn as_str(self) -> &'static str {
        self.0
    }
}

/// Function signature every wire-protocol executor satisfies.
pub type ProviderStream = fn(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError>;

/// Static dispatch table: protocol name → executor function.
///
/// `openai-completions`, `openai-responses`, and `anthropic-messages`
/// are real streaming executors; the others are placeholders that
/// return [`LlmError::UnsupportedApi`] with a clear message about what
/// configuration would be required to enable them.
pub static PROTOCOLS: &[(&str, ProtocolEntry)] = &[
    (
        ProtocolId::OPENAI_COMPLETIONS.0,
        ProtocolEntry::implemented(openai_completions_stream),
    ),
    (
        ProtocolId::OPENAI_RESPONSES.0,
        ProtocolEntry::implemented(openai_responses_stream),
    ),
    (
        ProtocolId::ANTHROPIC_MESSAGES.0,
        ProtocolEntry::implemented(anthropic_messages_stream),
    ),
    (
        ProtocolId::BEDROCK_CONVERSE_STREAM.0,
        ProtocolEntry::placeholder(
            "bedrock-converse-stream requires AWS SigV4 credentials and a region; \
             opencot-llm-rs does not yet implement the signer",
        ),
    ),
    (
        ProtocolId::GOOGLE_VERTEX.0,
        ProtocolEntry::placeholder(
            "google-vertex requires application-default credentials, a project \
             id, and a region; opencot-llm-rs does not yet implement the auth flow",
        ),
    ),
    (
        ProtocolId::MISTRAL_CONVERSATIONS.0,
        ProtocolEntry::placeholder(
            "mistral-conversations uses a different request shape than the \
             OpenAI-compatible executor; opencot-llm-rs does not yet implement it",
        ),
    ),
];

/// One slot in the dispatch table. `Placeholder` entries return
/// [`LlmError::UnsupportedApi`] without performing any I/O so callers
/// can detect the missing implementation from a clean error code
/// rather than a panic.
#[derive(Clone, Copy)]
pub struct ProtocolEntry {
    stream: Option<ProviderStream>,
    /// Why this entry is a placeholder. `None` for implemented
    /// protocols; `Some(_)` for not-yet-implemented protocols.
    placeholder_reason: Option<&'static str>,
}

impl ProtocolEntry {
    const fn implemented(stream: ProviderStream) -> Self {
        Self {
            stream: Some(stream),
            placeholder_reason: None,
        }
    }

    const fn placeholder(reason: &'static str) -> Self {
        Self {
            stream: None,
            placeholder_reason: Some(reason),
        }
    }

    pub fn is_implemented(&self) -> bool {
        self.stream.is_some()
    }

    pub fn placeholder_reason(&self) -> Option<&'static str> {
        self.placeholder_reason
    }
}

/// Every wire protocol a configured route may name, in the order the
/// surface should present it. The first entry is the default when no
/// protocol is specified.
pub fn supported_protocols() -> &'static [&'static str] {
    // Cached to avoid reallocating the slice on every call.
    static SUPPORTED: &[&str] = &[
        ProtocolId::OPENAI_COMPLETIONS.0,
        ProtocolId::OPENAI_RESPONSES.0,
        ProtocolId::ANTHROPIC_MESSAGES.0,
        ProtocolId::BEDROCK_CONVERSE_STREAM.0,
        ProtocolId::GOOGLE_VERTEX.0,
        ProtocolId::MISTRAL_CONVERSATIONS.0,
    ];
    SUPPORTED
}

/// Resolve the dispatch entry for `protocol`. Returns `None` when the
/// name does not match any known protocol.
pub fn lookup(protocol: &str) -> Option<&'static ProtocolEntry> {
    PROTOCOLS
        .iter()
        .find(|(name, _)| *name == protocol)
        .map(|(_, entry)| entry)
}

/// Drive one request through the executor registered for `model.api`.
///
/// Resolution mirrors [`crate::providers::Provider::stream`]: the
/// model's `api` field is the source of truth. Returns
/// [`LlmError::UnsupportedApi`] when the protocol is unknown or
/// still a placeholder.
pub fn build_provider_stream(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    let entry = lookup(&model.api).ok_or_else(|| LlmError::UnsupportedApi {
        api: model.api.clone(),
    })?;
    let stream = entry.stream.ok_or_else(|| LlmError::UnsupportedApi {
        api: model.api.clone(),
    })?;
    stream(model, request, api_key, extra_headers, timeout, signal, idle_timeout)
}

// Concrete executor thunks. Each forwards to the protocol's
// streaming implementation with the same parameter list. Wrapping
// them in thunks keeps the dispatch table a static array of plain
// function pointers.

fn openai_completions_stream(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    crate::api::openai_compatible::stream_chat_completion(
        model,
        request,
        api_key,
        extra_headers,
        timeout,
        signal,
        idle_timeout,
    )
}

fn openai_responses_stream(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    crate::api::openai_responses::stream_responses(
        model,
        request,
        api_key,
        extra_headers,
        timeout,
        signal,
        idle_timeout,
    )
}

fn anthropic_messages_stream(
    model: &Model,
    request: LlmRequest,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    timeout: Option<Duration>,
    signal: Option<AbortSignal>,
    idle_timeout: Option<Duration>,
) -> Result<LlmStream, LlmError> {
    crate::api::anthropic_messages_full::stream_anthropic_messages(
        model,
        request,
        api_key,
        extra_headers,
        timeout,
        signal,
        idle_timeout,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{InputCapability, Message, ModelCost, PromptContent, UserMessage, UserRole};

    fn model_with_api(api: &str) -> Model {
        Model {
            id: "x".into(),
            name: "X".into(),
            api: api.into(),
            provider: "x".into(),
            base_url: "http://example.test/v1".into(),
            reasoning: false,
            thinking_level_map: None,
            input: vec![InputCapability::Text],
            cost: ModelCost::default(),
            context_window: 8192,
            max_tokens: 1024,
            sampling_params: None,
            headers: None,
            compat: None,
        }
    }

    fn req(model: Model) -> LlmRequest {
        LlmRequest {
            model,
            messages: vec![Message::User(UserMessage {
                role: UserRole::User,
                content: PromptContent::Text("hi".into()),
                timestamp: 0,
            })],
            tools: None,
            options: Default::default(),
        }
    }

    #[test]
    fn supported_protocols_starts_with_openai_completions() {
        let list = supported_protocols();
        assert!(!list.is_empty());
        assert_eq!(list[0], ProtocolId::OPENAI_COMPLETIONS.0);
    }

    #[test]
    fn supported_protocols_includes_all_table_entries() {
        let list = supported_protocols();
        for (name, _) in PROTOCOLS {
            assert!(list.contains(name), "missing {name} from supported list");
        }
    }

    #[test]
    fn lookup_returns_implemented_entries() {
        let openai = lookup(ProtocolId::OPENAI_COMPLETIONS.0).unwrap();
        assert!(openai.is_implemented());
        let anthropic = lookup(ProtocolId::ANTHROPIC_MESSAGES.0).unwrap();
        assert!(anthropic.is_implemented());
        let responses = lookup(ProtocolId::OPENAI_RESPONSES.0).unwrap();
        assert!(responses.is_implemented());
    }

    #[test]
    fn lookup_returns_placeholder_for_bedrock() {
        let bedrock = lookup(ProtocolId::BEDROCK_CONVERSE_STREAM.0).unwrap();
        assert!(!bedrock.is_implemented());
        assert!(bedrock.placeholder_reason().unwrap().contains("SigV4"));
    }

    #[test]
    fn lookup_returns_none_for_unknown_protocol() {
        assert!(lookup("nonexistent-protocol").is_none());
    }

    #[tokio::test]
async fn build_provider_stream_uses_dispatch_table() {
    // Even with a bogus URL we get a stream – the executor is
    // chosen by `model.api`. We do not actually run the request.
    let mut model = model_with_api(ProtocolId::OPENAI_COMPLETIONS.0);
    model.base_url = "http://127.0.0.1:1/v1".into();
    let request = req(model.clone());
    let result = build_provider_stream(
        &model,
        request,
        Some("sk-test"),
        &BTreeMap::new(),
        Some(Duration::from_millis(50)),
        None,
        Some(Duration::from_millis(50)),
    );
    assert!(result.is_ok());
}

    #[test]
    fn build_provider_stream_unknown_api_is_unsupported() {
        let model = model_with_api("not-a-protocol");
        let request = req(model.clone());
        let result = build_provider_stream(
            &model,
            request,
            None,
            &BTreeMap::new(),
            None,
            None,
            None,
        );
        // We match on `Err` directly because the Ok variant contains a
        // non-Debug dyn Stream trait object.
        assert!(matches!(result, Err(LlmError::UnsupportedApi { .. })));
    }

    #[test]
    fn build_provider_stream_placeholder_is_unsupported() {
        let model = model_with_api(ProtocolId::BEDROCK_CONVERSE_STREAM.0);
        let request = req(model.clone());
        let result = build_provider_stream(
            &model,
            request,
            None,
            &BTreeMap::new(),
            None,
            None,
            None,
        );
        assert!(matches!(result, Err(LlmError::UnsupportedApi { .. })));
    }

    #[test]
    fn dispatch_table_has_unique_protocol_names() {
        let mut seen = std::collections::HashSet::new();
        for (name, _) in PROTOCOLS {
            assert!(seen.insert(*name), "duplicate protocol entry: {name}");
        }
    }
}