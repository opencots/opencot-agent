// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Manifest contract for sandbox plugins.

use crate::definition::{ToolCapability, ToolDefinition};
use crate::error::ToolError;
use opencot_protocol::{Capability, IntentDescriptor, PluginGeneration, PluginId};
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifestFile {
    pub plugin: PluginManifestCore,
    #[serde(default)]
    pub tools: Vec<PluginToolManifest>,
    #[serde(default)]
    pub intents: Vec<PluginIntentManifest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifestCore {
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub opencot_version: Option<VersionReq>,
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub cwd: Option<std::path::PathBuf>,
    #[serde(default)]
    pub plugin_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PluginManifest {
    pub core: PluginManifestCore,
    pub tools: Vec<PluginToolManifest>,
    pub intents: Vec<PluginIntentManifest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginToolManifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub schema_inline: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
    pub capability: String,
    #[serde(default)]
    pub requires_confirmation: bool,
    #[serde(default)]
    pub max_invocations_per_run: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PluginIntentManifest {
    pub id: String,
    pub description: String,
    #[serde(default = "default_loop")]
    pub loop_kind: String,
    #[serde(default)]
    pub tool_allowlist: Vec<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_loop() -> String {
    "ask".to_string()
}

impl PluginManifest {
    pub fn load(path: &Path) -> Result<Self, ToolError> {
        let raw = std::fs::read_to_string(path)?;
        let parsed: PluginManifestFile = toml::from_str(&raw).map_err(|error| {
            ToolError::InvalidArguments(format!("failed to parse {}: {error}", path.display()))
        })?;
        if parsed.plugin.name.trim().is_empty() {
            return Err(ToolError::InvalidArguments(
                "plugin name must not be blank".into(),
            ));
        }
        if parsed.tools.is_empty() && parsed.intents.is_empty() {
            return Err(ToolError::InvalidArguments(
                "plugin must declare a tool or intent".into(),
            ));
        }
        Ok(Self {
            core: parsed.plugin,
            tools: parsed.tools,
            intents: parsed.intents,
        })
    }

    pub fn plugin_id(&self) -> PluginId {
        PluginId::new(
            self.core
                .plugin_id
                .clone()
                .unwrap_or_else(|| self.core.name.clone()),
        )
    }

    pub fn tool_definitions(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
    ) -> Result<Vec<ToolDefinition>, ToolError> {
        self.tools
            .iter()
            .map(|tool| tool.to_definition(plugin_id.clone(), generation))
            .collect()
    }

    pub fn intent_descriptors(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
    ) -> Result<Vec<IntentDescriptor>, ToolError> {
        self.intents
            .iter()
            .map(|intent| intent.to_descriptor(plugin_id.clone(), generation))
            .collect()
    }
}

impl PluginToolManifest {
    fn to_definition(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
    ) -> Result<ToolDefinition, ToolError> {
        let capability = match self.capability.to_ascii_lowercase().as_str() {
            "read" => ToolCapability::Read,
            "write" => ToolCapability::Write,
            "execute" => ToolCapability::Execute,
            "network" => ToolCapability::Network,
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "unsupported tool capability `{other}`"
                )))
            }
        };
        let input_schema = match (&self.schema_inline, &self.input_schema) {
            (Some(inline), None) => serde_json::from_str(inline).map_err(|error| {
                ToolError::InvalidArguments(format!(
                    "tool {} has invalid schema_inline: {error}",
                    self.name
                ))
            })?,
            (None, Some(schema)) => schema.clone(),
            (Some(_), Some(_)) => {
                return Err(ToolError::InvalidArguments(format!(
                    "tool {} declares both schema_inline and input_schema",
                    self.name
                )))
            }
            (None, None) => serde_json::json!({"type": "object"}),
        };
        if !input_schema.is_object() {
            return Err(ToolError::InvalidArguments(format!(
                "tool {} input schema must be an object",
                self.name
            )));
        }
        let mut definition = ToolDefinition::native(
            &self.name,
            if self.description.is_empty() {
                &self.name
            } else {
                &self.description
            },
            input_schema,
            capability,
        )
        .with_plugin(plugin_id, generation)
        .requires_approval(self.requires_confirmation);
        if let Some(max) = self.max_invocations_per_run {
            if max == 0 {
                return Err(ToolError::InvalidArguments(format!(
                    "tool {} max_invocations_per_run must be positive",
                    self.name
                )));
            }
            definition = definition.with_max_invocations_per_run(max);
        }
        Ok(definition)
    }
}

impl PluginIntentManifest {
    fn to_descriptor(
        &self,
        plugin_id: PluginId,
        generation: PluginGeneration,
    ) -> Result<IntentDescriptor, ToolError> {
        if !matches!(self.loop_kind.as_str(), "ask" | "edit" | "agent" | "plan") {
            return Err(ToolError::InvalidArguments(format!(
                "intent {} has unsupported loop `{}`",
                self.id, self.loop_kind
            )));
        }
        let input_schema = self
            .input_schema
            .clone()
            .unwrap_or_else(|| serde_json::json!({"type": "object"}));
        let output_schema = self
            .output_schema
            .clone()
            .unwrap_or_else(|| serde_json::json!({"type": "object"}));
        if !input_schema.is_object() || !output_schema.is_object() {
            return Err(ToolError::InvalidArguments(format!(
                "intent {} schemas must be objects",
                self.id
            )));
        }
        let capabilities = if self.tool_allowlist.is_empty() {
            vec![]
        } else {
            vec![Capability::ToolExecute]
        };
        let descriptor = IntentDescriptor {
            intent_id: self.id.clone().into(),
            owner_plugin: plugin_id,
            generation,
            display_name: self.id.clone(),
            description: self.description.clone(),
            input_schema,
            output_schema,
            tags: self.tags.clone(),
            capabilities,
            ..Default::default()
        };
        descriptor
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        Ok(descriptor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_manifest_tools_and_intents() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("manifest.toml");
        std::fs::write(
            &path,
            r#"
[plugin]
name = "opencot-plugin-jest"
version = "0.1.0"
opencot_version = ">=0.5.0"
executable = "jest-plugin"

[[tools]]
name = "run_jest_tests"
schema_inline = '''{ "type": "object", "properties": { "pattern": {"type": "string"} } }'''
capability = "Execute"

[[intents]]
id = "test.jest"
description = "Run Jest tests"
loop_kind = "agent"
tool_allowlist = ["run_jest_tests", "read_file"]
"#,
        )
        .unwrap();
        let manifest = PluginManifest::load(&path).unwrap();
        assert_eq!(manifest.tools.len(), 1);
        assert_eq!(manifest.intents.len(), 1);
        let tools = manifest
            .tool_definitions(PluginId::new("jest"), PluginGeneration::new(2))
            .unwrap();
        assert_eq!(tools[0].capability, ToolCapability::Execute);
        let intents = manifest
            .intent_descriptors(PluginId::new("jest"), PluginGeneration::new(2))
            .unwrap();
        assert_eq!(intents[0].intent_id.as_str(), "test.jest");
    }

    #[test]
    fn rejects_invalid_capability() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("manifest.toml");
        std::fs::write(
            &path,
            r#"
[plugin]
name = "bad"
version = "0.1.0"
[[tools]]
name = "x"
capability = "Admin"
"#,
        )
        .unwrap();
        let manifest = PluginManifest::load(&path).unwrap();
        assert!(manifest
            .tool_definitions(PluginId::new("bad"), PluginGeneration::new(1))
            .is_err());
    }
}
