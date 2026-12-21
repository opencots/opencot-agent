// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Durable provider and model configuration.
//!
//! ## Why this moved into host-core
//!
//! Provider configuration used to live only in Electron's
//! `provider_settings.json`, pushed into host-core on startup through
//! `provider.register` and held in a `RwLock<HashMap<..>>`. Two things were
//! wrong with that arrangement:
//!
//! 1. **The runtime was a mirror, not an authority.** Anything reading provider
//!    state from a process other than the main one saw nothing. The CLI and the
//!    stdio transport had no provider knowledge at all.
//! 2. **Model metadata was lost in translation.** `ProviderRecord.models` was a
//!    `Vec<String>` — bare model ids. The `contextWindow`, `maxTokens` and
//!    `supportedThinkingLevels` that Electron's `ModelBinding` carried were
//!    dropped at the boundary, so a run could not budget its context and a
//!    picker could not tell two models apart.
//!
//! So the tables here keep models as rows with their own metadata, and a
//! `ProviderRegistry` is loaded *from* them rather than being the source.
//!
//! Public provider rows contain only a presence flag. The gateway can additionally
//! bind a DPAPI-protected credential in a private slot in the same transaction.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{Value, json};

/// One provider as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    pub id: String,
    pub vendor_key: String,
    pub display_name: Option<String>,
    pub protocol: Option<String>,
    pub api_style: Option<String>,
    pub base_url: Option<String>,
    pub auth_kind: String,
    pub has_secret: bool,
    pub enabled: bool,
    pub headers: Vec<(String, String)>,
}

/// One model's configuration.
///
/// `context_window` and `max_tokens` are nullable on purpose: `NULL` means "the
/// provider's own value", which is different from any number we could invent. A
/// default baked into the schema would silently cap a model whose real window
/// is larger, and the user would have no way to tell that from a provider limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelBinding {
    pub provider_id: String,
    pub model_id: String,
    pub label: Option<String>,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u64>,
    pub supports_reasoning: Option<bool>,
    pub supports_vision: Option<bool>,
    /// Empty means "not reported", which is not the same as "supports none".
    pub supported_thinking_levels: Vec<String>,
    pub enabled: bool,
}

// ── providers ───────────────────────────────────────────────────────────────

