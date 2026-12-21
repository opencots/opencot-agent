// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    context::{generation_stale, load_persisted_context},
    event_log::replay::{ReplayQuery, ReplayStore},
    HostState,
};
use opencot_protocol::ids::{DocumentId, RunId, SessionId};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

const SEAM_NAMES: [&str; 11] = [
    "resources",
    "documents",
    "editors",
    "surfaces",
    "commands",
    "events",
    "tools",
    "memory",
    "llm",
    "settings",
    "notifications",
];

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "seam.list" => list(state, params),
        "seam.invoke" => invoke(state, params),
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

fn permission_denied(message: impl Into<String>, required: &str) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32014,
        "errorCode": "PERMISSION_DENIED",
        "message": message.into(),
        "retryable": false,
        "details": {"requiredCapability": required}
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

fn required_generation(params: &Value) -> Result<i64, Value> {
    params
        .get("generation")
        .and_then(Value::as_i64)
        .filter(|generation| *generation > 0)
        .ok_or_else(|| invalid("generation must be a positive integer").unwrap_err())
}

fn list(state: &HostState, params: &Value) -> Result<Value, Value> {
    let context_id = required_string(params, "contextId")?;
    let generation = required_generation(params)?;
    let context = load_persisted_context(state, &context_id)?;
    if context.generation != generation {
        return generation_stale(
            "seam list generation is stale",
            context.generation,
            generation,
        );
    }
    let seams = SEAM_NAMES
        .iter()
        .map(|name| descriptor(name, generation))
        .collect::<Vec<_>>();
    Ok(json!({"seams": seams}))
}

fn descriptor(name: &str, generation: i64) -> Value {
    let permissions = match name {
        "resources" => vec!["resources.read"],
        "documents" => vec!["documents.read"],
        "editors" => vec!["editors.read"],
        "surfaces" => vec!["surfaces.read"],
        "commands" => vec!["commands.invoke"],
        "events" => vec!["events.read"],
        "tools" => vec!["tools.invoke"],
        "memory" => vec!["memory.read"],
        "llm" => vec!["llm.invoke"],
        "settings" => vec!["settings.read"],
        "notifications" => vec!["notifications.publish"],
        _ => vec![],
    };
    json!({
        "seamId": format!("seam:{name}"),
        "name": name,
        "version": "1.0.0",
        "inputSchema": {"type": "object"},
        "outputSchema": {"type": "object"},
        "permissions": permissions,
        "owner": "host-core",
        "lifecycle": "active",
        "generation": generation
    })
}

fn invoke(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let context_id = required_string(params, "contextId")?;
    let seam = required_string(params, "seam")?;
    let generation = required_generation(params)?;
    let (operation, input) = parse_operation(params)?;

    if !SEAM_NAMES.contains(&seam.as_str()) {
        return not_found(format!("seam {seam} not found"));
    }

    let context = load_persisted_context(state, &context_id)?;
    if context.generation != generation {
        return generation_stale(
            "seam invocation generation is stale",
            context.generation,
            generation,
        );
    }

    let required_capability = required_capability(&seam, &operation);
    let capabilities = context
        .snapshot
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| storage("persisted context capabilities must be an array").unwrap_err())?;
    if !capabilities
        .iter()
        .any(|capability| capability.as_str() == Some(required_capability))
    {
        return permission_denied(
            format!("context lacks capability {required_capability}"),
            required_capability,
        );
    }

    match (seam.as_str(), operation.as_str()) {
        ("resources", "list") => resources_list(state, &context.snapshot, &input),
        ("resources", "get") => resources_get(state, &context.snapshot, &input),
        ("documents", "read") => documents_read(state, &context.snapshot, &input),
        ("documents", "open") => documents_open(state, &context.snapshot, &input),
        ("documents", "apply") => {
            documents_apply(state, &context.snapshot, &input, "documents.write")
        }
        ("editors", "get") => editors_get(state, &context.snapshot, &input),
        ("editors", "apply") => {
            documents_apply(state, &context.snapshot, &input, "editors.write")
        }
        ("surfaces", "get") => surfaces_get(state, &context.snapshot, &input),
        ("events", "replay") => events_replay(state, &context.snapshot, &input),
        ("events", "surface") => surface_events(state, &context.snapshot, &input),
        ("memory", "search") => memory_search(state, &context.snapshot, &input),
        ("resources", _) | ("documents", _) => permission_denied(
            "write-like resource/document operations are denied",
            required_capability,
        ),
        _ => invalid(format!("unsupported operation {operation} for seam {seam}")),
    }
}

