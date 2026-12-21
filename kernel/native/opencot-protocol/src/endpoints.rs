// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Provider / endpoint surface.
//!
//! P0 deliberately does NOT carry credentials or secrets on the wire —
//! only the *policy name* the host used to resolve them. The health
//! fields are observed values, not routing inputs.

use crate::{
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    ids::EndpointId,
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

fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

/// Coarse-grained kind of endpoint. Distinct from [`EndpointCapability`]:
/// the kind tells you *what kind of thing* this is (LLM provider, MCP
/// server, internal tool backend), the capability tells you what
/// operations it exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    LlmProvider,
    McpServer,
    InternalTool,
    ExternalBridge,
}

impl EndpointKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlmProvider => "llm_provider",
            Self::McpServer => "mcp_server",
            Self::InternalTool => "internal_tool",
            Self::ExternalBridge => "external_bridge",
        }
    }
}

/// A specific capability an endpoint exposes (e.g. `chat`, `embeddings`,
/// `stream`). Free-form string so P0 can accept plugin-contributed
/// capabilities without a protocol bump. Validated only for emptiness.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EndpointCapability(String);

impl EndpointCapability {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        if self.0.trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "endpointCapability must not be blank",
            ));
        }
        Ok(())
    }
}

impl From<&str> for EndpointCapability {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for EndpointCapability {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Stable metadata about an endpoint the host has registered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointDescriptor {
    pub endpoint_id: EndpointId,
    pub kind: EndpointKind,
    pub display_name: String,
    /// Logical name of the credential policy the host used (e.g.
    /// `default`, `env:OPENAI_API_KEY`, `vault:work/openai`). The
    /// actual secret NEVER leaves the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_policy: Option<String>,
    pub capabilities: Vec<EndpointCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Plugin contribution that owns this endpoint, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_plugin: Option<crate::ids::PluginId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<crate::ids::PluginGeneration>,
}

impl EndpointDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("endpointId", &self.endpoint_id)?;
        require_text("displayName", &self.display_name)?;
        if let Some(owner) = &self.owner_plugin {
            require_id("ownerPlugin", owner)?;
        }
        if self.owner_plugin.is_some() != self.generation.is_some() {
            return Err(ProtocolError::invalid_request(
                "ownerPlugin and generation must be supplied together",
            ));
        }
        if self.capabilities.is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "endpoint descriptors must declare at least one capability",
                false,
            ));
        }
        for capability in &self.capabilities {
            capability.validate()?;
        }
        if let Some(policy) = &self.credential_policy {
            require_text("credentialPolicy", policy)?;
        }
        Ok(())
    }
}

/// Observed health snapshot for an endpoint. The latency and error rate
/// are NOT routing inputs in P0 — they're surfaced in the UI and used
/// for telemetry only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointHealth {
    pub endpoint_id: EndpointId,
    pub status: EndpointHealthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    /// 0.0..=1.0, observed over the recent sample window. -1 means
    /// "no samples yet".
    #[serde(default)]
    pub error_rate: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub observed_at_ms: i64,
}

impl EndpointHealth {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("endpointId", &self.endpoint_id)?;
        if !(self.error_rate >= 0.0 && self.error_rate <= 1.0) && self.error_rate != -1.0 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "errorRate must be 0.0..=1.0 or -1.0",
                false,
            ));
        }
        if self.observed_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "observedAtMs must not be negative",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointHealthStatus {
    Healthy,
    Degraded,
    Unreachable,
    Disabled,
    Unknown,
}

impl EndpointHealthStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unreachable => "unreachable",
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_requires_capabilities() {
        let descriptor = EndpointDescriptor {
            endpoint_id: EndpointId::from("ep.openai"),
            kind: EndpointKind::LlmProvider,
            display_name: "OpenAI".into(),
            credential_policy: None,
            capabilities: vec![],
            base_url: None,
            owner_plugin: None,
            generation: None,
        };
        assert!(descriptor.validate().is_err());
    }

    #[test]
    fn health_rejects_bad_error_rate() {
        let health = EndpointHealth {
            endpoint_id: EndpointId::from("ep.openai"),
            status: EndpointHealthStatus::Healthy,
            latency_ms: Some(120),
            error_rate: 1.5,
            message: None,
            observed_at_ms: 0,
        };
        assert!(health.validate().is_err());
    }

    #[test]
    fn health_status_wire_shape() {
        let status = EndpointHealthStatus::Unreachable;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"unreachable\"");
    }
}
