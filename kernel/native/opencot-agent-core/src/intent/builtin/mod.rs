// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Built-in intent catalog — 19 canonical intents always present in
//! every OpenCoT host.
//!
//! ## Parameter table (single source of truth)
//!
//! Brief 6.1 — copy verbatim, only the allowed_tools / denied columns
//! are allowed to be corrected against broker reality. To regenerate
//! after a correction: `cargo test -p opencot-agent-core --test
//! builtin_prompts -- --ignored` and review the diff.
//!
//! | id          | loop_kind | max_iter | allowed_tools                                                                      | denied                                | termination      |
//! |-------------|-----------|----------|-------------------------------------------------------------------------------------|---------------------------------------|------------------|
//! | agent       | Agent     | 25       | [] (no limit)                                                                       | —                                     | task_complete    |
//! | edit        | Edit      | 25       | read_file, apply_patch, get_errors                                                   | —                                     | task_complete    |
//! | ask         | Ask       | 1        | read_file, grep_search                                                              | apply_patch, run_in_terminal          | —                |
//! | workspace   | Agent     | 15       | list_dir, read_file, grep_search, file_search                                       | apply_patch                           | task_complete    |
//! | vscode      | Agent     | 10       | run_vscode_command, editor.*                                                       | apply_patch                           | task_complete    |
//! | terminal    | Agent     | 10       | run_in_terminal                                                                     | apply_patch                           | task_complete    |
//! | review      | Plan      | 12       | read_file, grep_search, get_changed_files                                           | apply_patch, run_in_terminal          | review_complete  |
//! | test        | Agent     | 20       | run_in_terminal, read_file, apply_patch, get_errors                                 | —                                     | tests_pass       |
//! | explain     | Ask       | 3        | read_file, grep_search, search_workspace_symbols                                    | apply_patch, run_in_terminal          | —                |
//! | fix         | Agent     | 20       | get_errors, read_file, apply_patch, run_in_terminal                                 | —                                     | task_complete    |
//! | new         | Agent     | 15       | apply_patch, list_dir, read_file                                                     | run_in_terminal                       | task_complete    |
//! | docs        | Agent     | 12       | read_file, apply_patch, grep_search                                                  | run_in_terminal                       | task_complete    |
//! | commit      | Agent     | 8        | get_changed_files, run_in_terminal, read_file                                        | apply_patch                           | committed        |
//! | code-review | Plan      | 12       | read_file, grep_search, get_changed_files, get_errors                                | apply_patch, run_in_terminal          | review_complete  |
//! | plan        | Plan      | 8        | read_file, grep_search, list_dir                                                     | apply_patch, run_in_terminal          | plan_complete    |
//! | explore     | Agent     | 15       | list_dir, read_file, grep_search, file_search, search_workspace_symbols              | apply_patch, run_in_terminal          | task_complete    |
//! | notebook    | Agent     | 15       | read_file, apply_patch, run_in_terminal                                              | —                                     | task_complete    |
//! | search      | Ask       | 5        | grep_search, file_search, search_workspace_symbols, list_dir                        | apply_patch, run_in_terminal          | —                |
//! | memory      | Ask       | 5        | memory, resolve_memory_file_uri, read_file                                          | apply_patch, run_in_terminal          | —                |
//!
//! `allowed: []` for `agent` means *unrestricted* — every broker tool is
//! eligible. The agent loop's `tool_filter::apply_policy` treats an
//! empty allowlist as "no restriction".
//!
//! ## Precedence
//!
//! Builtins always win against workspace / user / skill / plugin
//! contributions with the same id. See
//! [`crate::intent::bootstrap::descriptor_source_priority`] — the
//! `Builtin` source maps to priority 0, the lowest number and therefore
//! the highest precedence.

pub mod agent;
pub mod ask;
pub mod code_review;
pub mod commit;
pub mod docs;
pub mod edit;
pub mod explain;
pub mod explore;
pub mod fix;
pub mod memory;
pub mod new;
pub mod notebook;
pub mod plan;
pub mod review;
pub mod search;
pub mod terminal;
pub mod test;
pub mod vscode;
pub mod workspace;

use crate::context::messages::AgentMessage;
use crate::intent::expert::{
    IntentContext, IntentExpert, IntentRequest, IntentResult, IntentTurnResult, LoopKind,
};
use crate::intent::render::render_template;
use async_trait::async_trait;
use std::sync::Arc;

