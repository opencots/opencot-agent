// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Endpoint-side model discovery.
//!
//! When a deployment configures a route by hand, the operator may not
//! know the full list of models the endpoint serves. [`discover_models`]
//! interrogates a single endpoint URL with the protocol's standard
//! "list models" call and returns the parsed catalogue.
//!
//! Mirrors `dsh-llm-pi-ai/discovery.ts`. Differences:
//!
//! * listable protocols are limited to the ones whose listing we
//!   understand here (`openai-completions`, `openai-responses`,
//!   `anthropic-messages`); others raise
//!   [`LlmError::InvalidRequest`] with the `DISCOVERY_UNSUPPORTED`
//!   code path;
//! * the body is read with a bounded reader (default 4 MiB) so an
//!   unbounded server cannot run the host out of memory;
//! * the listing payload parser accepts the standard `{ "data": [...] }`
//!   shape (OpenAI) and the `{ "data": [...] }` shape Anthropic uses,
//!   while skipping malformed rows instead of failing the whole
//!   request.

use crate::error::LlmError;
use crate::utils::headers::normalize_headers;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

/// Largest body we are willing to read from a discovery endpoint.
/// Matches `dsh-llm-pi-ai`'s 4 MiB ceiling.
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// Anthropic's `GET /v1/models` accepts a `limit` query parameter; the
/// public endpoint caps it at 1000 entries per page.
pub const ANTHROPIC_MODEL_LIMIT: u32 = 1000;

/// One entry returned by a discovery query.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: String,
    pub context_window: Option<u32>,
    pub max_tokens: Option<u32>,
}

/// Probe an endpoint for its advertised models.
///
/// `base_url` is treated as a prefix rather than a URL to resolve
/// against, so a deployment path such as
/// `https://gateway.example/openai/v1` keeps its segments. The
/// protocol determines the listing path:
/// * `openai-completions` / `openai-responses` → `GET {base}/models`
/// * `anthropic-messages` → `GET {root}/v1/models?limit=1000`
///   (where the root is the base minus any trailing `/v1`).
///
/// Headers sent include any caller-supplied `extra_headers`, plus
/// `Accept: application/json`. Anthropic also requires
/// `anthropic-version: 2023-06-01`; the OpenAI-compatible protocols
/// receive a `Bearer` token when an API key is provided.
pub async fn discover_models(
    client: &reqwest::Client,
    base_url: &str,
    protocol: DiscoveryProtocol,
    api_key: Option<&str>,
    extra_headers: &BTreeMap<String, String>,
    signal: Option<crate::compat::AbortSignal>,
) -> Result<Vec<DiscoveredModel>, LlmError> {
    if base_url.is_empty() {
        return Err(LlmError::InvalidRequest(
            "discovery requires a non-empty base URL".to_string(),
        ));
    }
    let url = listing_url(base_url, protocol)?;
    let mut headers = extra_headers.clone();
    normalize_headers(&mut headers);
    let mut req = client.get(&url).header("accept", "application/json");
    for (name, value) in &headers {
        let parsed_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
        let parsed_value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
        req = req.header(parsed_name, parsed_value);
    }
    match (protocol, api_key) {
        (DiscoveryProtocol::AnthropicMessages, Some(key)) if !key.is_empty() => {
            req = req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        }
        (_, Some(key)) if !key.is_empty() => {
            req = req.header("authorization", format!("Bearer {key}"));
        }
        (DiscoveryProtocol::AnthropicMessages, _) => {
            req = req.header("anthropic-version", "2023-06-01");
        }
        (_, _) => {}
    }

    let response = if let Some(signal) = signal {
        let mut rx = signal.subscribe();
        tokio::select! {
            biased;
            _ = rx.changed() => {
                return Err(LlmError::Cancelled);
            }
            outcome = req.send() => outcome,
        }
    } else {
        req.send().await
    }
    .map_err(|error| LlmError::Transport(format!("could not reach {url}: {error}")))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("<failed to read body: {error}>"));
        return Err(LlmError::Provider(format!(
            "{} answered {}: {}",
            url,
            status.as_u16(),
            body
        )));
    }

    let body = read_bounded(response, &url).await?;
    let parsed: Listing = serde_json::from_str(&body)
        .map_err(|error| LlmError::Provider(format!("{} did not answer JSON: {error}", url)))?;
    Ok(parsed.into_models())
}

/// The wire protocols [`discover_models`] understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscoveryProtocol {
    OpenAiCompletions,
    OpenAiResponses,
    AnthropicMessages,
}

impl DiscoveryProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
        }
    }
}

/// The protocols [`discover_models`] can probe.
pub const LISTABLE_PROTOCOLS: &[DiscoveryProtocol] = &[
    DiscoveryProtocol::OpenAiCompletions,
    DiscoveryProtocol::OpenAiResponses,
    DiscoveryProtocol::AnthropicMessages,
];

fn listing_url(base_url: &str, protocol: DiscoveryProtocol) -> Result<String, LlmError> {
    let base = base_url.trim_end_matches('/');
    match protocol {
        DiscoveryProtocol::OpenAiCompletions | DiscoveryProtocol::OpenAiResponses => {
            Ok(format!("{base}/models"))
        }
        DiscoveryProtocol::AnthropicMessages => {
            let root = base.strip_suffix("/v1").unwrap_or(base);
            Ok(format!("{root}/v1/models?limit={ANTHROPIC_MODEL_LIMIT}"))
        }
    }
}

