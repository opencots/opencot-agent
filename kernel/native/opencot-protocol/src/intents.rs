// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Intent surface — descriptors, contributions, invocations, results.
//!
//! P0 ships the *wire shape only*. The dispatcher, sampling policy and
//! background summarizer described in earlier drafts deliberately do
//! NOT exist here; they belong to P1+ runtime layers.

use crate::{
    capabilities::Capability,
    errors::{ProtocolError, ProtocolResult},
    ids::{ConversationId, IntentId, InvocationId, PluginGeneration, PluginId, RunId},
    requests::{ChatMessage, ChatRole},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an intent contribution comes from. Wire-stable snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IntentSource {
    #[default]
    Builtin,
    Filesystem,
    Skill,
    Expert,
    Plugin,
}

impl IntentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Filesystem => "filesystem",
            Self::Skill => "skill",
            Self::Expert => "expert",
            Self::Plugin => "plugin",
        }
    }

    /// Used as `#[serde(skip_serializing_if = ...)]` on
    /// [`IntentDescriptor::source`] so legacy v2 fixtures (which omit
    /// `source` entirely) round-trip byte-exactly against the existing
    /// `tests/fixtures/v2/intent-descriptor.json` and
    /// `registry-snapshot.json`. Signature must be `fn(&Self) -> bool`
    /// to satisfy serde's skip predicate contract.
    pub fn is_default(value: &Self) -> bool {
        matches!(value, Self::Builtin)
    }
}

/// Stable descriptor for an intent contributed by a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentDescriptor {
    pub intent_id: IntentId,
    pub owner_plugin: PluginId,
    pub generation: PluginGeneration,
    pub display_name: String,
    pub description: String,
    /// JSON Schema for the intent's input payload. Always an object
    /// schema at the top level so the UI can render a structured form.
    pub input_schema: Value,
    /// JSON Schema for the intent's output payload. Same shape rule.
    pub output_schema: Value,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    // --- Task 0: additive intent-platform fields. All default so existing
    // v2 fixtures keep parsing unchanged. ---
    /// Alternative names (e.g. slash-command aliases) the host may
    /// resolve to this intent. Empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Free-form category bucket used by UI/registry sorting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Loop semantics: one of `ask | edit | agent | plan` when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_kind: Option<String>,
    /// Hard cap on tool iterations the loop may perform. `None` = host
    /// policy decides; `Some(0)` is rejected by `validate()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_iterations: Option<u32>,
    /// Signal name the loop emits to mark terminal completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_signal: Option<String>,
    /// Where this descriptor was contributed from. Legacy v2 fixtures
    /// that omit this field deserialize to [`IntentSource::Builtin`]
    /// and re-serialize unchanged — `skip_serializing_if` keeps the
    /// existing `tests/fixtures/v2/intent-descriptor.json` and
    /// `registry-snapshot.json` byte-equivalent on round-trip.
    #[serde(default, skip_serializing_if = "IntentSource::is_default")]
    pub source: IntentSource,
    /// Trust level the host requires to mount this contribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<crate::permissions::TrustLevel>,
    /// Mount scope (`session | workspace | user`) — controls visibility
    /// across host instances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_scope: Option<String>,
}

impl Default for IntentDescriptor {
    fn default() -> Self {
        Self {
            intent_id: IntentId::from(String::new()),
            owner_plugin: PluginId::from(String::new()),
            generation: PluginGeneration::new(0),
            display_name: String::new(),
            description: String::new(),
            input_schema: Value::Object(serde_json::Map::new()),
            output_schema: Value::Object(serde_json::Map::new()),
            tags: Vec::new(),
            capabilities: Vec::new(),
            aliases: Vec::new(),
            category: None,
            loop_kind: None,
            max_tool_iterations: None,
            termination_signal: None,
            source: IntentSource::Builtin,
            trust: None,
            mount_scope: None,
        }
    }
}

