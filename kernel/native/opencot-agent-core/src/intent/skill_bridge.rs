// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `SkillBridgeIntent` — wraps another intent and splices a skill body
//! into its rendered prompt.
//!
//! The runtime resolves the inner intent by id, then constructs a
//! `SkillBridgeIntent` whose loop_kind / policy / base tool list
//! delegate to the inner intent. The skill body is spliced according to
//! [`SkillMode`]:
//!
//! - `fork`   — body becomes the entire first user turn (new agent loop)
//! - `inline` — body is appended to the current user turn
//! - `embed`  — body is appended to the inner intent's system prompt
//!
//! `allowed_tools` extends the inner intent's allowed list
//! (intersection with the broker's live tools happens in the agent
//! loop).

use crate::agent::types::LlmRequest;
use crate::context::messages::AgentMessage;
use crate::intent::expert::{
    IntentContext, IntentError, IntentExpert, IntentPermissions, IntentPolicy, IntentRequest,
    IntentResult, LoopKind,
};
use crate::intent::render::render_template;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Splice mode — how the skill body lands in the inner intent's prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    /// Spawn a new agent loop, body becomes the first user turn.
    Fork,
    /// Append body to the current user turn.
    Inline,
    /// Append body to the inner intent's system prompt.
    Embed,
    /// Standalone skill — no inner intent. Body is the **system
    /// prompt** for a fresh agent loop. Used by slash commands that
    /// don't fork a known intent.
    Direct,
}

impl Default for SkillMode {
    fn default() -> Self {
        SkillMode::Fork
    }
}

/// Wire shape consumed from the TS-side `asIntent()` projection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillBridgeSpec {
    pub id: String,
    pub intent: String,
    pub mode: SkillMode,
    pub body: String,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub denylist: Vec<String>,
}

#[derive(Debug)]
pub struct SkillBridgeIntent {
    id: String,
    spec: SkillBridgeSpec,
    /// Inner intent. `None` for [`SkillMode::Direct`] skill specs — the
    /// bridge then **is** the intent, with the spec's `body` as its
    /// system prompt and the spec's allow/deny lists driving policy.
    inner: Option<Arc<dyn IntentExpert>>,
    /// Effective tool allowlist. **Intersection** of inner's allowlist
    /// and spec's allowlist when an inner is present (only narrow,
    /// never widen); when no inner is present, the spec's allowlist
    /// alone stands. Sorted + deduped via `BTreeSet`.
    allowed_tools_cache: Vec<String>,
    /// Combined denied list: union of spec.denylist. When an inner is
    /// present, the inner's policy's `denied_tools` are unioned too —
    /// denylist is *additive only* (the skill cannot **remove** from
    /// the inner's deny list).
    denied_tools: Vec<String>,
}

impl SkillBridgeIntent {
    /// Construct a bridge around an already-resolved inner intent.
    /// Returns `IntentError::NotFound` if the inner id mismatches the
    /// spec.
    ///
    /// Per the "只窄不宽" rule: the **effective allowlist** is the
    /// intersection of the inner's allowlist and the spec's allowlist.
    /// The combined denylist is the union of the inner's policy
    /// `denied_tools` and the spec's `denylist`.
    pub fn new(spec: SkillBridgeSpec, inner: Arc<dyn IntentExpert>) -> IntentResult<Self> {
        if inner.id() != spec.intent.as_str() {
            return Err(IntentError::NotFound(format!(
                "skill `{}` declares intent `{}` but registry resolved `{}`",
                spec.id,
                spec.intent,
                inner.id()
            )));
        }

        // id is "skill:<spec.id>" — namespaced so it never collides with the inner.
        let id = format!("skill:{}", spec.id);

        // Effective allowlist: inner ∩ spec.allowlist (intersection).
        let mut allow_set: BTreeSet<String> = inner.allowed_tools().iter().cloned().collect();
        if !spec.allowlist.is_empty() {
            let spec_set: BTreeSet<String> = spec.allowlist.iter().cloned().collect();
            // Empty spec list means "no constraint from the spec side";
            // intersect with the spec set to express "tools both sides
            // opt in to".
            allow_set.retain(|tool| spec_set.contains(tool));
        }
        let allowed_tools_cache: Vec<String> = allow_set.into_iter().collect();

        // Denied = inner.policy().denied_tools ∪ spec.denylist (union).
        let mut deny_set: BTreeSet<String> = inner.policy().denied_tools.iter().cloned().collect();
        for name in &spec.denylist {
            deny_set.insert(name.clone());
        }
        let denied_tools: Vec<String> = deny_set.into_iter().collect();

        Ok(Self {
            id,
            spec,
            inner: Some(inner),
            allowed_tools_cache,
            denied_tools,
        })
    }