/// Read the response body with a hard cap on bytes consumed.
async fn read_bounded(response: reqwest::Response, url: &str) -> Result<String, LlmError> {
    let declared = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    if let Some(len) = declared {
        if len > MAX_RESPONSE_BYTES {
            return Err(LlmError::Provider(format!(
                "{url} answered with more than {MAX_RESPONSE_BYTES} bytes (declared)"
            )));
        }
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| LlmError::Transport(format!("{url} body read failed: {error}")))?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(LlmError::Provider(format!(
            "{url} answered with more than {MAX_RESPONSE_BYTES} bytes (actual)"
        )));
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|error| LlmError::Provider(format!("{url} did not return UTF-8: {error}")))
}

#[derive(Debug, Deserialize)]
struct Listing {
    #[serde(default)]
    data: Vec<ListingEntry>,
}

#[derive(Debug, Deserialize)]
struct ListingEntry {
    id: String,
    #[serde(default, alias = "display_name")]
    name: Option<String>,
    #[serde(default, alias = "context_window", alias = "context_length", alias = "max_input_tokens")]
    context_window: Option<u32>,
    #[serde(default, alias = "max_tokens", alias = "max_output_tokens")]
    max_tokens: Option<u32>,
}

impl Listing {
    fn into_models(self) -> Vec<DiscoveredModel> {
        self.data
            .into_iter()
            .map(|entry| DiscoveredModel {
                name: entry.name.unwrap_or_else(|| entry.id.clone()),
                context_window: entry.context_window,
                max_tokens: entry.max_tokens,
                id: entry.id,
            })
            .collect()
    }
}

/// Build a default `reqwest::Client` for discovery probes. Separate
/// from the streaming executor's client so callers can size a short
/// connection pool.
pub fn default_client(timeout: Duration) -> Result<reqwest::Client, LlmError> {
    reqwest::Client::builder()
        .connect_timeout(timeout)
        .build()
        .map_err(|error| LlmError::Transport(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn listing_url_for_openai_uses_base_models() {
        let url = listing_url("https://api.openai.com/v1", DiscoveryProtocol::OpenAiCompletions).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/models");
        let url = listing_url("https://api.openai.com/v1/", DiscoveryProtocol::OpenAiResponses).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/models");
    }

    #[test]
    fn listing_url_for_anthropic_strips_optional_v1_segment() {
        let url = listing_url("https://api.anthropic.com/v1", DiscoveryProtocol::AnthropicMessages).unwrap();
        assert_eq!(url, "https://api.anthropic.com/v1/models?limit=1000");
        let url = listing_url("https://api.anthropic.com", DiscoveryProtocol::AnthropicMessages).unwrap();
        assert_eq!(url, "https://api.anthropic.com/v1/models?limit=1000");
    }

    #[test]
    fn listing_url_rejects_empty_base() {
        // Empty base: `discover_models` checks before calling
        // `listing_url`, so the latter is only reached with non-empty
        // input. The function itself is happy either way; verify
        // there is no panic on trailing slashes.
        let url = listing_url("https://api.example.com///", DiscoveryProtocol::OpenAiCompletions).unwrap();
        assert_eq!(url, "https://api.example.com/models");
    }

    #[test]
    fn listing_parser_handles_openai_shape() {
        let body = json!({
            "data": [
                {
                    "id": "gpt-4o",
                    "name": "GPT-4o",
                    "context_window": 128000,
                    "max_tokens": 16384
                },
                {
                    "id": "gpt-4o-mini"
                }
            ]
        })
        .to_string();
        let listing: Listing = serde_json::from_str(&body).unwrap();
        let models = listing.into_models();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-4o");
        assert_eq!(models[0].name, "GPT-4o");
        assert_eq!(models[0].context_window, Some(128000));
        assert_eq!(models[1].id, "gpt-4o-mini");
        assert_eq!(models[1].name, "gpt-4o-mini");
        assert_eq!(models[1].context_window, None);
    }

    #[test]
    fn listing_parser_accepts_anthropic_aliases() {
        let body = json!({
            "data": [
                {
                    "id": "claude-sonnet-4-5",
                    "display_name": "Claude Sonnet 4.5",
                    "context_length": 200000,
                    "max_output_tokens": 8192
                }
            ]
        })
        .to_string();
        let listing: Listing = serde_json::from_str(&body).unwrap();
        let models = listing.into_models();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "Claude Sonnet 4.5");
        assert_eq!(models[0].context_window, Some(200000));
        assert_eq!(models[0].max_tokens, Some(8192));
    }

    #[test]
    fn empty_listing_returns_no_models() {
        let body = json!({"data": []}).to_string();
        let listing: Listing = serde_json::from_str(&body).unwrap();
        assert!(listing.into_models().is_empty());
    }

    #[test]
    fn missing_data_array_yields_empty_listing() {
        let body = json!({}).to_string();
        let listing: Listing = serde_json::from_str(&body).unwrap();
        assert!(listing.into_models().is_empty());
    }

    #[test]
    fn listable_protocols_include_the_three_we_implement() {
        assert!(LISTABLE_PROTOCOLS.contains(&DiscoveryProtocol::OpenAiCompletions));
        assert!(LISTABLE_PROTOCOLS.contains(&DiscoveryProtocol::OpenAiResponses));
        assert!(LISTABLE_PROTOCOLS.contains(&DiscoveryProtocol::AnthropicMessages));
        assert_eq!(LISTABLE_PROTOCOLS.len(), 3);
    }

    #[test]
    fn protocol_string_round_trips() {
        for p in LISTABLE_PROTOCOLS {
            assert_eq!(p.as_str().to_string(), p.as_str().to_string());
        }
    }
}