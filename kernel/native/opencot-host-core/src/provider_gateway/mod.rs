// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// RPC surface for provider and model configuration, backed by SQLite.
//
// ## What changed and why
//
// This used to be a pure in-memory registry: the frontend pushed its
// `provider_settings.json` contents in on startup and they stayed in a
// `HashMap` until the process ended. Two consequences drove the move into
// `storage::providers`:
//
// 1. The runtime was a mirror. Any process other than the one the frontend
//    happened to run in — the CLI, the stdio transport — had no provider
//    configuration at all, so "which model does this workspace use" had a
//    different answer depending on who asked.
// 2. Model metadata died at the boundary. The in-memory `ProviderRecord` kept
//    `models: Vec<String>`, so a `ModelBinding`'s `contextWindow`, `maxTokens`
//    and `supportedThinkingLevels` were discarded on the way in. Nothing that
//    needed to budget a run could ask.
//
// So the gateway now reads and writes rows, and the in-memory registry is a
// *cache* loaded from them rather than the source of truth. `provider.register`
// keeps working — a frontend that still pushes its whole store gets the same
// result — but the data survives the process, and `model.*` methods exist for
// the per-model metadata that had nowhere to live before.
//
// Public provider metadata never contains keys. The local stdio caller may
// explicitly request current-user protection for recovery after restart.

use crate::adapters::{ProviderRecord, ProviderRegistry};
use crate::storage::providers as store;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn protect_model(
    tx: &rusqlite::Transaction<'_>,
    provider: &store::Provider,
    params: &Value,
) -> Result<bool, String> {
    use crate::storage::credentials::{self, Scope};
    if !provider.enabled || params.get("persistCredential").and_then(Value::as_bool) != Some(true) {
        return Ok(false);
    }
    let key = params.get("apiKey").and_then(Value::as_str).filter(|s| !s.is_empty())
        .ok_or("missing key for protected provider migration")?;
    credentials::store(tx, Scope::Model, &provider.id, &credentials::model_context(provider), key)
        .map_err(|_| "protected provider migration failed".to_string())
}

/// Both local transports use the same rehydration. Never expose this projection
/// through provider.list, and never copy a saved secret to a different endpoint.
pub fn restore_registry(conn: &Connection, registry: &ProviderRegistry) -> anyhow::Result<()> {
    use crate::storage::credentials::{self, Scope};
    let mut live = Vec::new();
    for provider in store::list_providers(conn)?.into_iter().filter(|p| p.enabled) {
        let mut record = ProviderRecord::from_rpc(&store::provider_to_json(&provider))
            .map_err(|_| anyhow::anyhow!("invalid saved provider"))?;
        record.models = store::list_models(conn, &provider.id)?.into_iter()
            .filter(|model| model.enabled).map(|model| model.model_id).collect();
        if provider.has_secret {
            record.api_key = credentials::read(conn, Scope::Model, &provider.id, &credentials::model_context(&provider))?;
        }
        live.push(record);
    }
    registry.replace(live);
    Ok(())
}

/// Provider/model configuration, backed by one SQLite connection.
///
/// Holds the connection rather than a `&Connection` because the async runtime
/// constructs this once and hands clones to every request handler, and
/// `rusqlite::Connection` is not `Clone`. `replace_all` needs `&mut`, which a
/// shared reference cannot give — so that one method opens a short transaction
/// through a lock instead of a long-lived `&mut`, keeping the type `Sync` and
/// the common read path lock-free.
///
/// ## Why there is still a registry in here
///
/// The database is the authority, but it is not the *only* reader. Two things
/// read provider state without going through a query:
///
/// - `RegistryService` publishes an L1 `registry.snapshot` from the in-memory
///   `ProviderRegistry`, and that snapshot is what `p1_process_e2e` asserts on;
/// - the LLM adapter resolves a provider per call from that same registry.
///
/// Dropping the in-memory half made `provider.register` persist correctly and
/// then be invisible to both — a write that lands and changes nothing. So this
/// writes **both**: the row is the durable record, the registry entry is the
/// live projection. They are updated together, and the database is re-read on
/// boot to rebuild the registry (see `runtime::stdio`).
pub struct ProviderGateway {
    conn: Arc<Mutex<Connection>>,
    registry: Arc<ProviderRegistry>,
}