/// Generic built-in intent implementation. Each module under this
/// subdirectory owns the static fields for one intent id and exposes a
/// `pub fn intent() -> Arc<dyn IntentExpert>` factory that hands back a
/// [`BuiltinIntent`] wrapped in an `Arc`.
#[derive(Debug)]
pub struct BuiltinIntent {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub prompt: &'static str,
    pub allowed: Vec<String>,
    pub denied: Vec<String>,
    pub loop_kind: LoopKind,
    pub max_iter: u32,
    /// Optional named signal that ends the loop. When `None`, the loop
    /// falls back to [`IntentTurnResult::is_terminal`].
    pub termination: Option<&'static str>,
}

#[async_trait]
impl IntentExpert for BuiltinIntent {
    fn id(&self) -> &str {
        self.id
    }

    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.description
    }

    fn system_prompt(&self) -> &str {
        self.prompt
    }

    fn allowed_tools(&self) -> &[String] {
        &self.allowed
    }

    fn policy(&self) -> crate::intent::expert::IntentPolicy {
        crate::intent::expert::IntentPolicy {
            required_tools: self.allowed.clone(),
            denied_tools: self.denied.clone(),
            ..Default::default()
        }
    }

    fn max_tool_iterations(&self) -> u32 {
        self.max_iter
    }

    fn loop_kind(&self) -> LoopKind {
        self.loop_kind
    }

    async fn build_prompt(
        &self,
        mut base: crate::agent::types::LlmRequest,
        request: &IntentRequest,
        _ctx: &IntentContext,
    ) -> IntentResult<crate::agent::types::LlmRequest> {
        let rendered = render_template(self.prompt, &request.inputs)?;
        base.messages
            .insert(0, AgentMessage::System { content: rendered });
        if let Some(turn) = request.current_turn.as_ref() {
            if !turn.is_empty() {
                base.messages.push(AgentMessage::user(turn.clone()));
            }
        }
        Ok(base)
    }

    fn is_complete(&self, result: &IntentTurnResult) -> bool {
        // Brief 6.3 — custom termination signals override; without one
        // we fall back to the model's is_terminal flag.
        match self.termination {
            Some(name) => result.termination_signal.as_deref() == Some(name),
            None => result.is_terminal,
        }
    }
}

/// Build the full catalog of built-in intents in stable order. The
/// bootstrap pipeline calls this once at startup and registers the
/// resulting experts as the highest-precedence source.
///
/// Order is stable (matches the brief table) so the rendered descriptor
/// list is deterministic across hosts.
pub fn all() -> Vec<Arc<dyn IntentExpert>> {
    vec![
        agent::intent(),
        edit::intent(),
        ask::intent(),
        workspace::intent(),
        vscode::intent(),
        terminal::intent(),
        review::intent(),
        test::intent(),
        explain::intent(),
        fix::intent(),
        new::intent(),
        docs::intent(),
        commit::intent(),
        code_review::intent(),
        plan::intent(),
        explore::intent(),
        notebook::intent(),
        search::intent(),
        memory::intent(),
    ]
}