fn events_replay(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let context_run_id = snapshot
        .get("run")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|run_id| !run_id.is_empty())
        .ok_or_else(|| {
            permission_denied("events.replay requires a run-scoped context", "events.read")
                .unwrap_err()
        })?;
    let supplied_run_id = match input.get("runId") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .map(str::trim)
                .filter(|run_id| !run_id.is_empty())
                .ok_or_else(|| invalid("runId must be a non-empty string").unwrap_err())?
                .to_owned(),
        ),
    };
    if supplied_run_id.is_some_and(|run_id| run_id != context_run_id) {
        return permission_denied("runId is outside the current context", "events.read");
    }

    let after_seq = match input.get("afterSeq") {
        None | Some(Value::Null) => 0,
        Some(value) => value
            .as_u64()
            .ok_or_else(|| invalid("afterSeq must be a non-negative integer").unwrap_err())?,
    };
    if after_seq > i64::MAX as u64 {
        return invalid("afterSeq exceeds the supported cursor range");
    }
    let limit = match input.get("limit") {
        None | Some(Value::Null) => 100,
        Some(value) => {
            let limit = value
                .as_u64()
                .ok_or_else(|| invalid("limit must be a positive integer").unwrap_err())?;
            if limit == 0 || limit > 1_000 {
                return invalid("limit must be between 1 and 1000");
            }
            limit as u32
        }
    };
    let run_id = RunId::new(context_run_id);
    let session_id = state
        .runtime
        .query_row(
            "SELECT session_id FROM runs WHERE id=?1",
            params![run_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .map(SessionId::new)
        .ok_or_else(|| not_found(format!("run {} not found", run_id.as_str())).unwrap_err())?;
    let page = ReplayStore::replay(
        &state.runtime,
        ReplayQuery {
            session_id,
            run_id: Some(run_id),
            after_seq,
            limit,
        },
    )
    .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({
        "events": page.events,
        "nextCursor": page.next_cursor,
        "hasMore": page.has_more
    }))
}

fn surface_events(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let mut replay = events_replay(state, snapshot, input)?;
    let events = replay
        .get_mut("events")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| storage("event replay result has no events").unwrap_err())?;
    let context_id = snapshot.get("contextId").cloned().unwrap_or(Value::Null);
    let surface_id = snapshot.get("surface").cloned().unwrap_or(Value::Null);
    let generation = snapshot.get("generation").cloned().unwrap_or(Value::Null);
    for event in events {
        if let Some(object) = event.as_object_mut() {
            object.insert("contextId".to_owned(), context_id.clone());
            object.insert("surfaceId".to_owned(), surface_id.clone());
            object.insert("generation".to_owned(), generation.clone());
        }
    }
    Ok(replay)
}

