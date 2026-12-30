// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `tool.policy` and `tool.enablement.set` — the two questions a UI asks about
//! which tools a conversation may use.
//!
//! Deliberately read-mostly: the agent's own list is a file (`AGENT.md`),
//! edited where every other agent field is edited. Only the *session* override
//! is written here, because it is the one decision that belongs to the
//! conversation rather than to the agent.

use serde_json::{json, Value};

use crate::HostState;

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "tool.policy" => Some(policy(state, params)),
        "tool.catalog" => Some(catalog(state, params)),
        "tool.enablement.set" => Some(set_override(state, params)),
        _ => None,
    }
}

/// The effective policy for one conversation, with the reason for each entry.
fn policy(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code":-32602,"message":"sessionId is required"}))?;
    let record = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            [session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|error| json!({"code":-32001,"message":error.to_string()}))?
        .flatten();
    let stored = crate::session::composition::load(&state.runtime, session_id).ok();
    let agent_id = stored
        .as_ref()
        .filter(|stored| stored.snapshot.is_pinned())
        .and_then(|stored| stored.snapshot.agent_id.as_ref().map(|id| id.as_str().to_owned()));
    let pinned = stored
        .as_ref()
        .filter(|stored| stored.snapshot.is_pinned())
        .and_then(|stored| stored.tool_policy.clone());
    let frozen = pinned.is_some();
    let agent = match pinned {
        Some(policy) => policy,
        None => {
            let root = record.as_deref().and_then(|workspace_id| {
                state
                    .runtime
                    .query_row(
                        "SELECT root_path FROM workspaces WHERE id=?1",
                        [workspace_id],
                        |row| row.get::<_, String>(0),
                    )
                    .ok()
                    .map(std::path::PathBuf::from)
            });
            match (agent_id.as_deref(), root.as_deref()) {
                (Some(agent_id), Some(root)) => crate::agents::read_tool_policy(root, agent_id),
                _ => crate::tool_policy::AgentToolPolicy::unfiltered(),
            }
        }
    };
    let overrides = crate::tool_policy::session_overrides(&state.runtime, session_id)
        .map_err(|error| json!({"code":-32001,"message":format!("{error:#}")}))?;
    Ok(json!({
        "sessionId": session_id,
        "agentId": agent_id,
        // `null` is "no opinion": every registered tool stays available. An
        // empty array would be `tools: none`, which is a different answer.
        "allow": agent.allow,
        "overrides": overrides,
        // `true` means this session keeps the list it started with; `false`
        // means the answer follows `AGENT.md` live, which is what a session
        // created before the pin column does.
        "frozen": frozen,
    }))
}


