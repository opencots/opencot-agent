// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Single `RegistrySnapshot` type. P0 only ships the data shape — there
//! is NO global registry implementation, hashing service or diff engine
//! in this crate. Hosts compose snapshots themselves; the protocol's job
//! is to validate that the snapshot is well-formed before it travels.

use crate::{
    endpoints::EndpointDescriptor,
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    hooks::HookDescriptor,
    intents::IntentDescriptor,
    tools::ToolDescriptor,
    PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

/// A point-in-time view of everything the host has registered. Emitted
/// by `registry.snapshot` and stamped with the protocol version that
/// produced it so consumers can branch on evolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySnapshot {
    /// Unix millis when the snapshot was captured.
    pub capture_time_ms: i64,
    /// The protocol version that produced this snapshot. Hosts MUST set
    /// this to the current `PROTOCOL_VERSION` at capture time.
    pub protocol_version: u32,
    #[serde(default)]
    pub intents: Vec<IntentDescriptor>,
    #[serde(default)]
    pub tools: Vec<ToolDescriptor>,
    #[serde(default)]
    pub endpoints: Vec<EndpointDescriptor>,
    #[serde(default)]
    pub hooks: Vec<HookDescriptor>,
    /// Required nonblank opaque hash, computed by the host. P0 does not
    /// mandate a hashing algorithm.
    pub hash: String,
}

impl RegistrySnapshot {
    pub fn validate(&self) -> ProtocolResult<()> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ProtocolError::new(
                ProtocolErrorCode::ProtocolVersionUnsupported,
                format!("snapshot protocolVersion must equal {}", PROTOCOL_VERSION),
                false,
            ));
        }
        if self.capture_time_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "captureTimeMs must not be negative",
            ));
        }
        require_id("hash", &self.hash)?;

        // Per-collection validation: descriptors and ID uniqueness.
        validate_unique("intents", self.intents.iter().map(|d| d.intent_id.as_str()))?;
        for intent in &self.intents {
            intent.validate()?;
        }

        // Tool names are NOT typed IDs; uniqueness still required for
        // a well-formed snapshot so the UI can index by name.
        validate_unique("tools", self.tools.iter().map(|d| d.name.as_str()))?;
        for tool in &self.tools {
            tool.validate()?;
        }

        validate_unique(
            "endpoints",
            self.endpoints.iter().map(|d| d.endpoint_id.as_str()),
        )?;
        for endpoint in &self.endpoints {
            endpoint.validate()?;
        }

        validate_unique("hooks", self.hooks.iter().map(|d| d.hook_id.as_str()))?;
        for hook in &self.hooks {
            hook.validate()?;
        }

        Ok(())
    }

    /// Convenience constructor used by tests / fixtures. Captures
    /// the time and caller-computed hash, and stamps `protocol_version`.
    pub fn empty(capture_time_ms: i64, hash: impl Into<String>) -> Self {
        Self {
            capture_time_ms,
            protocol_version: PROTOCOL_VERSION,
            intents: Vec::new(),
            tools: Vec::new(),
            endpoints: Vec::new(),
            hooks: Vec::new(),
            hash: hash.into(),
        }
    }
}

/// Helper used by the four collection validators. Returns the first
/// duplicate key found, so the error message names the offending ID.
fn validate_unique<'a, I>(collection: &str, keys: I) -> ProtocolResult<()>
where
    I: IntoIterator<Item = &'a str>,
{
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for key in keys {
        require_id(collection, key)?;
        if !seen.insert(key) {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                format!("{collection} contains duplicate id: {key}"),
                false,
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_must_use_current_protocol_version() {
        let mut snapshot = RegistrySnapshot::empty(0, "snapshot-1");
        snapshot.protocol_version = 1;
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn snapshot_rejects_negative_timestamp() {
        let snapshot = RegistrySnapshot::empty(-1, "snapshot-1");
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn snapshot_rejects_empty_hash() {
        let snapshot = RegistrySnapshot::empty(0, "");
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn snapshot_rejects_duplicate_tool_names() {
        use crate::tools::{ToolAnnotations, ToolDescriptor, ToolSource};
        use serde_json::json;
        let tool = || ToolDescriptor {
            name: "read_file".into(),
            generation: None,
            owner_plugin: None,
            source: ToolSource::Core,
            display_name: "Read".into(),
            description: "Read".into(),
            input_schema: json!({"type": "object"}),
            annotations: ToolAnnotations::default(),
            capabilities: vec![],
        };
        let snapshot = RegistrySnapshot {
            capture_time_ms: 0,
            protocol_version: PROTOCOL_VERSION,
            intents: vec![],
            tools: vec![tool(), tool()],
            endpoints: vec![],
            hooks: vec![],
            hash: "snapshot-1".into(),
        };
        let err = snapshot.validate().unwrap_err();
        assert!(err.message.contains("duplicate"));
    }
}
