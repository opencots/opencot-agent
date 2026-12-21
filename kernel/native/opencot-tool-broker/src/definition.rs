// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::error::ToolError;
use opencot_protocol::{
    capabilities::Capability,
    tools::{ToolAnnotations, ToolDescriptor, ToolSource},
    PluginGeneration, PluginId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ToolCapability {
    Read,
    Write,
    Execute,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequirements {
    pub capabilities: Vec<ToolCapability>,
    /// Per-run execution cap (e.g. for shell tools). `None` means
    /// unlimited; `Some(0)` is reserved for "registered but disabled".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_invocations_per_run: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub capability: ToolCapability,
    pub plugin_id: Option<PluginId>,
    pub generation: Option<PluginGeneration>,
    pub requires_approval: bool,
    pub external: bool,
    /// Connector that owns this tool (`pluginId/serverId`). `Some` marks the
    /// tool as MCP-served, which is what makes the per-run MCP policy able to
    /// filter it; `None` means a native/core or non-connector plugin tool,
    /// which the MCP policy must never restrict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    /// Per-run invocation cap. Enforced by the broker's invocation
    /// counter; `None` means the tool may run unlimited times per run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_invocations_per_run: Option<u32>,
    /// MCP `readOnlyHint` as declared by the connector. `Some(false)` means a
    /// write tool: if its outcome is unknown the broker must not retry it,
    /// because a second attempt could execute the same write twice. `None`
    /// means the connector did not say, so retry safety stays unknowable and
    /// callers keep their previous behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// Dispatch capability for the process that served this tool.
    ///
    /// Deliberately `skip`ped on the wire: the tool catalog is rendered in the
    /// UI, and this is the token the plugin bridge uses to pick which mounted
    /// process may answer. Carrying it on the definition (rather than only in
    /// the gateway's registration record) is what lets a host-side invocation
    /// reach the right process — without it the bridge refuses the call with
    /// "plugin identity is required", which is what happened to every MCP tool
    /// invoked from an agent run.
    #[serde(skip, default)]
    pub mount_token: Option<String>,
}

impl ToolDefinition {
    /// True when this tool is served by an MCP connector and is therefore
    /// subject to the run's `McpRunPolicy`.
    pub fn is_connector_tool(&self) -> bool {
        self.connector_id.is_some()
    }

    pub fn try_from_descriptor(descriptor: ToolDescriptor) -> Result<Self, ToolError> {
        descriptor
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let capability = match descriptor.capabilities.as_slice() {
            [Capability::ResourceRead] => ToolCapability::Read,
            [Capability::ResourceWrite] => ToolCapability::Write,
            [Capability::ToolExecute] => ToolCapability::Execute,
            [Capability::NetworkEgress] => ToolCapability::Network,
            _ => {
                return Err(ToolError::InvalidArguments(
                    "tool descriptor must declare exactly one supported capability".into(),
                ))
            }
        };
        // M1: preserve `max_invocations_per_run` so the broker can enforce
        // per-run caps. `destructive`, `idempotent`, `requires_workspace`
        // remain drop-on-arrival — they are advisory metadata that P0
        // brokers don't act on yet (spec §4.4).
        if descriptor.display_name != descriptor.name
            || descriptor.annotations.read_only != (capability == ToolCapability::Read)
            || descriptor.annotations.destructive
            || descriptor.annotations.idempotent
            || descriptor.annotations.requires_workspace
        {
            return Err(ToolError::InvalidArguments(
                "tool descriptor contains metadata the legacy broker cannot preserve".into(),
            ));
        }
        if descriptor
            .annotations
            .max_invocations_per_run
            .is_some_and(|max| max == 0)
        {
            return Err(ToolError::InvalidArguments(
                "tool descriptor max_invocations_per_run must be positive when set".into(),
            ));
        }
        Ok(Self {
            name: descriptor.name,
            description: descriptor.description,
            input_schema: descriptor.input_schema,
            capability,
            plugin_id: descriptor.owner_plugin,
            generation: descriptor.generation,
            requires_approval: descriptor.annotations.requires_confirmation,
            external: descriptor.source == ToolSource::External,
            connector_id: None,
            max_invocations_per_run: descriptor.annotations.max_invocations_per_run,
            // The descriptor's `read_only` mirrors `capability`; the explicit
            // three-state hint is only available through connector
            // registration, so it stays unknown here.
            read_only_hint: None,
            // Not part of a descriptor: the token is assigned by the gateway
            // that mounted the process (see `with_mount_token`).
            mount_token: None,
        })
    }

    pub fn to_descriptor(&self) -> Result<ToolDescriptor, ToolError> {
        let source = if self.external {
            ToolSource::External
        } else if self.plugin_id.is_some() {
            ToolSource::Plugin
        } else {
            ToolSource::Core
        };
        let capability = match self.capability {
            ToolCapability::Read => Capability::ResourceRead,
            ToolCapability::Write => Capability::ResourceWrite,
            ToolCapability::Execute => Capability::ToolExecute,
            ToolCapability::Network => Capability::NetworkEgress,
        };
        let descriptor = ToolDescriptor {
            name: self.name.clone(),
            generation: self.generation,
            owner_plugin: self.plugin_id.clone(),
            source,
            display_name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            annotations: ToolAnnotations {
                read_only: self.capability == ToolCapability::Read,
                requires_confirmation: self.requires_approval,
                max_invocations_per_run: self.max_invocations_per_run,
                ..Default::default()
            },
            capabilities: vec![capability],
        };
        descriptor
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        Ok(descriptor)
    }

    pub fn requirements(&self) -> ToolRequirements {
        ToolRequirements {
            capabilities: vec![self.capability],
            max_invocations_per_run: self.max_invocations_per_run,
        }
    }

    pub fn native(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        capability: ToolCapability,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            capability,
            plugin_id: None,
            generation: None,
            requires_approval: false,
            external: false,
            connector_id: None,
            max_invocations_per_run: None,
            read_only_hint: None,
            mount_token: None,
        }
    }
    pub fn external(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        capability: ToolCapability,
    ) -> Self {
        Self {
            external: true,
            ..Self::native(name, description, input_schema, capability)
        }
    }
    /// Mark this tool as served by an MCP connector. This is the only signal
    /// the run-scoped MCP policy keys on, so it must be set exactly when the
    /// tool is dispatched over the external connector bridge.
    pub fn with_connector(mut self, connector_id: impl Into<String>) -> Self {
        self.connector_id = Some(connector_id.into());
        self
    }
    pub fn with_plugin(mut self, plugin_id: PluginId, generation: PluginGeneration) -> Self {
        self.plugin_id = Some(plugin_id);
        self.generation = Some(generation);
        self
    }
    pub fn requires_approval(mut self, value: bool) -> Self {
        self.requires_approval = value;
        self
    }
    pub fn with_max_invocations_per_run(mut self, max: u32) -> Self {
        self.max_invocations_per_run = Some(max);
        self
    }
    /// Records the connector's `readOnlyHint`. `None` is preserved as unknown
    /// rather than coerced to `false`, so "not declared" and "declared write"
    /// stay distinguishable downstream.
    pub fn with_read_only_hint(mut self, hint: Option<bool>) -> Self {
        self.read_only_hint = hint;
        self
    }
    /// The mount token this tool's process was registered with. See the field
    /// docs on [`ToolDefinition::mount_token`].
    pub fn with_mount_token(mut self, mount_token: impl Into<String>) -> Self {
        self.mount_token = Some(mount_token.into());
        self
    }
}
