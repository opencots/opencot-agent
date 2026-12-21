// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Core [`IntentExpert`] trait + supporting types.
//!
//! The trait is the **canonical home** for intent definitions in
//! OpenCoT. It is consumed by the agent loop (`agent::loop`) and
//! projected onto the protocol `IntentDescriptor` for the wire.
//!
//! ## Canonical shape
//!
//! - [`IntentExpert::id`] / [`IntentExpert::name`] /
//!   [`IntentExpert::description`] / [`IntentExpert::system_prompt`]
//!   return `&str` so implementations are free to back them with owned
//!   `String` buffers — no `Box::leak`, no `'static` requirement.
//! - [`IntentExpert::build_prompt`] takes a partially-constructed
//!   `LlmRequest` and returns the final `LlmRequest`. This is where the
//!   intent splices its system prompt, filters the tool list, and adds
//!   the current user turn.
//! - [`IntentExpert::is_complete`] decides whether the current
//!   [`IntentTurnResult`] ends the loop; the default falls back to
//!   [`IntentTurnResult::is_terminal`].

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::agent::types::LlmRequest;
use crate::context::messages::AgentMessage;

/// What kind of agent loop an intent expects. Maps 1:1 to the agent
/// modes in `opencot-protocol::AgentMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopKind {
    /// Single LLM turn, plain text reply.
    Ask,
    /// Single LLM turn, edits applied via tool calls.
    Edit,
    /// Multi-turn ReAct loop up to `max_iterations`.
    Agent,
    /// Multi-turn but only emits a plan, no tool calls.
    Plan,
}

impl Default for LoopKind {
    fn default() -> Self {
        LoopKind::Ask
    }
}

impl LoopKind {
    pub fn is_multi_turn(self) -> bool {
        matches!(self, LoopKind::Agent | LoopKind::Plan)
    }
}

/// Coarse boolean permissions an intent requests from the host. Default
/// is all `false` (the locked-down baseline).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IntentPermissions {
    pub file_read: bool,
    pub file_write: bool,
    pub bash_execution: bool,
    pub network_access: bool,
}

/// Declarative tool + permission policy attached to an intent. The
/// agent loop applies [`IntentPolicy::effective_allowed_tools`] to the
/// broker's tool list at run time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IntentPolicy {
    /// Tools the intent cannot run without. Applied first.
    pub required_tools: Vec<String>,
    /// Tools the intent recommends but does not require.
    pub recommended_tools: Vec<String>,
    /// Tools the intent refuses even when offered.
    pub denied_tools: Vec<String>,
    /// Coarse-grained host permissions.
    pub permissions: IntentPermissions,
}

impl IntentPolicy {
    /// Effective allowlist: `required ∪ recommended − denied`.
    /// Empty `Vec` means *unrestricted* (all broker tools are eligible);
    /// deduped via `BTreeSet` for deterministic ordering.
    pub fn effective_allowed_tools(&self) -> Vec<String> {
        let mut set: BTreeSet<String> = BTreeSet::new();
        for name in &self.required_tools {
            set.insert(name.clone());
        }
        for name in &self.recommended_tools {
            set.insert(name.clone());
        }
        for denied in &self.denied_tools {
            set.remove(denied);
        }
        set.into_iter().collect()
    }
}

/// One turn's worth of model output, projected back to the intent so
/// [`IntentExpert::is_complete`] can decide whether the loop should
/// terminate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentTurnResult {
    /// Primary completion signal — true means "no more tool calls
    /// planned, the model gave us a final answer".
    pub is_terminal: bool,
    /// Text the model emitted on the final turn (or across iterations,
    /// when surfaced through telemetry).
    #[serde(default)]
    pub text: String,
    /// Number of tool calls the model requested this turn.
    #[serde(default)]
    pub tool_calls: u32,
    /// Optional named signal the intent recognises as termination
    /// (used by, for example, an "agent complete" semantic marker).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_signal: Option<String>,
}

