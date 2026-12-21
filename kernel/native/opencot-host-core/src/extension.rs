// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    context::{generation_stale, load_persisted_context},
    HostState,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "extension.package.register" => register_package(state, params),
        "extension.package.list" => list_packages(state),
        "extension.instance.create" => create_instance(state, params),
        "extension.instance.list" => list_instances(state, params),
        "extension.instance.delete" => delete_instance(state, params),
        "extension.binding.create" => crate::binding::create(state, params),
        "extension.binding.list" => crate::binding::list(state, params),
        "extension.binding.update" => crate::binding::update(state, params),
        "extension.binding.delete" => crate::binding::delete(state, params),
        "extension.recover" => crate::binding::recover(state, params),
        _ => return None,
    };
    Some(result)
}

fn invalid(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32602,
        "errorCode": "INVALID_ARGUMENT",
        "message": message.into(),
        "retryable": false
    }))
}

pub(crate) fn storage(error: impl ToString) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32001,
        "errorCode": "STORAGE_ERROR",
        "message": error.to_string(),
        "retryable": false
    }))
}

pub(crate) fn not_found(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32004,
        "errorCode": "NOT_FOUND",
        "message": message.into(),
        "retryable": false
    }))
}

pub(crate) fn permission_denied(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32003,
        "errorCode": "PERMISSION_DENIED",
        "message": message.into(),
        "retryable": false
    }))
}

pub(crate) fn required_string(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")).unwrap_err())
}

pub(crate) fn optional_string(params: &Value, key: &str) -> Result<Option<String>, Value> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| Some(value.to_owned()))
            .ok_or_else(|| invalid(format!("{key} must be a non-empty string")).unwrap_err()),
    }
}

pub(crate) fn required_generation(params: &Value) -> Result<i64, Value> {
    params
        .get("generation")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or_else(|| invalid("generation must be a positive integer").unwrap_err())
}

fn register_package(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let package_id = required_string(params, "packageId")?;
    let source = required_string(params, "source")?;
    let version = required_string(params, "version")?;
    let trust = required_string(params, "trust")?;
    let manifest = params.get("manifest").cloned().unwrap_or_else(|| json!({}));
    let permissions = params
        .get("permissions")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let contributions = params
        .get("contributions")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let permissions_array = permissions
        .as_array()
        .ok_or_else(|| invalid("permissions must be an array").unwrap_err())?;
    if permissions_array
        .iter()
        .any(|permission| permission.as_str().is_none())
    {
        return invalid("permissions must contain strings");
    }
    let now = now_ms();
    state
        .runtime
        .execute(
            "INSERT INTO extension_packages
             (package_id, manifest_json, source, version, trust, permissions_json,
              contributions_json, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)
             ON CONFLICT(package_id) DO UPDATE SET
               manifest_json=excluded.manifest_json, source=excluded.source,
               version=excluded.version, trust=excluded.trust,
               permissions_json=excluded.permissions_json,
               contributions_json=excluded.contributions_json, updated_at=excluded.updated_at",
            params![
                package_id,
                manifest.to_string(),
                source,
                version,
                trust,
                permissions.to_string(),
                contributions.to_string(),
                now
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    package_record(state, &package_id)
}

fn list_packages(state: &mut HostState) -> Result<Value, Value> {
    let mut statement = state
        .runtime
        .prepare("SELECT package_id FROM extension_packages ORDER BY package_id")
        .map_err(|error| storage(error).unwrap_err())?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| storage(error).unwrap_err())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| storage(error).unwrap_err())?;
    let packages = ids
        .into_iter()
        .map(|id| package_record(state, &id).map(|value| value["package"].clone()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "packages": packages }))
}

fn create_instance(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let instance_id = required_string(params, "instanceId")?;
    let package_id = required_string(params, "packageId")?;
    let workspace_id = required_string(params, "workspaceId")?;
    let generation = required_generation(params)?;
    let package = package_json(state, &package_id)?;
    let permissions = package["permissions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if permissions.iter().any(|permission| {
        !matches!(
            permission.as_str(),
            Some("resources.read")
                | Some("documents.read")
                | Some("editors.read")
                | Some("surfaces.read")
                | Some("presentations.read")
                | Some("events.read")
        )
    }) {
        return permission_denied("extension permissions exceed the read-only context capability");
    }
    let workspace_exists: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM workspaces WHERE id=?1",
            params![workspace_id],
            |row| row.get(0),
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if workspace_exists == 0 {
        return not_found(format!("workspace {workspace_id} not found"));
    }
    let now = now_ms();
    state
        .runtime
        .execute(
            "INSERT INTO extension_instances
             (instance_id, package_id, workspace_id, generation, status, activation_state,
              last_error, created_at, updated_at)
             VALUES (?1,?2,?3,?4,'active','pending',NULL,?5,?5)
             ON CONFLICT(instance_id) DO UPDATE SET
               package_id=excluded.package_id, workspace_id=excluded.workspace_id,
               generation=excluded.generation, status='active',
               activation_state='pending', last_error=NULL, updated_at=excluded.updated_at",
            params![instance_id, package_id, workspace_id, generation, now],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    instance_record(state, &instance_id)
}

