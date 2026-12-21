// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Hook surface — descriptors, invocations, results.
//!
//! P0 ships exactly three stages (spec §4.7): `PrePrompt`,
//! `PostResponse`, `PostTool`. `PreCompaction` is intentionally NOT in
//! the enum — no P0 emitter exists for it.

use crate::{
    capabilities::Capability,
    errors::{ProtocolError, ProtocolResult},
    ids::{ConversationId, HookId, PluginGeneration, PluginId, RunId, ToolInvocationId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// When a hook fires. Snake-cased on the wire. PreCompaction is *not*
/// included in P0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookStage {
    PrePrompt,
    PostResponse,
    PostTool,
}

impl HookStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PrePrompt => "pre_prompt",
            Self::PostResponse => "post_response",
            Self::PostTool => "post_tool",
        }
    }
}

/// Static metadata describing a single hook contribution. Mirrors the
/// shape of [`crate::intents::IntentDescriptor`] but for hooks: no JSON
/// schemas here because hooks are callbacks, not user-callable intents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDescriptor {
    pub hook_id: HookId,
    pub stage: HookStage,
    pub owner_plugin: PluginId,
    pub generation: PluginGeneration,
    pub display_name: String,
    pub description: String,
    /// What the hook expects as input. `Value` so the host can pass
    /// through plugin-defined shapes without a protocol bump.
    pub input_schema: Value,
    /// What the hook produces. Same rule.
    pub output_schema: Value,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

impl HookDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("hookId", &self.hook_id)?;
        require_id("ownerPlugin", &self.owner_plugin)?;
        require_text("displayName", &self.display_name)?;
        require_text("description", &self.description)?;
        if !self.input_schema.is_object() {
            return Err(ProtocolError::invalid_request(
                "inputSchema must be a JSON object",
            ));
        }
        if !self.output_schema.is_object() {
            return Err(ProtocolError::invalid_request(
                "outputSchema must be a JSON object",
            ));
        }
        for capability in &self.capabilities {
            capability.validate()?;
        }
        Ok(())
    }
}

/// Policy attached to a hook descriptor. Spec §4.7 insists on the
/// real name `HookPolicy` — the `Placeholder` name from earlier drafts
/// is NOT in the public API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    content = "details"
)]
pub enum HookPolicy {
    /// Always run, fail closed if the hook errors out.
    Required,
    /// Always run, but a hook failure is logged and the run continues.
    BestEffort,
    /// Only run if the user explicitly opted in via the settings UI.
    OptIn { opt_in_key: String },
    /// Run only when a specific capability is present on the run.
    Conditional { capability: String },
}

impl HookPolicy {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::OptIn { opt_in_key } => require_text("optInKey", opt_in_key),
            Self::Conditional { capability } => require_text("capability", capability),
            Self::Required | Self::BestEffort => Ok(()),
        }
    }
}

/// A specific invocation. The host fills in `trigger` so the hook
/// implementation can log / branch on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInvocation {
    pub hook_id: HookId,
    pub run_id: RunId,
    pub conversation_id: ConversationId,
    pub stage: HookStage,
    pub trigger: HookTrigger,
    pub payload: Value,
}

impl HookInvocation {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("hookId", &self.hook_id)?;
        require_id("runId", &self.run_id)?;
        require_id("conversationId", &self.conversation_id)?;
        self.trigger.validate()?;
        if !matches!(
            (self.stage, &self.trigger),
            (HookStage::PrePrompt, HookTrigger::PrePrompt { .. })
                | (HookStage::PostResponse, HookTrigger::PostResponse { .. })
                | (HookStage::PostTool, HookTrigger::PostTool { .. })
        ) {
            return Err(ProtocolError::invalid_request(
                "hook stage must match trigger kind",
            ));
        }
        Ok(())
    }
}

/// What fired the hook. Carries only the fields that the matching
/// `HookStage` needs. `PostTool` carries the invocation; `PrePrompt`
/// carries the user's text; `PostResponse` carries the assistant's text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    content = "data"
)]
pub enum HookTrigger {
    PrePrompt {
        user_text: String,
    },
    PostResponse {
        assistant_text: String,
    },
    PostTool {
        invocation_id: ToolInvocationId,
        tool_name: String,
    },
}

impl HookTrigger {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::PrePrompt { user_text } => require_text("userText", user_text),
            Self::PostResponse { assistant_text } => require_text("assistantText", assistant_text),
            Self::PostTool {
                invocation_id,
                tool_name,
            } => {
                require_id("invocationId", invocation_id)?;
                require_text("toolName", tool_name)
            }
        }
    }
}

/// The result a hook returns. `Accepted` lets the run proceed unchanged;
/// `Modified` swaps in `replacement_payload` for downstream consumers;
/// `Rejected` aborts the run with a structured reason (spec maps this
/// to `ProtocolErrorCode::HookRejected` at the host boundary).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    content = "details"
)]
pub enum HookResult {
    Accepted,
    Modified { replacement_payload: Value },
    Rejected { reason: String },
}

impl HookResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Accepted => Ok(()),
            Self::Modified { .. } => Ok(()),
            Self::Rejected { reason } => require_text("reason", reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_stage_must_match_trigger() {
        let mut invocation = HookInvocation {
            hook_id: HookId::from("hook-1"),
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            stage: HookStage::PrePrompt,
            trigger: HookTrigger::PostTool {
                invocation_id: ToolInvocationId::from("tool-1"),
                tool_name: "read_file".into(),
            },
            payload: serde_json::json!({}),
        };
        assert!(invocation.validate().is_err());
        invocation.stage = HookStage::PostTool;
        assert!(invocation.validate().is_ok());
    }

    #[test]
    fn hook_stage_wire_shape_is_snake_case() {
        let stage = HookStage::PostTool;
        let json = serde_json::to_string(&stage).unwrap();
        assert_eq!(json, "\"post_tool\"");
    }

    #[test]
    fn policy_opt_in_requires_key() {
        let policy = HookPolicy::OptIn {
            opt_in_key: "".into(),
        };
        assert!(policy.validate().is_err());
    }

    #[test]
    fn trigger_requires_payload() {
        let trigger = HookTrigger::PrePrompt {
            user_text: "".into(),
        };
        assert!(trigger.validate().is_err());
    }

    #[test]
    fn rejection_serializes_internally_tagged() {
        let result = HookResult::Rejected {
            reason: "no".into(),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"type\":\"rejected\""));
    }
}
