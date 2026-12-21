// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

mod authorization;
pub mod catalog;
mod contributions;
mod events;
mod generations;
pub mod intent_handler;
pub mod process_registry;
pub mod router;
#[cfg(test)]
mod tests;
pub mod trust;

pub use contributions::{PluginConnectorRegistration, PluginToolRegistration};

use anyhow::{anyhow, Result};
use opencot_protocol::plugin_packages::PluginTrust;
use opencot_protocol::{PluginGeneration, PluginId, TrustLevel, TrustPolicy};
use opencot_tool_broker::{ToolBroker, ToolCapability, ToolDefinition};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

struct PreparedPersistedTool {
    input: PluginToolRegistration,
    value: Value,
    actual_trust: TrustLevel,
}

#[derive(Clone)]
pub struct PluginGateway {
    broker: Arc<ToolBroker>,
    trust_policy: TrustPolicy,
    mutation: Arc<Mutex<()>>,
    generations: Arc<RwLock<HashMap<String, generations::GenerationRecord>>>,
    connectors: Arc<RwLock<HashMap<String, PluginConnectorRegistration>>>,
    tool_connectors: Arc<RwLock<HashMap<String, String>>>,
    tool_definitions: Arc<RwLock<HashMap<String, (PluginId, ToolDefinition)>>>,
}

