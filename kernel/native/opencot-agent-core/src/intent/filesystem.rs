// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! File-system mounted intents.
//!
//! A user / prebuilt intent is a directory shaped like:
//!
//! ```text
//! <root>/<intentId>/
//!   meta.json            ← canonical (snake_case) OR legacy (camelCase)
//!   system-prompt.md     ← required
//!   tools.json           ← optional legacy overlay
//! ```
//!
//! `FileSystemIntent::load_from_dir` is the single entry point. It
//! delegates the heavy lifting to
//! [`crate::intent::schema::normalize_intent_dir`], then fills the
//! public struct from the normalised package. Public field set is
//! unchanged — only the loader body moved.
//!
//! `discover_user_intents` is a convenience wrapper that scans
//! `<home>/.opencot/intents/` and yields one intent per sub-directory;
//! it uses the scanner's user-scope single-root shape so we don't pull
//! in the multi-root [`crate::intent::scanner::IntentScanner`].

use crate::intent::expert::{
    IntentContext, IntentError, IntentExpert, IntentPolicy, IntentRequest, IntentResult, LoopKind,
};
use crate::intent::render::render_template;
use crate::intent::schema::normalize_intent_dir;
use async_trait::async_trait;
use std::path::{Path, PathBuf};

pub use crate::intent::schema::{META_FILE, PROMPT_FILE, TOOLS_FILE};

pub const INTENTS_SUBDIR: &str = "intents";

#[derive(Debug, Clone)]
pub struct FileSystemIntent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub policy: IntentPolicy,
    pub allowed_tools: Vec<String>,
    pub denied_tools: Vec<String>,
    pub max_iterations: u32,
    pub loop_kind: LoopKind,
    pub termination_signal: Option<String>,
    pub source_dir: PathBuf,
}

impl FileSystemIntent {
    /// Load an intent from a directory containing `meta.json`,
    /// `system-prompt.md`, and (optionally) `tools.json`. Missing
    /// `tools.json` is fine; missing `meta.json` or `system-prompt.md`
    /// is an error.
    pub fn load_from_dir(dir: impl AsRef<Path>) -> IntentResult<Self> {
        let dir = dir.as_ref();
        let pkg = normalize_intent_dir(dir)?;

        // Description fallback matches the previous behaviour: empty
        // description gets synthesised from the id.
        let description = if pkg.description.is_empty() {
            format!("filesystem intent `{}`", pkg.id)
        } else {
            pkg.description.clone()
        };
        // `name` falls back to the id when meta.json doesn't supply one.
        let name = if pkg.name.is_empty() {
            pkg.id.clone()
        } else {
            pkg.name.clone()
        };

        // Compute the derived fields BEFORE the move of `pkg.system_prompt`.
        let allowed_tools = pkg.allowed_tools();
        let denied_tools = pkg.denied_tools();
        let source_dir = pkg.source_dir.clone();

        Ok(Self {
            id: pkg.id,
            name,
            description,
            system_prompt: pkg.system_prompt,
            policy: pkg.policy.clone(),
            allowed_tools,
            denied_tools,
            max_iterations: pkg.max_iterations,
            loop_kind: pkg.loop_kind,
            termination_signal: pkg.termination_signal,
            source_dir,
        })
    }
}

#[async_trait]
impl IntentExpert for FileSystemIntent {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }

    fn policy(&self) -> IntentPolicy {
        self.policy.clone()
    }

    fn max_tool_iterations(&self) -> u32 {
        self.max_iterations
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
        let rendered_system = render_template(&self.system_prompt, &request.inputs)?;
        if !rendered_system.is_empty() {
            base.messages.insert(
                0,
                crate::context::messages::AgentMessage::System {
                    content: rendered_system,
                },
            );
        }
        if let Some(turn) = request.current_turn.as_ref() {
            if !turn.is_empty() {
                base.messages
                    .push(crate::context::messages::AgentMessage::user(turn.clone()));
            }
        }
        Ok(base)
    }
}