fn delete_instance(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let instance_id = required_string(params, "instanceId")?;
    let transaction = state
        .runtime
        .transaction()
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .execute(
            "DELETE FROM extension_bindings WHERE instance_id=?1",
            params![instance_id],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let deleted = transaction
        .execute(
            "DELETE FROM extension_instances WHERE instance_id=?1",
            params![instance_id],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .commit()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({"instanceId": instance_id, "deleted": deleted == 1}))
}

fn list_instances(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = optional_string(params, "workspaceId")?;
    let ids: Vec<String> = if let Some(workspace_id) = workspace_id {
        let mut statement = state
            .runtime
            .prepare("SELECT instance_id FROM extension_instances WHERE workspace_id=?1 ORDER BY instance_id")
            .map_err(|error| storage(error).unwrap_err())?;
        let ids = statement
            .query_map(params![workspace_id], |row| row.get(0))
            .map_err(|error| storage(error).unwrap_err())?;
        ids.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| storage(error).unwrap_err())?
    } else {
        let mut statement = state
            .runtime
            .prepare("SELECT instance_id FROM extension_instances ORDER BY instance_id")
            .map_err(|error| storage(error).unwrap_err())?;
        let ids = statement
            .query_map([], |row| row.get(0))
            .map_err(|error| storage(error).unwrap_err())?;
        ids.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| storage(error).unwrap_err())?
    };
    let instances = ids
        .into_iter()
        .map(|id| instance_record(state, &id).map(|value| value["instance"].clone()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "instances": instances }))
}

pub(crate) fn package_json(state: &HostState, package_id: &str) -> Result<Value, Value> {
    let raw = state
        .runtime
        .query_row(
            "SELECT package_id, manifest_json, source, version, trust,
                    permissions_json, contributions_json, created_at, updated_at
             FROM extension_packages WHERE package_id=?1",
            params![package_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| {
            not_found(format!("extension package {package_id} not found")).unwrap_err()
        })?;
    let manifest =
        serde_json::from_str::<Value>(&raw.1).map_err(|error| storage(error).unwrap_err())?;
    let permissions =
        serde_json::from_str::<Value>(&raw.5).map_err(|error| storage(error).unwrap_err())?;
    let contributions =
        serde_json::from_str::<Value>(&raw.6).map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({
        "packageId": raw.0,
        "manifest": manifest,
        "source": raw.2,
        "version": raw.3,
        "trust": raw.4,
        "permissions": permissions,
        "contributions": contributions,
        "createdAt": raw.7,
        "updatedAt": raw.8,
    }))
}

pub(crate) fn package_record(state: &HostState, package_id: &str) -> Result<Value, Value> {
    package_json(state, package_id).map(|package| json!({ "package": package }))
}

pub(crate) fn instance_json(state: &HostState, instance_id: &str) -> Result<Value, Value> {
    state
        .runtime
        .query_row(
            "SELECT instance_id, package_id, workspace_id, generation, status,
                    activation_state, last_error, created_at, updated_at
             FROM extension_instances WHERE instance_id=?1",
            params![instance_id],
            |row| {
                Ok(json!({
                    "instanceId": row.get::<_, String>(0)?,
                    "packageId": row.get::<_, String>(1)?,
                    "workspaceId": row.get::<_, String>(2)?,
                    "generation": row.get::<_, i64>(3)?,
                    "status": row.get::<_, String>(4)?,
                    "activationState": row.get::<_, String>(5)?,
                    "lastError": row.get::<_, Option<String>>(6)?,
                    "createdAt": row.get::<_, i64>(7)?,
                    "updatedAt": row.get::<_, i64>(8)?,
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| {
            not_found(format!("extension instance {instance_id} not found")).unwrap_err()
        })
}

pub(crate) fn instance_record(state: &HostState, instance_id: &str) -> Result<Value, Value> {
    instance_json(state, instance_id).map(|instance| json!({ "instance": instance }))
}

pub(crate) fn validate_context(
    state: &HostState,
    context_id: &str,
    generation: i64,
) -> Result<Value, Value> {
    let context = load_persisted_context(state, context_id)?;
    if context.generation != generation {
        return generation_stale(
            "extension context generation is stale",
            context.generation,
            generation,
        )
        .map(|_| Value::Null);
    }
    Ok(context.snapshot)
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