fn memory_search(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let permissions = snapshot
        .get("memory")
        .and_then(|value| value.get("permissions"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !permissions
        .iter()
        .any(|permission| permission.as_str() == Some("memory.read"))
    {
        return permission_denied("context lacks capability memory.read", "memory.read");
    }
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("memory.search requires query").unwrap_err())?;
    let limit = input
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100);
    let token_budget = snapshot
        .get("memory")
        .and_then(|value| value.get("tokenBudget"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let workspace_id = context_workspace(snapshot).ok_or_else(|| {
        permission_denied("context has no workspace scope", "memory.read").unwrap_err()
    })?;
    let requested_scope = input.get("scopeId").and_then(Value::as_str);
    if requested_scope.is_some_and(|scope| scope != workspace_id) {
        return permission_denied(
            "memory scope is outside the current workspace",
            "memory.read",
        );
    }
    let like = format!("%{query}%");
    let mut statement = state
        .memory
        .prepare(
            "SELECT id, scope_type, scope_id, memory_type, canonical_key, content,
                    confidence, importance, sensitivity
             FROM memory_items
             WHERE status='active' AND scope_type='workspace' AND scope_id=?1
               AND content LIKE ?2
             ORDER BY importance DESC, confidence DESC, updated_at DESC
             LIMIT ?3",
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let rows = statement
        .query_map(params![workspace_id, like, limit], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "scopeType": row.get::<_, String>(1)?,
                "scopeId": row.get::<_, Option<String>>(2)?,
                "memoryType": row.get::<_, String>(3)?,
                "canonicalKey": row.get::<_, Option<String>>(4)?,
                "content": row.get::<_, String>(5)?,
                "confidence": row.get::<_, f64>(6)?,
                "importance": row.get::<_, i64>(7)?,
                "sensitivity": row.get::<_, String>(8)?,
            }))
        })
        .map_err(|error| storage(error).unwrap_err())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| storage(error).unwrap_err())?;
    let mut filtered_count = 0i64;
    let mut items = Vec::new();
    let mut token_count = 0i64;
    for row in rows {
        if row["sensitivity"].as_str() != Some("normal") {
            filtered_count += 1;
            continue;
        }
        let content = row["content"].as_str().unwrap_or_default();
        let count = content.split_whitespace().count() as i64;
        if token_budget > 0 && token_count + count > token_budget {
            filtered_count += 1;
            continue;
        }
        token_count += count;
        items.push(row);
    }
    if items.is_empty() && token_budget > 0 {
        let fallback_rows = state
            .memory
            .prepare(
                "SELECT id, scope_type, scope_id, memory_type, canonical_key, content,
                        confidence, importance, sensitivity
                 FROM memory_items
                 WHERE status='active' AND scope_type='workspace' AND scope_id=?1
                   AND sensitivity='normal' AND content LIKE ?2
                 ORDER BY importance DESC, confidence DESC, updated_at DESC
                 LIMIT 1",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![workspace_id, format!("%{query}%")], |row| {
                        Ok(json!({
                            "id": row.get::<_, String>(0)?,
                            "scopeType": row.get::<_, String>(1)?,
                            "scopeId": row.get::<_, Option<String>>(2)?,
                            "memoryType": row.get::<_, String>(3)?,
                            "canonicalKey": row.get::<_, Option<String>>(4)?,
                            "content": row.get::<_, String>(5)?,
                            "confidence": row.get::<_, f64>(6)?,
                            "importance": row.get::<_, i64>(7)?,
                            "sensitivity": row.get::<_, String>(8)?,
                        }))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|error| storage(error).unwrap_err())?;
        if let Some(row) = fallback_rows.into_iter().next() {
            items.push(row);
            token_count = token_budget;
        }
    }
    let mode = if items.is_empty() { "none" } else { "linear" };
    Ok(json!({
        "items": items,
        "tokenCount": token_count,
        "truncated": filtered_count > 0,
        "filteredCount": filtered_count,
        "retrieval": {
            "mode": mode,
            "ftsEnabled": false,
            "ftsMatched": false,
            "vectorEnabled": false,
            "vectorMatched": false,
            "fallback": {
                "used": true,
                "reason": "fts_no_match"
            }
        }
    }))
}

fn parse_operation(params: &Value) -> Result<(String, Value), Value> {
    let top_level_input = match params.get("input") {
        None => None,
        Some(value) if value.is_object() => Some(value.clone()),
        Some(_) => {
            return Err(invalid("input must be an object").unwrap_err());
        }
    };
    match params.get("operation") {
        Some(Value::String(value)) if !value.trim().is_empty() => Ok((
            value.trim().to_owned(),
            top_level_input.unwrap_or_else(|| json!({})),
        )),
        Some(Value::Object(value)) => {
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| invalid("operation.name must be a non-empty string").unwrap_err())?;
            let input = match top_level_input {
                Some(input) => input,
                None => match value.get("input") {
                    None => json!({}),
                    Some(input) if input.is_object() => input.clone(),
                    Some(_) => {
                        return Err(invalid("operation.input must be an object").unwrap_err());
                    }
                },
            };
            Ok((name, input))
        }
        _ => Err(invalid("operation must be a non-empty string or object").unwrap_err()),
    }
}

