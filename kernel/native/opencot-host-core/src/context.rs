// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::HostState;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};

const READ_ONLY_CAPABILITIES: [&str; 6] = [
    "resources.read",
    "documents.read",
    "editors.read",
    "surfaces.read",
    "presentations.read",
    "events.read",
];

pub(crate) struct PersistedContext {
    pub snapshot: Value,
    pub generation: i64,
}

#[derive(Default)]
struct ResolvedIds {
    workspace: Option<String>,
    resource: Option<String>,
    document: Option<String>,
    editor: Option<String>,
    surface: Option<String>,
    presentation: Option<String>,
    extension_instance: Option<String>,
    surface_generation: Option<i64>,
}

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "context.resolve" => resolve(state, params),
        "context.snapshot" => snapshot(state, params),
        "context.memory_refs.attach" => memory_refs_attach(state, params),
        "context.memory_refs.list" => memory_refs_list(state, params),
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

pub(crate) fn not_found(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32004,
        "errorCode": "NOT_FOUND",
        "message": message.into(),
        "retryable": false
    }))
}

pub(crate) fn generation_stale(
    message: impl Into<String>,
    expected: i64,
    received: i64,
) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32013,
        "errorCode": "GENERATION_STALE",
        "message": message.into(),
        "retryable": false,
        "details": {
            "expectedGeneration": expected,
            "receivedGeneration": received
        }
    }))
}

fn required_string(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")).unwrap_err())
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

fn optional_generation(params: &Value) -> Result<Option<i64>, Value> {
    match params.get("generation") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .filter(|generation| *generation > 0)
            .map(Some)
            .ok_or_else(|| invalid("generation must be a positive integer").unwrap_err()),
    }
}

fn target(params: &Value) -> Result<Option<(&'static str, String)>, Value> {
    let keys = [
        ("workspaceId", "workspace"),
        ("resourceId", "resource"),
        ("editorId", "editor"),
        ("surfaceId", "surface"),
        ("presentationId", "presentation"),
    ];
    let mut found = Vec::new();
    for (key, kind) in keys {
        if let Some(value) = params.get(key) {
            let value = value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| invalid(format!("{key} must be a non-empty string")).unwrap_err())?;
            found.push((kind, value.to_owned()));
        }
    }
    Ok(found.into_iter().max_by_key(|(kind, _)| match *kind {
        "workspace" => 0,
        "resource" => 1,
        "document" => 2,
        "editor" => 3,
        "surface" => 4,
        "presentation" => 5,
        _ => 0,
    }))
}

