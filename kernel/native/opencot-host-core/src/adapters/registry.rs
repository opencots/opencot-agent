// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// In-memory provider registry — populated by the host frontend (Electron, CLI,
// TUI, etc.) via the `provider.register` RPC. The agent runtime consults this
// registry before falling back to environment variables, so user-configured
// providers win over the env-only defaults that pre-dated this module.
//
// Keys are NEVER persisted by host-core; the host frontend owns secret storage
// and pushes the current value on every register call.

use std::collections::HashMap;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

/// One registered provider. `api_key` may be `None` for `authKind == "none"`.
///
/// `models` is informational — used so the registry can resolve a model_id
/// back to a provider when the agent only carries the model string.
///
/// Capabilities default to `streaming + tool_use + resume = true` when the
/// caller omits them; that's what every modern OpenAI/Anthropic compatible
/// endpoint supports, so omitting the field is safe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub id: String,
    pub vendor_key: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// `openai_compatible` / `anthropic` / `google_generative_ai` / custom.
    #[serde(default)]
    pub protocol: Option<String>,
    /// Which wire protocol this provider speaks. Nominal values are
    /// `openai-completions` / `anthropic-messages` / `openai-responses`; the
    /// desktop store's underscore spellings are also accepted. Normalisation
    /// happens in `adapters::llm::canonical_api_style`, not here, so this stays
    /// a record of what was configured rather than a second opinion about it.
    #[serde(default)]
    pub api_style: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// `none` / `api_key` / `api_key_and_base_url` — mirrors the Electron
    /// `ModelProvider.authKind` enum. When `none`, the adapter skips the
    /// credential check entirely.
    #[serde(default = "default_auth_kind")]
    pub auth_kind: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

fn default_auth_kind() -> String {
    "api_key_and_base_url".into()
}