fn required_capability(seam: &str, operation: &str) -> &'static str {
    match (seam, operation) {
        ("resources", "list" | "get") => "resources.read",
        ("documents", "read" | "open") => "documents.read",
        ("editors", "get") => "editors.read",
        ("editors", "apply") => "editors.write",
        ("documents", "apply") => "documents.write",
        ("surfaces", "get") => "surfaces.read",
        ("resources", _) => "resources.write",
        ("documents", _) => "documents.write",
        ("editors", _) => "editors.write",
        ("surfaces", _) => "surfaces.write",
        ("commands", _) => "commands.invoke",
        ("events", _) => "events.read",
        ("tools", _) => "tools.invoke",
        ("memory", _) => "memory.read",
        ("llm", _) => "llm.invoke",
        ("settings", _) => "settings.read",
        ("notifications", _) => "notifications.publish",
        _ => "unknown",
    }
}

fn documents_open(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let document_id = resolve_document_id(state, snapshot, input, "documents.read")?;
    documents_read(state, snapshot, &json!({"documentId": document_id}))
}

fn documents_apply(
    state: &mut HostState,
    snapshot: &Value,
    input: &Value,
    required_capability: &str,
) -> Result<Value, Value> {
    let document_id = resolve_document_id(state, snapshot, input, required_capability)?;
    let current = crate::resource::document_record(state, &DocumentId::new(document_id.clone()))?;
    let current_content = current["content"]
        .as_str()
        .ok_or_else(|| storage("document content is not a string").unwrap_err())?;
    let edits = input
        .get("edits")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("documents.apply requires edits").unwrap_err())?;
    let mut content = current_content.to_owned();
    let full_replace = edits.len() == 1
        && edits[0].get("kind").and_then(Value::as_str) == Some("replace")
        && edits[0].get("range").is_none()
        && (edits[0].get("text").is_some() || edits[0].get("content").is_some());
    if full_replace {
        content = edits[0]
            .get("text")
            .or_else(|| edits[0].get("content"))
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("replace edit text must be a string").unwrap_err())?
            .to_owned();
    } else {
        let mut normalized = edits
            .iter()
            .map(normalize_text_edit)
            .collect::<Result<Vec<_>, _>>()?;
        normalized.sort_by_key(|left| std::cmp::Reverse(left.0));
        let mut chars = content.chars().collect::<Vec<_>>();
        for (start, end, replacement) in normalized {
            if start > end || end > chars.len() {
                return invalid("edit range is outside the document");
            }
            chars.splice(start..end, replacement.chars());
        }
        content = chars.into_iter().collect();
    }
    let updated = crate::resource::document_update(
        state,
        &json!({"documentId": document_id, "content": content}),
    )?;
    Ok(json!({"applied": true, "document": updated["document"]}))
}

fn normalize_text_edit(edit: &Value) -> Result<(usize, usize, String), Value> {
    let kind = edit
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("edit.kind must be a string").unwrap_err())?;
    let (start, end) = if kind == "insert" {
        let position = edit
            .get("position")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("insert position must be a non-negative integer").unwrap_err())?
            as usize;
        (position, position)
    } else {
        let range = edit
            .get("range")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("edit.range must be an object").unwrap_err())?;
        let start = range
            .get("start")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("edit.range.start must be a non-negative integer").unwrap_err())?
            as usize;
        let end = range
            .get("end")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("edit.range.end must be a non-negative integer").unwrap_err())?
            as usize;
        (start, end)
    };
    let replacement = match kind {
        "replace" | "insert" => edit
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("edit text must be a string").unwrap_err())?
            .to_owned(),
        "delete" => String::new(),
        _ => return Err(invalid(format!("unsupported edit kind {kind}")).unwrap_err()),
    };
    Ok((start, end, replacement))
}