/// What an intent expects as input. Mirrors the JSON Schema subset used
/// elsewhere in OpenCoT (string / number / boolean / enum).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntentExample {
    pub inputs: Value,
    pub expected: Option<String>,
}

/// A user-supplied request for an intent to render.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IntentRequest {
    /// Inputs declared by the intent's `input_schema`, serialised.
    pub inputs: Value,
    /// Optional current user turn (chat composer content, slash command
    /// argument, etc.). When `None` the intent must derive the turn
    /// entirely from `inputs`.
    #[serde(default)]
    pub current_turn: Option<String>,
}

/// Shared context every intent render needs.
#[derive(Debug, Clone)]
pub struct IntentContext {
    pub cancel: CancellationToken,
    // Future fields: workspace_root, ignore_patterns, host_bridge, …
}

#[derive(Debug, Error)]
pub enum IntentError {
    #[error("invalid intent: {0}")]
    Invalid(String),
    #[error("io error reading intent directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("intent not found: {0}")]
    NotFound(String),
    #[error("template render error: {0}")]
    Template(String),
}

pub type IntentResult<T> = Result<T, IntentError>;

/// The core abstraction every concrete intent must implement.
///
/// An intent is a unit of work the user can request by name (e.g.
/// `agent`, `edit`, `explain`, or a filesystem-defined
/// `~/.opencot/intents/review.pr/`). The agent loop:
/// 1. looks up the intent by id via [`crate::intent::IntentRegistry`],
/// 2. constructs a base [`LlmRequest`] for the current run,
/// 3. calls [`IntentExpert::build_prompt`] to splice system / tools /
///    user message into it,
/// 4. dispatches the loop kind declared by [`IntentExpert::loop_kind`],
/// 5. checks [`IntentExpert::is_complete`] after every turn to decide
///    when to stop.
#[async_trait]
pub trait IntentExpert: Send + Sync + std::fmt::Debug {
    /// Stable identifier — must match across restarts.
    fn id(&self) -> &str;

    /// Human-readable name surfaced to the picker / telemetry.
    fn name(&self) -> &str;

    /// One-line description surfaced to the picker / telemetry.
    fn description(&self) -> &str;

    /// System prompt body. Loop uses this verbatim when constructing the
    /// initial LLM message history.
    fn system_prompt(&self) -> &str;

    /// Tools the intent needs. Empty slice means "no restriction"
    /// (every broker tool is eligible; final filter happens against
    /// the broker's live `tool_port.list()`).
    fn allowed_tools(&self) -> &[String];

    /// Policy attached to this intent. Default: empty policy (no
    /// required / recommended / denied tools, no permissions).
    fn policy(&self) -> IntentPolicy {
        IntentPolicy::default()
    }

    /// Max tool iterations the loop may perform before stopping.
    /// Default: 25.
    fn max_tool_iterations(&self) -> u32 {
        25
    }

    /// Which loop kind the intent expects. Default: [`LoopKind::Ask`].
    fn loop_kind(&self) -> LoopKind {
        LoopKind::Ask
    }

    /// Construct the final [`LlmRequest`] the loop will dispatch.
    ///
    /// `base` carries `session_id` / `lane_id` / `run_id` already, and
    /// the agent-loop-filtered tool list (filtered against
    /// [`IntentExpert::allowed_tools`] intersected with
    /// `tool_port.list()`). Implementations splice their system prompt
    /// as `AgentMessage::System` and append `current_turn` (if any) as
    /// a user message.
    async fn build_prompt(
        &self,
        base: LlmRequest,
        request: &IntentRequest,
        ctx: &IntentContext,
    ) -> IntentResult<LlmRequest>;

    /// Decide whether the loop is done after a given turn result.
    /// Default: delegate to [`IntentTurnResult::is_terminal`].
    fn is_complete(&self, result: &IntentTurnResult) -> bool {
        result.is_terminal
    }
}