impl Clone for ProviderGateway {
    fn clone(&self) -> Self {
        Self {
            conn: self.conn.clone(),
            registry: self.registry.clone(),
        }
    }
}

impl ProviderGateway {
    pub fn new(conn: Connection, registry: Arc<ProviderRegistry>) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
            registry,
        }
    }

    /// A gateway over a connection borrowed from elsewhere.
    ///
    /// `rusqlite` has no way to share one `Connection` across owners, so a
    /// caller that already holds one (the sync dispatch path, which holds the
    /// host state lock) passes the path to the database file instead of
    /// opening a second connection. Two connections to one SQLite file is safe
    /// here: every write is a short transaction and SQLite serialises them.
    pub fn from_path(
        path: &std::path::Path,
        registry: Arc<ProviderRegistry>,
    ) -> Result<Self, String> {
        Connection::open(path).map(|conn| Self::new(conn, registry)).map_err(|error| error.to_string())
    }

    pub fn connection(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// The live projection the LLM adapter and `registry.snapshot` read.
    pub fn registry(&self) -> &Arc<ProviderRegistry> {
        &self.registry
    }

    /// The connection, locked.
    ///
    /// A poisoned mutex is reported rather than recovered from: it means a
    /// previous provider write panicked mid-transaction, and silently opening a
    /// fresh connection would hide a half-applied `replace_all` behind a
    /// plausible-looking empty provider list.
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "provider connection poisoned".to_string())
    }

    /// The live projection a record is mirrored into.
    ///
    /// A live key can be temporary. Only verified OS-protected keys survive restart.
    fn project(&self, params: &Value, provider_id: &str) {
        let Ok(record) = ProviderRecord::from_rpc(params) else {
            return;
        };
        if record.id != provider_id {
            return;
        }
        self.registry.register(record);
    }

    /// `provider.register` — insert or replace one record.
    ///
    /// Models are replaced wholesale with the provider rather than merged. A
    /// frontend that registers a provider is describing its whole model set,
    /// and merging would leave a model the user just deleted selectable forever.
    pub fn register(&self, params: &Value) -> Result<Value, String> {
        let mut record = store::provider_from_json(params)?;
        // Key presence and durable protection are separate response fields.
        let had_secret = params
            .get("apiKey")
            .and_then(Value::as_str)
            .is_some_and(|key| !key.is_empty());
        if had_secret {
            record.has_secret = true;
        }
        let models = store::model_list_from_json(&record.id, params)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let existed = store::get_provider(&tx, &record.id).map_err(|e| e.to_string())?.is_some();
        store::upsert_provider(&tx, &record).map_err(|e| e.to_string())?;
        store::delete_models_of_provider(&tx, &record.id).map_err(|e| e.to_string())?;
        for model in &models {
            store::upsert_model(&tx, model).map_err(|e| e.to_string())?;
        }
        let protected = protect_model(&tx, &record, params)?;
        tx.commit().map_err(|e| e.to_string())?;
        // The database write is the durable half; this is the half the LLM
        // adapter and `registry.snapshot` read. Skipping it makes a successful
        // register invisible to both.
        if record.enabled {
            self.project(params, &record.id);
        } else {
            self.registry.unregister(&record.id);
        }
        Ok(json!({
            "id": record.id,
            "vendorKey": record.vendor_key,
            "hadSecret": had_secret,
            "credentialProtected": protected,
            "hasSecret": record.has_secret,
            "replaced": existed,
            "modelCount": models.len(),
        }))
    }

    /// `provider.unregister` — drop one record and its models.
    pub fn unregister(&self, params: &Value) -> Result<Value, String> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "id is required".to_string())?;
        let removed = store::delete_provider(&*self.lock()?, id).map_err(|error| error.to_string())?;
        self.registry.unregister(id);
        Ok(json!({ "id": id, "removed": removed }))
    }

    /// `provider.list` — every provider, with its enabled models nested in.
    ///
    /// One call rather than `list` + N `model.list`: the picker needs both and
    /// a frontend that issued N+1 requests would see a torn view where a model
    /// belongs to a provider that no longer exists.
    pub fn list(&self) -> Result<Value, String> {
        let providers =
            store::list_providers(&*self.lock()?).map_err(|error| error.to_string())?;
        let mut out = Vec::with_capacity(providers.len());
        for provider in &providers {
            let models = store::list_models(&*self.lock()?, &provider.id)
                .map_err(|error| error.to_string())?;
            let mut entry = store::provider_to_json(provider);
            if let Some(object) = entry.as_object_mut() {
                object.insert(
                    "models".to_string(),
                    Value::Array(models.iter().map(store::model_to_json).collect()),
                );
            }
            out.push(entry);
        }
        Ok(json!({ "providers": out }))
    }

    /// `provider.replace_all` — bulk replace, used on first sync.
    pub fn replace_all(&self, params: &Value) -> Result<Value, String> {
        let array = params
            .get("providers")
            .and_then(Value::as_array)
            .ok_or_else(|| "providers must be an array".to_string())?;
        let mut providers = Vec::with_capacity(array.len());
        for item in array {
            let mut record = store::provider_from_json(item)?;
            if item.get("apiKey").and_then(Value::as_str).is_some_and(|key| !key.is_empty()) {
                record.has_secret = true;
            }
            let models = store::model_list_from_json(&record.id, item)
                .map_err(|error| format!("provider {}: {error}", record.id))?;
            providers.push((record, models));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        store::replace_in_transaction(&tx, &providers).map_err(|e| e.to_string())?;
        let mut protected = 0;
        for ((provider, _), item) in providers.iter().zip(array) {
            if protect_model(&tx, provider, item)? {
                protected += 1;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        self.registry.replace(array.iter()
            .filter(|item| item.get("enabled").and_then(Value::as_bool).unwrap_or(true))
            .filter_map(|item| ProviderRecord::from_rpc(item).ok())
            .collect());
        Ok(json!({ "count": providers.len(), "credentialsProtected": protected }))
    }

    /// `model.list` — one provider's models with their full metadata.
    pub fn list_models(&self, params: &Value) -> Result<Value, String> {
        let provider_id = params
            .get("providerId")
            .or_else(|| params.get("provider"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "providerId is required".to_string())?;
        let models =
            store::list_models(&*self.lock()?, provider_id).map_err(|error| error.to_string())?;
        Ok(json!({
            "models": models.iter().map(store::model_to_json).collect::<Vec<_>>()
        }))
    }

    /// `model.upsert` — write one model's metadata.
    ///
    /// The provider must already exist: creating a model row for an unknown
    /// provider would produce an entry the agent cannot resolve, so the error is
    /// explicit rather than a foreign-key surprise at read time.
    pub fn upsert_model(&self, params: &Value) -> Result<Value, String> {
        // `model_from_json` reads the provider from `provider`; this method's
        // callers name it `providerId` because that is what the host's other
        // methods use. Normalising here means one parser serves both spellings
        // rather than two that could disagree about which is authoritative.
        let mut params = params.clone();
        let provider_id = params
            .get("providerId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let (Some(object), Some(provider)) = (params.as_object_mut(), provider_id.as_deref()) {
            object.insert("provider".to_string(), Value::String(provider.to_owned()));
        }
        let mut model = store::model_from_json(&params)?;
        if let Some(provider) = provider_id {
            model.provider_id = provider;
        }
        if store::get_provider(&*self.lock()?, &model.provider_id)
            .map_err(|error| error.to_string())?
            .is_none()
        {
            return Err(format!("unknown provider: {}", model.provider_id));
        }
        store::upsert_model(&*self.lock()?, &model).map_err(|error| error.to_string())?;
        Ok(store::model_to_json(&model))
    }

    /// `model.delete` — remove one model.
    pub fn delete_model(&self, params: &Value) -> Result<Value, String> {
        let provider_id = params
            .get("providerId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "providerId is required".to_string())?;
        let model_id = params
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "modelId is required".to_string())?;
        let removed = store::delete_model(&*self.lock()?, provider_id, model_id)
            .map_err(|error| error.to_string())?;
        Ok(json!({ "providerId": provider_id, "modelId": model_id, "removed": removed }))
    }
}