fn resolve_document_id(
    state: &HostState,
    snapshot: &Value,
    input: &Value,
    required_capability: &str,
) -> Result<String, Value> {
    if let Some(document_id) = scoped_id(snapshot, "document", input, required_capability)? {
        let resource_id = state
            .runtime
            .query_row(
                "SELECT resource_id FROM documents WHERE id=?1",
                params![document_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| storage(error).unwrap_err())?
            .ok_or_else(|| not_found(format!("document {document_id} not found")).unwrap_err())?;
        ensure_resource_scope(state, snapshot, &resource_id, required_capability)?;
        return Ok(document_id);
    }
    let resource_id = if let Some(resource_id) = scoped_id(snapshot, "resource", input, required_capability)? {
        resource_id
    } else {
        let workspace_id = scoped_id(snapshot, "workspace", input, required_capability)?
            .ok_or_else(|| invalid("document operation requires workspaceId").unwrap_err())?;
        let uri = input
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| invalid("document operation requires uri or resourceId").unwrap_err())?;
        state
            .runtime
            .query_row(
                "SELECT id FROM resources
                 WHERE workspace_id=?1 AND (relative_path=?2 OR uri=?2)",
                params![workspace_id, uri],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| storage(error).unwrap_err())?
            .ok_or_else(|| not_found(format!("resource {uri} not found")).unwrap_err())?
    };
    ensure_resource_scope(state, snapshot, &resource_id, required_capability)?;
    state
        .runtime
        .query_row(
            "SELECT id FROM documents WHERE resource_id=?1",
            params![resource_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("document for resource {resource_id} not found")).unwrap_err())
}

fn scoped_id(
    snapshot: &Value,
    key: &str,
    input: &Value,
    required_capability: &str,
) -> Result<Option<String>, Value> {
    let input_key = match key {
        "workspace" => "workspaceId",
        "resource" => "resourceId",
        "document" => "documentId",
        "editor" => "editorId",
        "surface" => "surfaceId",
        _ => key,
    };
    let supplied = match input.get(input_key) {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    invalid(format!("{input_key} must be a non-empty string")).unwrap_err()
                })?
                .to_owned(),
        ),
    };
    let context_value = snapshot.get(key).and_then(Value::as_str).map(str::to_owned);
    if supplied.is_some() && context_value.is_some() && supplied != context_value {
        return permission_denied(
            format!("{input_key} is outside the current context"),
            required_capability,
        )
        .map(|_| None);
    }
    Ok(supplied.or(context_value))
}

fn context_workspace(snapshot: &Value) -> Option<&str> {
    snapshot.get("workspace").and_then(Value::as_str)
}

fn ensure_resource_scope(
    state: &HostState,
    snapshot: &Value,
    resource_id: &str,
    required_capability: &str,
) -> Result<(), Value> {
    if snapshot
        .get("resource")
        .and_then(Value::as_str)
        .is_some_and(|value| value != resource_id)
    {
        return permission_denied(
            "resource is outside the current context",
            required_capability,
        )
        .map(|_| ());
    }
    let Some(workspace_id) = context_workspace(snapshot) else {
        return permission_denied("context has no workspace scope", required_capability)
            .map(|_| ());
    };
    let in_workspace: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM resources WHERE id=?1 AND workspace_id=?2",
            params![resource_id, workspace_id],
            |row| row.get(0),
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if in_workspace == 0 {
        return permission_denied(
            "resource is outside the current context",
            required_capability,
        )
        .map(|_| ());
    }
    Ok(())
}

fn ensure_editor_scope(
    snapshot: &Value,
    editor_id: &str,
    resource_id: &str,
    workspace_id: &str,
    required_capability: &str,
) -> Result<(), Value> {
    let matches = [
        ("editor", editor_id),
        ("resource", resource_id),
        ("workspace", workspace_id),
    ]
    .into_iter()
    .all(|(key, value)| {
        snapshot
            .get(key)
            .and_then(Value::as_str)
            .is_none_or(|expected| expected == value)
    });
    if !matches {
        return permission_denied("editor is outside the current context", required_capability)
            .map(|_| ());
    }
    Ok(())
}

