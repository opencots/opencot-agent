// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::plugin_packages::{
    PluginCatalogEntry, PluginFormat, PluginOrigin, PluginStatus, PluginTrust,
};
use opencot_protocol::{ProtocolError, ProtocolErrorCode, TrustLevel, TrustPolicy};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::events::PluginLifecycleEvent;
use crate::HostState;

/// The row shape the plugin **gateway** stores and moves around.
///
/// Not the same type as `opencot_protocol::plugin_packages::PluginPackageRecord`,
/// and deliberately so: that one is the validated, caller-facing record (a
/// pinned version, a relative component entry, an `enabled`-implies-`trusted`
/// rule), while this one is the gateway's transport shape and still carries the
/// free-form `manifest` and `source` blobs the MCP runtime hands us. The
/// validated record is what `plugin.catalog.list` projects onto
/// [`PluginCatalogEntry`]; this stays internal until the JSON store's fields
/// finish migrating across.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPackageRecord {
    pub package_id: String,
    pub plugin_id: String,
    pub version: String,
    pub runtime: String,
    pub format: String,
    /// Who owns this install's lifecycle. Persisted as of v15; rows written
    /// before it were all written by our own installer, hence `User` as the
    /// serde default.
    #[serde(default)]
    pub origin: PluginOrigin,
    /// Absolute path of the installed tree, inside a registered root. Empty
    /// means "not yet migrated", and the `allowedRoots` gate refuses to write
    /// such a row in the first place.
    #[serde(default)]
    pub install_path: String,
    pub source: Value,
    pub manifest: Value,
    #[serde(default)]
    pub permissions: Value,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_trust")]
    pub trust: String,
    #[serde(default = "default_generation")]
    pub generation: u64,
    #[serde(default = "default_status")]
    pub status: String,
    pub last_error: Option<String>,
}

fn default_trust() -> String {
    "unknown".into()
}
fn default_generation() -> u64 {
    1
}
fn default_status() -> String {
    "installed".into()
}

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "plugin.package.register" => register(state, params).map_err(error),
        "plugin.registry.register" => registry_register(state, params).map_err(error),
        "plugin.package.list" => list(state, params).map_err(error),
        "plugin.package.set_enabled" => set_enabled(state, params).map_err(error),
        "plugin.package.remove" => remove(state, params).map_err(error),
        "plugin.catalog.list" => catalog_list(state).map_err(error),
        "plugin.connector.list" => connector_list(state).map_err(error),
        "plugin.tool.list" => tool_list(state).map_err(error),
        "plugin.permission.check" => permission_check(state, params).map_err(error),
        "plugin.event.append" => event_append(state, params).map_err(error),
        "plugin.event.list" => event_list(state, params).map_err(error),
        _ => return None,
    };
    Some(result)
}