/// Helper used by the agent loop to project an [`IntentExpert`] onto
/// the protocol `IntentDescriptor`. Concrete bridge implementations
/// override `source` (Skill / Expert / Filesystem / Plugin) — built-in
/// intents leave it as [`IntentSource::Builtin`].
pub fn build_descriptor<E>(
    expert: &E,
    source: opencot_protocol::intents::IntentSource,
) -> opencot_protocol::IntentDescriptor
where
    E: IntentExpert + ?Sized,
{
    use opencot_protocol::{IntentDescriptor, IntentId, PluginGeneration, PluginId};

    IntentDescriptor {
        intent_id: IntentId::from(expert.id()),
        owner_plugin: PluginId::from("agent-core"),
        generation: PluginGeneration::new(0),
        display_name: expert.name().to_owned(),
        description: expert.description().to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        output_schema: serde_json::json!({"type": "object"}),
        tags: Vec::new(),
        capabilities: Vec::new(),
        aliases: Vec::new(),
        category: None,
        loop_kind: Some(loop_kind_as_str(expert.loop_kind()).to_owned()),
        max_tool_iterations: Some(expert.max_tool_iterations().max(1)),
        termination_signal: None,
        source,
        ..Default::default()
    }
}

fn loop_kind_as_str(kind: LoopKind) -> &'static str {
    match kind {
        LoopKind::Ask => "ask",
        LoopKind::Edit => "edit",
        LoopKind::Agent => "agent",
        LoopKind::Plan => "plan",
    }
}