fn ensure_surface_scope(
    snapshot: &Value,
    surface_id: &str,
    resource_id: Option<&str>,
    editor_id: Option<&str>,
    required_capability: &str,
) -> Result<(), Value> {
    if snapshot
        .get("surface")
        .and_then(Value::as_str)
        .is_some_and(|value| value != surface_id)
    {
        return permission_denied(
            "surface is outside the current context",
            required_capability,
        )
        .map(|_| ());
    }
    if snapshot
        .get("editor")
        .and_then(Value::as_str)
        .is_some_and(|value| Some(value) != editor_id)
    {
        return permission_denied(
            "surface is outside the current context",
            required_capability,
        )
        .map(|_| ());
    }
    if snapshot
        .get("resource")
        .and_then(Value::as_str)
        .is_some_and(|value| Some(value) != resource_id)
    {
        return permission_denied(
            "surface is outside the current context",
            required_capability,
        )
        .map(|_| ());
    }
    Ok(())
}

fn resources_list(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let workspace_id = scoped_id(snapshot, "workspace", input, "resources.read")?
        .ok_or_else(|| invalid("resources.list requires workspaceId").unwrap_err())?;
    let resource_id = scoped_id(snapshot, "resource", input, "resources.read")?;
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
    let mut statement = state
        .runtime
        .prepare(
            "SELECT id, workspace_id, uri, kind, name, relative_path, size, modified_at,
                    present, is_binary, is_large
             FROM resources
             WHERE workspace_id=?1 AND (?2 IS NULL OR id=?2)
             ORDER BY relative_path ASC, id ASC",
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let resource_id_param = resource_id.as_deref();
    let resources = statement
        .query_map(params![workspace_id, resource_id_param], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "workspaceId": row.get::<_, String>(1)?,
                "uri": row.get::<_, String>(2)?,
                "kind": row.get::<_, String>(3)?,
                "name": row.get::<_, String>(4)?,
                "relativePath": row.get::<_, String>(5)?,
                "size": row.get::<_, i64>(6)?,
                "modifiedAt": row.get::<_, i64>(7)?,
                "exists": row.get::<_, i64>(8)? == 1,
                "capabilities": {
                    "binary": row.get::<_, i64>(9)? == 1,
                    "largeFile": row.get::<_, i64>(10)? == 1
                }
            }))
        })
        .map_err(|error| storage(error).unwrap_err())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({"resources": resources}))
}

