// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{extension, HostState};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub(crate) fn create(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let binding_id = extension::required_string(params, "bindingId")?;
    let instance_id = extension::required_string(params, "instanceId")?;
    let target_kind = extension::required_string(params, "targetKind")?;
    let target_id = extension::required_string(params, "targetId")?;
    let context_id = extension::required_string(params, "contextId")?;
    let surface_id = extension::required_string(params, "surfaceId")?;
    let mount_token = extension::required_string(params, "mountToken")?;
    let generation = extension::required_generation(params)?;
    if !matches!(
        target_kind.as_str(),
        "workspace" | "resource" | "document" | "editor" | "surface"
    ) {
        return invalid("unsupported binding target kind");
    }
    let context = extension::validate_context(state, &context_id, generation)?;
    let instance = extension::instance_json(state, &instance_id)?;
    if instance["generation"] != generation {
        return stale(
            "extension instance generation is stale",
            instance["generation"].as_i64().unwrap_or_default(),
            generation,
        );
    }
    if instance["workspaceId"] != context["workspace"] {
        return permission_denied("binding context is outside the extension workspace");
    }
    if context["surface"].as_str() != Some(surface_id.as_str()) {
        return permission_denied("binding surface is outside the context");
    }
    let target_matches = match target_kind.as_str() {
        "workspace" => context["workspace"].as_str() == Some(target_id.as_str()),
        "resource" => context["resource"].as_str() == Some(target_id.as_str()),
        "document" => context["document"].as_str() == Some(target_id.as_str()),
        "editor" => context["editor"].as_str() == Some(target_id.as_str()),
        "surface" => context["surface"].as_str() == Some(target_id.as_str()),
        _ => false,
    };
    if !target_matches {
        return permission_denied("binding target is outside the context");
    }
    let now = extension::now_ms();
    state
        .runtime
        .execute(
            "INSERT INTO extension_bindings
             (binding_id, instance_id, target_kind, target_id, context_id, surface_id,
              mount_token, generation, state, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'active',?9,?9)
             ON CONFLICT(binding_id) DO UPDATE SET
               instance_id=excluded.instance_id, target_kind=excluded.target_kind,
               target_id=excluded.target_id, context_id=excluded.context_id,
               surface_id=excluded.surface_id, mount_token=excluded.mount_token,
               generation=excluded.generation, state='active', updated_at=excluded.updated_at",
            params![
                binding_id,
                instance_id,
                target_kind,
                target_id,
                context_id,
                surface_id,
                mount_token,
                generation,
                now
            ],
        )
        .map_err(|error| extension::storage(error).unwrap_err())?;
    record(state, &binding_id)
}

pub(crate) fn list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = extension::optional_string(params, "workspaceId")?;
    let sql = if workspace_id.is_some() {
        "SELECT b.binding_id FROM extension_bindings b
         JOIN extension_instances i ON i.instance_id=b.instance_id
         WHERE i.workspace_id=?1 ORDER BY b.binding_id"
    } else {
        "SELECT binding_id FROM extension_bindings ORDER BY binding_id"
    };
    let mut statement = state
        .runtime
        .prepare(sql)
        .map_err(|error| extension::storage(error).unwrap_err())?;
    let ids: Vec<String> = if let Some(workspace_id) = workspace_id {
        let rows = statement
            .query_map(params![workspace_id], |row| row.get(0))
            .map_err(|error| extension::storage(error).unwrap_err())?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
            .map_err(|error| extension::storage(error).unwrap_err())?
    } else {
        let rows = statement
            .query_map([], |row| row.get(0))
            .map_err(|error| extension::storage(error).unwrap_err())?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
            .map_err(|error| extension::storage(error).unwrap_err())?
    };
    let bindings = ids
        .into_iter()
        .map(|id| record(state, &id).map(|value| value["binding"].clone()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "bindings": bindings }))
}