impl IntentDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("intentId", &self.intent_id)?;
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
        for tag in &self.tags {
            if tag.trim().is_empty() {
                return Err(ProtocolError::invalid_request(
                    "intent tags must not be blank",
                ));
            }
        }
        for capability in &self.capabilities {
            capability.validate()?;
        }
        // Task 0 additive validation.
        for alias in &self.aliases {
            if alias.trim().is_empty() {
                return Err(ProtocolError::invalid_request(
                    "intent aliases must not be blank",
                ));
            }
        }
        if let Some(loop_kind) = &self.loop_kind {
            if !matches!(loop_kind.as_str(), "ask" | "edit" | "agent" | "plan") {
                return Err(ProtocolError::invalid_request(
                    "loopKind must be one of ask | edit | agent | plan",
                ));
            }
        }
        if let Some(max) = self.max_tool_iterations {
            if max < 1 {
                return Err(ProtocolError::invalid_request(
                    "maxToolIterations must be at least 1 when set",
                ));
            }
        }
        Ok(())
    }
}

/// Pointer to the plugin contribution that backs an intent. The
/// descriptor + contribution pair is what gets shown to the user as
/// "provided by X (vN)".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentContribution {
    pub plugin_id: PluginId,
    pub generation: PluginGeneration,
}

impl IntentContribution {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("pluginId", &self.plugin_id)
    }
}

/// A specific call to an intent. The `arguments` blob MUST validate
/// against the descriptor's `inputSchema` before the host will run it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentInvocation {
    /// Unique per invocation across a host process. This is the canonical
    /// correlation key for plugin JSONL frames and host-side cancellation.
    pub invocation_id: InvocationId,
    pub intent_id: IntentId,
    pub run_id: RunId,
    pub conversation_id: ConversationId,
    pub user_message: ChatMessage,
    pub arguments: Value,
    /// Optional: lets the caller attach a generation when invoking a
    /// plugin contribution. Required when the contribution is plugin-
    /// scoped; core/system intents may omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contribution: Option<IntentContribution>,
}

impl IntentInvocation {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("invocationId", &self.invocation_id)?;
        require_id("intentId", &self.intent_id)?;
        require_id("runId", &self.run_id)?;
        require_id("conversationId", &self.conversation_id)?;
        self.user_message.validate()?;
        if self.user_message.role != ChatRole::User {
            return Err(ProtocolError::invalid_request(
                "userMessage must have user role",
            ));
        }
        if let Some(contribution) = &self.contribution {
            contribution.validate()?;
        }
        if !self.arguments.is_object() {
            return Err(ProtocolError::invalid_request(
                "intent arguments must be a JSON object",
            ));
        }
        Ok(())
    }
}

/// Successful result of an intent invocation. Carries the original
/// invocation ID for correlation on the wire side, plus the output blob
/// (validated against `outputSchema` by the host before emission).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentResult {
    pub intent_id: IntentId,
    pub run_id: RunId,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contribution: Option<IntentContribution>,
}

impl IntentResult {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("intentId", &self.intent_id)?;
        require_id("runId", &self.run_id)?;
        if let Some(contribution) = &self.contribution {
            contribution.validate()?;
        }
        if !self.output.is_object() {
            return Err(ProtocolError::invalid_request(
                "intent output must be a JSON object",
            ));
        }
        Ok(())
    }
}

/// Wrapper that lets an `IntentProgress` flow through the standard
/// progress envelope (see `progress.rs`) without a dedicated
/// `IntentProgress` envelope type. The payload itself is `Value` so the
/// plugin can stream its own structured progress without P0 needing to
/// know the shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentProgressWrapper {
    pub intent_id: IntentId,
    pub run_id: RunId,
    pub stage: String,
    pub payload: Value,
}

impl IntentProgressWrapper {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("intentId", &self.intent_id)?;
        require_id("runId", &self.run_id)?;
        require_text("stage", &self.stage)
    }
}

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

// ---------------------------------------------------------------------------
// Editable packages and their frozen versions
// ---------------------------------------------------------------------------
//
// An intent used to be a descriptor plus a read-only prompt: the panel could
// show what `/edit` tells the model, and changing it meant dropping a directory
// into `.opencot/intents/` by hand. These two shapes are the wire half of
// making it an artifact — the text you edit, and the versions you build from
// it.