    /// Standalone bridge — no inner intent. The spec body becomes the
    /// system prompt, the spec allowlist becomes the effective
    /// allowlist (or unrestricted when the allowlist is empty), and the
    /// spec denylist drives the deny layer. Used by skill specs whose
    /// mode is [`SkillMode::Direct`].
    pub fn new_direct(spec: SkillBridgeSpec) -> IntentResult<Self> {
        let id = format!("skill:{}", spec.id);

        // Direct mode: spec allowlist is authoritative. Empty means
        // "unrestricted" (consistent with `IntentPolicy`).
        let allowed_tools_cache: Vec<String> = {
            let set: BTreeSet<String> = spec.allowlist.iter().cloned().collect();
            set.into_iter().collect()
        };

        let denied_tools: Vec<String> = {
            let set: BTreeSet<String> = spec.denylist.iter().cloned().collect();
            set.into_iter().collect()
        };

        Ok(Self {
            id,
            spec,
            inner: None,
            allowed_tools_cache,
            denied_tools,
        })
    }

    pub fn spec(&self) -> &SkillBridgeSpec {
        &self.spec
    }

    /// Inner intent, if any. Returns `None` for direct-mode bridges.
    pub fn inner(&self) -> Option<&Arc<dyn IntentExpert>> {
        self.inner.as_ref()
    }

    /// Whether this bridge wraps an inner intent (false for direct
    /// bridges).
    pub fn has_inner(&self) -> bool {
        self.inner.is_some()
    }

    /// Spec-time denylist additions (already unioned with the inner's
    /// policy `denied_tools` when an inner is present).
    pub fn denied_tools(&self) -> &[String] {
        &self.denied_tools
    }
}

