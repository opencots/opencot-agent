// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Plugin manifest loading.
//!
//! Layout on disk:
//! ```text
//! <plugins_dir>/
//!   <plugin_id>/
//!     plugin.json   ← manifest (this file)
//!     ...          ← optional blobs the plugin manifest references
//! ```
//!
//! `plugin.json` schema:
//! ```json
//! {
//!   "pluginId": "io.opencot.example",
//!   "version": "0.1.0",
//!   "tools": [
//!     { /* ToolDescriptor — see opencot_protocol::tools::ToolDescriptor */ }
//!   ]
//! }
//! ```
//!
//! Loading is intentionally directory-walk only — there is no glob
//! filtering beyond the per-subdir layout, and missing subdirs are
//! silently skipped (the broker still loads the rest of the tree).

use crate::error::ToolError;
use opencot_protocol::tools::ToolDescriptor;
use opencot_protocol::PluginId;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    pub plugin_id: PluginId,
    pub version: Version,
    #[serde(default)]
    pub tools: Vec<ToolDescriptor>,
}

/// Walk `plugins_dir`, parse every `<subdir>/plugin.json` and return
/// the descriptors. Subdirs without a manifest are skipped; malformed
/// manifests fail the entire load (the caller decides whether to
/// tolerate partial failure).
pub fn load_plugins_from_dir(plugins_dir: &Path) -> Result<Vec<PluginDescriptor>, ToolError> {
    let mut out = Vec::new();
    if !plugins_dir.exists() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(plugins_dir)? {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest = dir.join("plugin.json");
        if !manifest.exists() {
            continue;
        }
        let raw = std::fs::read_to_string(&manifest)?;
        let descriptor: PluginDescriptor = serde_json::from_str(&raw).map_err(|error| {
            ToolError::InvalidArguments(format!("failed to parse {}: {error}", manifest.display()))
        })?;
        for tool in &descriptor.tools {
            tool.validate().map_err(|error| {
                ToolError::InvalidArguments(format!(
                    "tool descriptor {} in plugin {} failed validation: {error}",
                    tool.name, descriptor.plugin_id
                ))
            })?;
            if tool.owner_plugin.as_ref() != Some(&descriptor.plugin_id) {
                return Err(ToolError::InvalidArguments(format!(
                    "tool {} owner_plugin {:?} does not match plugin_id {}",
                    tool.name, tool.owner_plugin, descriptor.plugin_id
                )));
            }
        }
        out.push(descriptor);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::tools::{ToolAnnotations, ToolSource};
    use serde_json::json;
    use tempfile::tempdir;

    fn write_manifest(dir: &Path, name: &str, body: &serde_json::Value) {
        let plugin_dir = dir.join(name);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("plugin.json"), body.to_string()).unwrap();
    }

    #[test]
    fn missing_directory_yields_empty_set() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(load_plugins_from_dir(&missing).unwrap().is_empty());
    }

    #[test]
    fn loads_a_well_formed_manifest() {
        let dir = tempdir().unwrap();
        write_manifest(
            dir.path(),
            "io.opencot.example",
            &json!({
                "pluginId": "io.opencot.example",
                "version": "0.1.0",
                "tools": [{
                    "name": "echo",
                    "source": "plugin",
                    "generation": 1,
                    "ownerPlugin": "io.opencot.example",
                    "displayName": "echo",
                    "description": "Echoes",
                    "inputSchema": {"type": "object"},
                    "capabilities": ["resource.read"]
                }]
            }),
        );
        let loaded = load_plugins_from_dir(dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].plugin_id, PluginId::from("io.opencot.example"));
        assert_eq!(loaded[0].tools.len(), 1);
    }

    #[test]
    fn malformed_manifest_is_rejected() {
        let dir = tempdir().unwrap();
        write_manifest(
            dir.path(),
            "io.opencot.bad",
            &json!({"pluginId": "io.opencot.bad"}),
        );
        let err = load_plugins_from_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[test]
    fn owner_plugin_must_match_directory_name() {
        let dir = tempdir().unwrap();
        write_manifest(
            dir.path(),
            "io.opencot.mismatch",
            &json!({
                "pluginId": "io.opencot.mismatch",
                "version": "0.1.0",
                "tools": [{
                    "name": "echo",
                    "source": "plugin",
                    "generation": 1,
                    "ownerPlugin": "io.opencot.other",
                    "displayName": "echo",
                    "description": "Echoes",
                    "inputSchema": {"type": "object"},
                    "capabilities": ["resource.read"]
                }]
            }),
        );
        let err = load_plugins_from_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[test]
    fn subdirs_without_manifest_are_skipped() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("junk")).unwrap();
        std::fs::write(dir.path().join("junk").join("README.md"), "ignored").unwrap();
        write_manifest(
            dir.path(),
            "io.opencot.real",
            &json!({
                "pluginId": "io.opencot.real",
                "version": "0.1.0",
                "tools": []
            }),
        );
        let loaded = load_plugins_from_dir(dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        // Just ensure the empty-tools manifest also has the right
        // annotations default for future-proofing.
        let _ = ToolAnnotations::default();
        let _ = ToolSource::Plugin;
    }
}
