// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-22 by OpenCoT Agent contributors for per-turn media inputs.
//
// Part of the host-side OpenCoT adapter. The upstream provider implementation
// remains attributed in native/opencot-llm-rs/NOTICE.

use async_trait::async_trait;
use futures_util::StreamExt;
use opencot_agent_core::{
    agent::types::{LlmEvent, LlmRequest, LlmUsage},
    context::messages::AgentMessage,
    error::{AgentError, AgentResult},
    ports::{LlmPort, LlmStream},
};
use opencot_llm_rs::{
    api::protocols::build_provider_stream,
    compat::AbortSignal,
    error::LlmError,
    types::{
        AssistantMessage, AssistantRole, Content, LlmRequest as ProviderRequest, Message, Model,
        PromptContent, StopReason, StreamEvent, StreamOptions, SystemMessage, SystemRole, Tool,
        ToolResultMessage, ToolResultRole, Usage, UserMessage, UserRole,
    },
};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, env, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

use super::registry::{ProviderRecord, ProviderRegistry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub streaming: bool,
    pub tool_use: bool,
    pub resume: bool,
    pub model_discovery: bool,
    pub vision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSelection {
    pub provider_id: String,
    pub model_id: String,
    pub api: String,
    pub base_url: String,
    pub capabilities: ProviderCapabilities,
    pub requires_credential: bool,
    pub contains_secret: bool,
}

impl ProviderSelection {
    pub fn from_metadata(model: Option<&str>, metadata: Option<&Value>) -> AgentResult<Self> {
        let object = metadata.and_then(Value::as_object);
        if let Some(value) = metadata {
            if contains_secret_key(value) {
                return Err(AgentError::Message(
                    "LLM_FAILURE code=INVALID_REQUEST retryable=false message=provider metadata contains secret fields".into(),
                ));
            }
        }
        let provider_id = object
            .and_then(|value| value.get("providerId").or_else(|| value.get("provider")))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("openai")
            .to_owned();
        let model_id = object
            .and_then(|value| value.get("modelId").or_else(|| value.get("model")))
            .and_then(Value::as_str)
            .or(model)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("gpt-4o-mini")
            .to_owned();
        let api = object
            .and_then(|value| value.get("api"))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("openai-completions")
            .to_owned();
        let base_url = object
            .and_then(|value| value.get("baseUrl"))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("https://api.openai.com/v1")
            .to_owned();
        // capabilities arrives in two shapes: an array of names from the Rust
        // registry (["vision", "tool_use"]) and an object of booleans from the
        // desktop adapter ({ streaming, toolUse, resume, modelDiscovery }).
        // Only the array used to be read, so a desktop-configured provider was
        // silently treated as text-only with no tool support — vision and tools
        // were off for every model the user configured in the UI.
        let capability_value = object.and_then(|value| value.get("capabilities"));
        let names = capability_value
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let flag = |key: &str, alt: &str| {
            capability_value
                .and_then(Value::as_object)
                .and_then(|map| map.get(key).or_else(|| map.get(alt)))
                .and_then(Value::as_bool)
        };
        Ok(Self {
            provider_id,
            model_id,
            api,
            base_url,
            capabilities: ProviderCapabilities {
                streaming: flag("streaming", "stream").unwrap_or(!names.contains(&"no_streaming")),
                tool_use: flag("toolUse", "tool_use")
                    .unwrap_or_else(|| names.iter().any(|name| matches!(*name, "tool_use" | "tools"))),
                resume: flag("resume", "resume").unwrap_or_else(|| names.contains(&"resume")),
                model_discovery: flag("modelDiscovery", "model_discovery")
                    .unwrap_or_else(|| names.contains(&"model_discovery")),
                vision: flag("vision", "vision").unwrap_or_else(|| {
                    names
                        .iter()
                        .any(|name| matches!(*name, "vision" | "image_input" | "multimodal"))
                }),
            },
            requires_credential: object
                .and_then(|value| value.get("requiresCredential"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            contains_secret: false,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableProviderFailure {
    pub code: &'static str,
    pub retryable: bool,
    pub provider: String,
    pub model: String,
    pub message: String,
}

impl StableProviderFailure {
    fn as_agent_error(&self) -> AgentError {
        AgentError::Message(format!(
            "LLM_FAILURE code={} retryable={} provider={} model={} message={}",
            self.code, self.retryable, self.provider, self.model, self.message
        ))
    }
}

pub fn stable_failure(error: &LlmError, provider: &str, model: &str) -> StableProviderFailure {
    let code = match error {
        LlmError::UnsupportedApi { .. } | LlmError::UnsupportedProvider { .. } => {
            "UNSUPPORTED_PROVIDER"
        }
        LlmError::Authentication(_) => "AUTH",
        LlmError::Cancelled => "ABORTED",
        LlmError::Timeout => "TIMEOUT",
        LlmError::Transport(_) => "TRANSPORT",
        LlmError::InvalidRequest(_) | LlmError::Serialization(_) => "INVALID_REQUEST",
        LlmError::Provider(_) => match error.code().as_str() {
            "RATE_LIMIT" => "RATE_LIMIT",
            "QUOTA_EXCEEDED" => "QUOTA",
            "AUTH" => "AUTH",
            "SERVER" => "SERVER",
            "TIMEOUT" => "TIMEOUT",
            "TRANSPORT" => "TRANSPORT",
            _ => "LLM_ERROR",
        },
    };
    let retryable = matches!(
        code,
        "RATE_LIMIT" | "QUOTA" | "SERVER" | "TRANSPORT" | "TIMEOUT"
    );
    StableProviderFailure {
        code,
        retryable,
        provider: provider.to_owned(),
        model: model.to_owned(),
        message: redact_secret(&error.to_string(), None),
    }
}

fn contains_secret_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, nested)| {
            let key = key.to_ascii_lowercase();
            key.contains("apikey")
                || key.contains("api_key")
                || key.contains("authorization")
                || key.contains("token")
                || key.contains("secret")
                || key.contains("password")
                || contains_secret_key(nested)
        }),
        Value::Array(items) => items.iter().any(contains_secret_key),
        _ => false,
    }
}

fn redact_secret(message: &str, secret: Option<&str>) -> String {
    let mut output = message.to_owned();
    if let Some(secret) = secret.filter(|value| !value.is_empty()) {
        output = output.replace(secret, "[REDACTED]");
    }
    let mut parts = Vec::new();
    let mut redact_next = false;
    for part in output.split_whitespace() {
        if redact_next {
            parts.push("[REDACTED]");
            redact_next = false;
        } else if part.eq_ignore_ascii_case("bearer") {
            parts.push("Bearer");
            redact_next = true;
        } else {
            parts.push(part);
        }
    }
    parts.join(" ")
}

#[derive(Clone)]
pub struct ProviderRuntime {
    default_selection: ProviderSelection,
    default_api_key: Option<String>,
    registry: Option<Arc<ProviderRegistry>>,
}

pub trait LlmPortFactory: Send + Sync {
    fn adapter_for(
        &self,
        model: Option<&str>,
        metadata: Option<&Value>,
    ) -> AgentResult<Arc<dyn LlmPort>>;
}

impl ProviderRuntime {
    pub fn from_environment() -> Self {
        let provider_id = env::var("OPENCOT_PROVIDER").unwrap_or_else(|_| "openai".into());
        let model_id = env::var("OPENCOT_MODEL_ID").unwrap_or_else(|_| "gpt-4o-mini".into());
        let api = env::var("OPENCOT_MODEL_API").unwrap_or_else(|_| "openai-completions".into());
        let base_url = env::var("OPENCOT_MODEL_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".into());
        let default_selection = ProviderSelection {
            provider_id: provider_id.clone(),
            model_id,
            api,
            base_url,
            capabilities: ProviderCapabilities {
                streaming: true,
                tool_use: true,
                resume: true,
                model_discovery: false,
                vision: false,
            },
            requires_credential: true,
            contains_secret: false,
        };
        Self {
            default_selection,
            default_api_key: env::var("OPENCOT_API_KEY").ok(),
            registry: None,
        }
    }

    /// Attach a registry so `adapter_for` can resolve user-configured
    /// providers. After this call the registry takes priority; if neither the
    /// metadata nor the model-id hit, the env-var defaults still apply so CLI
    /// / TUI deployments keep working unchanged.
    pub fn with_registry(mut self, registry: Arc<ProviderRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// Borrow the registry if attached. Used by the new RPC dispatch in
    /// `provider_gateway` to register / unregister without holding a second
    /// handle.
    pub fn registry(&self) -> Option<&Arc<ProviderRegistry>> {
        self.registry.as_ref()
    }

    pub fn adapter_for(
        &self,
        model: Option<&str>,
        metadata: Option<&Value>,
    ) -> AgentResult<Arc<dyn LlmPort>> {
        if let Some(port) = AccountPort::select(model, metadata)? {
            return Ok(Arc::new(port));
        }
        if let Some(meta) = metadata.filter(|m| m["agentImage"].as_bool() == Some(true)) {
            let id = meta.get("providerId").and_then(Value::as_str).unwrap_or("");
            let record = self.registry.as_ref().and_then(|r| r.lookup(id))
                .filter(|r| r.id == id && r.models.iter().any(|m| Some(m.as_str()) == model))
                .ok_or_else(|| AgentError::Message("Image model unavailable".into()))?;
            return registry_port(&record, true);
        }
        // Never route a desktop observation through a model alias or env fallback.
        if let Some(id) = metadata.and_then(|v| v.get("computerProvider")).and_then(Value::as_str) {
            let record = self.registry.as_ref().and_then(|r| r.lookup(id))
                .filter(|r| r.id == id && r.models.iter().any(|m| Some(m.as_str()) == model))
                .ok_or_else(|| AgentError::Message("Computer model unavailable".into()))?;
            return registry_port(&record, true);
        }
        // Registry lookup runs BEFORE the env-only defaults so user-configured
        // providers always win. The env path is the fallback for headless
        // deployments that haven't pushed a registry yet.
        if let Some(record) = self.lookup_registry(model, metadata) {
            eprintln!(
                "[host-core] adapter_for: registry hit id={} vendor={}",
                record.id, record.vendor_key
            );
            return build_port_from_registry(&record);
        }
        eprintln!("[host-core] adapter_for: registry miss, falling through to env");
        let mut selection = ProviderSelection::from_metadata(model, metadata)?;
        if metadata.is_none() {
            selection = self.default_selection.clone();
            if let Some(model) = model.filter(|value| !value.trim().is_empty()) {
                selection.model_id = model.to_owned();
            }
        }
        let protocol = opencot_llm_rs::api::protocols::lookup(&selection.api).ok_or_else(|| {
            stable_failure(
                &LlmError::UnsupportedApi {
                    api: selection.api.clone(),
                },
                &selection.provider_id,
                &selection.model_id,
            )
            .as_agent_error()
        })?;
        if !protocol.is_implemented() || !selection.capabilities.streaming {
            return Err(stable_failure(
                &LlmError::UnsupportedApi {
                    api: selection.api.clone(),
                },
                &selection.provider_id,
                &selection.model_id,
            )
            .as_agent_error());
        }
        let api_key = provider_api_key(&selection.provider_id).or_else(|| {
            (selection.provider_id == self.default_selection.provider_id)
                .then(|| self.default_api_key.clone())
                .flatten()
        });
        if selection.requires_credential && api_key.is_none() {
            return Err(AgentError::Message(format!(
                "LLM_FAILURE code=MISSING_CREDENTIAL retryable=false provider={} model={} message=provider credential is not configured",
                selection.provider_id, selection.model_id
            )));
        }
        let mut model = Model::test(&selection.provider_id, &selection.model_id, &selection.api);
        model.base_url = selection.base_url;
        if selection.capabilities.vision {
            model.input.push(opencot_llm_rs::types::InputCapability::Image);
        }
        let port = LlmRsPort::new(model)
            .with_credential_requirement(selection.requires_credential)
            .with_capabilities(selection.capabilities);
        let port = match api_key {
            Some(key) => port.with_api_key(key),
            None => port,
        };
        Ok(Arc::new(port))
    }

    /// Registry lookup. Returns `Some(record)` when either:
    ///   * metadata carries `providerId` matching a registered record, OR
    ///   * metadata is None and the model name uniquely maps to one record.
    ///
    /// Returns `None` when the registry has no hit (caller falls back to env).
    fn lookup_registry(
        &self,
        model: Option<&str>,
        metadata: Option<&Value>,
    ) -> Option<ProviderRecord> {
        let registry = self.registry.as_ref()?;
        let object = metadata.and_then(Value::as_object);
        // Explicit id wins.
        if let Some(id) = object
            .and_then(|value| value.get("providerId").or_else(|| value.get("provider")))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            if let Some(record) = registry.lookup(id) {
                return Some(record);
            }
        }
        // Best-effort: model-only lookup. Skips when ambiguous (multiple
        // providers expose the same model name) so we don't accidentally pick
        // the wrong one.
        if let Some(model_id) = model.filter(|value| !value.trim().is_empty()) {
            if let Some(record) = registry.lookup_by_model(model_id) {
                return Some(record);
            }
        }
        None
    }

    pub fn default_adapter(&self) -> Arc<dyn LlmPort> {
        let mut model = Model::test(
            &self.default_selection.provider_id,
            &self.default_selection.model_id,
            &self.default_selection.api,
        );
        model.base_url = self.default_selection.base_url.clone();
        if self.default_selection.capabilities.vision {
            model.input.push(opencot_llm_rs::types::InputCapability::Image);
        }
        let port = LlmRsPort::new(model)
            .with_credential_requirement(self.default_selection.requires_credential)
            .with_capabilities(self.default_selection.capabilities);
        match self.default_api_key.clone() {
            Some(key) => Arc::new(port.with_api_key(key)),
            None => Arc::new(port),
        }
    }
}

impl LlmPortFactory for ProviderRuntime {
    fn adapter_for(
        &self,
        model: Option<&str>,
        metadata: Option<&Value>,
    ) -> AgentResult<Arc<dyn LlmPort>> {
        self.adapter_for(model, metadata)
    }
}

fn provider_api_key(provider: &str) -> Option<String> {
    let suffix = provider
        .chars()
        .map(|value| {
            if value.is_ascii_alphanumeric() {
                value.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    env::var(format!("OPENCOT_PROVIDER_{suffix}_API_KEY")).ok()
}

/// Vendors that return reasoning inline in `content`, wrapped in think tags,
/// rather than on a dedicated `reasoning_content` / `thinking` field.
///
/// Kept as an explicit allowlist on purpose: a miss only costs a reasoning
/// block that renders as ordinary text, but a false positive would split
/// literal tags out of a provider's real answer, so the default is off.
const INLINE_THINK_VENDORS: &[&str] = &["minimax", "deepseek", "qwen", "kimi", "zai"];

/// Map a stored `apiStyle` onto the wire-protocol name llm-rs dispatches on.
///
/// The desktop store and llm-rs spell the same thing differently and neither
/// side is wrong on its own: Electron's `ApiStyle` uses underscores
/// (`chat_completions`, `anthropic_messages`) while the protocol table is keyed
/// on hyphens (`openai-completions`, `anthropic-messages`). `apiStyle` crosses
/// the bridge and is persisted verbatim, so both spellings turn up here.
///
/// Accepting both is deliberate rather than lenient. The value is
/// user-supplied configuration that the settings UI already accepted and stored,
/// and a mismatch is only observable on the first request — the one moment the
/// user cannot act on it. Failing here would surface as `unsupported api:
/// chat_completions`, naming a wire protocol the user never chose and cannot
/// see anywhere in the UI.
///
/// Returns `None` only for names that map to no protocol at all, which is
/// reported with the supported list rather than as a bare unknown-api error.
fn canonical_api_style(raw: &str) -> Option<&'static str> {
    match raw {
        // Already canonical.
        "openai-completions" => Some("openai-completions"),
        "openai-responses" => Some("openai-responses"),
        "anthropic-messages" => Some("anthropic-messages"),
        "bedrock-converse-stream" => Some("bedrock-converse-stream"),
        "google-vertex" => Some("google-vertex"),
        "mistral-conversations" => Some("mistral-conversations"),
        // Electron `ApiStyle`, plus the `protocol` spellings the presets use.
        "chat_completions" | "openai_compatible" | "openai" => Some("openai-completions"),
        "responses" | "openai_responses" => Some("openai-responses"),
        "anthropic_messages" | "anthropic" => Some("anthropic-messages"),
        "google_generative_ai" | "google_vertex" | "google" => Some("google-vertex"),
        _ => None,
    }
}

/// Build a port from a registry record. Mirrors the env-default branch but
/// pulls the api / model / api_key / headers straight from the record.
fn build_port_from_registry(record: &ProviderRecord) -> AgentResult<Arc<dyn LlmPort>> {
    registry_port(record, false)
}

fn registry_port(record: &ProviderRecord, vision: bool) -> AgentResult<Arc<dyn LlmPort>> {
    let api = match record.api_style.as_deref().map(str::trim) {
        // An absent or blank style means "whatever the provider speaks by
        // default", which is the OpenAI completions dialect.
        None | Some("") => "openai-completions".to_string(),
        Some(raw) => match canonical_api_style(raw) {
            Some(canonical) => canonical.to_string(),
            None => {
                return Err(AgentError::Message(format!(
                    "LLM_FAILURE code=INVALID_REQUEST retryable=false provider={} model={} \
                     message=unknown apiStyle {:?}; expected one of {}",
                    record.id,
                    record.models.first().map(String::as_str).unwrap_or(""),
                    raw,
                    opencot_llm_rs::api::protocols::supported_protocols().join(", "),
                )))
            }
        },
    };
    let protocol = opencot_llm_rs::api::protocols::lookup(&api).ok_or_else(|| {
        stable_failure(
            &LlmError::UnsupportedApi { api: api.clone() },
            &record.id,
            record.models.first().map(String::as_str).unwrap_or(""),
        )
        .as_agent_error()
    })?;
    if !protocol.is_implemented() {
        return Err(stable_failure(
            &LlmError::UnsupportedApi { api: api.clone() },
            &record.id,
            record.models.first().map(String::as_str).unwrap_or(""),
        )
        .as_agent_error());
    }
    let model_id = record.models.first().cloned().unwrap_or_default();
    if model_id.is_empty() {
        return Err(AgentError::Message(format!(
            "LLM_FAILURE code=INVALID_REQUEST retryable=false provider={} model= message=registered provider has no model id",
            record.id
        )));
    }
    let requires_credential = record.requires_credential();
    if requires_credential
        && record
            .api_key
            .as_ref()
            .map(|k| k.is_empty())
            .unwrap_or(true)
    {
        return Err(AgentError::Message(format!(
            "LLM_FAILURE code=MISSING_CREDENTIAL retryable=false provider={} model={} message=provider credential is not configured",
            record.id, model_id
        )));
    }
    let mut model = Model::test(&record.vendor_key, &model_id, &api);
    model.base_url = record.base_url.clone().unwrap_or_default();
    // MiniMax and friends wrap their reasoning in think tags inside `content`
    // rather than giving it a field of its own. `Model::test` hardcodes
    // `reasoning: false`, so the flag is what tells `opencot-llm-rs`'s
    // openai_compatible parser to split those tags out into `ThinkingDelta`
    // instead of letting reasoning render as the answer.
    //
    // Vendors outside the allowlist keep the flag false and their parsing is
    // byte-for-byte what it was before.
    model.reasoning = INLINE_THINK_VENDORS.contains(&record.vendor_key.as_str());
    let capabilities = ProviderCapabilities {
        streaming: true,
        tool_use: true,
        resume: true,
        model_discovery: false,
        vision,
    };
    if vision {
        model.input.push(opencot_llm_rs::types::InputCapability::Image);
    }
    let port = LlmRsPort::new(model)
        .with_credential_requirement(requires_credential)
        .with_capabilities(capabilities)
        .with_headers(
            record
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    let port = match record.api_key.as_ref().filter(|k| !k.is_empty()) {
        Some(key) => port.with_api_key(key.clone()),
        None => port,
    };
    Ok(Arc::new(port))
}

const ACCOUNT_PREFIX: &str = "opencot-account-";

// A reserved account route is resolved before registered providers. Neither
// registry entries nor model metadata can choose its target, headers or API.
#[derive(Debug)]
struct AccountPort {
    vision: bool,
    account: String,
    raw: String,
}

impl AccountPort {
    fn select(model: Option<&str>, metadata: Option<&Value>) -> AgentResult<Option<Self>> {
        let provider = metadata
            .and_then(|v| v.get("providerId").or_else(|| v.get("provider")))
            .and_then(Value::as_str)
            .unwrap_or("");
        let model = model
            .or_else(|| {
                metadata
                    .and_then(|v| v.get("modelId").or_else(|| v.get("model")))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        let invalid = || AgentError::Message("OpenCoT 账号或模型选择无效，请重新选择模型。".into());
        let (account, raw) = if let Some(qualified) = model.strip_prefix(ACCOUNT_PREFIX) {
            let (id, raw) = qualified.split_once('/').ok_or_else(invalid)?;
            if !provider.is_empty() && provider.strip_prefix(ACCOUNT_PREFIX) != Some(id) {
                return Err(invalid());
            }
            (id, raw)
        } else if let Some(id) = provider.strip_prefix(ACCOUNT_PREFIX) {
            (id, model)
        } else {
            return Ok(None);
        };
        if account.is_empty()
            || account.len() > 128
            || !account
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || raw.is_empty()
            || raw.len() > 128
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
            || metadata.is_some_and(contains_secret_key)
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            vision: metadata.is_some_and(|v| v.get("computerProvider").is_some() || v["agentImage"].as_bool() == Some(true)),
            account: account.to_owned(),
            raw: raw.to_owned(),
        }))
    }
}

fn budget_group(parts: &[&str], cache_is_additive: bool) -> opencot_agent_core::ports::BudgetGroup {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"opencot/budget/v1");
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    opencot_agent_core::ports::BudgetGroup { provider_model: digest.finalize().into(), cache_is_additive }
}

#[async_trait]
impl LlmPort for AccountPort {
    fn budget_group(&self, _model: Option<&str>) -> Option<opencot_agent_core::ports::BudgetGroup> {
        // The cloud account is stable across short-lived access-token refreshes.
        Some(budget_group(&["opencot-account", &self.account, &self.raw], false))
    }

    async fn stream(
        &self,
        mut request: LlmRequest,
        cancel: CancellationToken,
    ) -> AgentResult<LlmStream> {
        let qualified = format!("{ACCOUNT_PREFIX}{}/{}", self.account, self.raw);
        if request
            .model
            .as_deref()
            .is_some_and(|m| m != qualified && m != self.raw)
        {
            return Err(AgentError::Message(
                "OpenCoT 账号模型已变化，请重新选择。".into(),
            ));
        }
        let account = self.account.clone();
        let model_id = self.raw.clone();
        let (bearer, headers) = tokio::task::spawn_blocking(move || {
            crate::cloud::model_access(&account).map(|token| {
                let fields = crate::cloud::usage_headers(&account, &model_id, &token);
                (token, fields)
            })
        })
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| {
                AgentError::Message("无法验证 OpenCoT 账号，请检查连接并重新登录。".into())
            })?;
        if cancel.is_cancelled() {
            return Err(AgentError::Message("已取消".into()));
        }
        let mut model = Model::test("opencot-account", &self.raw, "openai-completions");
        model.base_url = "https://dev.opencot.ai/v1".into();
        if self.vision {
            model.input.push(opencot_llm_rs::types::InputCapability::Image);
        }
        request.model = Some(self.raw.clone());
        let mut port = LlmRsPort::new(model).with_api_key(bearer).with_headers(headers);
        port.billing_account = Some(self.account.clone());
        port.stream(request, cancel).await
    }
}

#[derive(Debug)]
pub struct LlmRsPort {
    model: Model,
    // Set exclusively by AccountPort after authenticating the pinned owner.
    billing_account: Option<String>,
    api_key: Option<String>,
    headers: BTreeMap<String, String>,
    timeout: Option<Duration>,
    requires_credential: bool,
    capabilities: ProviderCapabilities,
}

impl LlmRsPort {
    pub fn new(model: Model) -> Self {
        let vision = model
            .input
            .iter()
            .any(|capability| matches!(capability, opencot_llm_rs::types::InputCapability::Image));
        Self {
            headers: model.headers.clone().unwrap_or_default(),
            billing_account: None,
            model,
            api_key: None,
            timeout: None,
            requires_credential: true,
            capabilities: ProviderCapabilities {
                streaming: true,
                tool_use: true,
                resume: true,
                model_discovery: false,
                vision,
            },
        }
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_credential_requirement(mut self, required: bool) -> Self {
        self.requires_credential = required;
        self
    }

    pub fn with_capabilities(mut self, capabilities: ProviderCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.headers = headers;
        self
    }
}

// Only the current user turn may supply bytes. Never send documents to a
// different provider or replay them as history on a later turn.
fn take_agent_files(messages: &mut [AgentMessage], endpoint: &str) -> AgentResult<Option<BTreeMap<String, Value>>> {
    let Some(AgentMessage::User { attachments, .. }) = messages.last_mut() else {
        return Ok(None);
    };
    let mut files = Vec::new();
    attachments.retain(|file| {
        if file.path.is_some() || !file.is_agent_media() || file.data.is_none() {
            return true;
        }
        files.push(serde_json::json!({"name": file.name, "type": file.mime_type, "data": file.data}));
        false
    });
    if files.is_empty() {
        return Ok(None);
    }
    if endpoint.trim_end_matches('/') != "https://dev.opencot.ai/v1" {
        return Err(AgentError::Message("附件需要支持该格式的 OpenCoT 账户模型。".into()));
    }
    Ok(Some(BTreeMap::from([("opencot_files".to_string(), Value::Array(files))])))
}

#[async_trait]
impl LlmPort for LlmRsPort {
    fn budget_group(&self, model: Option<&str>) -> Option<opencot_agent_core::ports::BudgetGroup> {
        // BYOK providers have no cloud account ID. A key or endpoint change starts
        // a fresh window. The one-way composite key never appears on events.
        Some(budget_group(
            &[
                "provider",
                self.model.provider.as_str(),
                &self.model.api,
                &self.model.base_url,
                self.api_key.as_deref().unwrap_or_default(),
                model.unwrap_or(&self.model.id),
            ],
            self.model.api.starts_with("anthropic"),
        ))
    }

    async fn stream(
        &self,
        mut request: LlmRequest,
        cancel: CancellationToken,
    ) -> AgentResult<LlmStream> {
        if self.requires_credential && self.api_key.is_none() {
            return Err(AgentError::Message(format!(
                "LLM_FAILURE code=MISSING_CREDENTIAL retryable=false provider={} model={} message=provider credential is not configured",
                self.model.provider, self.model.id
            )));
        }
        let mut model = self.model.clone();
        if let Some(model_id) = request.model {
            model.id = model_id.clone();
            model.name = model_id;
        }
        /*
         * 一次性诊断：把这次真正要发给 provider 的 `max_tokens` 打出来。
         *
         * 群聊里"正文永远为空"已经确认是 `done.reason=length` + 输出 120，但看不出
         * 这个 120 是会话设置没送到（None）还是 llm-rs 侧改了值。这一行分辨两者。
         * 只有设置了 `OPENCOT_LLM_TRACE_FILE` 才写。
         */
        if let Ok(trace_file) = std::env::var("OPENCOT_LLM_TRACE_FILE") {
            if !trace_file.is_empty() {
                use std::io::Write as _;
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&trace_file)
                {
                    let _ = writeln!(
                        file,
                        "request-max-tokens={:?} provider={} model={} reasoning={} thinking={:?} lane={:?} run={}",
                        request.settings.max_output_tokens,
                        model.provider,
                        model.id,
                        model.reasoning,
                        request.settings.thinking_level,
                        // 哪条 lane 发的：`title` / `rotate` / 正文各不相同。
                        // 只有 model 时看不出一条"不明模型"是谁发的 —— 这里就是为了分它。
                        request.lane_id,
                        request.run_id,
                    );
                }
            }
        }
        let media = take_agent_files(&mut request.messages, &model.base_url)?;
        let provider_request = ProviderRequest {
            model: model.clone(),
            messages: to_provider_messages_with_vision(
                &request.messages,
                request.settings.system_prompt.as_deref(),
                self.capabilities.vision,
            )?,
            tools: (!request.tools.is_empty()).then(|| {
                request
                    .tools
                    .iter()
                    .map(|tool| Tool {
                        name: tool.name.clone(),
                        description: tool.description.clone(),
                        parameters: tool.input_schema.clone(),
                        constrained_sampling: None,
                    })
                    .collect()
            }),
            options: {
                let mut options = StreamOptions::default();
                // A first-class field, not a `metadata` key. The protocol
                // builders merge metadata into the body verbatim, so a
                // `thinkingLevel` key shipped as a field no provider knows and
                // the chosen level did nothing. See `opencot-llm-rs::api::thinking`.
                options.thinking_level = to_provider_thinking_level(&request.settings.thinking_level);
                options.metadata = media;
                options.max_tokens = request.settings.max_output_tokens;
                options
            },
        };
        let signal = AbortSignal::new();
        let signal_for_cancel = signal.clone();
        tokio::spawn(async move {
            cancel.cancelled().await;
            signal_for_cancel.abort();
        });
        let stream = build_provider_stream(
            &model,
            provider_request,
            self.api_key.as_deref(),
            &self.headers,
            self.timeout,
            Some(signal),
            self.timeout,
        )
        .map_err(|error| {
            map_llm_error_with_context(
                error,
                model.provider.as_str(),
                model.id.as_str(),
                self.api_key.as_deref(),
            )
        })?;
        let provider = model.provider.to_string();
        let model_id = model.id.clone();
        let api_key = self.api_key.clone();
        let billing = self.billing_account.clone();
        let mapped = stream.then(move |item| {
            let identity = match (&item, &billing, &api_key) {
                (Ok(StreamEvent::Done { message, .. }), Some(account), Some(token)) =>
                    message.response_id.as_ref().map(|id|
                        (account.clone(), token.clone(), model_id.clone(), id.clone())),
                _ => None,
            };
            let mut events = map_stream_events(item, &provider, &model_id, api_key.as_deref());
            async move {
                if let (Some((account, token, model, id)),
                    Some(Ok(LlmEvent::Usage { usage, account_debit }))) =
                    (identity, events.first_mut())
                {
                    let counts = *usage;
                    *account_debit = tokio::task::spawn_blocking(move ||
                        crate::cloud::account_debit(&token, &account, &model, &id, counts)
                    ).await.ok().flatten();
                }
                futures_util::stream::iter(events)
            }
        }).flatten();
        Ok(Box::pin(mapped))
    }
}

/// Bridge the host's thinking level onto the provider crate's.
///
/// The two crates deliberately model the same idea differently. The protocol
/// enum has an `Off` variant, because a session setting has to be able to say
/// "no thinking" as a value. The provider enum has no `Off`, because on the
/// wire "no thinking" is the *absence* of a reasoning field — an `Off` variant
/// there would have to be translated to that absence at every call site, and
/// each site that forgot would send reasoning to a model the user had turned
/// it off for.
fn to_provider_thinking_level(
    level: &opencot_protocol::ThinkingLevel,
) -> Option<opencot_llm_rs::types::ThinkingLevel> {
    use opencot_llm_rs::types::ThinkingLevel as Provider;
    use opencot_protocol::ThinkingLevel as Host;
    Some(match level {
        Host::Off => return None,
        Host::Minimal => Provider::Minimal,
        Host::Low => Provider::Low,
        Host::Medium => Provider::Medium,
        Host::High => Provider::High,
        Host::Xhigh => Provider::Xhigh,
        Host::Max => Provider::Max,
    })
}

#[cfg(test)]
fn to_provider_messages(messages: &[AgentMessage], system_prompt: Option<&str>) -> Result<Vec<Message>, AgentError> {
    to_provider_messages_with_vision(messages, system_prompt, false)
}

fn to_provider_messages_with_vision(
    messages: &[AgentMessage],
    system_prompt: Option<&str>,
    vision_capable: bool,
) -> Result<Vec<Message>, AgentError> {
    let mut projected = Vec::with_capacity(messages.len() + usize::from(system_prompt.is_some()));
    let mut pending_tool_calls = Vec::<(String, String)>::new();

    if let Some(prompt) = system_prompt.filter(|value| !value.trim().is_empty()) {
        projected.push(Message::System(SystemMessage {
            role: SystemRole::System,
            content: PromptContent::Text(prompt.trim().to_owned()),
            sections: None,
            tools_added: None,
            tools_removed: None,
            replace: None,
            timestamp: 0,
        }));
    }

    for message in messages {
        let projected_message: Result<Message, AgentError> = match message {
        AgentMessage::User {
            content,
            attachments,
        } => {
            if attachments.is_empty() {
                Ok(Message::User(UserMessage {
                    role: UserRole::User,
                    content: PromptContent::Text(content.clone()),
                    timestamp: 0,
                }))
            } else {
                let mut blocks = vec![Content::Text {
                    text: content.clone(),
                    text_signature: None,
                }];
                for attachment in attachments {
                    if vision_capable
                        && attachment.is_image()
                        && attachment
                            .data
                            .as_deref()
                            .filter(|value| !value.trim().is_empty())
                            .is_none()
                    {
                        return Err(AgentError::Message(format!(
                            "ATTACHMENT_MISSING_DATA {}",
                            attachment.reference()
                        )));
                    }
                    attachment.validate().map_err(|error| {
                        AgentError::Message(format!("ATTACHMENT_INVALID {}", error.message))
                    })?;
                    if vision_capable && attachment.is_image() {
                        let data = attachment.data.as_deref().expect("checked above");
                        blocks.push(Content::Image {
                            data: data.to_owned(),
                            mime_type: attachment.mime_type.clone(),
                        });
                    } else {
                        blocks.push(Content::Text {
                            text: attachment.reference(),
                            text_signature: None,
                        });
                    }
                }
                Ok(Message::User(UserMessage {
                    role: UserRole::User,
                    content: PromptContent::Blocks(blocks),
                    timestamp: 0,
                }))
            }
        }
        AgentMessage::System { content } => Ok(Message::System(SystemMessage {
            role: SystemRole::System,
            content: PromptContent::Text(content.clone()),
            sections: None,
            tools_added: None,
            tools_removed: None,
            replace: None,
            timestamp: 0,
        })),
        AgentMessage::Assistant {
            content,
            thinking,
            tool_calls,
        } => {
            if !pending_tool_calls.is_empty() {
                return Err(AgentError::Message(
                    "assistant message appeared before prior tool calls received results".into(),
                ));
            }
            let mut blocks = Vec::new();
            if !thinking.is_empty() {
                blocks.push(Content::Thinking {
                    thinking: thinking.clone(),
                    thinking_signature: None,
                    redacted: None,
                });
            }
            if !content.is_empty() {
                blocks.push(Content::Text {
                    text: content.clone(),
                    text_signature: None,
                });
            }
            for call in tool_calls {
                let invocation_id = call.invocation_id.to_string();
                if pending_tool_calls
                    .iter()
                    .any(|(id, _)| id == &invocation_id)
                {
                    return Err(AgentError::Message(format!(
                        "duplicate assistant tool call invocation id {invocation_id}"
                    )));
                }
                pending_tool_calls.push((invocation_id.clone(), call.tool_name.clone()));
                blocks.push(Content::ToolCall {
                    id: invocation_id,
                    name: call.tool_name.clone(),
                    arguments: call
                        .arguments
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                    thought_signature: None,
                    namespace: None,
                });
            }
            Ok(Message::Assistant(AssistantMessage {
                role: AssistantRole::Assistant,
                content: blocks,
                api: String::new(),
                provider: String::new(),
                model: String::new(),
                response_model: None,
                response_id: None,
                provider_thinking_level: None,
                diagnostics: None,
                usage: Usage::default(),
                stop_reason: StopReason::Pending,
                deferred: None,
                error_message: None,
                raw_stop_reason: None,
                end_turn: None,
                timestamp: 0,
            }))
        }
        AgentMessage::Tool {
            invocation_id,
            content,
            tool_name,
            is_error,
        } => {
            Ok(Message::ToolResult(ToolResultMessage {
            role: ToolResultRole::ToolResult,
            tool_call_id: invocation_id.to_string(),
            tool_name: {
                let id = invocation_id.to_string();
                let Some((_, expected_name)) = pending_tool_calls
                    .iter()
                    .enumerate()
                    .find_map(|(index, (expected_id, expected_name))| {
                        (expected_id == &id).then(|| (index, expected_name.clone()))
                    })
                else {
                    return Err(AgentError::Message(format!(
                        "tool result {id} without a matching assistant tool call"
                    )));
                };
                if !tool_name.is_empty() && tool_name != &expected_name {
                    return Err(AgentError::Message(format!(
                        "tool result {id} names {tool_name}, expected {expected_name}"
                    )));
                }
                pending_tool_calls.retain(|(expected_id, _)| expected_id != &id);
                expected_name
            },
            content: vec![Content::Text {
                text: serde_json::to_string(content).unwrap_or_else(|_| content.to_string()),
                text_signature: None,
            }],
            details: Some(content.clone()),
            usage: None,
            is_error: *is_error,
            timestamp: 0,
            }))
        }
        };
        projected.push(projected_message?);
    }

    if let Some((invocation_id, _)) = pending_tool_calls.first() {
        return Err(AgentError::Message(format!(
            "assistant tool call {invocation_id} without a matching tool result"
        )));
    }
    Ok(normalize_tool_result_order(projected))
}

fn normalize_tool_result_order(messages: Vec<Message>) -> Vec<Message> {
    let mut normalized = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        let Message::Assistant(assistant) = &messages[index] else {
            normalized.push(messages[index].clone());
            index += 1;
            continue;
        };
        let order = assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        normalized.push(messages[index].clone());
        index += 1;
        if order.is_empty() {
            continue;
        }
        let start = index;
        while index < messages.len() && matches!(messages[index], Message::ToolResult(_)) {
            index += 1;
        }
        let mut results = messages[start..index].to_vec();
        results.sort_by_key(|message| match message {
            Message::ToolResult(result) => order
                .iter()
                .position(|id| id == &result.tool_call_id)
                .unwrap_or(order.len()),
            _ => order.len(),
        });
        normalized.extend(results);
    }
    normalized
}

/// One provider event can carry more than one fact.
///
/// `Done` is the case that matters: it is both "the round finished" and the
/// only place the provider states what the round cost. Dropping either half is
/// a silent loss — no terminal signal hangs the client, no usage means the UI
/// can never show what a turn actually consumed.
fn map_stream_events(
    item: Result<StreamEvent, LlmError>,
    provider: &str,
    model: &str,
    api_key: Option<&str>,
) -> Vec<Result<LlmEvent, AgentError>> {
    match item {
        Err(error) => vec![Err(map_llm_error_with_context(
            error, provider, model, api_key,
        ))],
        Ok(StreamEvent::TextDelta { delta, .. }) => vec![Ok(LlmEvent::TextDelta { text: delta })],
        Ok(StreamEvent::ThinkingDelta { delta, .. }) => {
            vec![Ok(LlmEvent::ThinkingDelta { text: delta })]
        }
        Ok(StreamEvent::ToolCallEnd { tool_call, .. }) => match tool_call {
            Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } => vec![Ok(LlmEvent::ToolCall {
                request: opencot_agent_core::agent::types::ToolCallRequest {
                    invocation_id: id.into(),
                    tool_name: name,
                    arguments: Value::Object(arguments.into_iter().collect::<Map<_, _>>()),
                    permission_mode: opencot_protocol::PermissionMode::Inherit,
                },
            })],
            other => vec![Err(AgentError::Message(format!(
                "provider emitted non-tool content for tool call: {other:?}"
            )))],
        },
        Ok(StreamEvent::Done { message, .. }) => {
            let usage = LlmUsage {
                input: message.usage.input,
                output: message.usage.output,
                cache_read: message.usage.cache_read,
                cache_write: message.usage.cache_write,
                reasoning: message.usage.reasoning.unwrap_or(0),
                total: message.usage.total_tokens,
            };
            // Providers that report nothing get no usage event at all, rather
            // than a row of zeroes the UI would have to explain.
            let reported = usage.input > 0 || usage.output > 0 || usage.total > 0
                || usage.cache_read > 0 || usage.cache_write > 0;
            let mut events = Vec::with_capacity(2);
            if reported {
                events.push(Ok(LlmEvent::Usage { usage, account_debit: None }));
            }
            events.push(Ok(LlmEvent::Completed));
            events
        }
        Ok(StreamEvent::Error { error, .. }) => vec![Err(AgentError::Message(format!(
            "LLM_FAILURE code=LLM_ERROR retryable=false provider={} model={} message={}",
            provider,
            model,
            redact_secret(
                &error
                    .error_message
                    .unwrap_or_else(|| "provider stream error".into()),
                api_key,
            )
        )))],
        Ok(_) => Vec::new(),
    }
}

fn map_llm_error_with_context(
    error: LlmError,
    provider: &str,
    model: &str,
    api_key: Option<&str>,
) -> AgentError {
    if matches!(error, LlmError::Cancelled) {
        AgentError::Cancelled
    } else {
        let mut failure = stable_failure(&error, provider, model);
        failure.message = redact_secret(&failure.message, api_key);
        failure.as_agent_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_agent_core::agent::types::ToolCallRequest;
    use opencot_agent_core::context::messages::AgentMessage;
    use opencot_protocol::ToolInvocationId;
    use serde_json::json;
    use std::collections::HashMap;

    /// The stored `apiStyle` has to survive the round trip through Electron's
    /// underscore-spelled `ApiStyle`, because that is the only spelling the
    /// desktop store ever wrote. A regression here is invisible until the first
    /// send, so it is pinned directly.
    #[test]
    fn agent_media_is_bound_to_platform_and_current_turn() {
        let endpoint = "https://dev.opencot.ai/v1";
        let mut messages = vec![AgentMessage::user_with_attachments("Please read", vec![
            opencot_protocol::Attachment {
                name: Some("clip.mp4".into()), mime_type:"video/mp4".into(), size_bytes:3,
                data:Some("YWJj".into()), path:None,
            }
        ])];
        assert!(take_agent_files(&mut messages.clone(), "https://other.invalid/v1").is_err());
        let mut later = messages.clone();
        later.push(AgentMessage::assistant("previous"));
        assert!(take_agent_files(&mut later,endpoint).unwrap().is_none());
        let extra=take_agent_files(&mut messages,endpoint).unwrap().unwrap();
        assert_eq!(extra["opencot_files"][0],json!({"name":"clip.mp4","type":"video/mp4","data":"YWJj"}));
        assert!(take_agent_files(&mut messages,endpoint).unwrap().is_none());
        let provider_request = ProviderRequest {
            model:Model::test("opencot-account","gpt-6.3-astra","openai-completions"),
            messages:to_provider_messages(&messages,None).unwrap(),
            tools:None,
            options:StreamOptions{metadata:Some(extra),..Default::default()},
        };
        let body=opencot_llm_rs::api::openai_compatible::build_chat_completion_request(&provider_request).unwrap();
        assert_eq!(body["opencot_files"][0]["data"],"YWJj");
        assert!(!body["messages"].to_string().contains("YWJj"));
    }

    #[test]
    fn budget_route_isolates_account_credentials_and_model_overrides() {
        let account = |model| AccountPort::select(Some(model), None).unwrap().unwrap()
            .budget_group(None).unwrap().provider_model;
        assert_ne!(account("opencot-account-a/m"), account("opencot-account-b/m"));
        assert_ne!(account("opencot-account-a/m"), account("opencot-account-a/n"));
        let port = |key| LlmRsPort::new(Model::test("test", "m", "openai-completions"))
            .with_api_key(key);
        let key = port("a").budget_group(None).unwrap().provider_model;
        assert_eq!(key, port("a").budget_group(Some("m")).unwrap().provider_model);
        assert_ne!(key, port("a").budget_group(Some("n")).unwrap().provider_model);
        assert_ne!(key, port("b").budget_group(None).unwrap().provider_model);
    }

    #[test]
    fn account_routes_are_explicit_and_scoped() {
        let m = "opencot-account-a/gpt-6-luna";
        assert_eq!(
            AccountPort::select(Some(m), None).unwrap().unwrap().raw,
            "gpt-6-luna"
        );
        let meta = json!({"providerId":"opencot-account-b"});
        assert!(AccountPort::select(Some(m), Some(&meta)).is_err());
        assert!(AccountPort::select(Some("opencot-account-a/"), None).is_err());
        assert!(AccountPort::select(Some("gpt-6-luna"), None)
            .unwrap()
            .is_none());
        assert_eq!(
            AccountPort::select(Some("gpt-6-luna"), Some(&meta))
                .unwrap()
                .unwrap()
                .account,
            "b"
        );
    }

    #[test]
    fn electron_api_style_spellings_resolve_to_protocols() {
        assert_eq!(
            canonical_api_style("chat_completions"),
            Some("openai-completions")
        );
        assert_eq!(
            canonical_api_style("anthropic_messages"),
            Some("anthropic-messages")
        );
        assert_eq!(canonical_api_style("responses"), Some("openai-responses"));
        assert_eq!(
            canonical_api_style("google_generative_ai"),
            Some("google-vertex")
        );
        // The preset `protocol` values reach the same field on a custom entry.
        assert_eq!(
            canonical_api_style("openai_compatible"),
            Some("openai-completions")
        );
        assert_eq!(canonical_api_style("anthropic"), Some("anthropic-messages"));
    }

    /// Already-canonical names must pass through unchanged, and anything that
    /// maps to no protocol must be reported rather than silently defaulted —
    /// defaulting would send the user's requests to a dialect they did not pick.
    #[test]
    fn canonical_api_style_passes_through_and_rejects_unknown() {
        for canonical in opencot_llm_rs::api::protocols::supported_protocols() {
            assert_eq!(
                canonical_api_style(canonical),
                Some(*canonical),
                "{canonical} should be its own canonical form"
            );
            // And it must actually be dispatchable, or the pass-through is a lie.
            assert!(
                opencot_llm_rs::api::protocols::lookup(canonical).is_some(),
                "{canonical} is listed as supported but does not resolve"
            );
        }
        assert_eq!(canonical_api_style("chat"), None);
        assert_eq!(canonical_api_style("openai-chat"), None);
        assert_eq!(canonical_api_style(""), None);
    }

    /// The stored value is the one the dispatch used, so a stale row written
    /// before the alias existed must produce a working port rather than
    /// `unsupported api: chat_completions`.
    #[test]
    fn registry_record_with_underscore_api_style_builds_a_port() {
        let record = ProviderRecord {
            id: "p-underscore".into(),
            vendor_key: "minimax".into(),
            display_name: Some("MiniMax".into()),
            protocol: Some("openai_compatible".into()),
            api_style: Some("chat_completions".into()),
            base_url: Some("https://api.minimaxi.com/v1".into()),
            auth_kind: "api_key_and_base_url".into(),
            api_key: Some("sk-test".into()),
            models: vec!["MiniMax-M3".into()],
            headers: HashMap::new(),
        };
        let port = build_port_from_registry(&record)
            .expect("an underscore apiStyle must still build a port");
        // Streaming through it is the real assertion: a port that builds but
        // cannot dispatch is exactly the failure this bug produced.
        let _ = port;
    }

    /// A name that maps to no protocol has to fail with something the user can
    /// act on, naming the accepted values instead of repeating the bad one.
    #[test]
    fn unknown_api_style_names_the_supported_protocols() {
        let record = ProviderRecord {
            id: "p-bogus".into(),
            vendor_key: "custom".into(),
            display_name: None,
            protocol: Some("openai_compatible".into()),
            api_style: Some("openai-chat".into()),
            base_url: Some("https://example.invalid/v1".into()),
            auth_kind: "none".into(),
            api_key: None,
            models: vec!["m1".into()],
            headers: HashMap::new(),
        };
        let message = build_port_from_registry(&record)
            .expect_err("an unknown apiStyle must not build a port")
            .to_string();
        assert!(message.contains("openai-chat"), "should name the bad value: {message}");
        assert!(
            message.contains("openai-completions"),
            "should list what is accepted: {message}"
        );
    }

    #[test]
    fn provider_selection_keeps_only_public_run_metadata() {        let selection = ProviderSelection::from_metadata(
            Some("model-b"),
            Some(&json!({
                "providerId": "provider-b",
                "api": "openai-completions",
                "baseUrl": "https://example.invalid/v1",
                "capabilities": ["streaming", "tool_use", "vision"]
            })),
        )
        .unwrap();

        assert_eq!(selection.provider_id, "provider-b");
        assert_eq!(selection.model_id, "model-b");
        assert_eq!(selection.base_url, "https://example.invalid/v1");
        assert!(selection.capabilities.streaming);
        assert!(selection.capabilities.tool_use);
        assert!(selection.capabilities.vision);
        assert!(!selection.contains_secret);
    }

    #[test]
    fn provider_selection_rejects_secret_fields_without_echoing_them() {
        let error = ProviderSelection::from_metadata(
            Some("model-a"),
            Some(&json!({"providerId": "provider-a", "apiKey": "super-secret"})),
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("INVALID_REQUEST"));
        assert!(!message.contains("super-secret"));
    }

    #[test]
    fn provider_failures_have_stable_codes_and_retry_flags() {
        let auth = stable_failure(
            &LlmError::Authentication("Bearer super-secret".into()),
            "p",
            "m",
        );
        assert_eq!(auth.code, "AUTH");
        assert!(!auth.retryable);
        assert!(!auth.message.contains("super-secret"));

        let rate = stable_failure(&LlmError::Provider("HTTP 429".into()), "p", "m");
        assert_eq!(rate.code, "RATE_LIMIT");
        assert!(rate.retryable);

        let transport = stable_failure(&LlmError::Transport("ECONNRESET".into()), "p", "m");
        assert_eq!(transport.code, "TRANSPORT");
        assert!(transport.retryable);
    }

    #[test]
    fn projects_structured_assistant_blocks_in_stable_order() {
        let messages = vec![
            AgentMessage::assistant_with_thinking_and_tool_calls(
                "answer",
                "reasoning",
                vec![
                    ToolCallRequest {
                        invocation_id: ToolInvocationId::new("call-b"),
                        tool_name: "second".into(),
                        arguments: json!({"n": 2}),
                        permission_mode: opencot_protocol::PermissionMode::Inherit,
                    },
                    ToolCallRequest {
                        invocation_id: ToolInvocationId::new("call-a"),
                        tool_name: "first".into(),
                        arguments: json!({"n": 1}),
                        permission_mode: opencot_protocol::PermissionMode::Inherit,
                    },
                ],
            ),
            AgentMessage::tool_with_metadata(
                ToolInvocationId::new("call-b"),
                "second",
                json!("b"),
                false,
            ),
            AgentMessage::tool_with_metadata(
                ToolInvocationId::new("call-a"),
                "first",
                json!("a"),
                false,
            ),
        ];

        let projected = to_provider_messages(&messages, None).unwrap();
        let Message::Assistant(assistant) = &projected[0] else {
            panic!("expected assistant message");
        };
        assert!(matches!(&assistant.content[0], Content::Thinking { thinking, .. } if thinking == "reasoning"));
        assert!(matches!(&assistant.content[1], Content::Text { text, .. } if text == "answer"));
        assert!(matches!(&assistant.content[2], Content::ToolCall { id, name, .. } if id == "call-b" && name == "second"));
        assert!(matches!(&assistant.content[3], Content::ToolCall { id, name, .. } if id == "call-a" && name == "first"));
    }

    #[test]
    fn projects_tool_result_with_matching_name_and_error_metadata() {
        let messages = vec![
            AgentMessage::assistant_with_tool_calls(
                "",
                vec![ToolCallRequest {
                    invocation_id: ToolInvocationId::new("call-1"),
                    tool_name: "read".into(),
                    arguments: json!({"path": "README.md"}),
                    permission_mode: opencot_protocol::PermissionMode::Inherit,
                }],
            ),
            AgentMessage::Tool {
                invocation_id: ToolInvocationId::new("call-1"),
                tool_name: "read".into(),
                content: json!({"error": "denied"}),
                is_error: true,
            },
        ];

        let projected = to_provider_messages(&messages, None).unwrap();
        let Message::ToolResult(result) = &projected[1] else {
            panic!("expected tool result");
        };
        assert_eq!(result.tool_call_id, "call-1");
        assert_eq!(result.tool_name, "read");
        assert!(result.is_error);
    }

    #[test]
    fn projects_parallel_tool_results_in_assistant_call_order() {
        let messages = vec![
            AgentMessage::assistant_with_tool_calls(
                "",
                vec![
                    ToolCallRequest {
                        invocation_id: ToolInvocationId::new("call-b"),
                        tool_name: "second".into(),
                        arguments: json!({}),
                        permission_mode: opencot_protocol::PermissionMode::Inherit,
                    },
                    ToolCallRequest {
                        invocation_id: ToolInvocationId::new("call-a"),
                        tool_name: "first".into(),
                        arguments: json!({}),
                        permission_mode: opencot_protocol::PermissionMode::Inherit,
                    },
                ],
            ),
            AgentMessage::tool_with_metadata(
                ToolInvocationId::new("call-a"),
                "first",
                json!("a"),
                false,
            ),
            AgentMessage::tool_with_metadata(
                ToolInvocationId::new("call-b"),
                "second",
                json!("b"),
                false,
            ),
        ];

        let projected = to_provider_messages(&messages, None).unwrap();
        let Message::ToolResult(first) = &projected[1] else {
            panic!("expected first tool result");
        };
        let Message::ToolResult(second) = &projected[2] else {
            panic!("expected second tool result");
        };
        assert_eq!(first.tool_call_id, "call-b");
        assert_eq!(second.tool_call_id, "call-a");
    }

    #[test]
    fn rejects_tool_result_without_a_matching_assistant_call() {
        let messages = vec![AgentMessage::Tool {
            invocation_id: ToolInvocationId::new("missing"),
            tool_name: "read".into(),
            content: json!("result"),
            is_error: false,
        }];

        let error = to_provider_messages(&messages, None).expect_err("unpaired tool result must fail");
        assert!(error.to_string().contains("without a matching assistant tool call"));
    }

    #[test]
    fn rejects_unfinished_parallel_tool_calls() {
        let messages = vec![AgentMessage::assistant_with_tool_calls(
            "",
            vec![ToolCallRequest {
                invocation_id: ToolInvocationId::new("call-1"),
                tool_name: "read".into(),
                arguments: json!({}),
                permission_mode: opencot_protocol::PermissionMode::Inherit,
            }],
        )];

        let error = to_provider_messages(&messages, None).expect_err("unfinished tool call must fail");
        assert!(error.to_string().contains("without a matching tool result"));
    }

    #[test]
    fn projects_image_attachment_for_vision_models_only() {
        let attachment = opencot_protocol::commands::Attachment {
            name: Some("diagram.png".into()),
            mime_type: "image/png".into(),
            size_bytes: 4,
            path: Some("/workspace/diagram.png".into()),
            data: Some("aGVsbG8=".into()),
        };
        let messages = vec![AgentMessage::user_with_attachments(
            "inspect this",
            vec![attachment.clone()],
        )];

        let projected = to_provider_messages_with_vision(&messages, None, true).unwrap();
        let Message::User(user) = &projected[0] else {
            panic!("expected user message");
        };
        let PromptContent::Blocks(blocks) = &user.content else {
            panic!("vision input must use content blocks");
        };
        assert!(matches!(&blocks[0], Content::Text { text, .. } if text == "inspect this"));
        assert!(matches!(&blocks[1], Content::Image { data, mime_type } if data == "aGVsbG8=" && mime_type == "image/png"));

        let projected = to_provider_messages_with_vision(&messages, None, false).unwrap();
        let Message::User(user) = &projected[0] else {
            panic!("expected user message");
        };
        let PromptContent::Blocks(blocks) = &user.content else {
            panic!("non-vision input must retain an explicit attachment reference");
        };
        assert!(matches!(&blocks[1], Content::Text { text, .. } if text.contains("diagram.png") && text.contains("image/png") && text.contains("/workspace/diagram.png")));
    }

    #[test]
    fn missing_image_data_is_reported_for_vision_models() {
        let messages = vec![AgentMessage::user_with_attachments(
            "inspect this",
            vec![opencot_protocol::commands::Attachment {
                name: Some("missing.png".into()),
                mime_type: "image/png".into(),
                size_bytes: 100,
                path: None,
                data: None,
            }],
        )];
        let error = to_provider_messages_with_vision(&messages, None, true)
            .expect_err("vision projection must fail when image bytes are unavailable");
        assert!(error.to_string().contains("ATTACHMENT_MISSING_DATA"));
    }
}