#[async_trait]
impl IntentExpert for SkillBridgeIntent {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        // Bridge inherits the inner's name when present.
        match &self.inner {
            Some(inner) => inner.name(),
            None => &self.spec.id,
        }
    }

    fn description(&self) -> &str {
        match &self.inner {
            Some(inner) => inner.description(),
            None => "",
        }
    }

    fn system_prompt(&self) -> &str {
        match (&self.inner, self.spec.mode) {
            // Direct bridge: spec body *is* the system prompt. Cache it
            // on first access via a `String` field below; for now
            // borrow from the spec directly.
            (None, _) => &self.spec.body,
            (Some(inner), _) => inner.system_prompt(),
        }
    }

    fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools_cache
    }

    fn policy(&self) -> IntentPolicy {
        // Permissions always come from the inner; a skill cannot widen
        // a locked-down intent (`file_write:false` stays false).
        // The denied list, however, is the union computed in
        // `new` / `new_direct` (which already merges in the inner's
        // `denied_tools`).
        match &self.inner {
            Some(inner) => {
                let mut p = inner.policy();
                p.denied_tools = self.denied_tools.clone();
                p
            }
            None => IntentPolicy {
                permissions: IntentPermissions::default(),
                required_tools: self.spec.allowlist.clone(),
                recommended_tools: Vec::new(),
                denied_tools: self.denied_tools.clone(),
            },
        }
    }

    fn max_tool_iterations(&self) -> u32 {
        match &self.inner {
            Some(inner) => inner.max_tool_iterations(),
            None => 25,
        }
    }

    fn loop_kind(&self) -> LoopKind {
        match &self.inner {
            Some(inner) => inner.loop_kind(),
            None => LoopKind::Agent,
        }
    }

    async fn build_prompt(
        &self,
        base: LlmRequest,
        request: &IntentRequest,
        ctx: &IntentContext,
    ) -> IntentResult<LlmRequest> {
        let rendered_body = render_template(&self.spec.body, &request.inputs)?;

        // Direct-mode bridge: no inner to delegate to; build the prompt
        // ourselves with the spec body as the system prompt.
        let Some(inner) = self.inner.as_ref() else {
            let mut out = base;
            out.messages.push(AgentMessage::System {
                content: rendered_body,
            });
            if let Some(turn) = request.current_turn.as_ref() {
                if !turn.is_empty() {
                    out.messages.push(AgentMessage::user(turn.clone()));
                }
            }
            return Ok(out);
        };

        // Branch on splice mode. The inner's `build_prompt` is responsible
        // for splicing its own system / user messages; we mutate the
        // resulting message history (or the `request` payload) to add the
        // skill body in the right place.
        match self.spec.mode {
            SkillMode::Fork => {
                // Body becomes the entire first user turn; current turn
                // is discarded (the user pressed /commit, prior turns
                // are irrelevant).
                let mut req = request.clone();
                req.current_turn = Some(rendered_body);
                inner.build_prompt(base, &req, ctx).await
            }
            SkillMode::Inline => {
                // Body is appended to the current user turn.
                let mut req = request.clone();
                let merged = match req.current_turn.take() {
                    Some(prev) if !prev.is_empty() => {
                        format!("{prev}\n\n{rendered_body}")
                    }
                    _ => rendered_body,
                };
                req.current_turn = Some(merged);
                inner.build_prompt(base, &req, ctx).await
            }
            SkillMode::Embed => {
                // Body becomes an extra system-prompt section on top of
                // whatever the inner produced. Run the inner first, then
                // splice.
                let rendered = inner.build_prompt(base, request, ctx).await?;
                // Find the last System message and append; if none,
                // insert a new System at index 0.
                let mut out = rendered;
                let section = format!("\n\n# Skill body\n{rendered_body}");
                let last_system = out
                    .messages
                    .iter()
                    .rposition(|m| matches!(m, AgentMessage::System { .. }));
                match last_system {
                    Some(idx) => match &mut out.messages[idx] {
                        AgentMessage::System { content } => content.push_str(&section),
                        _ => unreachable!("rposition guarantees a System variant"),
                    },
                    None => out.messages.insert(
                        0,
                        AgentMessage::System {
                            content: format!("# Skill body\n{rendered_body}"),
                        },
                    ),
                }
                Ok(out)
            }
            SkillMode::Direct => {
                // Direct mode only makes sense without an inner (see
                // `new_direct`). If a caller manually constructs a
                // `SkillBridgeIntent::new` with mode=Direct, fall back
                // to fork semantics — fresh user turn, inner renders
                // rest.
                let mut req = request.clone();
                req.current_turn = Some(rendered_body);
                inner.build_prompt(base, &req, ctx).await
            }
        }
    }

    fn is_complete(&self, result: &crate::intent::expert::IntentTurnResult) -> bool {
        match &self.inner {
            Some(inner) => inner.is_complete(result),
            None => result.is_terminal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, LlmRequest};
    use crate::context::messages::AgentMessage;
    use crate::intent::expert::{IntentPermissions, IntentPolicy};
    use async_trait::async_trait;
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    #[derive(Debug)]
    struct StubInner {
        id: String,
        allow: Vec<String>,
        policy: IntentPolicy,
        prompt: String,
        loop_kind: LoopKind,
    }

    #[async_trait]
    impl IntentExpert for StubInner {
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
            &self.allow
        }
        fn policy(&self) -> IntentPolicy {
            self.policy.clone()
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
            if !self.prompt.is_empty() {
                base.messages.insert(
                    0,
                    AgentMessage::System {
                        content: self.prompt.clone(),
                    },
                );
            }
            if let Some(turn) = req.current_turn.as_ref() {
                if !turn.is_empty() {
                    base.messages.push(AgentMessage::user(turn.clone()));
                }
            }
            Ok(base)
        }
    }

    fn base() -> LlmRequest {
        LlmRequest {
            session_id: SessionId::new("s"),
            lane_id: LaneId::new("l"),
            run_id: RunId::new("r"),
            messages: Vec::new(),
            tools: Vec::new(),
            model: None,
            settings: AgentRunSettings::default(),
        }
    }

    fn ctx() -> IntentContext {
        IntentContext {
            cancel: CancellationToken::new(),
        }
    }

    fn stub(id: &str, allow: &[&str]) -> Arc<dyn IntentExpert> {
        Arc::new(StubInner {
            id: id.into(),
            allow: allow.iter().map(|s| s.to_string()).collect(),
            policy: IntentPolicy {
                permissions: IntentPermissions::default(),
                ..IntentPolicy::default()
            },
            prompt: format!("<{id}-system>"),
            loop_kind: LoopKind::Agent,
        })
    }

    fn stub_with_policy(id: &str, allow: &[&str], policy: IntentPolicy) -> Arc<dyn IntentExpert> {
        Arc::new(StubInner {
            id: id.into(),
            allow: allow.iter().map(|s| s.to_string()).collect(),
            policy,
            prompt: format!("<{id}-system>"),
            loop_kind: LoopKind::Agent,
        })
    }

    fn stub_with_permissions(
        id: &str,
        allow: &[&str],
        permissions: IntentPermissions,
    ) -> Arc<dyn IntentExpert> {
        Arc::new(StubInner {
            id: id.into(),
            allow: allow.iter().map(|s| s.to_string()).collect(),
            policy: IntentPolicy {
                permissions,
                ..IntentPolicy::default()
            },
            prompt: format!("<{id}-system>"),
            loop_kind: LoopKind::Agent,
        })
    }

    fn spec(id: &str, intent: &str, mode: SkillMode, body: &str) -> SkillBridgeSpec {
        SkillBridgeSpec {
            id: id.into(),
            intent: intent.into(),
            mode,
            body: body.into(),
            allowlist: vec![],
            denylist: vec![],
        }
    }

    #[tokio::test]
    async fn fork_mode_makes_body_the_user_turn() {
        let inner = stub("agent", &["read_file"]);
        let bridge = SkillBridgeIntent::new(
            spec(
                "commit",
                "agent",
                SkillMode::Fork,
                "Write a Conventional Commit.",
            ),
            inner,
        )
        .unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("ignored previous turn".into()),
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        assert_eq!(out.messages.len(), 2);
        match &out.messages[0] {
            AgentMessage::System { content } => assert_eq!(content, "<agent-system>"),
            other => panic!("expected System first, got {other:?}"),
        }
        match &out.messages[1] {
            AgentMessage::User { content, .. } => {
                assert_eq!(content, "Write a Conventional Commit.");
            }
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn inline_mode_appends_to_existing_user_turn() {
        let inner = stub("agent", &[]);
        let bridge = SkillBridgeIntent::new(
            spec("review", "agent", SkillMode::Inline, "Be terse."),
            inner,
        )
        .unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("Review this PR".into()),
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        match &out.messages[1] {
            AgentMessage::User { content, .. } => {
                assert_eq!(content, "Review this PR\n\nBe terse.");
            }
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn inline_mode_with_no_existing_turn_uses_body_only() {
        let inner = stub("agent", &[]);
        let bridge = SkillBridgeIntent::new(
            spec("review", "agent", SkillMode::Inline, "Be terse."),
            inner,
        )
        .unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: None,
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        match &out.messages.last().unwrap() {
            AgentMessage::User { content, .. } => assert_eq!(content, "Be terse."),
            other => panic!("expected User last, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn embed_mode_appends_body_to_system_prompt() {
        let inner = stub("agent", &[]);
        let bridge = SkillBridgeIntent::new(
            spec("review", "agent", SkillMode::Embed, "Voice: terse and dry."),
            inner,
        )
        .unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("ignored".into()),
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        // System message is the only one (the user turn "ignored" was not
        // appended because the inner stub dropped it on embed — actually
        // the stub DOES add it — so we expect [System, User].
        let system_content = match &out.messages[0] {
            AgentMessage::System { content } => content.clone(),
            other => panic!("expected System first, got {other:?}"),
        };
        assert!(system_content.contains("<agent-system>"));
        assert!(system_content.contains("# Skill body"));
        assert!(system_content.contains("Voice: terse and dry."));
        // User turn preserved.
        match &out.messages[1] {
            AgentMessage::User { content, .. } => assert_eq!(content, "ignored"),
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[test]
    fn allowlist_intersects_with_inner_per_only_narrow_not_widen_rule() {
        // Brief 4.3 — "只窄不宽": with an inner present, the effective
        // allowlist is the **intersection** of `inner.allowed_tools()`
        // and `spec.allowlist` — the skill cannot **widen** the inner's
        // tool gate. Here inner allows `["read_file", "grep_search"]`
        // and the spec only permits `["run_in_terminal"]`; the
        // intersection is empty (no tool both sides opt in to).
        let inner = stub("agent", &["read_file", "grep_search"]);
        let bridge = SkillBridgeIntent::new(
            SkillBridgeSpec {
                id: "commit".into(),
                intent: "agent".into(),
                mode: SkillMode::Fork,
                body: "x".into(),
                allowlist: vec!["run_in_terminal".into()],
                denylist: vec![],
            },
            inner,
        )
        .unwrap();
        let allow = bridge.allowed_tools();
        assert!(
            !allow.contains(&"run_in_terminal".to_string()),
            "skill spec must not widen the inner's allowlist (intersection expected)"
        );
        assert!(
            !allow.contains(&"read_file".to_string()),
            "tools only present in the inner are NOT added by intersection"
        );
    }

    #[test]
    fn allowlist_intersection_when_inner_and_spec_share_tools() {
        // Overlapping tools should pass through unchanged.
        let inner = stub("agent", &["read_file", "grep_search"]);
        let bridge = SkillBridgeIntent::new(
            SkillBridgeSpec {
                id: "commit".into(),
                intent: "agent".into(),
                mode: SkillMode::Fork,
                body: "x".into(),
                allowlist: vec!["read_file".into(), "run_in_terminal".into()],
                denylist: vec![],
            },
            inner,
        )
        .unwrap();
        let allow = bridge.allowed_tools();
        assert!(allow.contains(&"read_file".to_string()));
        assert!(!allow.contains(&"grep_search".to_string())); // not in spec list
        assert!(!allow.contains(&"run_in_terminal".to_string())); // not in inner list
    }

    #[test]
    fn empty_spec_allowlist_falls_back_to_inner_unchanged() {
        // Spec.deny with no spec.allowlist means "don't constrain the
        // inner's allowlist further" — the effective list is the inner's.
        let inner = stub("agent", &["read_file", "grep_search"]);
        let bridge = SkillBridgeIntent::new(
            SkillBridgeSpec {
                id: "summarise".into(),
                intent: "agent".into(),
                mode: SkillMode::Fork,
                body: "x".into(),
                allowlist: vec![],
                denylist: vec![],
            },
            inner,
        )
        .unwrap();
        let allow = bridge.allowed_tools();
        assert!(allow.contains(&"read_file".to_string()));
        assert!(allow.contains(&"grep_search".to_string()));
    }

    #[test]
    fn denylist_unions_inner_policy_and_spec() {
        // Brief 4.3 — denylist is union. Inner's `policy().denied_tools`
        // always wins; spec can add more.
        let inner = stub("agent", &["read_file", "grep_search"]);
        // Stub returns the default empty policy; to test union we need
        // an inner with denied_tools in its policy.
        let deny_inner = stub_with_policy(
            "agent",
            &["read_file", "grep_search"],
            IntentPolicy {
                denied_tools: vec!["foo".into()],
                ..IntentPolicy::default()
            },
        );
        let bridge = SkillBridgeIntent::new(
            SkillBridgeSpec {
                id: "commit".into(),
                intent: "agent".into(),
                mode: SkillMode::Fork,
                body: "x".into(),
                allowlist: vec![],
                denylist: vec!["bar".into()],
            },
            deny_inner,
        )
        .unwrap();
        let denied = bridge.denied_tools();
        assert!(denied.contains(&"foo".to_string()));
        assert!(denied.contains(&"bar".to_string()));
        // Same bridge through `policy()`:
        let policy = bridge.policy();
        assert!(policy.denied_tools.contains(&"foo".to_string()));
        assert!(policy.denied_tools.contains(&"bar".to_string()));
        // Sanity: the unused inner keeps the compile honest.
        let _ = inner;
    }

    #[test]
    fn policy_permissions_come_from_inner_only() {
        // Brief 4.3 — skill cannot change inner `file_write:false` to true.
        let inner = stub_with_permissions(
            "agent",
            &["read_file"],
            IntentPermissions {
                file_read: true,
                file_write: false,
                bash_execution: false,
                network_access: false,
            },
        );
        let bridge = SkillBridgeIntent::new(
            SkillBridgeSpec {
                id: "commit".into(),
                intent: "agent".into(),
                mode: SkillMode::Fork,
                body: "x".into(),
                allowlist: vec![],
                denylist: vec![],
            },
            inner,
        )
        .unwrap();
        let p = bridge.policy();
        // Spec has no `permissions` field; the bridge forwards the inner.
        assert!(p.permissions.file_read);
        assert!(!p.permissions.file_write);
        assert!(!p.permissions.bash_execution);
        assert!(!p.permissions.network_access);
    }

    #[test]
    fn direct_mode_bridge_has_no_inner_and_uses_spec_allowlist() {
        let bridge = SkillBridgeIntent::new_direct(SkillBridgeSpec {
            id: "echo".into(),
            intent: String::new(), // ignored in direct mode
            mode: SkillMode::Direct,
            body: "echo-back system prompt".into(),
            allowlist: vec!["read_file".into(), "grep_search".into()],
            denylist: vec!["run_in_terminal".into()],
        })
        .unwrap();
        assert_eq!(bridge.id(), "skill:echo");
        assert!(!bridge.has_inner());
        assert!(bridge.inner().is_none());
        // system_prompt is the spec body.
        assert_eq!(bridge.system_prompt(), "echo-back system prompt");
        // Allowlist is the spec's, verbatim (sorted/deduped).
        let allow = bridge.allowed_tools();
        assert!(allow.contains(&"read_file".to_string()));
        assert!(allow.contains(&"grep_search".to_string()));
        assert!(!allow.contains(&"run_in_terminal".to_string()));
        // Denylist mirrors spec.
        let denied = bridge.denied_tools();
        assert!(denied.contains(&"run_in_terminal".to_string()));
        // policy() should expose allowlist as required_tools and
        // denylist as denied_tools.
        let p = bridge.policy();
        assert!(p.required_tools.contains(&"read_file".to_string()));
        assert!(p.denied_tools.contains(&"run_in_terminal".to_string()));
    }

    #[tokio::test]
    async fn direct_mode_build_prompt_emits_spec_body_as_system() {
        let bridge = SkillBridgeIntent::new_direct(SkillBridgeSpec {
            id: "echo".into(),
            intent: String::new(),
            mode: SkillMode::Direct,
            body: "You only echo inputs back.".into(),
            allowlist: vec![],
            denylist: vec![],
        })
        .unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("hello".into()),
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        // System + User — no inner to add anything else.
        assert_eq!(out.messages.len(), 2);
        match &out.messages[0] {
            AgentMessage::System { content } => {
                assert_eq!(content, "You only echo inputs back.")
            }
            other => panic!("expected System first, got {other:?}"),
        }
        match &out.messages[1] {
            AgentMessage::User { content, .. } => assert_eq!(content, "hello"),
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[test]
    fn mismatched_intent_id_is_rejected() {
        let inner = stub("agent", &[]);
        let err =
            SkillBridgeIntent::new(spec("commit", "ask", SkillMode::Fork, "x"), inner).unwrap_err();
        assert!(matches!(err, IntentError::NotFound(_)));
    }

    #[test]
    fn bridge_id_is_namespaced() {
        let inner = stub("agent", &[]);
        let bridge =
            SkillBridgeIntent::new(spec("commit", "agent", SkillMode::Fork, "x"), inner).unwrap();
        assert_eq!(bridge.id(), "skill:commit");
    }

    #[tokio::test]
    async fn template_placeholders_render_in_body() {
        let inner = stub("agent", &[]);
        let bridge = SkillBridgeIntent::new(
            spec(
                "summarise",
                "agent",
                SkillMode::Fork,
                "Summarise {{inputs.file}}.",
            ),
            inner,
        )
        .unwrap();
        let req = IntentRequest {
            inputs: json!({"file": "README.md"}),
            current_turn: None,
        };
        let out = bridge.build_prompt(base(), &req, &ctx()).await.unwrap();
        match &out.messages[1] {
            AgentMessage::User { content, .. } => {
                assert_eq!(content, "Summarise README.md.");
            }
            other => panic!("expected User second, got {other:?}"),
        }
    }
}