/// The editable text of one intent package.
///
/// Three fields rather than a directory listing because that *is* the package:
/// `meta.json`, `system-prompt.md` and an optional `tools.json` overlay. The
/// hash travels with the text so a caller can tell "nothing changed" from "I
/// saved the same thing again" without re-reading the files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentPackageText {
    pub intent_id: IntentId,
    pub meta: String,
    pub prompt: String,
    /// `None` means the package has no `tools.json` — not an empty one. The
    /// difference survives a round trip, because a save that drops the overlay
    /// must delete the file rather than leave the old one applying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    /// SHA-256 over the three fields above.
    pub content_hash: String,
}

impl IntentPackageText {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("prompt", &self.prompt)?;
        require_text("meta", &self.meta)?;
        Ok(())
    }
}

/// One frozen version of an intent.
///
/// `version` is the number a mount pins. The content hash is carried alongside
/// because "v3" alone does not prove the bytes are still v3's bytes — the hash
/// is what a composition snapshot records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentVersionSummary {
    pub version: u32,
    pub content_hash: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub note: String,
}

/// One package on disk, as the editor's "on disk" section lists it.
///
/// Separate from [`IntentDescriptor`] because it answers a different question:
/// a descriptor says what the *registry* can run, this says what *files* exist
/// in one workspace. An intent can be in either and not the other — a package
/// written a second ago is not in the registry yet, and a built-in is in the
/// registry with no files at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentPackageSummary {
    pub intent_id: String,
    pub display_name: String,
    pub description: String,
    /// How many frozen versions exist. Zero means "never built".
    pub versions: u32,
}

/// One member of an intent suite, as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentSetMemberText {
    pub intent_id: String,
    pub meta: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    pub content_hash: String,
    /// Whether this member is usable for the caller's scope: session beats
    /// workspace beats global, and nothing recorded means enabled.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// `loaded` | `degraded` | `error`. A card is a directory of packages, and
    /// one missing prompt used to turn the whole card into an error string; the
    /// reader could not see the eighteen members that were fine, nor which one
    /// was not.
    #[serde(default = "loaded_by_default")]
    pub load_state: String,
    /// Why it is not `loaded`, in the words the loader used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_message: Option<String>,
}

const fn enabled_by_default() -> bool {
    true
}

fn loaded_by_default() -> String {
    "loaded".to_owned()
}

/// A whole suite — several intent packages edited, versioned and mounted as one.
///
/// The unit matters: versioning each intent separately cannot answer "which
/// combination was running on Tuesday", and a mount that points at loose
/// versions changes meaning the moment one of them is rebuilt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentSetText {
    pub set_id: String,
    pub name: String,
    pub description: String,
    pub members: Vec<IntentSetMemberText>,
    /// SHA-256 over the suite's metadata and every member.
    pub content_hash: String,
    /// The scope that decided this card's state, when one did. Reported so a
    /// caller can say "this session muted it" instead of presenting a local
    /// choice as the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

/// A row in the suites list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentSetSummary {
    pub set_id: String,
    pub name: String,
    pub description: String,
    pub member_count: u32,
    pub versions: u32,
}

/// One frozen suite version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentSetVersionSummary {
    pub version: u32,
    pub content_hash: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub note: String,
    /// The members that were in the suite when it was frozen, in order.
    #[serde(default)]
    pub members: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn descriptor_rejects_non_object_schemas() {
        let descriptor = IntentDescriptor {
            intent_id: IntentId::from("intent.edit"),
            owner_plugin: PluginId::from("plugin.core"),
            generation: PluginGeneration::new(1),
            display_name: "Edit".into(),
            description: "Edit a resource".into(),
            input_schema: json!("not an object"),
            output_schema: json!({"type": "object"}),
            ..Default::default()
        };
        assert!(descriptor.validate().is_err());
    }

    #[test]
    fn invocation_rejects_non_object_arguments() {
        let invocation = IntentInvocation {
            invocation_id: InvocationId::from("inv-1"),
            intent_id: IntentId::from("intent.edit"),
            run_id: RunId::from("run-1"),
            conversation_id: ConversationId::from("conv-1"),
            user_message: ChatMessage {
                message_id: None,
                role: ChatRole::User,
                content: "Edit this".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: json!("not an object"),
            contribution: None,
        };
        assert!(invocation.validate().is_err());
    }
}