/// Layer an expert's persona onto the prompt the run's own intent assembled.
///
/// An expert is a **layer**, not an intent. The run already chose the intent it
/// runs; the expert contributes voice here and a narrowed tool surface at the
/// broker. There is deliberately no wrapper type: a type that implements
/// [`IntentExpert`] by forwarding every method to another one exists only to
/// pretend there are two intents, and there is one.
///
/// The persona is appended under a single heading rather than spliced into the
/// middle of the inner prompt, so the intent's own system message stays
/// recognisable byte-for-byte up to the section boundary. An empty persona
/// changes nothing.
pub async fn layer_persona(
    inner: &dyn IntentExpert,
    persona: &str,
    base: LlmRequest,
    request: &IntentRequest,
    ctx: &IntentContext,
) -> IntentResult<LlmRequest> {
    let mut out = inner.build_prompt(base, request, ctx).await?;
    if persona.is_empty() {
        return Ok(out);
    }
    let section = format!("\n\n# Voice & Style\n{persona}");
    let last_system = out
        .messages
        .iter()
        .rposition(|message| matches!(message, AgentMessage::System { .. }));
    match last_system {
        Some(index) => match &mut out.messages[index] {
            AgentMessage::System { content } => content.push_str(&section),
            _ => unreachable!("rposition guarantees a System variant"),
        },
        None => out.messages.insert(
            0,
            AgentMessage::System {
                content: format!("# Voice & Style\n{persona}"),
            },
        ),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, ToolDefinition};
    use crate::context::messages::AgentMessage;
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;

    fn base_request() -> LlmRequest {
        LlmRequest {
            session_id: SessionId::new("s1"),
            lane_id: LaneId::new("l1"),
            run_id: RunId::new("r1"),
            messages: Vec::new(),
            tools: vec![ToolDefinition {
                name: "read_file".into(),
                description: "read".into(),
                input_schema: json!({}),
            }],
            model: None,
            settings: AgentRunSettings::default(),
        }
    }

    fn ctx() -> IntentContext {
        IntentContext {
            cancel: CancellationToken::new(),
        }
    }

    #[derive(Debug)]
    struct StubIntent {
        id: String,
        prompt: String,
        max_iter: u32,
        loop_kind: LoopKind,
        signal: Option<&'static str>,
    }

    #[async_trait]
    impl IntentExpert for StubIntent {
        fn id(&self) -> &str {
            &self.id
        }
        fn name(&self) -> &str {
            &self.id
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn system_prompt(&self) -> &str {
            &self.prompt
        }
        fn allowed_tools(&self) -> &[String] {
            &[]
        }
        fn max_tool_iterations(&self) -> u32 {
            self.max_iter
        }
        fn loop_kind(&self) -> LoopKind {
            self.loop_kind
        }
        async fn build_prompt(
            &self,
            mut base: LlmRequest,
            req: &IntentRequest,
            _ctx: &IntentContext,
        ) -> IntentResult<LlmRequest> {
            base.messages.insert(
                0,
                AgentMessage::System {
                    content: format!(
                        "{}|{}",
                        self.prompt,
                        req.current_turn.clone().unwrap_or_default()
                    ),
                },
            );
            Ok(base)
        }
        fn is_complete(&self, result: &IntentTurnResult) -> bool {
            match self.signal {
                Some(name) => result.termination_signal.as_deref() == Some(name),
                None => result.is_terminal,
            }
        }
    }

    /// Compile-time + runtime proof that the trait accepts `String`
    /// buffers behind `&str` accessors — no `Box::leak`, no
    /// `'static` requirement.
    #[test]
    fn dynamic_id_no_leak() {
        let id_owned = String::from("dyn-id");
        let prompt_owned = String::from("dyn-prompt");
        let e = StubIntent {
            id: id_owned.clone(),
            prompt: prompt_owned.clone(),
            max_iter: 3,
            loop_kind: LoopKind::Ask,
            signal: None,
        };
        assert_eq!(e.id(), "dyn-id");
        assert_eq!(e.name(), "dyn-id");
        assert_eq!(e.system_prompt(), "dyn-prompt");
        // `id_owned` would error if the trait insisted on &'static str —
        // the fact this compiles is the proof.
        drop(id_owned);
        drop(prompt_owned);
    }

    #[tokio::test]
    async fn build_prompt_prepends_system() {
        let e = StubIntent {
            id: "x".into(),
            prompt: "sys".into(),
            max_iter: 25,
            loop_kind: LoopKind::Ask,
            signal: None,
        };
        let mut base = base_request();
        base.messages.push(AgentMessage::user("hello"));
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("hi".into()),
        };
        let out = e.build_prompt(base, &req, &ctx()).await.unwrap();
        assert_eq!(out.messages.len(), 2);
        match &out.messages[0] {
            AgentMessage::System { content } => {
                assert_eq!(content, "sys|hi");
            }
            other => panic!("expected System first, got {other:?}"),
        }
        match &out.messages[1] {
            AgentMessage::User { content, .. } => assert_eq!(content, "hello"),
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[test]
    fn default_max_iterations_is_25() {
        #[derive(Debug)]
        struct DefaultIter;
        #[async_trait]
        impl IntentExpert for DefaultIter {
            fn id(&self) -> &str {
                "d"
            }
            fn name(&self) -> &str {
                "d"
            }
            fn description(&self) -> &str {
                "d"
            }
            fn system_prompt(&self) -> &str {
                "d"
            }
            fn allowed_tools(&self) -> &[String] {
                &[]
            }
            async fn build_prompt(
                &self,
                base: LlmRequest,
                _req: &IntentRequest,
                _ctx: &IntentContext,
            ) -> IntentResult<LlmRequest> {
                Ok(base)
            }
        }
        assert_eq!(DefaultIter.max_tool_iterations(), 25);
    }

    #[test]
    fn default_loop_kind_is_ask() {
        #[derive(Debug)]
        struct DefaultKind;
        #[async_trait]
        impl IntentExpert for DefaultKind {
            fn id(&self) -> &str {
                "d"
            }
            fn name(&self) -> &str {
                "d"
            }
            fn description(&self) -> &str {
                "d"
            }
            fn system_prompt(&self) -> &str {
                "d"
            }
            fn allowed_tools(&self) -> &[String] {
                &[]
            }
            async fn build_prompt(
                &self,
                base: LlmRequest,
                _req: &IntentRequest,
                _ctx: &IntentContext,
            ) -> IntentResult<LlmRequest> {
                Ok(base)
            }
        }
        assert_eq!(DefaultKind.loop_kind(), LoopKind::Ask);
    }

    #[test]
    fn is_complete_default_uses_is_terminal() {
        #[derive(Debug)]
        struct DefaultComplete;
        #[async_trait]
        impl IntentExpert for DefaultComplete {
            fn id(&self) -> &str {
                "d"
            }
            fn name(&self) -> &str {
                "d"
            }
            fn description(&self) -> &str {
                "d"
            }
            fn system_prompt(&self) -> &str {
                "d"
            }
            fn allowed_tools(&self) -> &[String] {
                &[]
            }
            async fn build_prompt(
                &self,
                base: LlmRequest,
                _req: &IntentRequest,
                _ctx: &IntentContext,
            ) -> IntentResult<LlmRequest> {
                Ok(base)
            }
        }
        let terminal = IntentTurnResult {
            is_terminal: true,
            text: String::new(),
            tool_calls: 0,
            termination_signal: None,
        };
        let not_terminal = IntentTurnResult {
            is_terminal: false,
            text: String::new(),
            tool_calls: 1,
            termination_signal: None,
        };
        assert!(DefaultComplete.is_complete(&terminal));
        assert!(!DefaultComplete.is_complete(&not_terminal));
    }

    #[test]
    fn termination_signal_override() {
        let e = StubIntent {
            id: "x".into(),
            prompt: "sys".into(),
            max_iter: 3,
            loop_kind: LoopKind::Agent,
            signal: Some("task_complete"),
        };
        let complete = IntentTurnResult {
            is_terminal: false, // override must win
            text: String::new(),
            tool_calls: 0,
            termination_signal: Some("task_complete".into()),
        };
        let other = IntentTurnResult {
            is_terminal: false,
            text: String::new(),
            tool_calls: 0,
            termination_signal: Some("not_done".into()),
        };
        assert!(e.is_complete(&complete));
        assert!(!e.is_complete(&other));
    }

    #[test]
    fn loop_kind_default_is_ask() {
        assert_eq!(LoopKind::default(), LoopKind::Ask);
        assert!(!LoopKind::Ask.is_multi_turn());
        assert!(LoopKind::Agent.is_multi_turn());
        assert!(LoopKind::Plan.is_multi_turn());
        assert!(!LoopKind::Edit.is_multi_turn());
    }

    #[test]
    fn loop_kind_serialises_in_snake_case() {
        let json = serde_json::to_string(&LoopKind::Agent).unwrap();
        assert_eq!(json, "\"agent\"");
    }

    #[test]
    fn intent_policy_effective_allowed_tools_dedupes_and_subtracts_denied() {
        let policy = IntentPolicy {
            required_tools: vec!["a".into(), "b".into()],
            recommended_tools: vec!["b".into(), "c".into()],
            denied_tools: vec!["c".into()],
            permissions: IntentPermissions::default(),
        };
        let out = policy.effective_allowed_tools();
        assert_eq!(out, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn intent_policy_empty_means_unrestricted() {
        let policy = IntentPolicy::default();
        assert!(policy.effective_allowed_tools().is_empty());
    }

    #[test]
    fn descriptor_projects_trait_into_protocol_descriptor() {
        let e = StubIntent {
            id: "review".into(),
            prompt: "sys".into(),
            max_iter: 7,
            loop_kind: LoopKind::Agent,
            signal: None,
        };
        let desc = build_descriptor(&e, opencot_protocol::intents::IntentSource::Builtin);
        assert_eq!(desc.intent_id.as_str(), "review");
        assert_eq!(desc.display_name, "review");
        assert_eq!(desc.loop_kind.as_deref(), Some("agent"));
        assert_eq!(desc.max_tool_iterations, Some(7));
    }
}