pub(crate) fn update(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let binding_id = extension::required_string(params, "bindingId")?;
    let generation = extension::required_generation(params)?;
    let current = binding_json(state, &binding_id)?;
    if current["generation"].as_i64() != Some(generation) {
        return stale(
            "binding generation is stale",
            current["generation"].as_i64().unwrap_or_default(),
            generation,
        );
    }
    let mount_token = extension::required_string(params, "mountToken")?;
    let state_value = extension::required_string(params, "state")?;
    if !matches!(
        state_value.as_str(),
        "active" | "suspended" | "recoverable" | "failed"
    ) {
        return invalid("unsupported binding state");
    }
    state.runtime.execute(
        "UPDATE extension_bindings SET mount_token=?2, state=?3, updated_at=?4 WHERE binding_id=?1",
        params![binding_id, mount_token, state_value, extension::now_ms()],
    ).map_err(|error| extension::storage(error).unwrap_err())?;
    record(state, &binding_id)
}

pub(crate) fn delete(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let binding_id = extension::required_string(params, "bindingId")?;
    let changed = state
        .runtime
        .execute(
            "DELETE FROM extension_bindings WHERE binding_id=?1",
            params![binding_id],
        )
        .map_err(|error| extension::storage(error).unwrap_err())?;
    Ok(json!({ "bindingId": binding_id, "deleted": changed == 1 }))
}

pub(crate) fn recover(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = extension::required_string(params, "workspaceId")?;
    state
        .runtime
        .execute(
            "UPDATE extension_bindings SET state='recoverable', updated_at=?2
         WHERE instance_id IN (SELECT instance_id FROM extension_instances WHERE workspace_id=?1)
           AND state IN ('active','suspended')",
            params![workspace_id, extension::now_ms()],
        )
        .map_err(|error| extension::storage(error).unwrap_err())?;
    list(state, &json!({"workspaceId": workspace_id}))
}

fn record(state: &HostState, binding_id: &str) -> Result<Value, Value> {
    binding_json(state, binding_id).map(|binding| json!({ "binding": binding }))
}

fn binding_json(state: &HostState, binding_id: &str) -> Result<Value, Value> {
    state
        .runtime
        .query_row(
            "SELECT binding_id, instance_id, target_kind, target_id, context_id, surface_id,
                mount_token, generation, state, created_at, updated_at
         FROM extension_bindings WHERE binding_id=?1",
            params![binding_id],
            |row| {
                Ok(json!({
                    "bindingId": row.get::<_, String>(0)?,
                    "instanceId": row.get::<_, String>(1)?,
                    "targetKind": row.get::<_, String>(2)?,
                    "targetId": row.get::<_, String>(3)?,
                    "contextId": row.get::<_, String>(4)?,
                    "surfaceId": row.get::<_, String>(5)?,
                    "mountToken": row.get::<_, String>(6)?,
                    "generation": row.get::<_, i64>(7)?,
                    "state": row.get::<_, String>(8)?,
                    "createdAt": row.get::<_, i64>(9)?,
                    "updatedAt": row.get::<_, i64>(10)?,
                }))
            },
        )
        .optional()
        .map_err(|error| extension::storage(error).unwrap_err())?
        .ok_or_else(|| {
            extension::not_found(format!("extension binding {binding_id} not found")).unwrap_err()
        })
}

fn invalid(message: impl Into<String>) -> Result<Value, Value> {
    Err(
        json!({"rpcCode":-32602,"errorCode":"INVALID_ARGUMENT","message":message.into(),"retryable":false}),
    )
}

fn permission_denied(message: impl Into<String>) -> Result<Value, Value> {
    Err(
        json!({"rpcCode":-32003,"errorCode":"PERMISSION_DENIED","message":message.into(),"retryable":false}),
    )
}

fn stale(message: impl Into<String>, expected: i64, received: i64) -> Result<Value, Value> {
    Err(
        json!({"rpcCode":-32013,"errorCode":"GENERATION_STALE","message":message.into(),"retryable":false,"details":{"expectedGeneration":expected,"receivedGeneration":received}}),
    )
}