impl ProviderRecord {
    /// Project only approved endpoint metadata; API keys and headers never
    /// enter a serialized intermediate value or a client-facing error.
    pub fn to_endpoint_descriptor(
        &self,
    ) -> opencot_protocol::ProtocolResult<opencot_protocol::endpoints::EndpointDescriptor> {
        use opencot_protocol::endpoints::{EndpointDescriptor, EndpointKind};
        let descriptor = EndpointDescriptor {
            endpoint_id: self.id.clone().into(),
            kind: EndpointKind::LlmProvider,
            display_name: if self.vendor_key.trim().is_empty() {
                self.id.clone()
            } else {
                self.vendor_key.clone()
            },
            credential_policy: self
                .api_key
                .as_ref()
                .filter(|key| !key.trim().is_empty())
                .map(|_| "configured".into()),
            capabilities: vec!["chat".into(), "stream".into()],
            base_url: self.base_url.clone(),
            owner_plugin: None,
            generation: None,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Construct from the wire JSON shape sent by the frontend. Returns a
    /// structured error when mandatory fields are missing or malformed so the
    /// caller can surface a clear RPC error instead of a panic.
    pub fn from_rpc(params: &serde_json::Value) -> Result<Self, String> {
        let object = params.as_object().ok_or("params must be an object")?;
        let id = object
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("id is required")?
            .trim()
            .to_owned();
        if id.is_empty() {
            return Err("id must not be empty".into());
        }
        let vendor_key = object
            .get("vendorKey")
            .and_then(serde_json::Value::as_str)
            .ok_or("vendorKey is required")?
            .trim()
            .to_owned();
        if vendor_key.is_empty() {
            return Err("vendorKey must not be empty".into());
        }
        Ok(Self {
            id,
            vendor_key,
            display_name: object
                .get("displayName")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            protocol: object
                .get("protocol")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            api_style: object
                .get("apiStyle")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            base_url: object
                .get("baseUrl")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            auth_kind: object
                .get("authKind")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(default_auth_kind),
            api_key: object
                .get("apiKey")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            models: object
                .get("models")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| match item {
                            // Bare id strings are the older payload shape; a CLI
                            // and older frontends still send it, and a provider
                            // that silently lost its models on register would
                            // read as "the user deleted them".
                            serde_json::Value::String(id) => Some(id.trim().to_owned()),
                            // Full model objects — what the desktop store has
                            // sent since models carried their own metadata.
                            // Only the id is kept here: the window, output cap
                            // and thinking levels live in `llm_models`, and this
                            // record is the in-memory projection the LLM adapter
                            // reads, not the stored row.
                            serde_json::Value::Object(fields) => fields
                                .get("modelId")
                                .or_else(|| fields.get("id"))
                                .and_then(serde_json::Value::as_str)
                                .map(|id| id.trim().to_owned()),
                            _ => None,
                        })
                        .filter(|id| !id.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            headers: object
                .get("headers")
                .and_then(serde_json::Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// Whether this provider needs an API key. `authKind == "none"` providers
    /// (local models) skip credential checks.
    pub fn requires_credential(&self) -> bool {
        self.auth_kind != "none"
    }
}

/// Concurrent in-memory registry. Cloning is cheap — the inner state is shared
/// behind an `RwLock`. Read paths use `lookup`; mutations use `register` /
/// `unregister` / `replace`.
#[derive(Debug, Default)]
pub struct ProviderRegistry {
    inner: RwLock<HashMap<String, ProviderRecord>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace one record by `id`. Returns the previous record if
    /// any (used by tests).
    pub fn register(&self, record: ProviderRecord) -> Option<ProviderRecord> {
        let mut guard = self.inner.write().expect("provider registry poisoned");
        guard.insert(record.id.clone(), record)
    }

    /// Remove by `id`. The returned record is the one that was removed, or
    /// `None` if nothing matched.
    pub fn unregister(&self, id: &str) -> Option<ProviderRecord> {
        let mut guard = self.inner.write().expect("provider registry poisoned");
        guard.remove(id)
    }

    /// Replace the entire registry contents in one shot — used by Electron on
    /// startup so the host-core view matches its `ProviderStore` snapshot.
    pub fn replace(&self, records: Vec<ProviderRecord>) {
        let mut guard = self.inner.write().expect("provider registry poisoned");
        guard.clear();
        for record in records {
            guard.insert(record.id.clone(), record);
        }
    }

    /// Lookup by the provider's stable `id`. The id is the same value the
    /// frontend stores in its `ProviderStore` and ships to the renderer, so
    /// this is the canonical lookup key.
    pub fn lookup(&self, id: &str) -> Option<ProviderRecord> {
        let guard = self.inner.read().expect("provider registry poisoned");
        guard.get(id).cloned()
    }

    /// Best-effort model_id → provider lookup. Used when the renderer only
    /// sends `modelId` (legacy paths and fallback paths). Hits when exactly
    /// one provider exposes the model; otherwise returns `None` so the
    /// caller falls through to the env-default path.
    pub fn lookup_by_model(&self, model_id: &str) -> Option<ProviderRecord> {
        let guard = self.inner.read().expect("registry poisoned");
        let mut hits = guard
            .values()
            .filter(|record| record.models.iter().any(|m| m == model_id));
        match hits.next() {
            Some(first) => {
                if hits.next().is_some() {
                    None
                } else {
                    Some(first.clone())
                }
            }
            None => None,
        }
    }

    /// All registered records. Callers must NOT include `api_key` when
    /// serializing back to the renderer (the JSON wire shape strips it).
    pub fn list(&self) -> Vec<ProviderRecord> {
        self.snapshot()
    }

    /// Clone the current typed source state and release the registry guard.
    /// Internal consumers must project records before serialization: these
    /// records retain private credentials needed by the provider runtime.
    pub fn snapshot(&self) -> Vec<ProviderRecord> {
        let guard = self.inner.read().expect("provider registry poisoned");
        guard.values().cloned().collect()
    }

    /// Public records with `api_key` stripped — the safe shape to send back
    /// to renderer-side IPC handlers (or anyone outside host-core).
    pub fn public_list(&self) -> Vec<serde_json::Value> {
        self.list()
            .into_iter()
            .map(|mut record| {
                record.api_key = None;
                record.headers.clear();
                serde_json::to_value(record).unwrap_or(serde_json::Value::Null)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str, models: &[&str]) -> ProviderRecord {
        let mut headers = HashMap::new();
        headers.insert("Authorization".into(), "secret-sentinel".into());
        ProviderRecord {
            id: id.into(),
            vendor_key: "custom".into(),
            display_name: Some(id.into()),
            protocol: Some("openai_compatible".into()),
            api_style: Some("chat_completions".into()),
            base_url: Some("https://example.invalid/v1".into()),
            auth_kind: "api_key_and_base_url".into(),
            api_key: Some("sk-test".into()),
            models: models.iter().map(|m| m.to_string()).collect(),
            headers,
        }
    }

    #[test]
    fn register_and_lookup_by_id() {
        let reg = ProviderRegistry::new();
        let rec = record("prov-a", &["model-a"]);
        reg.register(rec.clone());
        assert_eq!(reg.lookup("prov-a"), Some(rec));
        assert_eq!(reg.lookup("missing"), None);
    }

    #[test]
    fn unregister_returns_previous() {
        let reg = ProviderRegistry::new();
        let rec = record("prov-a", &["model-a"]);
        reg.register(rec.clone());
        let removed = reg.unregister("prov-a");
        assert_eq!(removed, Some(rec));
        assert!(reg.lookup("prov-a").is_none());
    }

    #[test]
    fn lookup_by_model_unique_hit() {
        let reg = ProviderRegistry::new();
        reg.register(record("prov-a", &["model-a", "model-b"]));
        reg.register(record("prov-b", &["model-c"]));
        let hit = reg.lookup_by_model("model-c");
        assert_eq!(hit.map(|r| r.id), Some("prov-b".into()));
    }

    #[test]
    fn lookup_by_model_ambiguous_returns_none() {
        let reg = ProviderRegistry::new();
        reg.register(record("prov-a", &["shared"]));
        reg.register(record("prov-b", &["shared"]));
        assert!(reg.lookup_by_model("shared").is_none());
    }

    #[test]
    fn public_list_strips_api_key() {
        let reg = ProviderRegistry::new();
        reg.register(record("prov-a", &["model-a"]));
        let public = reg.public_list();
        assert_eq!(public.len(), 1);
        assert!(public[0].get("apiKey").is_none(), "apiKey must be stripped");
        assert!(
            !public[0].to_string().contains("secret-sentinel"),
            "header secrets must be stripped"
        );
        assert!(public[0].get("id").is_some());
    }

    #[test]
    fn from_rpc_minimal() {
        let rec = ProviderRecord::from_rpc(&json!({
            "id": "p1",
            "vendorKey": "custom",
        }))
        .unwrap();
        assert_eq!(rec.id, "p1");
        assert_eq!(rec.vendor_key, "custom");
        assert_eq!(rec.auth_kind, "api_key_and_base_url");
        assert!(rec.api_key.is_none());
    }

    /// The payload the desktop store actually sends: full model objects, not
    /// bare id strings.
    ///
    /// This shape arrived together with per-model metadata, and only the
    /// storage-side parser (`storage::providers::model_list_from_json`) was
    /// taught it. `from_rpc` still expected strings, so it filtered every
    /// object away and produced a record with no models — while the database
    /// row was written correctly. The durable half looked perfect and the run
    /// failed on the first send with `registered provider has no model id`.
    #[test]
    fn from_rpc_accepts_full_model_objects() {
        let rec = ProviderRecord::from_rpc(&json!({
            "id": "p1",
            "vendorKey": "minimax",
            "models": [
                {
                    "modelId": "MiniMax-M3",
                    "displayName": "MiniMax M3",
                    "contextWindow": 1000000,
                    "maxTokens": 32768,
                    "supportsReasoning": true,
                    "supportedThinkingLevels": ["off", "high"],
                },
                { "modelId": "MiniMax-M2.7" },
                { "id": "legacy-id-field" },
                "bare-string-id",
            ],
        }))
        .unwrap();
        assert_eq!(
            rec.models,
            vec!["MiniMax-M3", "MiniMax-M2.7", "legacy-id-field", "bare-string-id"],
            "every id shape must survive; the projection only needs the ids"
        );
    }

    /// `from_rpc` and `storage::providers::model_list_from_json` are two
    /// parsers for the same `provider.register` payload: the first builds the
    /// in-memory projection the LLM adapter reads, the second writes the row.
    /// They drifted once, and the drift was invisible from either side alone —
    /// the store was correct, the projection was empty.
    ///
    /// Feeding one payload to both and comparing keeps them honest going
    /// forward: a change to either parser that the other does not get shows up
    /// here rather than on the user's first message.
    #[test]
    fn projection_and_storage_parsers_agree_on_models() {
        let payload = json!({
            "id": "prov-parse",
            "vendorKey": "minimax",
            "models": [
                { "modelId": "MiniMax-M3", "contextWindow": 1000000 },
                { "modelId": "MiniMax-M2.7" },
                "bare-string-id",
            ],
        });
        let projected = ProviderRecord::from_rpc(&payload).unwrap().models;
        let stored = crate::storage::providers::model_list_from_json("prov-parse", &payload)
            .unwrap()
            .into_iter()
            .map(|binding| binding.model_id)
            .collect::<Vec<_>>();
        assert_eq!(projected, stored);
        assert_eq!(projected.len(), 3, "neither parser may silently drop models");
    }

    #[test]
    fn from_rpc_rejects_missing_fields() {
        assert!(ProviderRecord::from_rpc(&json!({"id": "p1"})).is_err());
        assert!(ProviderRecord::from_rpc(&json!({"vendorKey": "x"})).is_err());
        assert!(ProviderRecord::from_rpc(&json!({"id": "", "vendorKey": "x"})).is_err());
        assert!(ProviderRecord::from_rpc(&json!({"id": "p1", "vendorKey": ""})).is_err());
    }
}
