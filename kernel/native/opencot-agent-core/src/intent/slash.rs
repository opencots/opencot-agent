// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Slash-token resolution.
//!
//! [`resolve_slash_token`] turns a user-typed slash command
//! (e.g. `/commit`, `commit`, `/chat`) into either:
//!
//! - [`ResolvedIntent::Direct`] — wraps an `Arc<dyn IntentExpert>`,
//!   either the registry entry that matched by id / alias, or a
//!   [`SkillBridgeIntent`] wrapped (or not wrapped) around an inner,
//! - [`ResolvedIntent::Forked`] — declares that the caller should
//!   spawn a fresh agent loop with `body` as the first user turn,
//!   referring to `intent_id` (a registry entry).
//!
//! Resolution order (after stripping a leading `/`):
//!
//! 1. Registry direct id.
//! 2. Registry descriptor alias (`IntentDescriptor::aliases`).
//! 3. Skill bridge spec id (matches the canonical TS projection).
//! 4. Otherwise [`IntentError::NotFound`].
//!
//! Skill hits then branch on [`SkillBridgeSpec::mode`]:
//!
//! - `direct`  → `SkillBridgeIntent` **without** an inner — the spec's
//!   body is the system prompt. Policy comes from the spec alone.
//! - `fork`    → `ResolvedIntent::Forked { intent_id, body, input }`.
//!   The inner must exist in the registry; otherwise `NotFound`.
//! - `inline`  → `SkillBridgeIntent` wrapping the inner (single loop,
//!   body appended to the current user turn).
//!
//! Intent-id matches always win over skill hits — an intent registered
//! with id `review` shadows any skill spec also named `review`.

use crate::intent::expert::{IntentError, IntentExpert, IntentResult};
use crate::intent::registry::IntentRegistry;
use crate::intent::skill_bridge::{SkillBridgeIntent, SkillBridgeSpec, SkillMode};
use opencot_protocol::IntentId;
use std::sync::Arc;

/// What the slash resolver returns to the agent loop.
#[derive(Debug)]
pub enum ResolvedIntent {
    /// The runtime should `Arc::clone` the expert and dispatch through
    /// the normal agent loop.
    Direct(Arc<dyn IntentExpert>),
    /// The runtime should spawn a fresh loop whose first user turn is
    /// `body`; the resolved intent for that loop is `intent_id`.
    Forked {
        intent_id: IntentId,
        body: String,
        input: String,
    },
}