impl PluginGateway {
    pub fn new(broker: Arc<ToolBroker>, trust_policy: TrustPolicy) -> Self {
        Self {
            broker,
            trust_policy,
            mutation: Arc::new(Mutex::new(())),
            generations: Arc::new(RwLock::new(HashMap::new())),
            connectors: Arc::new(RwLock::new(HashMap::new())),
            tool_connectors: Arc::new(RwLock::new(HashMap::new())),
            tool_definitions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Production registration resolves persisted trust before touching broker state.
    pub fn register_persisted_tool(
        &self,
        state: &crate::adapters::SharedHostState,
        input: PluginToolRegistration,
    ) -> Result<Value> {
        let prepared = self.prepare_persisted_tool(state, input)?;
        self.publish_persisted_tool(state, prepared)
    }

    fn prepare_persisted_tool(
        &self,
        state: &crate::adapters::SharedHostState,
        input: PluginToolRegistration,
    ) -> Result<PreparedPersistedTool> {
        authorization::validate(&input)?;
        let value = serde_json::to_value(&input)?;
        let actual_trust = {
            let state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            catalog::tool_contribution_trust(&state, &value)?
        };
        trust::authorize_tool_contribution(&self.trust_policy, actual_trust)?;
        Ok(PreparedPersistedTool {
            input,
            value,
            actual_trust,
        })
    }

    fn publish_persisted_tool(
        &self,
        state: &crate::adapters::SharedHostState,
        prepared: PreparedPersistedTool,
    ) -> Result<Value> {
        // Lock order: gateway mutation -> broker generation/tools -> database.
        // No database guard is held while entering the broker or gateway maps.
        self.register_tool_with_commit(prepared.input, prepared.actual_trust, || {
            let state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            let transaction = state.runtime.unchecked_transaction()?;
            catalog::tool_upsert_with_policy(&state, &prepared.value, &self.trust_policy)?;
            transaction.commit()?;
            Ok(())
        })
    }

    pub fn register_tool(
        &self,
        input: PluginToolRegistration,
        actual_trust: TrustLevel,
    ) -> Result<Value> {
        self.register_tool_with_commit(input, actual_trust, || Ok(()))
    }

    fn register_tool_with_commit(
        &self,
        input: PluginToolRegistration,
        actual_trust: TrustLevel,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<Value> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        authorization::validate(&input)?;
        trust::authorize_tool_contribution(&self.trust_policy, actual_trust)?;
        let capability = parse_capability(&input.capability)?;
        let id = PluginId::new(&input.plugin_id);
        self.check_generation(
            &id,
            input.connector_id.as_deref(),
            input.generation,
            &input.mount_token,
        )?;
        if let Some(connector_id) = input.connector_id.as_deref() {
            let connectors = self.connectors.read().unwrap();
            let connector = connectors
                .get(connector_id)
                .ok_or_else(|| anyhow!("connector not registered: {connector_id}"))?;
            if connector.plugin_id != input.plugin_id || connector.package_id != input.package_id {
                return Err(anyhow!("connector identity does not match plugin package"));
            }
        }
        if self
            .broker
            .list()
            .iter()
            .any(|tool| tool.name == input.tool_name)
        {
            return Err(anyhow!("duplicate tool: {}", input.tool_name));
        }
        let definition = ToolDefinition::external(
            input.tool_name.clone(),
            input.description.clone(),
            input.input_schema.clone(),
            capability,
        )
        .requires_approval(input.requires_approval);
        // A connector id is what makes this tool subject to the run's MCP
        // policy downstream. Only MCP registrations carry one.
        let definition = match input.connector_id.as_deref() {
            Some(connector_id) => definition.with_connector(connector_id),
            None => definition,
        };
        // The read-only hint rides on the per-tool definition, which is the
        // record this gateway already keeps for `(connectorId, toolName)`;
        // it reaches the external executor via `ToolDefinitionRef`.
        let definition = definition.with_read_only_hint(input.read_only_hint);
        // The mount token has to ride along too. Without it a host-side
        // invocation reaches the plugin bridge with no identity for the process
        // that owns the tool, and every MCP tool called from an agent run fails
        // with "plugin identity is required" — the tool is visible, the call is
        // authorized, and the dispatch still has nowhere to go.
        let definition = definition.with_mount_token(input.mount_token.clone());
        // Query broker directly for existing tools of this plugin.
        let existing = self
            .broker
            .list()
            .into_iter()
            .filter(|tool| tool.plugin_id.as_ref() == Some(&id))
            .collect::<Vec<_>>();
        if existing.iter().any(|tool| tool.name == input.tool_name) {
            return Err(anyhow!("duplicate tool: {}", input.tool_name));
        }
        let mut all = existing;
        all.push(definition);
        self.broker.plugins.register_with_commit(
            id.clone(),
            PluginGeneration::new(input.generation),
            all,
            commit,
        )?;
        if let Some(connector_id) = input.connector_id.as_deref() {
            self.tool_connectors
                .write()
                .unwrap()
                .insert(input.tool_name.clone(), connector_id.to_owned());
        }
        self.generations.write().unwrap().insert(
            generation_key(&id, input.connector_id.as_deref()),
            generations::GenerationRecord {
                generation: PluginGeneration::new(input.generation),
                mount_token: input.mount_token.clone(),
                active: true,
            },
        );
        Ok(
            json!({"registered": true, "toolName": input.tool_name, "pluginId": input.plugin_id, "generation": input.generation, "mountToken": input.mount_token}),
        )
    }

    pub fn register_connector(&self, input: PluginConnectorRegistration) -> Result<Value> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        authorization::validate_connector(&input)?;
        let id = PluginId::new(&input.plugin_id);
        self.check_generation(
            &id,
            Some(&input.connector_id),
            input.generation,
            &input.mount_token,
        )?;
        self.generations.write().unwrap().insert(
            generation_key(&id, Some(&input.connector_id)),
            generations::GenerationRecord {
                generation: PluginGeneration::new(input.generation),
                mount_token: input.mount_token.clone(),
                active: input.status != "stopped",
            },
        );
        self.connectors
            .write()
            .unwrap()
            .insert(input.connector_id.clone(), input.clone());
        Ok(json!({"registered": true, "connector": input}))
    }

    pub fn connector_status(
        &self,
        connector_id: &str,
        status: &str,
        generation: u64,
        mount_token: &str,
        last_error: Option<String>,
    ) -> Result<Value> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        let mut connectors = self.connectors.write().unwrap();
        let connector = connectors
            .get_mut(connector_id)
            .ok_or_else(|| anyhow!("connector not found: {connector_id}"))?;
        let plugin = PluginId::new(&connector.plugin_id);
        if status == "stopped" {
            let records = self.generations.read().unwrap();
            let record = records
                .get(&generation_key(&plugin, Some(connector_id)))
                .ok_or_else(|| anyhow!("plugin generation is unknown: {}", connector.plugin_id))?;
            if record.generation.value() != generation {
                return Err(anyhow!("GENERATION_STALE: {}", connector.plugin_id));
            }
            if record.mount_token != mount_token {
                return Err(anyhow!("MOUNT_STALE: {}", connector.plugin_id));
            }
        } else {
            self.check_generation(&plugin, Some(connector_id), generation, mount_token)?;
        }
        if !matches!(status, "starting" | "ready" | "failed" | "stopped") {
            return Err(anyhow!("invalid connector status"));
        }
        connector.status = status.to_owned();
        connector.last_error = last_error;
        if status == "stopped" {
            if let Some(record) = self
                .generations
                .write()
                .unwrap()
                .get_mut(&generation_key(&plugin, Some(connector_id)))
            {
                record.active = false;
            }
            let owned_tools = self
                .tool_connectors
                .read()
                .unwrap()
                .iter()
                .filter(|(_, connector)| connector == &connector_id)
                .map(|(tool, _)| tool.clone())
                .collect::<Vec<_>>();
            for tool_name in owned_tools {
                self.broker.unregister_plugin_tool(&tool_name);
                self.tool_connectors.write().unwrap().remove(&tool_name);
                self.tool_definitions.write().unwrap().remove(&tool_name);
            }
        }
        Ok(json!({"connectorId": connector_id, "status": status, "generation": generation}))
    }