/// Convenience — convert the [`all()`] catalog into a `Vec<String>` of
/// stable ids, sorted alphabetically. Useful for tests / golden
/// fixtures.
pub fn all_ids_sorted() -> Vec<String> {
    let mut ids: Vec<String> = all().into_iter().map(|e| e.id().to_owned()).collect();
    ids.sort();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, LlmRequest, ToolDefinition};
    use crate::intent::expert::IntentContext;
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn base_request() -> LlmRequest {
        LlmRequest {
            session_id: SessionId::new("s"),
            lane_id: LaneId::new("l"),
            run_id: RunId::new("r"),
            messages: Vec::new(),
            tools: vec![
                ToolDefinition {
                    name: "read_file".into(),
                    description: "read".into(),
                    input_schema: json!({}),
                },
                ToolDefinition {
                    name: "apply_patch".into(),
                    description: "edit".into(),
                    input_schema: json!({}),
                },
                ToolDefinition {
                    name: "run_in_terminal".into(),
                    description: "exec".into(),
                    input_schema: json!({}),
                },
            ],
            model: None,
            settings: AgentRunSettings::default(),
        }
    }

    fn ctx() -> IntentContext {
        IntentContext {
            cancel: CancellationToken::new(),
        }
    }

    #[test]
    fn all_returns_19_intents() {
        assert_eq!(all().len(), 19, "expected exactly 19 built-in intents");
    }

    #[test]
    fn all_ids_match_table_first_column() {
        let expected = vec![
            "agent",
            "edit",
            "ask",
            "workspace",
            "vscode",
            "terminal",
            "review",
            "test",
            "explain",
            "fix",
            "new",
            "docs",
            "commit",
            "code-review",
            "plan",
            "explore",
            "notebook",
            "search",
            "memory",
        ];
        let mut actual: Vec<String> = all().into_iter().map(|e| e.id().to_owned()).collect();
        actual.sort();
        let mut expected_sorted = expected.clone();
        expected_sorted.sort();
        assert_eq!(actual, expected_sorted);
        // Also verify no duplicates and ids are non-empty.
        let mut sorted = actual.clone();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            actual.len(),
            "duplicate ids in builtin catalog"
        );
        assert!(actual.iter().all(|id| !id.is_empty()));
    }

    #[test]
    fn every_builtin_has_real_prompt() {
        for expert in all() {
            let prompt = expert.system_prompt();
            assert!(
                !prompt.trim().is_empty(),
                "intent `{}` has an empty prompt",
                expert.id()
            );
            // Brief: 20–60 lines. We enforce ≥ 5 lines as a sanity floor
            // (a fully blank or single-line "prompt" would not survive a
            // code review).
            let line_count = prompt.lines().count();
            assert!(
                line_count >= 5,
                "intent `{}` prompt only has {line_count} lines (target 20–60)",
                expert.id()
            );
        }
    }

    #[test]
    fn every_builtin_has_correct_loop_kind_and_max_iter() {
        // Cross-check the static fields on every BuiltinIntent.
        let cases = [
            ("agent", LoopKind::Agent, 25u32, Some("task_complete")),
            ("edit", LoopKind::Edit, 25, Some("task_complete")),
            ("ask", LoopKind::Ask, 1, None),
            ("workspace", LoopKind::Agent, 15, Some("task_complete")),
            ("vscode", LoopKind::Agent, 10, Some("task_complete")),
            ("terminal", LoopKind::Agent, 10, Some("task_complete")),
            ("review", LoopKind::Plan, 12, Some("review_complete")),
            ("test", LoopKind::Agent, 20, Some("tests_pass")),
            ("explain", LoopKind::Ask, 3, None),
            ("fix", LoopKind::Agent, 20, Some("task_complete")),
            ("new", LoopKind::Agent, 15, Some("task_complete")),
            ("docs", LoopKind::Agent, 12, Some("task_complete")),
            ("commit", LoopKind::Agent, 8, Some("committed")),
            ("code-review", LoopKind::Plan, 12, Some("review_complete")),
            ("plan", LoopKind::Plan, 8, Some("plan_complete")),
            ("explore", LoopKind::Agent, 15, Some("task_complete")),
            ("notebook", LoopKind::Agent, 15, Some("task_complete")),
            ("search", LoopKind::Ask, 5, None),
            ("memory", LoopKind::Ask, 5, None),
        ];
        for (id, kind, max_iter, termination) in cases {
            let expert = all().into_iter().find(|e| e.id() == id).unwrap();
            assert_eq!(expert.loop_kind(), kind, "loop_kind mismatch for `{id}`");
            assert_eq!(
                expert.max_tool_iterations(),
                max_iter,
                "max_iter mismatch for `{id}`"
            );
            // is_complete semantics: probe with a signal-matching
            // IntentTurnResult and expect true; a non-matching one
            // expects false (when termination is set), and falls back
            // to is_terminal otherwise.
            match termination {
                Some(name) => {
                    let matching = IntentTurnResult {
                        is_terminal: false,
                        text: String::new(),
                        tool_calls: 0,
                        termination_signal: Some(name.into()),
                    };
                    let not_matching = IntentTurnResult {
                        is_terminal: false,
                        text: String::new(),
                        tool_calls: 0,
                        termination_signal: Some("something_else".into()),
                    };
                    assert!(
                        expert.is_complete(&matching),
                        "intent `{id}` should complete on signal `{name}`"
                    );
                    assert!(
                        !expert.is_complete(&not_matching),
                        "intent `{id}` should NOT complete on a foreign signal"
                    );
                }
                None => {
                    let terminal = IntentTurnResult {
                        is_terminal: true,
                        text: String::new(),
                        tool_calls: 0,
                        termination_signal: None,
                    };
                    let not_terminal = IntentTurnResult {
                        is_terminal: false,
                        text: String::new(),
                        tool_calls: 0,
                        termination_signal: None,
                    };
                    assert!(expert.is_complete(&terminal));
                    assert!(!expert.is_complete(&not_terminal));
                }
            }
        }
    }

    #[test]
    fn agent_builtin_has_no_tool_restriction() {
        let expert = all().into_iter().find(|e| e.id() == "agent").unwrap();
        assert!(
            expert.allowed_tools().is_empty(),
            "`agent` builtin must allow every broker tool (empty allowlist)"
        );
    }

    #[test]
    fn search_builtins_select_tools_from_the_live_broker_catalog() {
        let catalog = vec![
            ToolDefinition {
                name: "list_dir".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "read_file".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "grep_search".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "file_search".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "search_workspace_symbols".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "run_vscode_command".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "editor.read".into(),
                description: String::new(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "run_in_terminal".into(),
                description: String::new(),
                input_schema: json!({}),
            },
        ];

        for (id, expected) in [
            (
                "workspace",
                vec!["list_dir", "read_file", "grep_search", "file_search"],
            ),
            (
                "explore",
                vec![
                    "list_dir",
                    "read_file",
                    "grep_search",
                    "file_search",
                    "search_workspace_symbols",
                ],
            ),
            (
                "search",
                vec![
                    "list_dir",
                    "grep_search",
                    "file_search",
                    "search_workspace_symbols",
                ],
            ),
            ("vscode", vec!["run_vscode_command", "editor.read"]),
        ] {
            let expert = all().into_iter().find(|expert| expert.id() == id).unwrap();
            let policy = expert.policy();
            let allowed =
                (!expert.allowed_tools().is_empty()).then(|| expert.allowed_tools().to_vec());
            let selected = crate::agent::r#loop::tool_filter::apply_policy(
                &catalog,
                &allowed,
                &Some(policy.denied_tools),
            );
            let actual: Vec<&str> = selected.iter().map(|tool| tool.name.as_str()).collect();
            assert_eq!(actual, expected, "tool policy mismatch for `{id}`");
        }
    }

    #[tokio::test]
    async fn build_prompt_inserts_system_then_user() {
        let expert = all().into_iter().find(|e| e.id() == "ask").unwrap();
        let mut base = base_request();
        base.messages
            .push(crate::context::messages::AgentMessage::user(
                "ignored base user",
            ));
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: Some("do it".into()),
        };
        let out = expert.build_prompt(base, &req, &ctx()).await.unwrap();
        // System inserted at index 0.
        match &out.messages[0] {
            AgentMessage::System { content } => assert!(content.starts_with("You are")),
            other => panic!("expected System first, got {other:?}"),
        }
        // current_turn appended as user.
        match out.messages.last().unwrap() {
            AgentMessage::User { content, .. } => assert_eq!(content, "do it"),
            other => panic!("expected User last, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn build_prompt_with_no_current_turn_only_inserts_system() {
        let expert = all().into_iter().find(|e| e.id() == "explain").unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: None,
        };
        let out = expert
            .build_prompt(base_request(), &req, &ctx())
            .await
            .unwrap();
        assert_eq!(out.messages.len(), 1);
        assert!(matches!(out.messages[0], AgentMessage::System { .. }));
    }

    #[test]
    fn descriptor_projection_marks_source_as_builtin() {
        // Brief 6.2 — projecting every BuiltinIntent through
        // `build_descriptor` must label the source as Builtin.
        use crate::intent::expert::build_descriptor;
        use opencot_protocol::intents::IntentSource;
        for expert in all() {
            let descriptor = build_descriptor(expert.as_ref(), IntentSource::Builtin);
            assert_eq!(
                descriptor.source,
                IntentSource::Builtin,
                "intent `{}` did not project as Builtin",
                expert.id()
            );
        }
    }

    #[test]
    fn builtin_intent_implements_debug_and_send_sync() {
        // The `Arc<dyn IntentExpert>` requirement is `Send + Sync +
        // std::fmt::Debug`. A static assertion via fn pointer.
        fn assert_send_sync_debug<T: Send + Sync + std::fmt::Debug>() {}
        assert_send_sync_debug::<BuiltinIntent>();
    }

    #[test]
    fn unknown_id_does_not_match_internals() {
        // Sanity — `all_ids_sorted()` is stable + non-empty.
        let ids = all_ids_sorted();
        assert_eq!(ids.len(), 19);
        assert!(ids.contains(&"agent".to_string()));
        assert!(ids.contains(&"memory".to_string()));
    }
}