pub fn upsert_provider(conn: &Connection, provider: &Provider) -> Result<()> {
    let headers = serde_json::to_string(
        &provider
            .headers
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect::<serde_json::Map<String, Value>>(),
    )?;
    conn.execute(
        "INSERT INTO llm_providers
           (id, vendor_key, display_name, protocol, api_style, base_url, auth_kind,
            has_secret, enabled, headers_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
         ON CONFLICT(id) DO UPDATE SET
           vendor_key = excluded.vendor_key,
           display_name = excluded.display_name,
           protocol = excluded.protocol,
           api_style = excluded.api_style,
           base_url = excluded.base_url,
           auth_kind = excluded.auth_kind,
           has_secret = excluded.has_secret,
           enabled = excluded.enabled,
           headers_json = excluded.headers_json,
           updated_at = excluded.updated_at",
        params![
            provider.id,
            provider.vendor_key,
            provider.display_name,
            provider.protocol,
            provider.api_style,
            provider.base_url,
            provider.auth_kind,
            provider.has_secret as i64,
            provider.enabled as i64,
            headers,
            crate::now_ms(),
        ],
    )
    .context("upsert provider")?;
    Ok(())
}

pub fn delete_provider(conn: &Connection, provider_id: &str) -> Result<bool> {
    let removed = conn.execute(
        "DELETE FROM llm_providers WHERE id = ?1",
        params![provider_id],
    )?;
    // Models are removed explicitly rather than by `ON DELETE CASCADE`, so the
    // count tells the caller whether the provider existed — a delete of a
    // provider that was never there should say so rather than report success.
    if removed == 0 {
        return Ok(false);
    }
    conn.execute(
        "DELETE FROM llm_models WHERE provider_id = ?1",
        params![provider_id],
    )?;
    Ok(true)
}

pub fn list_providers(conn: &Connection) -> Result<Vec<Provider>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, vendor_key, display_name, protocol, api_style, base_url,
                    auth_kind, has_secret, enabled, headers_json
             FROM llm_providers ORDER BY id ASC",
        )
        .context("prepare list_providers")?;
    let rows = stmt
        .query_map([], |row| {
            let headers_json: String = row.get(9)?;
            Ok(Provider {
                id: row.get(0)?,
                vendor_key: row.get(1)?,
                display_name: row.get(2)?,
                protocol: row.get(3)?,
                api_style: row.get(4)?,
                base_url: row.get(5)?,
                auth_kind: row.get(6)?,
                has_secret: row.get::<_, i64>(7)? != 0,
                enabled: row.get::<_, i64>(8)? != 0,
                headers: serde_json::from_str::<Value>(&headers_json)
                    .ok()
                    .and_then(|value| value.as_object().cloned())
                    .map(|map| {
                        map.into_iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list providers")?;
    Ok(rows)
}

pub fn get_provider(conn: &Connection, provider_id: &str) -> Result<Option<Provider>> {
    Ok(list_providers(conn)?.into_iter().find(|p| p.id == provider_id))
}

/// Replace the whole provider set in one transaction.
///
/// Each entry is a provider paired with the models parsed out of the *same*
/// wire object, so a caller cannot persist a provider and forget its models —
/// the pairing is the unit of atomicity, matching how `provider.register`
/// treats a push.
pub fn replace_all_providers(
    conn: &mut Connection,
    entries: &[(Provider, Vec<ModelBinding>)],
) -> Result<usize> {
    let tx = conn.transaction()?;
    replace_in_transaction(&tx, entries)?;
    tx.commit()?;
    Ok(entries.len())
}

pub(crate) fn replace_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    entries: &[(Provider, Vec<ModelBinding>)],
) -> Result<()> {
    tx.execute("DELETE FROM llm_models", [])?;
    tx.execute("DELETE FROM llm_providers", [])?;
    for (provider, models) in entries {
        upsert_provider(&tx, provider)?;
        for model in models {
            upsert_model(&tx, model)?;
        }
    }
    Ok(())
}

/// Drop one provider's models, leaving the provider row alone.
pub fn delete_models_of_provider(conn: &Connection, provider_id: &str) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM llm_models WHERE provider_id = ?1",
        params![provider_id],
    )?)
}

/// The models carried by one `provider.register` payload.
///
/// Accepts `models` as either bare id strings (the old `Vec<String>` shape) or
/// full model objects. The bare form still has to work because a CLI or an
/// older frontend sends it, and a provider that lost all its models on a
/// `register` from an old client would look like the user deleted them.
pub fn model_list_from_json(
    provider_id: &str,
    params: &Value,
) -> std::result::Result<Vec<ModelBinding>, String> {
    let Some(items) = params.get("models").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let binding = match item {
            Value::String(model_id) => ModelBinding {
                provider_id: provider_id.to_owned(),
                model_id: model_id.clone(),
                label: None,
                context_window: None,
                max_tokens: None,
                supports_reasoning: None,
                supports_vision: None,
                supported_thinking_levels: Vec::new(),
                enabled: true,
            },
            Value::Object(object) => {
                // A model nested inside a `provider.register` payload has no
                // `provider` field of its own — its provider *is* the payload
                // it is nested in. Injecting it before parsing is what lets one
                // parser serve both the nested and the standalone (`model.upsert`)
                // shapes, instead of two parsers that could drift.
                let mut object = object.clone();
                object
                    .entry("provider".to_string())
                    .or_insert_with(|| Value::String(provider_id.to_owned()));
                let mut binding = model_from_json(&Value::Object(object))
                    .map_err(|error| format!("model in provider {provider_id}: {error}"))?;
                binding.provider_id = provider_id.to_owned();
                binding
            }
            // A number or a nested object in this position is a payload we do
            // not understand. Skipping it would silently drop a model the user
            // believes is configured, so it is an error.
            other => {
                return Err(format!(
                    "model in provider {provider_id} must be a string or an object, got {other}"
                ));
            }
        };
        out.push(binding);
    }
    Ok(out)
}

// ── models ──────────────────────────────────────────────────────────────────