fn resolve(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let context_id = optional_string(params, "contextId")?;
    let selected_target = target(params)?;
    if context_id.is_none() && selected_target.is_none() {
        return invalid("contextId or one target identity is required");
    }
    let extension_instance = optional_string(params, "extensionInstanceId")?;
    let run = optional_string(params, "runId")?;
    let requested_generation = optional_generation(params)?;

    if selected_target.is_none() {
        let context_id = context_id.as_deref().unwrap();
        let persisted = load_persisted_context(state, context_id)?;
        if let Some(generation) = requested_generation {
            ensure_generation(persisted.generation, generation)?;
        }
        return Ok(json!({"context": persisted.snapshot}));
    }

    let (target_kind, target_id) = selected_target.unwrap();
    let existing_generation = context_id
        .as_deref()
        .map(|context_id| persisted_generation(state, context_id))
        .transpose()?
        .flatten();
    let related = resolve_target(state, target_kind, &target_id)?;
    if let Some(generation) = requested_generation {
        if let Some(current_generation) = related.surface_generation {
            ensure_generation(current_generation, generation)?;
        } else if let Some(existing_generation) = existing_generation {
            ensure_generation(existing_generation, generation)?;
        }
    }
    let context_id = context_id.unwrap_or_else(|| format!("context-{target_kind}-{target_id}"));
    let generation = related
        .surface_generation
        .or(requested_generation)
        .or(existing_generation)
        .unwrap_or(1);
    let revision = next_revision(state, &context_id)?;
    let memory_permissions = params
        .get("memoryPermissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let memory_token_budget = params
        .get("memoryTokenBudget")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, 16_384);
    let mut capabilities = READ_ONLY_CAPABILITIES
        .iter()
        .map(|value| Value::String((*value).to_owned()))
        .collect::<Vec<_>>();
    if memory_permissions
        .iter()
        .any(|value| value == "memory.read")
    {
        capabilities.push(Value::String("memory.read".to_owned()));
    }
    let workspace_for_memory = related.workspace.clone();
    let snapshot = json!({
        "contextId": context_id,
        "revision": revision,
        "generation": generation,
        "workspace": related.workspace,
        "resource": related.resource,
        "document": related.document,
        "editor": related.editor,
        "surface": related.surface,
        "presentation": related.presentation,
        "extensionInstance": extension_instance.or(related.extension_instance),
        "run": run,
        "memory": {
            "permissions": memory_permissions,
            "tokenBudget": memory_token_budget
        },
        "memoryRefs": project_memory_refs(state, &context_id, workspace_for_memory.as_deref(), &memory_permissions, memory_token_budget)?,
        "capabilities": capabilities,
    });
    let now = now_ms();
    state
        .runtime
        .execute(
            "INSERT INTO contexts
                (context_id, revision, generation, snapshot_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(context_id) DO UPDATE SET
                revision=excluded.revision,
                generation=excluded.generation,
                snapshot_json=excluded.snapshot_json,
                updated_at=excluded.updated_at",
            params![context_id, revision, generation, snapshot.to_string(), now],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({"context": snapshot}))
}

fn persisted_generation(state: &HostState, context_id: &str) -> Result<Option<i64>, Value> {
    state
        .runtime
        .query_row(
            "SELECT generation FROM contexts WHERE context_id=?1",
            params![context_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())
}

fn snapshot(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let context_id = required_string(params, "contextId")?;
    let requested_generation = optional_generation(params)?;
    let persisted = load_persisted_context(state, &context_id)?;
    if let Some(generation) = requested_generation {
        ensure_generation(persisted.generation, generation)?;
    }
    let mut snapshot = persisted.snapshot;
    let workspace = snapshot
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let permissions = snapshot
        .get("memory")
        .and_then(|v| v.get("permissions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let permissions = permissions
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let budget = snapshot
        .get("memory")
        .and_then(|v| v.get("tokenBudget"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, 16_384);
    snapshot["memoryRefs"] = project_memory_refs(
        state,
        &context_id,
        workspace.as_deref(),
        &permissions,
        budget,
    )?;
    Ok(json!({"context": snapshot}))
}

fn memory_refs_attach(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let context_id = required_string(params, "contextId")?;
    let context = load_persisted_context(state, &context_id)?;
    if let Some(generation) = optional_generation(params)? {
        ensure_generation(context.generation, generation)?;
    }
    let mut refs = params
        .get("refIds")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if refs.is_empty() {
        refs.push(required_string(params, "refId")?);
    }
    let mut attached = Vec::new();
    for ref_id in refs {
        let changed = state
            .runtime
            .execute(
                "UPDATE external_memory_refs SET context_id=?1, updated_at=?2 WHERE ref_id=?3",
                params![context_id, crate::now_ms(), ref_id],
            )
            .map_err(|e| storage(e).unwrap_err())?;
        if changed == 0 {
            return not_found(format!("external memory ref {ref_id} not found"));
        }
        attached.push(ref_id);
    }
    Ok(json!({"contextId":context_id,"refIds":attached,"attached":true}))
}

fn memory_refs_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let context_id = required_string(params, "contextId")?;
    let context = load_persisted_context(state, &context_id)?;
    if let Some(generation) = optional_generation(params)? {
        ensure_generation(context.generation, generation)?;
    }
    let workspace = context.snapshot.get("workspace").and_then(Value::as_str);
    let permissions = context
        .snapshot
        .get("memory")
        .and_then(|v| v.get("permissions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let permissions = permissions
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let budget = context
        .snapshot
        .get("memory")
        .and_then(|v| v.get("tokenBudget"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, 16_384);
    Ok(
        json!({"memoryRefs":project_memory_refs(state, &context_id, workspace, &permissions, budget)?}),
    )
}

fn project_memory_refs(
    state: &HostState,
    context_id: &str,
    workspace: Option<&str>,
    permissions: &[String],
    budget: i64,
) -> Result<Value, Value> {
    if !permissions
        .iter()
        .any(|permission| permission == "memory.read")
        || budget <= 0
    {
        return Ok(json!([]));
    }
    let mut stmt = state.runtime.prepare("SELECT ref_id,provider,source_uri,scope_type,scope_id,content_hash,sensitivity,provenance_json,content FROM external_memory_refs WHERE context_id=?1 OR (context_id IS NULL AND (scope_type='global' OR (scope_type='workspace' AND scope_id=?2))) ORDER BY updated_at DESC LIMIT 200").map_err(|e| storage(e).unwrap_err())?;
    let mut used = 0i64;
    let mut refs = Vec::new();
    let rows = stmt
        .query_map(params![context_id, workspace], |row| {
            let content: String = row.get(8)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                content,
            ))
        })
        .map_err(|e| storage(e).unwrap_err())?;
    for row in rows {
        let (
            id,
            provider,
            source_uri,
            scope_type,
            scope_id,
            content_hash,
            sensitivity,
            provenance_json,
            content,
        ) = row.map_err(|e| storage(e).unwrap_err())?;
        let cost = ((content.chars().count() as i64) + 3) / 4;
        if used + cost > budget {
            break;
        }
        used += cost;
        let provenance: Value =
            serde_json::from_str(&provenance_json).unwrap_or_else(|_| json!({}));
        refs.push(json!({"refId":id,"provider":provider,"sourceUri":source_uri,"scopeType":scope_type,"scopeId":scope_id,"contentHash":content_hash,"sensitivity":sensitivity,"provenance":provenance,"content":content}));
    }
    Ok(Value::Array(refs))
}

fn ensure_generation(expected: i64, received: i64) -> Result<(), Value> {
    if expected != received {
        return generation_stale("context generation is stale", expected, received).map(|_| ());
    }
    Ok(())
}

pub(crate) fn load_persisted_context(
    state: &HostState,
    context_id: &str,
) -> Result<PersistedContext, Value> {
    let (generation, snapshot_json) = state
        .runtime
        .query_row(
            "SELECT generation, snapshot_json FROM contexts WHERE context_id=?1",
            params![context_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("context {context_id} not found")).unwrap_err())?;
    let mut snapshot: Value = serde_json::from_str(&snapshot_json)
        .map_err(|error| storage(format!("invalid persisted context: {error}")).unwrap_err())?;
    backfill_read_only_capabilities(state, context_id, &mut snapshot)?;
    Ok(PersistedContext {
        snapshot,
        generation,
    })
}

fn backfill_read_only_capabilities(
    state: &HostState,
    context_id: &str,
    snapshot: &mut Value,
) -> Result<(), Value> {
    let Some(capabilities) = snapshot
        .get_mut("capabilities")
        .and_then(Value::as_array_mut)
    else {
        return storage("persisted context capabilities must be an array").map(|_| ());
    };
    if capabilities
        .iter()
        .any(|capability| capability.as_str() == Some("events.read"))
    {
        return Ok(());
    }
    capabilities.push(Value::String("events.read".to_owned()));
    state
        .runtime
        .execute(
            "UPDATE contexts SET snapshot_json=?2, updated_at=?3 WHERE context_id=?1",
            params![context_id, snapshot.to_string(), now_ms()],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(())
}

fn next_revision(state: &HostState, context_id: &str) -> Result<i64, Value> {
    let revision = state
        .runtime
        .query_row(
            "SELECT revision FROM contexts WHERE context_id=?1",
            params![context_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(revision.unwrap_or(0) + 1)
}

fn resolve_target(
    state: &HostState,
    target_kind: &str,
    target_id: &str,
) -> Result<ResolvedIds, Value> {
    if target_kind == "workspace" {
        let exists: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM workspaces WHERE id=?1",
                params![target_id],
                |row| row.get(0),
            )
            .map_err(|error| storage(error).unwrap_err())?;
        if exists == 0 {
            return Err(not_found(format!("workspace {target_id} not found")).unwrap_err());
        }
        return Ok(ResolvedIds {
            workspace: Some(target_id.to_owned()),
            ..ResolvedIds::default()
        });
    }

    let sql = match target_kind {
        "presentation" => {
            "SELECT
                CASE WHEN e.id IS NOT NULL THEN e.workspace_id ELSE r.workspace_id END,
                CASE WHEN e.id IS NOT NULL THEN e.resource_id ELSE r.id END,
                d.id, e.id, s.id, p.id,
                s.extension_instance_id, s.generation
             FROM presentations p
             JOIN surfaces s ON s.id=p.surface_id
             LEFT JOIN editors e ON e.id=s.editor_id
             LEFT JOIN documents d
               ON d.id=e.document_id
               OR (e.id IS NULL AND d.resource_id=s.resource_id)
             LEFT JOIN resources r
               ON r.id=CASE WHEN e.id IS NOT NULL THEN e.resource_id ELSE s.resource_id END
             WHERE p.id=?1"
        }
        "surface" => {
            "SELECT
                CASE WHEN e.id IS NOT NULL THEN e.workspace_id ELSE r.workspace_id END,
                CASE WHEN e.id IS NOT NULL THEN e.resource_id ELSE r.id END,
                d.id, e.id, s.id, p.id,
                s.extension_instance_id, s.generation
             FROM surfaces s
             LEFT JOIN editors e ON e.id=s.editor_id
             LEFT JOIN documents d
               ON d.id=e.document_id
               OR (e.id IS NULL AND d.resource_id=s.resource_id)
             LEFT JOIN resources r
               ON r.id=CASE WHEN e.id IS NOT NULL THEN e.resource_id ELSE s.resource_id END
             LEFT JOIN presentations p ON p.id=(
                SELECT p2.id
                FROM presentations p2
                WHERE p2.surface_id=s.id
                ORDER BY p2.updated_at DESC, p2.id DESC
                LIMIT 1
             )
             WHERE s.id=?1"
        }
        "editor" => {
            "SELECT w.id, r.id, d.id, e.id, s.id, p.id,
                    s.extension_instance_id, s.generation
             FROM editors e
             JOIN documents d ON d.id=e.document_id AND d.resource_id=e.resource_id
             JOIN resources r ON r.id=e.resource_id AND r.workspace_id=e.workspace_id
             JOIN workspaces w ON w.id=e.workspace_id
             LEFT JOIN surfaces s ON s.id=(
                SELECT s2.id
                FROM surfaces s2
                WHERE s2.editor_id=e.id
                ORDER BY s2.updated_at DESC, s2.id DESC
                LIMIT 1
             )
             LEFT JOIN presentations p ON p.id=(
                SELECT p2.id
                FROM presentations p2
                WHERE p2.surface_id=s.id
                ORDER BY p2.updated_at DESC, p2.id DESC
                LIMIT 1
             )
             WHERE e.id=?1"
        }
        "resource" => {
            "SELECT w.id, r.id, d.id, e.id, s.id, p.id,
                    s.extension_instance_id, s.generation
             FROM resources r
             JOIN workspaces w ON w.id=r.workspace_id
             LEFT JOIN documents d ON d.resource_id=r.id
             LEFT JOIN editors e
               ON e.resource_id=r.id
              AND e.workspace_id=r.workspace_id
              AND e.document_id=d.id
             LEFT JOIN surfaces s ON s.id=(
                SELECT s2.id
                FROM surfaces s2
                WHERE (e.id IS NOT NULL AND s2.editor_id=e.id)
                   OR (e.id IS NULL AND s2.resource_id=r.id)
                ORDER BY s2.updated_at DESC, s2.id DESC
                LIMIT 1
             )
             LEFT JOIN presentations p ON p.id=(
                SELECT p2.id
                FROM presentations p2
                WHERE p2.surface_id=s.id
                ORDER BY p2.updated_at DESC, p2.id DESC
                LIMIT 1
             )
             WHERE r.id=?1"
        }
        _ => {
            return Err(invalid(format!("unsupported context target: {target_kind}")).unwrap_err())
        }
    };
    state
        .runtime
        .query_row(sql, params![target_id], resolved_ids_from_row)
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("{target_kind} {target_id} not found")).unwrap_err())
}

fn resolved_ids_from_row(row: &Row<'_>) -> rusqlite::Result<ResolvedIds> {
    Ok(ResolvedIds {
        workspace: row.get(0)?,
        resource: row.get(1)?,
        document: row.get(2)?,
        editor: row.get(3)?,
        surface: row.get(4)?,
        presentation: row.get(5)?,
        extension_instance: row.get(6)?,
        surface_generation: row.get(7)?,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