/// Walk `<home>/.opencot/intents/<id>/` and load every sub-directory
/// that contains a `meta.json`. Sub-directories that fail to load are
/// logged (caller-supplied callback) and skipped — never panic.
pub fn discover_user_intents<F>(
    home: impl AsRef<Path>,
    mut on_warn: F,
) -> IntentResult<Vec<FileSystemIntent>>
where
    F: FnMut(&Path, &IntentError),
{
    let intents_dir = home.as_ref().join(".opencot").join("intents");
    if !intents_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let entries = std::fs::read_dir(&intents_dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match FileSystemIntent::load_from_dir(&path) {
            Ok(intent) => out.push(intent),
            Err(error) => on_warn(&path, &error),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, LlmRequest};
    use crate::context::messages::AgentMessage;
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    fn write_meta(dir: &Path, body: serde_json::Value) {
        write(dir, META_FILE, &serde_json::to_string(&body).unwrap());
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

    #[test]
    fn loads_minimal_intent() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("agent");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "agent",
                "description": "general-purpose coding agent",
                "loopKind": "agent",
            }),
        );
        write(&intent_dir, PROMPT_FILE, "You are an OpenCoT agent.\n");
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        assert_eq!(intent.id, "agent");
        assert_eq!(intent.name, "agent");
        assert_eq!(intent.description, "general-purpose coding agent");
        assert_eq!(intent.loop_kind, LoopKind::Agent);
        assert!(intent.allowed_tools.is_empty());
        assert!(intent.denied_tools.is_empty());
    }

    #[test]
    fn loads_with_tools_json_and_merges_required_optional() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("review");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "review", "loopKind": "agent"}));
        write(&intent_dir, PROMPT_FILE, "You review code.\n");
        write(
            &intent_dir,
            TOOLS_FILE,
            r#"{
                "required": ["read_file", "grep_search"],
                "optional": ["get_errors"],
                "denied": ["run_in_terminal", "apply_patch"]
            }"#,
        );
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        assert_eq!(
            intent.allowed_tools,
            vec![
                "read_file".to_string(),
                "grep_search".to_string(),
                "get_errors".to_string()
            ]
        );
        assert_eq!(
            intent.denied_tools,
            vec!["run_in_terminal".to_string(), "apply_patch".to_string()]
        );
        // Policy required_tools mirrors the required subset (not the
        // merged allowed_tools — optional lands in `recommended_tools`).
        assert_eq!(
            intent.policy.required_tools,
            vec!["read_file".to_string(), "grep_search".to_string()]
        );
        assert_eq!(
            intent.policy.recommended_tools,
            vec!["get_errors".to_string()]
        );
        // effective_allowed_tools dedupes + subtracts denied → empty
        // (run_in_terminal & apply_patch denied; everything else allow).
        let eff = intent.policy.effective_allowed_tools();
        assert_eq!(eff.len(), 3);
        assert!(eff.contains(&"read_file".to_string()));
        assert!(eff.contains(&"grep_search".to_string()));
        assert!(eff.contains(&"get_errors".to_string()));
    }

    #[test]
    fn rejects_missing_meta_json() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("broken");
        std::fs::create_dir(&intent_dir).unwrap();
        write(&intent_dir, PROMPT_FILE, "x");
        let err = FileSystemIntent::load_from_dir(&intent_dir).unwrap_err();
        assert!(matches!(err, IntentError::Invalid(_)));
        assert!(format!("{err}").contains("meta.json missing"));
    }

    #[test]
    fn rejects_missing_prompt() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("broken");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "broken"}));
        let err = FileSystemIntent::load_from_dir(&intent_dir).unwrap_err();
        assert!(format!("{err}").contains("system-prompt.md missing"));
    }

    #[test]
    fn rejects_invalid_meta_json() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("broken");
        std::fs::create_dir(&intent_dir).unwrap();
        write(&intent_dir, META_FILE, "{not json");
        write(&intent_dir, PROMPT_FILE, "x");
        let err = FileSystemIntent::load_from_dir(&intent_dir).unwrap_err();
        assert!(matches!(err, IntentError::Invalid(_)));
    }

    #[test]
    fn default_loop_kind_is_ask_when_meta_omits_it() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("ask");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "ask"}));
        write(&intent_dir, PROMPT_FILE, "x");
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        assert_eq!(intent.loop_kind, LoopKind::Ask);
    }

    #[test]
    fn missing_tools_json_is_fine() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("lite");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "lite"}));
        write(&intent_dir, PROMPT_FILE, "x");
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        assert!(intent.allowed_tools.is_empty());
        assert!(intent.denied_tools.is_empty());
    }

    #[test]
    fn discover_yields_nothing_when_root_missing() {
        let dir = tempdir().unwrap();
        let out = discover_user_intents(dir.path(), |_, _| {
            panic!("callback must not fire for missing root");
        })
        .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn discover_walks_subdirectory_and_skips_broken() {
        let dir = tempdir().unwrap();
        let intents_root = dir.path().join(".opencot").join("intents");
        std::fs::create_dir_all(&intents_root).unwrap();

        let good_dir = intents_root.join("good");
        std::fs::create_dir(&good_dir).unwrap();
        write_meta(&good_dir, json!({"id": "good"}));
        write(&good_dir, PROMPT_FILE, "ok");

        let broken_dir = intents_root.join("broken");
        std::fs::create_dir(&broken_dir).unwrap();
        // No meta.json → should be skipped, not panic.
        let broken_path = broken_dir.clone();
        let out = discover_user_intents(dir.path(), |path, _err| {
            assert_eq!(path, broken_path);
        })
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "good");
    }

    #[tokio::test]
    async fn build_prompt_splices_inputs_into_system_prompt_and_user_turn() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("greet");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "greet", "loopKind": "ask"}));
        write(
            &intent_dir,
            PROMPT_FILE,
            "Hello {{inputs.name}}, answer with one word.",
        );
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        let req = IntentRequest {
            inputs: json!({"name": "world"}),
            current_turn: Some("ask now".into()),
        };
        let out = intent.build_prompt(base(), &req, &ctx()).await.unwrap();
        // Expect [System(rendered), User(turn)].
        assert_eq!(out.messages.len(), 2);
        match &out.messages[0] {
            AgentMessage::System { content } => {
                assert_eq!(content, "Hello world, answer with one word.");
            }
            other => panic!("expected System first, got {other:?}"),
        }
        match &out.messages[1] {
            AgentMessage::User { content, .. } => {
                assert_eq!(content, "ask now");
            }
            other => panic!("expected User second, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn build_prompt_without_current_turn_skips_user_message() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("silent");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "silent"}));
        write(&intent_dir, PROMPT_FILE, "system-only");
        let intent = FileSystemIntent::load_from_dir(&intent_dir).unwrap();
        let req = IntentRequest {
            inputs: json!({}),
            current_turn: None,
        };
        let out = intent.build_prompt(base(), &req, &ctx()).await.unwrap();
        assert_eq!(out.messages.len(), 1);
        match &out.messages[0] {
            AgentMessage::System { content } => assert_eq!(content, "system-only"),
            other => panic!("expected System, got {other:?}"),
        }
    }
}
