// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::HostState;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "surface.create" => surface_create(state, params),
        "surface.get" => surface_get(state, params),
        "presentation.create" => presentation_create(state, params),
        "presentation.update" => presentation_update(state, params),
        "presentation.list" => presentation_list(state, params),
        "presentation.recover" => presentation_recover(state, params),
        "presentation.close" => presentation_close(state, params),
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

fn storage(error: impl ToString) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32001,
        "errorCode": "STORAGE_ERROR",
        "message": error.to_string(),
        "retryable": false
    }))
}

fn not_found(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32004,
        "errorCode": "NOT_FOUND",
        "message": message.into(),
        "retryable": false
    }))
}

fn conflict(message: impl Into<String>, details: Value) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32010,
        "errorCode": "CONFLICT",
        "message": message.into(),
        "retryable": false,
        "details": details
    }))
}

fn mount_stale(message: impl Into<String>, details: Value) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32011,
        "errorCode": "MOUNT_STALE",
        "message": message.into(),
        "retryable": false,
        "details": details
    }))
}

fn required_string(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("missing parameter: {key}")).unwrap_err())
}

fn optional_string(params: &Value, key: &str) -> Result<Option<String>, Value> {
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

fn required_generation(params: &Value) -> Result<i64, Value> {
    params
        .get("generation")
        .and_then(Value::as_i64)
        .filter(|generation| *generation > 0)
        .ok_or_else(|| invalid("generation must be a positive integer").unwrap_err())
}

fn validate_stable_layout(
    layout: &Value,
    surface_id: &str,
    presentation_id: &str,
) -> Result<(), Value> {
    let Some(mode) = layout.get("mode") else {
        return Ok(());
    };
    let mode = mode
        .as_str()
        .filter(|value| matches!(*value, "host" | "canvas" | "tiled" | "detached"))
        .ok_or_else(|| {
            invalid("layout.mode must be host, canvas, tiled, or detached").unwrap_err()
        })?;

    let bounds = layout
        .get("bounds")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("layout.bounds must be an object").unwrap_err())?;
    for key in ["x", "y", "width", "height"] {
        let number = bounds
            .get(key)
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .ok_or_else(|| invalid(format!("layout.bounds.{key} must be finite")).unwrap_err())?;
        if matches!(key, "width" | "height") && number <= 0.0 {
            return invalid(format!("layout.bounds.{key} must be greater than zero")).map(|_| ());
        }
    }

    let split = layout
        .get("split")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("layout.split must be a boolean").unwrap_err())?;
    let direction = layout.get("direction");
    let ratio = layout.get("ratio");
    let children = layout
        .get("children")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("layout.children must be an array").unwrap_err())?;
    if split {
        if !matches!(
            direction.and_then(Value::as_str),
            Some("horizontal") | Some("vertical")
        ) {
            return invalid("layout.direction must be horizontal or vertical").map(|_| ());
        }
        let ratio = ratio
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value > 0.0 && *value < 1.0)
            .ok_or_else(|| invalid("layout.ratio must be between 0 and 1").unwrap_err())?;
        let _ = ratio;
        if children.len() < 2
            || children
                .iter()
                .any(|child| child.as_str().is_none_or(|value| value.trim().is_empty()))
        {
            return invalid("layout.children must contain at least two presentation IDs")
                .map(|_| ());
        }
    } else {
        if direction != Some(&Value::Null) || ratio != Some(&Value::Null) || !children.is_empty() {
            return invalid(
                "layout direction, ratio, and children must be empty when split is false",
            )
            .map(|_| ());
        }
    }

    let layout_surface_id = layout
        .get("surfaceId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid("layout.surfaceId must be a non-empty string").unwrap_err())?;
    if layout_surface_id != surface_id {
        return conflict(
            "layout.surfaceId does not match presentation surface",
            json!({
                "surfaceId": surface_id,
                "layoutSurfaceId": layout_surface_id
            }),
        )
        .map(|_| ());
    }
    let layout_presentation_id = layout
        .get("presentationId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid("layout.presentationId must be a non-empty string").unwrap_err())?;
    if layout_presentation_id != presentation_id {
        return conflict(
            "layout.presentationId does not match presentation",
            json!({
                "presentationId": presentation_id,
                "layoutPresentationId": layout_presentation_id
            }),
        )
        .map(|_| ());
    }

    let _ = mode;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn surface_create(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required_string(params, "surfaceId")?;
    let kind = required_string(params, "kind")?;
    let owner = required_string(params, "owner")?;
    let resource_id = optional_string(params, "resourceId")?;
    let editor_id = optional_string(params, "editorId")?;
    let extension_instance_id = optional_string(params, "extensionInstanceId")?;
    let generation = required_generation(params)?;
    let now = now_ms();

    state
        .runtime
        .execute(
            "INSERT INTO surfaces (id, kind, owner, resource_id, editor_id, extension_instance_id, generation, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, owner=excluded.owner,
               resource_id=excluded.resource_id, editor_id=excluded.editor_id,
               extension_instance_id=excluded.extension_instance_id,
               generation=excluded.generation, updated_at=excluded.updated_at",
            params![
                id,
                kind,
                owner,
                resource_id,
                editor_id,
                extension_instance_id,
                generation,
                now
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;

    surface_get(state, &json!({"surfaceId": id}))
}

fn surface_get(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required_string(params, "surfaceId")?;
    let surface = state
        .runtime
        .query_row(
            "SELECT id, kind, owner, resource_id, editor_id, extension_instance_id, generation, created_at, updated_at
             FROM surfaces WHERE id=?1",
            params![id],
            |row| {
                Ok(json!({
                    "surfaceId": row.get::<_, String>(0)?,
                    "kind": row.get::<_, String>(1)?,
                    "owner": row.get::<_, String>(2)?,
                    "resourceId": row.get::<_, Option<String>>(3)?,
                    "editorId": row.get::<_, Option<String>>(4)?,
                    "extensionInstanceId": row.get::<_, Option<String>>(5)?,
                    "generation": row.get::<_, i64>(6)?,
                    "createdAt": row.get::<_, i64>(7)?,
                    "updatedAt": row.get::<_, i64>(8)?
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("surface not found: {id}")).unwrap_err())?;
    Ok(json!({"surface": surface}))
}

fn presentation_create(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required_string(params, "presentationId")?;
    let surface_id = required_string(params, "surfaceId")?;
    let window_id = required_string(params, "windowId")?;
    let mode = required_string(params, "mode")?;
    if !matches!(
        mode.as_str(),
        "host" | "canvas" | "tiled" | "pane" | "detached"
    ) {
        return invalid("mode must be one of: host, canvas, tiled, pane, detached");
    }
    let mount_token = required_string(params, "mountToken")?;
    let layout = params
        .get("layout")
        .cloned()
        .filter(|value| value.is_object())
        .ok_or_else(|| invalid("missing parameter: layout").unwrap_err())?;
    validate_stable_layout(&layout, &surface_id, &id)?;
    let surface_exists: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM surfaces WHERE id=?1",
            params![surface_id],
            |row| row.get(0),
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if surface_exists == 0 {
        return not_found(format!("surface not found: {surface_id}"));
    }
    let existing_surface = state
        .runtime
        .query_row(
            "SELECT surface_id FROM presentations WHERE id=?1",
            params![id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;
    if let Some(existing_surface_id) = existing_surface {
        if existing_surface_id != surface_id {
            return conflict(
                format!("presentation {id} is already bound to another surface"),
                json!({
                    "presentationId": id,
                    "surfaceId": existing_surface_id,
                    "requestedSurfaceId": surface_id
                }),
            );
        }
    }
    let now = now_ms();
    state
        .runtime
        .execute(
            "INSERT INTO presentations (id, surface_id, window_id, mode, mount_token, layout_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(id) DO UPDATE SET surface_id=excluded.surface_id, window_id=excluded.window_id,
               mode=excluded.mode, mount_token=excluded.mount_token, layout_json=excluded.layout_json,
               updated_at=excluded.updated_at",
            params![id, surface_id, window_id, mode, mount_token, layout.to_string(), now],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    presentation_row(state, &id).map(|presentation| json!({"presentation": presentation}))
}

fn presentation_update(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required_string(params, "presentationId")?;
    let mount_token = required_string(params, "mountToken")?;
    let current = state
        .runtime
        .query_row(
            "SELECT surface_id, window_id, mode, mount_token FROM presentations WHERE id=?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("presentation not found: {id}")).unwrap_err())?;
    if current.3 != mount_token {
        return mount_stale(
            format!("presentation mount is stale: {id}"),
            json!({
                "presentationId": id,
                "expectedMountToken": current.3,
                "receivedMountToken": mount_token
            }),
        );
    }

    let layout = params
        .get("layout")
        .cloned()
        .filter(|value| value.is_object())
        .ok_or_else(|| invalid("missing parameter: layout").unwrap_err())?;
    validate_stable_layout(&layout, &current.0, &id)?;

    let window_id = optional_string(params, "windowId")?.unwrap_or(current.1);
    let mode = optional_string(params, "mode")?.unwrap_or(current.2);
    if !matches!(
        mode.as_str(),
        "host" | "canvas" | "tiled" | "pane" | "detached"
    ) {
        return invalid("mode must be one of: host, canvas, tiled, pane, detached");
    }
    let now = now_ms();
    let updated = state
        .runtime
        .execute(
            "UPDATE presentations
             SET window_id=?1, mode=?2, layout_json=?3, updated_at=?4
             WHERE id=?5 AND mount_token=?6",
            params![window_id, mode, layout.to_string(), now, id, mount_token],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if updated == 0 {
        return mount_stale(
            format!("presentation mount is stale: {id}"),
            json!({
                "presentationId": id,
                "receivedMountToken": mount_token
            }),
        );
    }
    presentation_row(state, &id).map(|presentation| json!({"presentation": presentation}))
}

fn presentation_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let surface_id = required_string(params, "surfaceId")?;
    let mut statement = state
        .runtime
        .prepare(
            "SELECT id, surface_id, window_id, mode, mount_token, layout_json, created_at, updated_at
             FROM presentations WHERE surface_id=?1 ORDER BY created_at ASC, id ASC",
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let rows = statement
        .query_map(params![surface_id], presentation_from_row)
        .map_err(|error| storage(error).unwrap_err())?;
    let presentations = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({"presentations": presentations}))
}

fn presentation_recover(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = optional_string(params, "workspaceId")?;
    let mut statement = state
        .runtime
        .prepare(
            "SELECT
               p.id, p.surface_id, p.window_id, p.mode, p.mount_token, p.layout_json,
               p.created_at, p.updated_at,
               s.id, s.kind, s.owner, s.resource_id, s.editor_id,
               s.extension_instance_id, s.generation,
               e.id, e.workspace_id, e.resource_id, e.document_id, e.language_id
             FROM presentations p
             JOIN surfaces s ON s.id = p.surface_id
             LEFT JOIN editors e ON e.id = s.editor_id
             ORDER BY p.created_at ASC, p.id ASC",
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let rows = statement
        .query_map([], |row| {
            let layout_json: String = row.get(5)?;
            let layout = serde_json::from_str(&layout_json).unwrap_or(Value::Null);
            let editor_id: Option<String> = row.get(15)?;
            let editor = editor_id.map(|id| {
                json!({
                    "id": id,
                    "workspaceId": row.get::<_, Option<String>>(16).ok().flatten(),
                    "resourceId": row.get::<_, Option<String>>(17).ok().flatten(),
                    "documentId": row.get::<_, Option<String>>(18).ok().flatten(),
                    "languageId": row.get::<_, Option<String>>(19).ok().flatten()
                })
            });
            Ok(json!({
                "presentation": {
                    "presentationId": row.get::<_, String>(0)?,
                    "surfaceId": row.get::<_, String>(1)?,
                    "windowId": row.get::<_, String>(2)?,
                    "mode": row.get::<_, String>(3)?,
                    "mountToken": row.get::<_, String>(4)?,
                    "layout": layout,
                    "createdAt": row.get::<_, i64>(6)?,
                    "updatedAt": row.get::<_, i64>(7)?
                },
                "surface": {
                    "surfaceId": row.get::<_, String>(8)?,
                    "kind": row.get::<_, String>(9)?,
                    "owner": row.get::<_, String>(10)?,
                    "resourceId": row.get::<_, Option<String>>(11)?,
                    "editorId": row.get::<_, Option<String>>(12)?,
                    "extensionInstanceId": row.get::<_, Option<String>>(13)?,
                    "generation": row.get::<_, i64>(14)?
                },
                "editor": editor
            }))
        })
        .map_err(|error| storage(error).unwrap_err())?;
    let mut presentations = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| storage(error).unwrap_err())?;
    if let Some(workspace_id) = workspace_id {
        presentations.retain(|record| {
            let editor_workspace = record
                .get("editor")
                .and_then(Value::as_object)
                .and_then(|editor| editor.get("workspaceId"))
                .and_then(Value::as_str);
            let layout_workspace = record
                .get("presentation")
                .and_then(Value::as_object)
                .and_then(|presentation| presentation.get("layout"))
                .and_then(Value::as_object)
                .and_then(|layout| layout.get("workspaceId"))
                .and_then(Value::as_str);
            editor_workspace == Some(workspace_id.as_str())
                || layout_workspace == Some(workspace_id.as_str())
        });
    }
    Ok(json!({"presentations": presentations}))
}

fn presentation_close(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required_string(params, "presentationId")?;
    let deleted = state
        .runtime
        .execute("DELETE FROM presentations WHERE id=?1", params![id])
        .map_err(|error| storage(error).unwrap_err())?;
    if deleted == 0 {
        return not_found(format!("presentation not found: {id}"));
    }
    Ok(json!({"closed": true}))
}

fn presentation_row(state: &HostState, id: &str) -> Result<Value, Value> {
    state
        .runtime
        .query_row(
            "SELECT id, surface_id, window_id, mode, mount_token, layout_json, created_at, updated_at
             FROM presentations WHERE id=?1",
            params![id],
            presentation_from_row,
        )
        .map_err(|error| storage(error).unwrap_err())
}

fn presentation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let layout_json: String = row.get(5)?;
    let layout = serde_json::from_str(&layout_json).unwrap_or(Value::Null);
    Ok(json!({
        "presentationId": row.get::<_, String>(0)?,
        "surfaceId": row.get::<_, String>(1)?,
        "windowId": row.get::<_, String>(2)?,
        "mode": row.get::<_, String>(3)?,
        "mountToken": row.get::<_, String>(4)?,
        "layout": layout,
        "createdAt": row.get::<_, i64>(6)?,
        "updatedAt": row.get::<_, i64>(7)?
    }))
}
