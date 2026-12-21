// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Chat-runtime snapshot types — distinct from `requests.rs`, which holds
//! the wire payloads. These types describe *what a chat session is*
//! rather than *what is on the wire right now*.
//!
//! P0 deliberately omits `SamplingPolicy`: the spec reserves it for P2
//! and adding it now would require a protocol bump later anyway (spec
//! §4.6).

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{ConversationId, EndpointId, PluginId, RunId},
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

/// A point-in-time snapshot of the model + endpoint the chat session
/// is bound to. The plugin generation on the snapshot lets the UI warn
/// when an admin swaps the model out from under an active conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatModelSnapshot {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointId>,
    /// Plugin that contributed this model binding (when applicable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_plugin: Option<PluginId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<crate::ids::PluginGeneration>,
    /// Unix millis when this binding was installed.
    pub installed_at_ms: i64,
}

impl ChatModelSnapshot {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("provider", &self.provider)?;
        require_text("model", &self.model)?;
        if let Some(endpoint) = &self.endpoint {
            require_id("endpoint", endpoint)?;
        }
        if let Some(owner) = &self.owner_plugin {
            require_id("ownerPlugin", owner)?;
        }
        if self.installed_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "installedAtMs must not be negative",
            ));
        }
        Ok(())
    }
}

/// Coarse-grained token estimate used by the UI to display "X of Y" and
/// decide when to summarize. NOT a billing source of truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenEstimate {
    pub tokens: u32,
    pub context_window: u32,
}

impl TokenEstimate {
    pub fn validate(&self) -> ProtocolResult<()> {
        if self.tokens > self.context_window {
            return Err(ProtocolError::invalid_request(
                "tokens must not exceed contextWindow",
            ));
        }
        Ok(())
    }

    pub fn utilization(&self) -> f32 {
        if self.context_window == 0 {
            0.0
        } else {
            self.tokens as f32 / self.context_window as f32
        }
    }
}

/// A named slice of context the host has assembled for a chat session.
/// The UI uses these to show "memory", "files", "tools", etc. as
/// collapsible panels. `kind` is a free-form slug so P0 can add new
/// slices without a protocol bump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatContextSlice {
    pub kind: String,
    pub display_name: String,
    #[serde(default)]
    pub tokens: u32,
    /// Free-form content summary; the full body lives in the host's
    /// storage, not on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl ChatContextSlice {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("kind", &self.kind)?;
        require_text("displayName", &self.display_name)
    }
}

/// Description of a single chat session. Distinct from the in-flight
/// `ChatRequest` / `ChatResponse`: this is the long-lived identity the
/// sidebar lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSessionDescriptor {
    pub conversation_id: ConversationId,
    pub display_name: String,
    pub model: ChatModelSnapshot,
    pub created_at_ms: i64,
    pub last_active_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<RunId>,
    /// Concurrency hint: number of runs the session is currently
    /// juggling. Mostly surfaces in UI as "X parallel branches".
    #[serde(default)]
    pub in_flight_runs: u32,
}

impl ChatSessionDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("conversationId", &self.conversation_id)?;
        require_text("displayName", &self.display_name)?;
        self.model.validate()?;
        if self.created_at_ms < 0 || self.last_active_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "timestamps must not be negative",
            ));
        }
        if let Some(run) = &self.active_run {
            require_id("activeRun", run)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_estimate_rejects_overflow() {
        let estimate = TokenEstimate {
            tokens: 100,
            context_window: 50,
        };
        assert!(estimate.validate().is_err());
    }

    #[test]
    fn session_descriptor_validates_timestamps() {
        let descriptor = ChatSessionDescriptor {
            conversation_id: ConversationId::from("conv-1"),
            display_name: "Demo".into(),
            model: ChatModelSnapshot {
                provider: "openai".into(),
                model: "gpt-5".into(),
                endpoint: None,
                owner_plugin: None,
                generation: None,
                installed_at_ms: 0,
            },
            created_at_ms: -1,
            last_active_at_ms: 0,
            active_run: None,
            in_flight_runs: 0,
        };
        assert!(descriptor.validate().is_err());
    }

    #[test]
    fn context_slice_requires_kind() {
        let slice = ChatContextSlice {
            kind: "".into(),
            display_name: "Memory".into(),
            tokens: 0,
            summary: None,
        };
        assert!(slice.validate().is_err());
    }
}