    pub fn connectors(&self) -> Value {
        serde_json::to_value(self.connectors.read().unwrap().values().collect::<Vec<_>>())
            .unwrap_or_else(|_| json!([]))
    }

    fn check_generation(
        &self,
        id: &PluginId,
        connector_id: Option<&str>,
        generation: u64,
        mount_token: &str,
    ) -> Result<()> {
        if let Some(record) = self
            .generations
            .read()
            .unwrap()
            .get(&generation_key(id, connector_id))
        {
            if generation < record.generation.value() {
                return Err(anyhow!("GENERATION_STALE: {}", id.as_str()));
            }
            if generation == record.generation.value() && record.mount_token != mount_token {
                return Err(anyhow!("MOUNT_STALE: {}", id.as_str()));
            }
            if !record.active && generation == record.generation.value() {
                return Err(anyhow!("GENERATION_STOPPED: {}", id.as_str()));
            }
        }
        Ok(())
    }

    pub fn unregister(&self, plugin_id: &str, generation: u64, mount_token: &str) -> Result<Value> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        let id = PluginId::new(plugin_id);
        let connector_id = None;
        let mut records = self.generations.write().unwrap();
        let Some(record) = records.get_mut(&generation_key(&id, connector_id)) else {
            return Ok(json!({"unregistered": false}));
        };
        if record.generation.value() != generation {
            return Err(anyhow!("GENERATION_STALE: {plugin_id}"));
        }
        if record.mount_token != mount_token {
            return Err(anyhow!("MOUNT_STALE: {plugin_id}"));
        }
        if !record.active {
            return Ok(json!({"unregistered": false}));
        }
        self.broker.unregister_plugin(&id, record.generation)?;
        self.tool_definitions
            .write()
            .unwrap()
            .retain(|_, (plugin, _)| *plugin != id);
        self.tool_connectors
            .write()
            .unwrap()
            .retain(|tool, _| {
                self.broker.get(tool).is_some()
                    && self.tool_definitions.read().unwrap().contains_key(tool)
            });
        record.active = false;
        Ok(json!({"unregistered": true, "pluginId": plugin_id, "generation": generation}))
    }

    pub fn unregister_tool(
        &self,
        plugin_id: &str,
        connector_id: Option<&str>,
        generation: u64,
        mount_token: &str,
        tool_name: &str,
    ) -> Result<Value> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        let id = PluginId::new(plugin_id);
        let records = self.generations.read().unwrap();
        let record = records
            .get(&generation_key(&id, connector_id))
            .ok_or_else(|| anyhow!("plugin generation is unknown: {plugin_id}"))?;
        if record.generation.value() != generation {
            return Err(anyhow!("GENERATION_STALE: {plugin_id}"));
        }
        if record.mount_token != mount_token {
            return Err(anyhow!("MOUNT_STALE: {plugin_id}"));
        }
        if !record.active {
            return Ok(json!({"unregistered": false, "toolName": tool_name}));
        }
        let owned = self
            .broker
            .list()
            .iter()
            .any(|tool| tool.name == tool_name && tool.plugin_id.as_ref() == Some(&id));
        let connector_owned = connector_id.is_none()
            || self
                .tool_connectors
                .read()
                .unwrap()
                .get(tool_name)
                .map(String::as_str)
                == connector_id;
        let removed = owned && connector_owned && self.broker.unregister(tool_name).is_some();
        if removed {
            drop(records);
            self.tool_connectors.write().unwrap().remove(tool_name);
        }
        Ok(
            json!({"unregistered": removed, "toolName": tool_name, "pluginId": plugin_id, "generation": generation}),
        )
    }

    /// Reconcile in-memory broker publication with the durable package record.
    /// Disabling a package, lowering its trust below policy, or moving it to a
    /// new generation fences every already-published tool before snapshots or
    /// invocations can observe stale definitions.
    pub fn reconcile_catalog_package(
        &self,
        state: &crate::adapters::SharedHostState,
        plugin_id: &str,
    ) -> Result<()> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        // Read the copy that is actually enabled, not "a row for this plugin
        // id". Several versions can be installed and exactly one is enabled
        // (`idx_plugin_packages_one_enabled`), and the generation this
        // reconciles against is that copy's. Reading an arbitrary row would
        // compare the live fence against a retired version's number and
        // revoke a healthy plugin.
        //
        // `None` — no enabled copy, or none at all — is a legitimate answer
        // here rather than an error: the reconciliation below turns it into
        // "revoke", which is the correct outcome for a plugin that is not
        // running.
        let persisted: Option<(bool, u64, String)> = {
            use rusqlite::OptionalExtension;
            let state = state.lock().map_err(|_| anyhow!("host state poisoned"))?;
            state
                .runtime
                .query_row(
                    "SELECT enabled,generation,trust FROM plugin_packages
                     WHERE plugin_id=?1 AND enabled=1
                     ORDER BY version DESC LIMIT 1",
                    [plugin_id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)? != 0,
                            row.get::<_, i64>(1)? as u64,
                            row.get(2)?,
                        ))
                    },
                )
                .optional()?
        };
        let (enabled, persisted_generation, trust) = match persisted {
            Some(row) => row,
            None => (false, 0, String::new()),
        };
        // Parsed through the registry's own vocabulary, not `parse_trust`
        // directly: that function predates `unknown` and treats a column
        // holding it as an error, which would collapse "not yet judged" into
        // "judged and refused". Both refuse to run, so the outcome matches, but
        // the code would be lying about why.
        let trust_allowed = PluginTrust::from_legacy(&trust)
            .and_then(|value| value.level())
            .and_then(|level| trust::authorize_tool_contribution(&self.trust_policy, level).ok())
            .is_some();
        let id = PluginId::new(plugin_id);
        let generations = self.generations.read().unwrap();
        let active_generation = generations
            .iter()
            .filter(|(key, record)| {
                key.starts_with(&format!("{}\u{1f}", plugin_id)) && record.active
            })
            .map(|(_, record)| record.generation.value())
            .max();
        let stale_or_forbidden =
            !enabled || !trust_allowed || active_generation != Some(persisted_generation);
        drop(generations);
        if !stale_or_forbidden {
            return Ok(());
        }
        self.revoke_plugin_locked(&id, plugin_id)?;
        Ok(())
    }

    /// Remove all broker definitions owned by a plugin immediately. This is
    /// used before durable package deletion, where reconciliation has no row
    /// left to inspect.
    pub fn revoke_plugin(&self, plugin_id: &str) -> Result<()> {
        let _mutation = self
            .mutation
            .lock()
            .map_err(|_| anyhow!("plugin gateway poisoned"))?;
        self.revoke_plugin_locked(&PluginId::new(plugin_id), plugin_id)
    }

    fn revoke_plugin_locked(&self, id: &PluginId, plugin_id: &str) -> Result<()> {
        let generations = self.generations.read().unwrap();
        let active_generation = generations
            .iter()
            .filter(|(key, record)| {
                key.starts_with(&format!("{}\u{1f}", plugin_id)) && record.active
            })
            .map(|(_, record)| record.generation.value())
            .max();
        drop(generations);
        if let Some(generation) = active_generation {
            self.broker
                .unregister_plugin(id, PluginGeneration::new(generation))
                .map_err(|error| anyhow!(error.to_string()))?;
        }
        self.tool_definitions
            .write()
            .unwrap()
            .retain(|_, (plugin, _)| *plugin != *id);
        self.tool_connectors
            .write()
            .unwrap()
            .retain(|tool, _| {
                self.broker.get(tool).is_some()
                    && self.tool_definitions.read().unwrap().contains_key(tool)
            });
        self.generations
            .write()
            .unwrap()
            .iter_mut()
            .filter(|(key, _)| key.starts_with(&format!("{}\u{1f}", plugin_id)))
            .for_each(|(_, record)| record.active = false);
        Ok(())
    }

    pub fn list(&self) -> Value {
        serde_json::to_value(self.broker.list()).unwrap_or_else(|_| json!([]))
    }
}

fn generation_key(plugin_id: &PluginId, connector_id: Option<&str>) -> String {
    format!(
        "{}\u{1f}{}",
        plugin_id.as_str(),
        connector_id.unwrap_or("plugin")
    )
}

fn parse_capability(value: &str) -> Result<ToolCapability> {
    match value {
        "read" => Ok(ToolCapability::Read),
        "write" => Ok(ToolCapability::Write),
        "execute" => Ok(ToolCapability::Execute),
        "network" => Ok(ToolCapability::Network),
        other => Err(anyhow!("unknown tool capability: {other}")),
    }
}