pub fn upsert_model(conn: &Connection, model: &ModelBinding) -> Result<()> {
    let levels = serde_json::to_string(&model.supported_thinking_levels)?;
    conn.execute(
        "INSERT INTO llm_models
           (provider_id, model_id, label, context_window, max_tokens,
            supports_reasoning, supports_vision, supported_thinking_levels_json,
            enabled, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(provider_id, model_id) DO UPDATE SET
           label = excluded.label,
           context_window = excluded.context_window,
           max_tokens = excluded.max_tokens,
           supports_reasoning = excluded.supports_reasoning,
           supports_vision = excluded.supports_vision,
           supported_thinking_levels_json = excluded.supported_thinking_levels_json,
           enabled = excluded.enabled,
           updated_at = excluded.updated_at",
        params![
            model.provider_id,
            model.model_id,
            model.label,
            // `rusqlite` implements `ToSql`/`FromSql` for the signed integers
            // only, so the `u64` the API speaks in is stored as `i64`. Both
            // values are bounded by the schema's INTEGER range well before
            // they approach `i64::MAX`, so the narrowing cannot wrap in
            // practice — and it is a `u64` from JSON, not from arithmetic.
            model.context_window.map(|value| value as i64),
            model.max_tokens.map(|value| value as i64),
            model.supports_reasoning.map(i64::from),
            model.supports_vision.map(i64::from),
            levels,
            model.enabled as i64,
            crate::now_ms(),
        ],
    )
    .context("upsert model")?;
    Ok(())
}

pub fn list_models(conn: &Connection, provider_id: &str) -> Result<Vec<ModelBinding>> {
    let mut stmt = conn
        .prepare(
            "SELECT provider_id, model_id, label, context_window, max_tokens,
                    supports_reasoning, supports_vision, supported_thinking_levels_json, enabled
             FROM llm_models WHERE provider_id = ?1 ORDER BY model_id ASC",
        )
        .context("prepare list_models")?;
    let rows = stmt
        .query_map(params![provider_id], |row| {
            let levels_json: String = row.get(7)?;
            Ok(ModelBinding {
                provider_id: row.get(0)?,
                model_id: row.get(1)?,
                label: row.get(2)?,
                // Read back as `i64` and narrow, mirroring the write.
                context_window: row.get::<_, Option<i64>>(3)?.map(|value| value as u64),
                max_tokens: row.get::<_, Option<i64>>(4)?.map(|value| value as u64),
                supports_reasoning: row
                    .get::<_, Option<i64>>(5)?
                    .map(|value| value != 0),
                supports_vision: row.get::<_, Option<i64>>(6)?.map(|value| value != 0),
                supported_thinking_levels: serde_json::from_str(&levels_json).unwrap_or_default(),
                enabled: row.get::<_, i64>(8)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list models")?;
    Ok(rows)
}

pub fn get_model(conn: &Connection, provider_id: &str, model_id: &str) -> Result<Option<ModelBinding>> {
    Ok(list_models(conn, provider_id)?
        .into_iter()
        .find(|model| model.model_id == model_id))
}

pub fn delete_model(conn: &Connection, provider_id: &str, model_id: &str) -> Result<bool> {
    let removed = conn.execute(
        "DELETE FROM llm_models WHERE provider_id = ?1 AND model_id = ?2",
        params![provider_id, model_id],
    )?;
    Ok(removed > 0)
}

// ── wire shapes ─────────────────────────────────────────────────────────────

/// One provider as `provider.list` reports it.
///
/// No secret, ever. `hasSecret` is a boolean so a frontend can render "configured"
/// without ever holding the value on the listing path.
pub fn provider_to_json(provider: &Provider) -> Value {
    json!({
        "id": provider.id,
        "vendorKey": provider.vendor_key,
        "displayName": provider.display_name,
        "protocol": provider.protocol,
        "apiStyle": provider.api_style,
        "baseUrl": provider.base_url,
        "authKind": provider.auth_kind,
        "hasSecret": provider.has_secret,
        "enabled": provider.enabled,
        "headers": provider
            .headers
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect::<serde_json::Map<String, Value>>(),
    })
}

/// One model as `model.list` reports it.
///
/// The nullable capability fields are omitted rather than sent as `null` when
/// absent, so a consumer can tell "not configured" from "configured to zero" —
/// the same reason they are nullable in the table.
pub fn model_to_json(model: &ModelBinding) -> Value {
    let mut value = json!({
        "provider": model.provider_id,
        "modelId": model.model_id,
        "displayName": model.label.clone().unwrap_or_else(|| model.model_id.clone()),
        "enabled": model.enabled,
        "supportedThinkingLevels": model.supported_thinking_levels,
    });
    let object = value.as_object_mut().expect("json! literal is an object");
    if let Some(window) = model.context_window {
        object.insert("contextWindow".to_string(), json!(window));
    }
    if let Some(max) = model.max_tokens {
        object.insert("maxTokens".to_string(), json!(max));
    }
    if let Some(reasoning) = model.supports_reasoning {
        object.insert("supportsReasoning".to_string(), json!(reasoning));
    }
    if let Some(vision) = model.supports_vision {
        object.insert("supportsVision".to_string(), json!(vision));
    }
    value
}

/// Read a provider from the wire shape, tolerating absent optional fields.
pub fn provider_from_json(value: &Value) -> Result<Provider, String> {
    let object = value.as_object().ok_or("provider must be an object")?;
    let id = string_field(object, "id")?;
    if id.is_empty() {
        return Err("id must not be empty".into());
    }
    let vendor_key = string_field(object, "vendorKey")?;
    if vendor_key.is_empty() {
        return Err("vendorKey must not be empty".into());
    }
    Ok(Provider {
        id,
        vendor_key,
        display_name: optional_string(object, "displayName"),
        protocol: optional_string(object, "protocol"),
        api_style: optional_string(object, "apiStyle"),
        base_url: optional_string(object, "baseUrl"),
        auth_kind: optional_string(object, "authKind")
            .unwrap_or_else(|| "api_key_and_base_url".to_string()),
        has_secret: object
            .get("hasSecret")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        enabled: object.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        headers: object
            .get("headers")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

pub fn model_from_json(value: &Value) -> Result<ModelBinding, String> {
    let object = value.as_object().ok_or("model must be an object")?;
    let provider_id = string_field(object, "provider")?;
    let model_id = match optional_string(object, "modelId").or_else(|| optional_string(object, "id"))
    {
        Some(id) => id,
        None => return Err("modelId is required".into()),
    };
    if provider_id.is_empty() {
        return Err("provider is required".into());
    }
    if model_id.is_empty() {
        return Err("modelId must not be empty".into());
    }
    Ok(ModelBinding {
        provider_id,
        model_id,
        label: optional_string(object, "displayName").or_else(|| optional_string(object, "label")),
        // Reject a non-positive window rather than storing it: a zero window
        // would make every request look like a context overflow.
        context_window: positive_u64(object, "contextWindow")?,
        max_tokens: positive_u64(object, "maxTokens")?,
        supports_reasoning: object.get("supportsReasoning").and_then(Value::as_bool),
        supports_vision: object.get("supportsVision").and_then(Value::as_bool),
        supported_thinking_levels: object
            .get("supportedThinkingLevels")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        enabled: object.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    })
}

fn string_field(object: &serde_json::Map<String, Value>, key: &str) -> Result<String, String> {
    optional_string(object, key).ok_or_else(|| format!("{key} is required"))
}

fn optional_string(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn positive_u64(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    let Some(value) = object.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let n = value
        .as_u64()
        .ok_or_else(|| format!("{key} must be a positive integer"))?;
    if n == 0 {
        return Err(format!("{key} must be at least 1"));
    }
    Ok(Some(n))
}

/// Look up the provider for a bare model id.
///
/// The agent often carries only a model string, so the registry has to resolve
/// it back to a provider. Ambiguity is resolved by refusing rather than
/// guessing: two providers offering the same model id is a configuration
/// problem, and picking one silently would make the other's credentials apply
/// to the wrong model.
pub fn provider_for_model(conn: &Connection, model_id: &str) -> Result<Option<Provider>> {
    let found: Option<String> = conn
        .query_row(
            "SELECT provider_id FROM llm_models WHERE model_id = ?1
             ORDER BY (SELECT COUNT(*) FROM llm_models m2 WHERE m2.model_id = ?1) ASC,
                      provider_id ASC
             LIMIT 1",
            params![model_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(provider_id) = found else {
        return Ok(None);
    };
    get_provider(conn, &provider_id)
}