/// Every registered tool, grouped the way a person thinks about it, with the
/// effective answer for one agent and one conversation.
///
/// The grouping is not cosmetic: "which MCP server does this come from" is the
/// only way to decide a whole server at once, and it is the difference between a
/// list of forty names and three decisions.
fn catalog(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let agent_id = params
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let resolved = params
        .get("agentUid")
        .map(|uid| {
            crate::agents::identity::resolve(
                &state.runtime,
                workspace_id.unwrap_or_default(),
                uid,
                agent_id,
            )
        })
        .transpose()?;
    let agent_id = resolved.as_deref().or(agent_id);
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(broker) = state.tool_broker.get().cloned() else {
        return Err(json!({"code":-32002,"message":"the tool catalog is not attached yet"}));
    };
    // The policy the catalog is answered against: a session's own (pinned list +
    // its overrides) when one is named, otherwise the agent's file.
    let (agent, overrides, frozen) = match session_id {
        Some(session_id) => {
            let stored = crate::session::composition::load(&state.runtime, session_id).ok();
            let pinned = stored
                .as_ref()
                .filter(|stored| stored.snapshot.is_pinned())
                .and_then(|stored| stored.tool_policy.clone());
            let frozen = pinned.is_some();
            let resolved_agent = match pinned {
                Some(policy) => policy,
                None => agent_policy(state, agent_id, workspace_id)?,
            };
            let overrides = crate::tool_policy::session_overrides(&state.runtime, session_id)
                .map_err(|error| json!({"code":-32001,"message":format!("{error:#}")}))?;
            (resolved_agent, overrides, frozen)
        }
        None => (agent_policy(state, agent_id, workspace_id)?, Default::default(), false),
    };
    let effective = crate::tool_policy::EffectiveToolPolicy {
        agent: agent.clone(),
        overrides,
        note: None,
    };
    let mut groups: Vec<Value> = Vec::new();
    for definition in broker.list() {
        let (group_id, group_kind, group_label) = match (
            definition.connector_id.as_ref(),
            definition.plugin_id.as_ref(),
        ) {
            (Some(connector), _) => (
                format!("connector:{}", connector.as_str()),
                "connector",
                connector.as_str().to_owned(),
            ),
            (None, Some(plugin)) => (
                format!("plugin:{}", plugin.as_str()),
                "plugin",
                plugin.as_str().to_owned(),
            ),
            _ => ("native".to_owned(), "native", "Built-in".to_owned()),
        };
        let tool = json!({
            "name": definition.name,
            "description": definition.description,
            "capability": match definition.capability {
                opencot_tool_broker::ToolCapability::Read => "read",
                opencot_tool_broker::ToolCapability::Write => "write",
                opencot_tool_broker::ToolCapability::Execute => "execute",
                opencot_tool_broker::ToolCapability::Network => "network",
            },
            "allowed": effective.allows(definition.name.as_str()),
            "reason": effective.reason(definition.name.as_str()),
        });
        match groups
            .iter_mut()
            .find(|group| group["id"].as_str() == Some(group_id.as_str()))
        {
            Some(group) => group["tools"]
                .as_array_mut()
                .expect("tools array")
                .push(tool),
            None => groups.push(json!({
                "id": group_id,
                "kind": group_kind,
                "label": group_label,
                "tools": [tool],
            })),
        }
    }
    // Stable order: builtins first, then the rest alphabetically. A catalog that
    // reshuffles between two opens is a catalog nobody can click twice.
    groups.sort_by(|left, right| {
        let rank = |group: &Value| match group["kind"].as_str() {
            Some("native") => 0,
            _ => 1,
        };
        rank(left)
            .cmp(&rank(right))
            .then_with(|| {
                left["label"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["label"].as_str().unwrap_or_default())
            })
    });
    Ok(json!({
        "agentId": agent_id,
        "sessionId": session_id,
        "frozen": frozen,
        "allow": agent.allow,
        "unmatched": crate::tool_policy::unmatched_selectors(
            &agent,
            &broker.list().iter().map(|tool| tool.name.clone()).collect::<Vec<_>>(),
        ),
        "groups": groups,
    }))
}

/// The agent's own list, from its file.
fn agent_policy(
    state: &mut HostState,
    agent_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<crate::tool_policy::AgentToolPolicy, Value> {
    let Some(agent_id) = agent_id else {
        return Ok(crate::tool_policy::AgentToolPolicy::unfiltered());
    };
    // Scoped by workspace when one is named: the same agent id can exist in
    // several projects, and reading the wrong one's `tools:` line would answer
    // for an agent this caller is not looking at.
    let root: Option<String> = match workspace_id {
        Some(workspace_id) => state
            .runtime
            .query_row(
                "SELECT w.root_path FROM agents a JOIN workspaces w ON w.id = a.workspace_id
                 WHERE a.id = ?1 AND a.workspace_id = ?2 LIMIT 1",
                [agent_id, workspace_id],
                |row| row.get(0),
            )
            .ok(),
        None => {
            let mut query = state
                .runtime
                .prepare(
                    "SELECT w.root_path FROM agents a JOIN workspaces w ON w.id=a.workspace_id
                 WHERE a.id=?1 LIMIT 2",
                )
                .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
            let mut roots = query
                .query_map([agent_id], |r| r.get::<_, String>(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
            if roots.len() > 1 {
                return Err(
                    json!({"code":-32602,"message":"ambiguous agentId; workspaceId is required"}),
                );
            }
            roots.pop()
        }
    };
    Ok(match root {
        Some(root) => crate::agents::read_tool_policy(std::path::Path::new(&root), agent_id),
        None => crate::tool_policy::AgentToolPolicy::unfiltered(),
    })
}

fn set_override(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code":-32602,"message":"sessionId is required"}))?;
    let item = params
        .get("item")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| json!({"code":-32602,"message":"item is required"}))?;
    let enabled = params
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| json!({"code":-32602,"message":"enabled must be a boolean"}))?;
    let now = crate::now_ms();
    crate::tool_policy::set_session_override(&state.runtime, session_id, item, enabled, now)
        .map_err(|error| json!({"code":-32001,"message":format!("{error:#}")}))?;
    Ok(json!({ "sessionId": session_id, "item": item, "enabled": enabled }))
}

use rusqlite::OptionalExtension;