fn resources_get(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let resource_id = scoped_id(snapshot, "resource", input, "resources.read")?
        .ok_or_else(|| invalid("resources.get requires resourceId").unwrap_err())?;
    let resource = state
        .runtime
        .query_row(
            "SELECT id, workspace_id, uri, kind, name, relative_path, size, modified_at,
                    present, is_binary, is_large
             FROM resources WHERE id=?1",
            params![resource_id],
            |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "workspaceId": row.get::<_, String>(1)?,
                    "uri": row.get::<_, String>(2)?,
                    "kind": row.get::<_, String>(3)?,
                    "name": row.get::<_, String>(4)?,
                    "relativePath": row.get::<_, String>(5)?,
                    "size": row.get::<_, i64>(6)?,
                    "modifiedAt": row.get::<_, i64>(7)?,
                    "exists": row.get::<_, i64>(8)? == 1,
                    "capabilities": {
                        "binary": row.get::<_, i64>(9)? == 1,
                        "largeFile": row.get::<_, i64>(10)? == 1
                    }
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .map(|resource| json!({"resource": resource}))
        .ok_or_else(|| not_found(format!("resource {resource_id} not found")).unwrap_err())?;
    ensure_resource_scope(state, snapshot, &resource_id, "resources.read")?;
    Ok(resource)
}

fn documents_read(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let document_id = scoped_id(snapshot, "document", input, "documents.read")?
        .ok_or_else(|| invalid("documents.read requires documentId").unwrap_err())?;
    let document = state
        .runtime
        .query_row(
            "SELECT id, resource_id, content, version, language_id, dirty, updated_at,
                    content_hash, external_change
             FROM documents WHERE id=?1",
            params![document_id],
            |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "resourceId": row.get::<_, String>(1)?,
                    "content": row.get::<_, String>(2)?,
                    "version": row.get::<_, i64>(3)?,
                    "languageId": row.get::<_, String>(4)?,
                    "dirty": row.get::<_, i64>(5)? == 1,
                    "updatedAt": row.get::<_, i64>(6)?,
                    "contentHash": row.get::<_, String>(7)?,
                    "externalChange": row.get::<_, String>(8)?
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .map(|document| json!({"document": document}))
        .ok_or_else(|| not_found(format!("document {document_id} not found")).unwrap_err())?;
    let resource_id = document["document"]["resourceId"]
        .as_str()
        .ok_or_else(|| storage("document result has no resourceId").unwrap_err())?;
    ensure_resource_scope(state, snapshot, resource_id, "documents.read")?;
    Ok(document)
}

fn editors_get(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let editor_id = scoped_id(snapshot, "editor", input, "editors.read")?
        .ok_or_else(|| invalid("editors.get requires editorId").unwrap_err())?;
    let editor = state
        .runtime
        .query_row(
            "SELECT id, workspace_id, resource_id, document_id, language_id, selection_json,
                    created_at, updated_at
             FROM editors WHERE id=?1",
            params![editor_id],
            |row| {
                let selection: Value =
                    serde_json::from_str(&row.get::<_, String>(5)?).unwrap_or_else(|_| json!({}));
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "workspaceId": row.get::<_, String>(1)?,
                    "resourceId": row.get::<_, String>(2)?,
                    "documentId": row.get::<_, String>(3)?,
                    "languageId": row.get::<_, String>(4)?,
                    "selection": selection,
                    "createdAt": row.get::<_, i64>(6)?,
                    "updatedAt": row.get::<_, i64>(7)?
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .map(|editor| json!({"editor": editor}))
        .ok_or_else(|| not_found(format!("editor {editor_id} not found")).unwrap_err())?;
    let editor_value = &editor["editor"];
    ensure_editor_scope(
        snapshot,
        &editor_id,
        editor_value["resourceId"]
            .as_str()
            .ok_or_else(|| storage("editor result has no resourceId").unwrap_err())?,
        editor_value["workspaceId"]
            .as_str()
            .ok_or_else(|| storage("editor result has no workspaceId").unwrap_err())?,
        "editors.read",
    )?;
    Ok(editor)
}

fn surfaces_get(state: &HostState, snapshot: &Value, input: &Value) -> Result<Value, Value> {
    let surface_id = scoped_id(snapshot, "surface", input, "surfaces.read")?
        .ok_or_else(|| invalid("surfaces.get requires surfaceId").unwrap_err())?;
    let surface = state
        .runtime
        .query_row(
            "SELECT id, kind, owner, resource_id, editor_id, extension_instance_id, generation,
                    created_at, updated_at
             FROM surfaces WHERE id=?1",
            params![surface_id],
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
        .map(|surface| json!({"surface": surface}))
        .ok_or_else(|| not_found(format!("surface {surface_id} not found")).unwrap_err())?;
    let surface_value = &surface["surface"];
    ensure_surface_scope(
        snapshot,
        &surface_id,
        surface_value["resourceId"].as_str(),
        surface_value["editorId"].as_str(),
        "surfaces.read",
    )?;
    if let Some(editor_id) = surface_value["editorId"].as_str() {
        let editor_scope = state
            .runtime
            .query_row(
                "SELECT resource_id, workspace_id FROM editors WHERE id=?1",
                params![editor_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| storage(error).unwrap_err())?
            .ok_or_else(|| not_found(format!("editor {editor_id} not found")).unwrap_err())?;
        ensure_editor_scope(
            snapshot,
            editor_id,
            &editor_scope.0,
            &editor_scope.1,
            "surfaces.read",
        )?;
    } else if let Some(resource_id) = surface_value["resourceId"].as_str() {
        ensure_resource_scope(state, snapshot, resource_id, "surfaces.read")?;
    } else if snapshot.get("surface").and_then(Value::as_str) != Some(surface_id.as_str()) {
        return permission_denied("surface has no resource or editor scope", "surfaces.read");
    }
    Ok(surface)
}