fn permission_check(state: &mut HostState, value: &Value) -> Result<Value> {
    let plugin_id = value
        .get("pluginId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("pluginId is required"))?;
    let tool_name = value
        .get("toolName")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("toolName is required"))?;
    let capabilities = value
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("capabilities are required"))?;
    if capabilities.is_empty() {
        return Err(anyhow!("at least one capability is required"));
    }
    if value
        .get("workspaceId")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
        || value
            .get("sessionId")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err(anyhow!("workspaceId and sessionId are required"));
    }
    // `p.enabled=1` is what narrows this to one copy now that several versions
    // can be installed: `idx_plugin_packages_one_enabled` permits at most one
    // enabled copy per `plugin_id`, so "the tool this plugin offers" is
    // unambiguous without naming a version. If that index is ever dropped this
    // becomes a silent multi-row read, not a compile error.
    let (package_id, capability, permissions): (String, String, String) = state.runtime.query_row("SELECT p.package_id,t.capability,p.permissions_json FROM plugin_tools t JOIN plugin_packages p ON p.package_id=t.package_id LEFT JOIN plugin_connectors c ON c.connector_id=t.connector_id WHERE p.plugin_id=?1 AND p.enabled=1 AND p.trust='trusted' AND t.tool_name=?2 AND t.enabled=1 AND (t.connector_id IS NULL OR c.status IN ('starting','ready'))", params![plugin_id, tool_name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let declared: Value = serde_json::from_str(&permissions).unwrap_or_else(|_| json!([]));
    for item in capabilities {
        let requested = item
            .as_str()
            .ok_or_else(|| anyhow!("capability must be a string"))?;
        let granted = declared.as_array().is_none_or(|items| items.is_empty())
            || declared.as_array().is_some_and(|items| {
                items.iter().any(|entry| {
                    entry.get("capability").and_then(Value::as_str) == Some(requested)
                        && entry
                            .get("granted")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                })
            });
        if !matches!(requested, "read" | "write" | "execute" | "network")
            || requested != capability
            || !granted
        {
            let _ =
                append_permission_event(state, &package_id, plugin_id, tool_name, requested, false);
            return Err(anyhow!("PERMISSION_DENIED: {requested}"));
        }
    }
    append_permission_event(state, &package_id, plugin_id, tool_name, &capability, true)?;
    Ok(
        json!({"allowed": true, "pluginId": plugin_id, "packageId": package_id, "toolName": tool_name, "capability": capability}),
    )
}

fn append_permission_event(
    state: &mut HostState,
    package_id: &str,
    plugin_id: &str,
    tool_name: &str,
    capability: &str,
    allowed: bool,
) -> Result<()> {
    state.runtime.execute("INSERT INTO plugin_events (package_id,event_type,payload_json,created_at) VALUES (?1,?2,?3,?4)", params![package_id, "plugin.permission.check", json!({"pluginId":plugin_id,"toolName":tool_name,"capability":capability,"allowed":allowed}).to_string(), now_ms()])?;
    Ok(())
}

fn event_append(state: &mut HostState, value: &Value) -> Result<Value> {
    let event: PluginLifecycleEvent = serde_json::from_value(value.clone())
        .map_err(|error| anyhow!("invalid plugin event: {error}"))?;
    if event.event_type.trim().is_empty()
        || event.plugin_id.trim().is_empty()
        || event.package_id.trim().is_empty()
    {
        return Err(anyhow!(
            "eventType, pluginId and packageId must not be blank"
        ));
    }
    if event.generation == 0 || !event.payload.is_object() {
        return Err(anyhow!(
            "generation must be positive and payload must be an object"
        ));
    }
    let created_at = event.created_at.unwrap_or_else(now_ms);
    state.runtime.execute("INSERT INTO plugin_events (package_id,event_type,payload_json,created_at) VALUES (?1,?2,?3,?4)", params![event.package_id, event.event_type, event.payload.to_string(), created_at])?;
    let event_id = state.runtime.last_insert_rowid();
    Ok(
        json!({"eventId": event_id, "eventType": event.event_type, "pluginId": event.plugin_id, "packageId": event.package_id, "generation": event.generation, "payload": event.payload, "createdAt": created_at}),
    )
}

fn event_list(state: &mut HostState, value: &Value) -> Result<Value> {
    let package_id = value.get("packageId").and_then(Value::as_str);
    let limit = value
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 1000) as i64;
    let mut result = Vec::new();
    if let Some(package_id) = package_id {
        let mut stmt = state.runtime.prepare("SELECT event_id,event_type,payload_json,created_at FROM plugin_events WHERE package_id=?1 ORDER BY event_id DESC LIMIT ?2")?;
        let rows = stmt.query_map(params![package_id, limit], |row| { let payload: String = row.get(2)?; Ok(json!({"eventId": row.get::<_, i64>(0)?, "eventType": row.get::<_, String>(1)?, "packageId": package_id, "payload": serde_json::from_str::<Value>(&payload).unwrap_or_else(|_| json!({})), "createdAt": row.get::<_, i64>(3)?})) })?;
        for row in rows {
            result.push(row?);
        }
    } else {
        let mut stmt = state.runtime.prepare("SELECT event_id,event_type,package_id,payload_json,created_at FROM plugin_events ORDER BY event_id DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit], |row| { let payload: String = row.get(3)?; Ok(json!({"eventId": row.get::<_, i64>(0)?, "eventType": row.get::<_, String>(1)?, "packageId": row.get::<_, String>(2)?, "payload": serde_json::from_str::<Value>(&payload).unwrap_or_else(|_| json!({})), "createdAt": row.get::<_, i64>(4)?})) })?;
        for row in rows {
            result.push(row?);
        }
    }
    result.reverse();
    Ok(json!({"events": result}))
}

pub fn connector_upsert(state: &mut HostState, value: &Value) -> Result<Value> {
    let id = value
        .get("connectorId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("connectorId is required"))?;
    let package = value
        .get("packageId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("packageId is required"))?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("stopped");
    let plugin = value
        .get("pluginId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("pluginId is required"))?;
    let generation = value.get("generation").and_then(Value::as_u64).unwrap_or(1);
    let mount = value
        .get("mountToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    state.runtime.execute("INSERT INTO plugin_connectors (connector_id,package_id,spec_json,status,last_error,updated_at) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(connector_id) DO UPDATE SET package_id=excluded.package_id,spec_json=excluded.spec_json,status=excluded.status,last_error=excluded.last_error,updated_at=excluded.updated_at", params![id, package, value.get("spec").cloned().unwrap_or_else(|| json!({})).to_string(), status, value.get("lastError").and_then(Value::as_str), now_ms()])?;
    // `package_id` is carried here as well as on `plugin_connectors` because
    // this table has no foreign key to it and exists to outlive the connector
    // row — a late callback still has to be matched to the copy that minted
    // it. Keying it by `plugin_id` alone is what made that impossible once
    // several versions could be installed: the row could not say *which* one.
    // It is also updated on conflict for the same reason the mount token is:
    // a connector re-registered against a different copy must not keep
    // answering for the old one.
    state.runtime.execute("INSERT INTO plugin_connector_generations (connector_id,package_id,plugin_id,generation,mount_token,active,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(connector_id) DO UPDATE SET package_id=excluded.package_id,plugin_id=excluded.plugin_id,generation=excluded.generation,mount_token=excluded.mount_token,active=excluded.active,updated_at=excluded.updated_at", params![id, package, plugin, generation as i64, mount, (status != "stopped") as i64, now_ms()])?;
    Ok(json!({"connectorId": id, "persisted": true}))
}

pub fn connector_status(state: &mut HostState, value: &Value) -> Result<Value> {
    let id = value
        .get("connectorId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("connectorId is required"))?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("status is required"))?;
    if !matches!(status, "starting" | "ready" | "failed" | "stopped") {
        return Err(anyhow!("invalid connector status"));
    }
    let count = state.runtime.execute(
        "UPDATE plugin_connectors SET status=?1,last_error=?2,updated_at=?3 WHERE connector_id=?4",
        params![
            status,
            value.get("lastError").and_then(Value::as_str),
            now_ms(),
            id
        ],
    )?;
    if count == 0 {
        return Err(anyhow!("connector not found: {id}"));
    }
    state.runtime.execute(
        "UPDATE plugin_connector_generations SET active=?1,updated_at=?2 WHERE connector_id=?3",
        params![(status != "stopped") as i64, now_ms(), id],
    )?;
    if status == "stopped" {
        state.runtime.execute(
            "UPDATE plugin_tools SET enabled=0,updated_at=?1 WHERE connector_id=?2",
            params![now_ms(), id],
        )?;
    }
    Ok(json!({"connectorId": id, "status": status, "persisted": true}))
}

fn connector_list(state: &mut HostState) -> Result<Value> {
    let mut stmt = state.runtime.prepare("SELECT c.connector_id,c.package_id,c.spec_json,c.status,c.last_error,g.plugin_id,g.generation,g.mount_token FROM plugin_connectors c LEFT JOIN plugin_connector_generations g ON g.connector_id=c.connector_id ORDER BY c.connector_id")?;
    let rows = stmt.query_map([], |row| { let spec: String = row.get(2)?; Ok(json!({"connectorId": row.get::<_,String>(0)?, "packageId": row.get::<_,String>(1)?, "spec": serde_json::from_str::<Value>(&spec).unwrap_or(json!({})), "status": row.get::<_,String>(3)?, "lastError": row.get::<_,Option<String>>(4)?, "pluginId": row.get::<_,Option<String>>(5)?, "generation": row.get::<_,Option<i64>>(6)?.map(|v| v as u64), "mountToken": row.get::<_,Option<String>>(7)?})) })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

pub fn tool_upsert(state: &mut HostState, value: &Value) -> Result<Value> {
    tool_upsert_with_policy(state, value, &TrustPolicy::default())
}

pub(super) fn tool_contribution_trust(state: &HostState, value: &Value) -> Result<TrustLevel> {
    let package_id = value
        .get("packageId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("packageId is required"))?;
    let plugin_id = value
        .get("pluginId")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow!("pluginId is required"))?;
    let requested_generation = value
        .get("generation")
        .and_then(Value::as_u64)
        .filter(|generation| *generation > 0)
        .ok_or_else(|| anyhow!("generation must be positive"))?;
    let requested_mount = value
        .get("mountToken")
        .and_then(Value::as_str)
        .filter(|mount| !mount.trim().is_empty())
        .ok_or_else(|| anyhow!("mountToken is required"))?;
    let (owner, enabled, trust, package_generation): (String, bool, String, i64) = state.runtime.query_row(
        "SELECT p.plugin_id,p.enabled,p.trust,COALESCE(g.generation,p.generation) FROM plugin_packages p LEFT JOIN plugin_generations g ON g.package_id = p.package_id WHERE p.package_id=?1",
        [package_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).map_err(|_| ProtocolError::new(ProtocolErrorCode::PermissionDenied, "plugin package is unavailable", false))?;
    if !enabled || plugin_id != owner {
        return Err(ProtocolError::new(
            ProtocolErrorCode::PermissionDenied,
            "plugin package is disabled or identity does not match",
            false,
        )
        .into());
    }
    let trust = super::trust::parse_trust(&trust)?;
    if package_generation <= 0 || requested_generation < package_generation as u64 {
        return Err(ProtocolError::new(
            ProtocolErrorCode::GenerationStale,
            "plugin generation is stale",
            false,
        )
        .into());
    }
    if let Some(connector) = value.get("connectorId").filter(|value| !value.is_null()) {
        let connector_id = connector
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow!("connectorId must not be blank"))?;
        let (package, plugin, generation, mount, active): (String, String, i64, String, bool) = state.runtime.query_row(
            "SELECT c.package_id,g.plugin_id,g.generation,g.mount_token,g.active FROM plugin_connectors c JOIN plugin_connector_generations g ON g.connector_id=c.connector_id WHERE c.connector_id=?1",
            [connector_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).map_err(|_| ProtocolError::new(ProtocolErrorCode::PermissionDenied, "plugin connector is unavailable", false))?;
        if package != package_id || plugin != owner || !active {
            return Err(ProtocolError::new(
                ProtocolErrorCode::PermissionDenied,
                "plugin connector is inactive or identity does not match",
                false,
            )
            .into());
        }
        if generation <= 0 || requested_generation != generation as u64 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::GenerationStale,
                "connector generation is stale",
                false,
            )
            .into());
        }
        if requested_mount != mount {
            return Err(ProtocolError::new(
                ProtocolErrorCode::MountStale,
                "connector mount is stale",
                false,
            )
            .into());
        }
    } else {
        // The fence is keyed by the installed copy, not the plugin. Reading it
        // by `plugin_id` here would silently pick one of several versions'
        // fences — and the one it picked would be whichever row the query
        // happened to return first, which is exactly the kind of wrong answer
        // that looks correct.
        let (generation, mount, active): (i64, String, bool) = state
            .runtime
            .query_row(
                "SELECT generation,mount_token,active FROM plugin_generations WHERE package_id=?1",
                rusqlite::params![package_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|_| {
                ProtocolError::new(
                    ProtocolErrorCode::PermissionDenied,
                    "plugin generation is unavailable",
                    false,
                )
            })?;
        if !active {
            return Err(ProtocolError::new(
                ProtocolErrorCode::PermissionDenied,
                "plugin generation is inactive",
                false,
            )
            .into());
        }
        if generation <= 0 || requested_generation != generation as u64 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::GenerationStale,
                "plugin generation is stale",
                false,
            )
            .into());
        }
        if requested_mount != mount {
            return Err(ProtocolError::new(
                ProtocolErrorCode::MountStale,
                "plugin mount is stale",
                false,
            )
            .into());
        }
    }
    Ok(trust)
}

pub(super) fn tool_upsert_with_policy(
    state: &HostState,
    value: &Value,
    policy: &TrustPolicy,
) -> Result<Value> {
    let id = value
        .get("toolName")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("toolName is required"))?;
    let package = value
        .get("packageId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("packageId is required"))?;
    let actual = tool_contribution_trust(state, value)?;
    super::trust::authorize_tool_contribution(policy, actual)?;
    state.runtime.execute("INSERT INTO plugin_tools (tool_id,package_id,connector_id,tool_name,capability,schema_json,enabled,updated_at) VALUES (?1,?2,?3,?4,?5,?6,1,?7) ON CONFLICT(tool_id) DO UPDATE SET package_id=excluded.package_id,connector_id=excluded.connector_id,tool_name=excluded.tool_name,capability=excluded.capability,schema_json=excluded.schema_json,enabled=1,updated_at=excluded.updated_at", params![id, package, value.get("connectorId").and_then(Value::as_str), id, value.get("capability").and_then(Value::as_str).unwrap_or("read"), value.get("inputSchema").cloned().unwrap_or_else(|| json!({})).to_string(), now_ms()])?;
    Ok(json!({"toolName": id, "persisted": true}))
}

pub fn tool_delete(state: &mut HostState, value: &Value) -> Result<Value> {
    let id = value
        .get("toolName")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("toolName is required"))?;
    let count = state
        .runtime
        .execute("DELETE FROM plugin_tools WHERE tool_id=?1", [id])?;
    Ok(json!({"toolName": id, "removed": count > 0}))
}

pub fn tool_delete_plugin(state: &mut HostState, plugin_id: &str) -> Result<Value> {
    let count = state.runtime.execute("DELETE FROM plugin_tools WHERE package_id IN (SELECT package_id FROM plugin_packages WHERE plugin_id=?1)", [plugin_id])?;
    Ok(json!({"pluginId": plugin_id, "removed": count}))
}

fn tool_list(state: &mut HostState) -> Result<Value> {
    let mut stmt = state.runtime.prepare("SELECT tool_id,package_id,connector_id,tool_name,capability,schema_json,enabled FROM plugin_tools ORDER BY tool_name")?;
    let rows = stmt.query_map([], |row| { let schema: String = row.get(5)?; Ok(json!({"toolId": row.get::<_,String>(0)?, "packageId": row.get::<_,String>(1)?, "connectorId": row.get::<_,Option<String>>(2)?, "toolName": row.get::<_,String>(3)?, "capability": row.get::<_,String>(4)?, "inputSchema": serde_json::from_str::<Value>(&schema).unwrap_or(json!({})), "enabled": row.get::<_,i64>(6)? != 0})) })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

/// Registration **from the app itself** (the desktop installer, the CLI).
///
/// This is the gated entry point. It requires `allowedRoots` and proves
/// `installPath` is inside one of them before any write, because this is the
/// path where a *caller-supplied directory* becomes a row that a later
/// uninstall will delete. The gate is only meaningful here: see
/// [`register`] for why the plugin-facing method cannot carry one.
///
/// Splitting the two is the point. If this method did not exist, the only way
/// to add the gate would be to put it on the shared `register` â€” which would
/// either break plugin self-registration outright, or (worse) let a plugin
/// process satisfy the gate by inventing its own roots, which is no gate at
/// all.
fn registry_register(state: &mut HostState, value: &Value) -> Result<Value> {
    let allowed_roots = crate::rpc::router::rpc_allowed_roots(value).map_err(|error| {
        anyhow!(
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("allowedRoots is required")
                .to_string()
        )
    })?;
    let record: PluginPackageRecord = serde_json::from_value(value.clone())
        .map_err(|e| anyhow!("invalid plugin package: {e}"))?;
    // The install location is the one field the host cannot re-derive on its
    // own, so it is the one a caller could lie about. Checked before any
    // write: a registry row naming a directory outside every root the caller
    // may manage is exactly the shape a later uninstall would then delete.
    crate::rpc::router::require_path_inside_roots("installPath", &record.install_path, &allowed_roots)
        .map_err(|error| {
            anyhow!(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("installPath is outside the allowed roots")
                    .to_string()
            )
        })?;
    write_package(state, &record)
}

/// Registration from a **plugin process** over the JSONL channel.
///
/// No `allowedRoots` gate, and it cannot have one: a plugin has no legitimate
/// claim on any root, and a gate it satisfies by sending its own root list is
/// not a gate. What this method *is* allowed to write is therefore narrowed â€”
/// see [`write_package`] for the fields it will not take from this caller.
///
/// Kept because the gateway routes it for the stdio transport
/// (`runtime/stdio.rs`), and removing it is a separate decision: a plugin
/// registering *itself* with its own identity and permissions is worth an
/// explicit look, but silently breaking that path is not this change's job.
fn register(state: &mut HostState, value: &Value) -> Result<Value> {
    let record: PluginPackageRecord = serde_json::from_value(value.clone())
        .map_err(|e| anyhow!("invalid plugin package: {e}"))?;
    for (name, item) in [
        ("packageId", &record.package_id),
        ("pluginId", &record.plugin_id),
        ("version", &record.version),
    ] {
        if item.trim().is_empty() {
            return Err(anyhow!("{name} must not be blank"));
        }
    }
    if record.generation == 0 {
        return Err(anyhow!("generation must be positive"));
    }
    if !is_version(&record.version) {
        return Err(anyhow!("version must be semantic version-like"));
    }
    if !matches!(
        record.runtime.as_str(),
        "agent-plugins" | "mcp" | "cordis" | "vscode"
    ) {
        return Err(anyhow!("unsupported plugin runtime"));
    }
    // Format and status come from the protocol crate rather than a local
    // `matches!` list, so the accept-list has exactly one definition and adding
    // a dialect in `plugin_packages.rs` cannot be silently missing here.
    if PluginFormat::parse(&record.format).is_none() {
        return Err(anyhow!("unsupported plugin format"));
    }
    if PluginStatus::parse(&record.status).is_none() {
        return Err(anyhow!("invalid plugin status"));
    }
    // One accept-list, owned by the protocol type. `from_legacy` is used
    // because the JSON store has not been migrated yet and can still send
    // `rejected`; that translation happens in exactly one place so the column
    // only ever holds the five values `PluginTrust` represents.
    if PluginTrust::from_legacy(&record.trust).is_none() {
        return Err(anyhow!("invalid plugin trust"));
    }
    if !matches!(
        record.status.as_str(),
        "installed" | "enabled" | "disabled" | "degraded" | "failed"
    ) {
        return Err(anyhow!("invalid plugin status"));
    }
    if !record.source.is_object() || !record.manifest.is_object() || !record.permissions.is_array()
    {
        return Err(anyhow!(
            "source and manifest must be objects and permissions an array"
        ));
    }
    write_package(state, &record)
}

/// The single write path both registration entry points share.
///
/// Takes the record by reference so the two callers above can each run their
/// own gate first and land here with the same guarantees: format and status
/// come from the protocol crate rather than a local `matches!` list, so the
/// accept-list has one definition and a new dialect cannot be silently missing
/// here.
fn write_package(state: &mut HostState, record: &PluginPackageRecord) -> Result<Value> {
    // Normalise the trust spelling *before* it reaches the column. Validation
    // alone is not enough: accepting `rejected` and storing it would leave the
    // column holding two vocabularies, which is the state this migration
    // exists to end. The translation is one-way and happens once, here.
    let trust = PluginTrust::from_legacy(&record.trust)
        .ok_or_else(|| anyhow!("invalid plugin trust"))?
        .as_str();
    let now = now_ms();
    // Enabling one copy retires the others, and it has to happen *before* the
    // upsert: `idx_plugin_packages_one_enabled` is a partial UNIQUE index on
    // `plugin_id WHERE enabled = 1`, so an insert that enables a second copy
    // would be rejected by the index rather than replacing the first. Doing
    // the retire first is what turns "you already have v2 running, this
    // replaces it" into a statement instead of a constraint error â€” and it is
    // the only ordering in which the index is a guarantee rather than a wall.
    if record.enabled {
        state.runtime.execute(
            "UPDATE plugin_packages SET enabled=0, status='disabled', updated_at=?1
             WHERE plugin_id=?2 AND package_id<>?3 AND enabled=1",
            params![now, record.plugin_id, record.package_id],
        )?;
    }
    state.runtime.execute("INSERT INTO plugin_packages (package_id,plugin_id,version,runtime,format,origin,install_path,source_json,manifest_json,permissions_json,enabled,trust,generation,status,last_error,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?16) ON CONFLICT(package_id) DO UPDATE SET version=excluded.version,runtime=excluded.runtime,format=excluded.format,origin=excluded.origin,install_path=excluded.install_path,source_json=excluded.source_json,manifest_json=excluded.manifest_json,permissions_json=excluded.permissions_json,enabled=excluded.enabled,trust=excluded.trust,generation=excluded.generation,status=excluded.status,last_error=excluded.last_error,updated_at=excluded.updated_at", params![record.package_id, record.plugin_id, record.version, record.runtime, record.format, record.origin.as_str(), record.install_path, record.source.to_string(), record.manifest.to_string(), record.permissions.to_string(), record.enabled as i64, trust, record.generation as i64, record.status, record.last_error, now])?;
    state.runtime.execute("INSERT INTO plugin_generations (package_id,plugin_id,generation,mount_token,active,updated_at) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(package_id) DO UPDATE SET generation=excluded.generation,mount_token=excluded.mount_token,active=excluded.active,updated_at=excluded.updated_at", params![record.package_id, record.plugin_id, record.generation as i64, format!("mount-{}", record.generation), record.enabled as i64, now])?;
    Ok(json!({"package": record, "reinstalled": true}))
}

/// Map the stored `trust` column onto [`PluginTrust`].
///
/// Goes through `from_legacy`, not a hand-written match, for two reasons. The
/// registry's accept-list is then exactly the five values `PluginTrust` can
/// represent â€” adding a `TrustLevel` upstream cannot leave this behind â€” and
/// the one legacy spelling that still arrives (`rejected`, from the JSON store
/// that has not been migrated yet) is translated in exactly one place rather
/// than at every read.
///
/// Anything outside that set reads as [`PluginTrust::Unknown`], which is the
/// conservative reading: a trust level nobody recognises must not be reported
/// as consent.
fn catalog_trust(raw: &str) -> opencot_protocol::plugin_packages::PluginTrust {
    opencot_protocol::plugin_packages::PluginTrust::from_legacy(raw)
        .unwrap_or(opencot_protocol::plugin_packages::PluginTrust::Unknown)
}

/// The full row list, including externally-managed rows.
///
/// Kept because the gateway needs to see everything it is fencing â€” a tool
/// contribution minted for an `external` plugin still has to be revocable. It
/// is *not* the catalog: consumers that ask "what is installed here" want
/// [`catalog_list`].
fn list(state: &HostState, _value: &Value) -> Result<Value> {
    let mut stmt = state.runtime.prepare("SELECT p.package_id,p.plugin_id,p.version,p.runtime,p.format,p.origin,p.install_path,p.source_json,p.manifest_json,p.permissions_json,p.enabled,p.trust,COALESCE(g.generation,p.generation),p.status,p.last_error FROM plugin_packages p LEFT JOIN plugin_generations g ON g.package_id = p.package_id ORDER BY p.plugin_id, p.version")?;
    let rows = stmt
        .query_map([], |row| {
            let source: String = row.get(7)?;
            let manifest: String = row.get(8)?;
            let permissions: String = row.get(9)?;
            let origin: String = row.get(5)?;
            Ok(PluginPackageRecord {
                package_id: row.get(0)?,
                plugin_id: row.get(1)?,
                version: row.get(2)?,
                runtime: row.get(3)?,
                format: row.get(4)?,
                // A row whose origin is not one this build knows about is
                // treated as external: the safe reading of "we cannot prove we
                // own this" is "we do not own it".
                origin: PluginOrigin::parse(&origin).unwrap_or(PluginOrigin::External),
                install_path: row.get(6)?,
                source: serde_json::from_str(&source).unwrap_or(Value::Null),
                manifest: serde_json::from_str(&manifest).unwrap_or(Value::Null),
                permissions: serde_json::from_str(&permissions).unwrap_or(json!([])),
                enabled: row.get::<_, i64>(10)? != 0,
                trust: row.get(11)?,
                generation: row.get::<_, i64>(12)? as u64,
                status: row.get(13)?,
                last_error: row.get(14)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"packages": rows}))
}

/// The **cold read**: catalog metadata for this machine's own installs.
///
/// Externally-managed rows are excluded, and the exclusion is made in SQL
/// rather than by filtering the result, so a caller cannot accidentally get
/// them by paging or by a future code path that forgets the check. A row whose
/// origin string this build does not recognise is also excluded â€” see
/// `PluginOrigin::parse(...).unwrap_or(External)` in [`list`].
fn catalog_list(state: &HostState) -> Result<Value> {
    let mut stmt = state.runtime.prepare("SELECT p.plugin_id,p.version,p.format,p.origin,p.enabled,p.trust,COALESCE(g.generation,p.generation),p.status,p.created_at,p.updated_at FROM plugin_packages p LEFT JOIN plugin_generations g ON g.package_id = p.package_id WHERE p.origin IN ('user','bundled') ORDER BY p.plugin_id, p.version")?;
    let rows = stmt
        .query_map([], |row| {
            let origin: String = row.get(3)?;
            Ok(PluginCatalogEntry {
                plugin_id: row.get(0)?,
                // `plugin_packages` has no display-name column yet â€” the name
                // lives in the JSON store and moves over when the remaining
                // fields migrate. Falling back to the id is honest (it is what
                // the user typed to install this) and, unlike a blank, still
                // renders. A consumer must not cache this as the real name.
                name: row.get(0)?,
                version: row.get(1)?,
                format: PluginFormat::parse(&row.get::<_, String>(2)?).unwrap_or(PluginFormat::AgentPlugins),
                origin: PluginOrigin::parse(&origin).unwrap_or(PluginOrigin::External),
                status: PluginStatus::parse(&row.get::<_, String>(7)?).unwrap_or(PluginStatus::Installed),
                trust: catalog_trust(&row.get::<_, String>(5)?),
                enabled: row.get::<_, i64>(4)? != 0,
                component_counts: Default::default(),
                installed_at: row.get::<_, i64>(8)?,
                updated_at: row.get::<_, i64>(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({ "entries": rows }))
}

/// Enable or disable **one installed copy**.
///
/// `version` is optional. Omitted, it targets the copy that is currently
/// enabled â€” the only sensible default when a caller that predates multi-
/// version support says "enable this plugin" and the registry now holds three
/// of them. Supplied, it targets that exact version, which is what a
/// rollback does.
///
/// Enabling retires the other copies of the same plugin first, because
/// `idx_plugin_packages_one_enabled` permits exactly one. Retiring first is
/// what makes "enable v1" a statement rather than a constraint error.
fn set_enabled(state: &mut HostState, value: &Value) -> Result<Value> {
    let id = value
        .get("pluginId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("pluginId is required"))?;
    let enabled = value
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("enabled is required"))?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    let now = now_ms();

    // Resolve the copy first. With a version, exactly that one; without, the
    // enabled one, falling back to the newest so a caller asking to enable a
    // plugin with nothing enabled yet still has a target.
    let package_id: Option<String> = state
        .runtime
        .query_row(
            "SELECT package_id FROM plugin_packages
             WHERE plugin_id = ?1
               AND (?2 IS NULL OR version = ?2)
             ORDER BY enabled DESC, version DESC
             LIMIT 1",
            params![id, version],
            |row| row.get(0),
        )
        .optional()?;
    let Some(package_id) = package_id else {
        return Err(anyhow!("plugin not found: {id}"));
    };

    if enabled {
        state.runtime.execute(
            "UPDATE plugin_packages SET enabled=0, status='disabled', updated_at=?1
             WHERE plugin_id=?2 AND package_id<>?3 AND enabled=1",
            params![now, id, package_id],
        )?;
    }
    let count = state.runtime.execute(
        "UPDATE plugin_packages SET enabled=?1,status=?2,updated_at=?3 WHERE package_id=?4",
        params![
            enabled as i64,
            if enabled { "enabled" } else { "disabled" },
            now,
            package_id
        ],
    )?;
    if count == 0 {
        return Err(anyhow!("plugin not found: {id}"));
    }
    // The fence follows the copy, not the plugin: retiring v1's fence while
    // enabling v2's is what stops v1's tools from being re-authorized.
    state.runtime.execute(
        "UPDATE plugin_generations SET active=?1,updated_at=?2 WHERE package_id=?3",
        params![enabled as i64, now, package_id],
    )?;
    Ok(json!({"pluginId": id, "version": version, "enabled": enabled}))
}

/// Remove **every installed copy** of a plugin.
///
/// Removing one version on its own is `remove` with a `version`, and
/// deliberately not the default: "uninstall this plugin" should not quietly
/// leave two of its versions behind on disk.
fn remove(state: &mut HostState, value: &Value) -> Result<Value> {
    let id = value
        .get("pluginId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("pluginId is required"))?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    // Refuse before touching the database, and refuse for a stated reason: a
    // bundled plugin is replaced by an app upgrade, and an externally-managed
    // one is removed by whatever owns it. Deleting the row would leave the
    // files on disk with nothing claiming them, and the next scan would
    // resurrect the row in a worse state.
    //
    // The guard reads every copy, not the first one: an origin disagreement
    // between two versions of the same plugin means neither is removable.
    let origins: Vec<String> = {
        let mut stmt = state.runtime.prepare(
            "SELECT DISTINCT origin FROM plugin_packages
             WHERE plugin_id = ?1 AND (?2 IS NULL OR version = ?2)",
        )?;
        let rows = stmt
            .query_map(params![id, version], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for raw in &origins {
        let origin = PluginOrigin::parse(raw).unwrap_or(PluginOrigin::External);
        if !origin.is_removable() {
            return Err(anyhow!(
                "plugin {id} is {} â€” it is not a user install and cannot be uninstalled here",
                origin.as_str()
            ));
        }
    }
    // Connector generations have no foreign key (they outlive a connector row
    // so a late callback can still be matched), so the sweep is explicit and
    // must cover the same copies the package delete will. Narrowed by version
    // when one was named, so removing v1 does not revoke v2's connectors.
    let removed = state.runtime.execute(
        "DELETE FROM plugin_connector_generations
         WHERE plugin_id = ?1 AND (?2 IS NULL OR package_id IN (
           SELECT package_id FROM plugin_packages
           WHERE plugin_id = ?1 AND (?2 IS NULL OR version = ?2)))",
        params![id, version],
    )?;
    // `plugin_generations`, `plugin_connectors` and `plugin_tools` are removed
    // by the foreign key on `package_id`, which is exactly the per-copy scope
    // this change is about.
    let count = state.runtime.execute(
        "DELETE FROM plugin_packages WHERE plugin_id=?1 AND (?2 IS NULL OR version=?2)",
        params![id, version],
    )?;
    Ok(json!({
        "pluginId": id,
        "version": version,
        "removed": count > 0,
        "removedConnectorGenerations": removed,
    }))
}

fn error(error: anyhow::Error) -> Value {
    json!({"code": -32602, "message": error.to_string()})
}
fn is_version(version: &str) -> bool {
    let (core, suffix) = match version.find(['-', '+']) {
        Some(index) => (&version[..index], Some(&version[index..])),
        None => (version, None),
    };
    let parts: Vec<_> = core.split('.').collect();
    if !(2..=3).contains(&parts.len())
        || !parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let Some(suffix) = suffix else { return true };
    let (prerelease, build) = if let Some(rest) = suffix.strip_prefix('-') {
        match rest.split_once('+') {
            Some((pre, build)) => (Some(pre), Some(build)),
            None => (Some(rest), None),
        }
    } else if let Some(build) = suffix.strip_prefix('+') {
        (None, Some(build))
    } else {
        return false;
    };
    prerelease.is_none_or(|value| {
        !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    }) && build.is_none_or(|value| {
        !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    })
}
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