/// Resolve a slash token.
///
/// `token` may carry a leading `/` — it is stripped before the lookup.
/// `skills` is the canonical list of [`SkillBridgeSpec`]s as projected
/// from the TS side; empty entries are skipped silently.
pub fn resolve_slash_token(
    token: &str,
    registry: &IntentRegistry,
    skills: &[SkillBridgeSpec],
) -> IntentResult<ResolvedIntent> {
    let token = token.strip_prefix('/').unwrap_or(token);
    if token.is_empty() {
        return Err(IntentError::NotFound("empty slash token".into()));
    }

    // 1. Registry direct id.
    if let Some(expert) = registry.resolve(token) {
        return Ok(ResolvedIntent::Direct(expert));
    }

    // 2. Registry alias — scan descriptors so we read from the wire
    //    projection rather than re-deriving. Empty aliases are skipped.
    for (_, record) in registry.contributions() {
        if record.descriptor.aliases.iter().any(|a| a == token) {
            return Ok(ResolvedIntent::Direct(record.expert));
        }
    }

    // 3. Skill spec id — note this only fires for tokens that didn't
    //    already match an intent by id or alias.
    let Some(spec) = skills.iter().find(|s| s.id == token) else {
        return Err(IntentError::NotFound(format!("slash token `{token}`")));
    };

    match spec.mode {
        SkillMode::Direct => {
            let bridge = SkillBridgeIntent::new_direct(spec.clone())
                .map_err(|e| IntentError::NotFound(format!("skill `{}`: {e}", spec.id)))?;
            Ok(ResolvedIntent::Direct(Arc::new(bridge)))
        }
        SkillMode::Fork => {
            // Per brief: "在构造 Forked 前校验 inner 存在"
            if registry.resolve(&spec.intent).is_none() {
                return Err(IntentError::NotFound(format!(
                    "skill `{}` declares intent `{}` but no such intent is registered",
                    spec.id, spec.intent
                )));
            }
            Ok(ResolvedIntent::Forked {
                intent_id: IntentId::from(spec.intent.clone()),
                body: spec.body.clone(),
                input: token.to_owned(),
            })
        }
        SkillMode::Inline | SkillMode::Embed => {
            let inner = registry.resolve(&spec.intent).ok_or_else(|| {
                IntentError::NotFound(format!(
                    "skill `{}` declares intent `{}` but no such intent is registered",
                    spec.id, spec.intent
                ))
            })?;
            let bridge = SkillBridgeIntent::new(spec.clone(), inner)
                .map_err(|e| IntentError::NotFound(format!("skill `{}`: {e}", spec.id)))?;
            Ok(ResolvedIntent::Direct(Arc::new(bridge)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::LlmRequest;
    use crate::context::messages::AgentMessage;
    use crate::intent::expert::{IntentContext, IntentPolicy, IntentRequest, LoopKind};
    use crate::intent::registry::IntentContributionRecord;
    use async_trait::async_trait;
    use opencot_protocol::intents::IntentSource;
    use opencot_protocol::permissions::TrustLevel;
    use opencot_protocol::{IntentDescriptor, IntentId, PluginGeneration, PluginId};
    use serde_json::json;

    #[derive(Debug)]
    struct StubIntent {
        id: String,
        allow: Vec<String>,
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
            "stub-system"
        }
        fn allowed_tools(&self) -> &[String] {
            &self.allow
        }
        fn policy(&self) -> IntentPolicy {
            IntentPolicy::default()
        }
        fn loop_kind(&self) -> LoopKind {
            LoopKind::Agent
        }
        async fn build_prompt(
            &self,
            mut base: LlmRequest,
            _req: &IntentRequest,
            _ctx: &IntentContext,
        ) -> IntentResult<LlmRequest> {
            base.messages.insert(
                0,
                AgentMessage::System {
                    content: format!("<{}>", self.id),
                },
            );
            Ok(base)
        }
    }

    fn stub(id: &str) -> Arc<dyn IntentExpert> {
        Arc::new(StubIntent {
            id: id.into(),
            allow: vec!["read_file".into()],
        })
    }

    fn record(id: &str, aliases: &[&str]) -> (Arc<dyn IntentExpert>, IntentContributionRecord) {
        let expert = stub(id);
        let descriptor = IntentDescriptor {
            intent_id: IntentId::from(id.to_owned()),
            owner_plugin: PluginId::from("test"),
            generation: PluginGeneration::new(1),
            display_name: id.into(),
            description: "stub".into(),
            input_schema: json!({"type": "object"}),
            output_schema: json!({"type": "object"}),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
            loop_kind: Some("agent".into()),
            max_tool_iterations: Some(25),
            source: IntentSource::Builtin,
            trust: Some(TrustLevel::Trusted),
            ..Default::default()
        };
        let rec = IntentContributionRecord {
            descriptor,
            expert: expert.clone(),
            generation: 1,
            trust: TrustLevel::Trusted,
        };
        (expert, rec)
    }

    fn build_registry(
        entries: &[(Arc<dyn IntentExpert>, IntentContributionRecord)],
    ) -> IntentRegistry {
        let reg = IntentRegistry::new();
        for (_, rec) in entries {
            reg.register_contribution(rec.clone()).unwrap();
        }
        reg
    }

    fn spec(id: &str, intent_id: &str, mode: SkillMode, body: &str) -> SkillBridgeSpec {
        SkillBridgeSpec {
            id: id.into(),
            intent: intent_id.into(),
            mode,
            body: body.into(),
            allowlist: vec![],
            denylist: vec![],
        }
    }

    #[test]
    fn registry_direct_id_resolves_direct() {
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let resolved = resolve_slash_token("agent", &reg, &[]).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => assert_eq!(e.id(), "agent"),
            other => panic!("expected Direct(agent), got {other:?}"),
        }
    }

    #[test]
    fn leading_slash_is_stripped_before_lookup() {
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let resolved = resolve_slash_token("/agent", &reg, &[]).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => assert_eq!(e.id(), "agent"),
            other => panic!("expected Direct(agent), got {other:?}"),
        }
    }

    #[test]
    fn alias_resolves_to_described_expert() {
        let entries = vec![record("agent", &["chat"])];
        let reg = build_registry(&entries);
        let resolved = resolve_slash_token("/chat", &reg, &[]).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => assert_eq!(e.id(), "agent"),
            other => panic!("expected Direct(agent) via alias, got {other:?}"),
        }
    }

    #[test]
    fn skill_fork_resolves_to_forked_variant() {
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let skills = vec![spec(
            "commit",
            "agent",
            SkillMode::Fork,
            "Write a Conventional Commit.",
        )];
        let resolved = resolve_slash_token("/commit", &reg, &skills).unwrap();
        match resolved {
            ResolvedIntent::Forked {
                intent_id,
                body,
                input,
            } => {
                assert_eq!(intent_id.as_str(), "agent");
                assert_eq!(body, "Write a Conventional Commit.");
                // input is the bare token (leading `/` already stripped)
                assert_eq!(input, "commit");
            }
            other => panic!("expected Forked, got {other:?}"),
        }
    }

    #[test]
    fn intent_id_wins_over_skill_spec_with_same_id() {
        // Register both an intent and a skill spec with id "review";
        // the intent wins. The skill body's "voice" should NOT show up.
        let entries = vec![record("review", &[])];
        let reg = build_registry(&entries);
        let skills = vec![spec(
            "review",
            "agent",
            SkillMode::Fork,
            "Skill body that must not leak",
        )];
        let resolved = resolve_slash_token("/review", &reg, &skills).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => assert_eq!(e.id(), "review"),
            other => panic!("expected Direct(review intent), got {other:?}"),
        }
    }

    #[test]
    fn unknown_token_returns_not_found() {
        let entries = vec![record("agent", &["chat"])];
        let reg = build_registry(&entries);
        let err = resolve_slash_token("/nope", &reg, &[]).unwrap_err();
        assert!(matches!(err, IntentError::NotFound(_)));
        // Also no skills in play — same NotFound path.
        let err = resolve_slash_token("/missing", &reg, &[]).unwrap_err();
        assert!(matches!(err, IntentError::NotFound(_)));
    }

    #[test]
    fn skill_fork_with_missing_inner_returns_not_found() {
        // Skill declares intent: "nope" but registry has nothing by
        // that id. Resolver must surface NotFound BEFORE constructing
        // the Forked variant.
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let skills = vec![spec("commit", "nope", SkillMode::Fork, "Will not run")];
        let err = resolve_slash_token("/commit", &reg, &skills).unwrap_err();
        assert!(matches!(err, IntentError::NotFound(_)));
    }

    #[test]
    fn skill_direct_resolves_to_standalone_bridge() {
        // No inner: the bridge itself is the expert. /echo with mode=Direct
        // must return a "skill:echo" bridge with the spec body as the
        // system prompt.
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let skills = vec![spec(
            "echo",
            "agent",
            SkillMode::Direct,
            "echo-back system prompt",
        )];
        let resolved = resolve_slash_token("/echo", &reg, &skills).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => {
                assert_eq!(e.id(), "skill:echo");
                assert_eq!(e.system_prompt(), "echo-back system prompt");
            }
            other => panic!("expected Direct(standalone bridge), got {other:?}"),
        }
    }

    #[test]
    fn skill_inline_resolves_to_bridge_wrapping_inner() {
        let entries = vec![record("agent", &[])];
        let reg = build_registry(&entries);
        let skills = vec![spec("review", "agent", SkillMode::Inline, "Be terse.")];
        let resolved = resolve_slash_token("/review", &reg, &skills).unwrap();
        match resolved {
            ResolvedIntent::Direct(e) => {
                // Bridge id is namespaced — "skill:<spec.id>".
                assert_eq!(e.id(), "skill:review");
                // system_prompt comes from the inner (the bridge is
                // transparent for system prompt; the inline body is
                // spliced onto the user turn at build_prompt time).
                assert_eq!(e.system_prompt(), "stub-system");
            }
            other => panic!("expected Direct(wrapping inner), got {other:?}"),
        }
    }
}
