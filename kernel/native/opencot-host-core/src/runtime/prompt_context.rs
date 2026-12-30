// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Workspace-scoped prompt context. The host owns discovery so providers only
//! receive bounded, explicitly assembled text through the existing run request.

use opencot_agent_core::agent::types::ContextSegment;
use opencot_agent_core::prompts::compose_system_prompt_with_segments;
use opencot_protocol::AgentMode;
use serde_json::Value;
use std::fs;
use std::path::Path;

const MAX_PROJECT_INSTRUCTIONS: usize = 16 * 1024;
/// How many skill lines reach the prompt.
///
/// A line is `Name — description`, so this is a listing an agent can be asked to
/// read out, not a pin. It was 16, which silently dropped half of an installed
/// set of 30 — and a model told "the skills above" while the list stops mid-way
/// answers with what it can see.
const MAX_SKILLS: usize = 64;
/// Ceiling for one skill line.
///
/// Bounded hard because the *count* went up: 64 lines at the old 4 KB each would
/// be a quarter of a megabyte of standing prompt. A description that does not
/// fit in 320 characters is a description the catalog should have trimmed.
const MAX_SKILL_BYTES: usize = 320;
/// Characters of recalled context that reach the prompt.
///
/// Character budget, not bytes: `take` on chars cannot split a UTF-8 sequence,
/// and 8 K chars is the same order as the protocol's 8 KB byte ceiling for
/// ASCII while staying safe for CJK.
const MAX_INJECTED_CONTEXT_CHARS: usize = 8 * 1024;

pub(crate) fn compose(
    mode: AgentMode,
    workspace_root: Option<&Path>,
    // The pinned agent's own memory directory, when the session pinned one.
    // Passed in rather than derived: only the host knows the workspace root and
    // the session's composition, and keeping assembly a pure function is what
    // lets the layering be tested without a database.
    persona_memory: Option<&Path>,
    persona: Option<&str>,
    // The expert layer this session pinned, already rendered. Passed in for the
    // same reason the persona is: assembly stays a pure function, and the host is
    // the only place that knows both the database and the directories.
    expert: Option<&str>,
    metadata: Option<&Value>,
) -> (String, Vec<ContextSegment>) {
    let file_instructions = workspace_root
        .and_then(load_workspace_instructions)
        .unwrap_or_default();
    let explicit_instructions = metadata
        .and_then(|value| value.get("projectInstructions"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .chars()
                .take(MAX_PROJECT_INSTRUCTIONS)
                .collect::<String>()
        })
        .unwrap_or_default();
    let mut instruction_text = file_instructions;
    if !explicit_instructions.is_empty() {
        if !instruction_text.is_empty() {
            instruction_text.push_str("\n\n");
        }
        instruction_text.push_str(&explicit_instructions);
    }
    let skills = metadata
        .and_then(|value| value.get("skills"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .take(MAX_SKILLS)
        .map(|value| value.chars().take(MAX_SKILL_BYTES).collect::<String>())
        .collect::<Vec<_>>();
    let skill_refs = skills.iter().map(String::as_str).collect::<Vec<_>>();
    // An agent on `auto` is not told what is installed — only how many, and
    // which tool lists them. The sentence belongs with the instructions rather
    // than inside the (empty) skill list, because it is a rule about how to
    // treat a list that is not there.
    if let Some(note) = metadata
        .and_then(|value| value.get("skillsAuto"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !instruction_text.is_empty() {
            instruction_text.push_str("\n\n");
        }
        instruction_text.push_str(note);
    }
    // 本会话引用的知识库（composer 的知识库选择器写入 knowledge.sqlite，host 组装
    // 提示时读出来）。只列出可检索的来源，并告诉模型用哪个工具 —— 否则界面上勾上了
    // 引用，模型却不知道有这回事。
    let knowledge_refs = metadata
        .and_then(|value| value.get("knowledgeRefs"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    let before_knowledge = instruction_text.len();
    if !knowledge_refs.is_empty() {
        if !instruction_text.is_empty() {
            instruction_text.push_str("\n\n");
        }
        instruction_text.push_str("Knowledge bases available to this session:\n");
        for line in &knowledge_refs {
            instruction_text.push_str("- ");
            instruction_text.push_str(line);
            instruction_text.push('\n');
        }
        instruction_text.push_str(
            "Use the `knowledge_search` tool to look things up in these knowledge bases; \
             searches from this session are restricted to them.",
        );
    }
    // Recalled memory (a plugin's `UserPromptSubmit` output, or anything else
    // that arrives as `injectedContext`). Truncated at the same ceiling the
    // protocol enforces, so a caller that bypasses the wire (resume, tests) also
    // cannot crowd out the transcript.
    let recalled = metadata
        .and_then(|value| value.get("injectedContext"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .chars()
                .take(MAX_INJECTED_CONTEXT_CHARS)
                .collect::<String>()
        })
        .unwrap_or_default();
    let recalled_refs: Vec<&str> = if recalled.is_empty() {
        Vec::new()
    } else {
        vec![recalled.as_str()]
    };
    // The standing working set: `.opencot/memory/{identity,state,references}.md`,
    // with the pinned agent's own layer read over it file by file. Read on every
    // turn rather than cached, because the point of the files is that a person
    // (or the agent, between turns) can edit them and see the change on the next
    // request.
    let core_memory = workspace_root
        .map(|root| crate::memory_files::CoreMemory::load_layered(root, persona_memory))
        .and_then(|memory| memory.render());
    // Private standalone memory is supplied only by the local owner turn.
    // Keep its budget separate from keyword recall and project instructions.
    let owner_memory = metadata
        .and_then(|value| value.get("ownerMemory"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 28 * 1024);
    let core_memory = match (core_memory, owner_memory) {
        (Some(shared), Some(private)) => Some(format!("{shared}\n\n{private}")),
        (None, Some(private)) => Some(private.to_owned()),
        (shared, None) => shared,
    };
    // The mounted intent card, when the run resolved one.
    //
    // It rides with the persona rather than getting its own section because
    // `compose_system_prompt_with_segments` has no intents slot, and adding one
    // would change a signature every caller and test passes through. The order
    // is what matters and it is preserved: identity, then what that identity may
    // invoke, then project instructions.
    // The agent's persona and the expert layer are one identity, in that order:
    // the agent is the role, the expert is the layer stacked on it.
    //
    // Folded into one string rather than pushed as separate segments because
    // `compose_system_prompt_with_segments` has no expert slot, exactly like the
    // intent card below — and the order that matters is preserved: identity, then
    // what that identity may invoke, then project instructions.
    let identity = match (persona, expert) {
        (Some(persona), Some(expert)) => Some(format!("{}\n\n{}", persona.trim(), expert.trim())),
        (Some(persona), None) => Some(persona.to_owned()),
        (None, Some(expert)) => Some(expert.to_owned()),
        (None, None) => None,
    };
    let mut identity_block = match (identity.as_deref(), render_intents(metadata)) {
        (Some(identity), Some(intents)) => Some(format!("{identity}\n\n{intents}")),
        (Some(identity), None) => Some(identity.to_owned()),
        (None, Some(intents)) => Some(intents),
        (None, None) => None,
    };
    // What this run may switch itself onto. After the identity and the mounted
    // intents because it is a capability of the run rather than of who the agent
    // is — and absent entirely for a single-model agent, which is most of them.
    if let Some(models) = render_models(metadata) {
        identity_block = Some(match identity_block {
            Some(existing) => format!("{existing}\n\n{models}"),
            None => models,
        });
    }
    let persona_with_intents = identity_block;
    let (prompt, mut segments) = compose_system_prompt_with_segments(
        mode,
        None,
        persona_with_intents.as_deref(),
        (!instruction_text.is_empty()).then_some(instruction_text.as_str()),
        &skill_refs,
        core_memory.as_deref(),
        &recalled_refs,
    );
    // This section was already included in instructions. Split, never count it twice.
    if !knowledge_refs.is_empty() {
        if let Some(instructions) = segments.iter_mut().find(|s| s.kind == "instructions") {
            let bytes = (instruction_text.len().saturating_sub(before_knowledge) as u64).min(instructions.bytes);
            instructions.bytes -= bytes;
            segments.push(ContextSegment { kind: "knowledge".into(), bytes });
        }
    }
    (prompt, segments)
}

/// The models this run may switch between, when the agent has a choice.
///
/// `metadata.models` is `Agent::models_it_may_use` as `agents::pinned` resolved
/// it, and `metadata.modelNow` is the model this turn actually dispatched on —
/// both facts are needed: the list alone leaves the model unsure which entry it
/// is currently running as, which is exactly the state in which it would
/// "switch" to the model it is already on.
///
/// A single-entry list renders nothing. Advertising "you may switch between
/// [x]" when the only alternative is `x` is an instruction to do something
/// impossible, and the tool would refuse it.
fn render_models(metadata: Option<&Value>) -> Option<String> {
    let models: Vec<&str> = metadata
        .and_then(|value| value.get("models"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if models.len() < 2 {
        return None;
    }
    let current = metadata
        .and_then(|value| value.get("modelNow"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut text = String::from("## Model choice\n");
    if let Some(current) = current {
        text.push_str(&format!("This turn runs on {current}.\n"));
    }
    text.push_str("You may move this conversation onto any of:\n");
    for model in models {
        if Some(model) == current {
            text.push_str(&format!("- {model} (current)\n"));
        } else {
            text.push_str(&format!("- {model}\n"));
        }
    }
    text.push_str(
        "Switch with `switch_model` when another one fits the task better — a cheaper model \
         for a quick lookup, a stronger one for a hard review. The switch takes effect from \
         the next message, not this one.",
    );
    Some(text)
}

/// One `Config` heading plus a bullet per mounted intent.
///
/// `metadata.intents` is the list `agents::pinned::with_intent_manifest` built:
/// the card's members as `id - description`, in card order. The bodies are
/// deliberately absent — the model is told to call `intent_load` for the one it
/// needs, which is what keeps a 19-intent card from costing ~10k tokens a turn.
fn render_intents(metadata: Option<&Value>) -> Option<String> {
    let lines: Vec<&str> = metadata
        .and_then(|value| value.get("intents"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let heading = metadata
        .and_then(|value| value.get("intentsHeading"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("this agent");
    let mut text = format!("## Mounted intents ({heading})\n");
    for line in lines {
        text.push_str("- ");
        text.push_str(line);
        text.push('\n');
    }
    if let Some(note) = metadata
        .and_then(|value| value.get("intentsNote"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        text.push('\n');
        text.push_str(note);
    }
    Some(text.trim_end().to_owned())
}

fn load_workspace_instructions(root: &Path) -> Option<String> {    let path = root.join("AGENTS.md");
    let content = fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_PROJECT_INSTRUCTIONS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_workspace_agents_and_explicit_skills_with_bounds() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("AGENTS.md"), "workspace rules").unwrap();
        let metadata = serde_json::json!({
            "projectInstructions": "run tests",
            "skills": ["skill-a", "skill-b"]
        });
        let (prompt, segments) = compose(AgentMode::Agent, Some(directory.path()), None, None, None, Some(&metadata));
        assert!(prompt.contains("workspace rules"));
        assert!(prompt.contains("run tests"));
        assert!(prompt.contains("skill-a"));
        assert!(prompt.contains("skill-b"));
        // åˆ†æ®µå¿…é¡»è¦†ç›–æœ€ç»ˆå­—ç¬¦ä¸²çš„æ¯ä¸€ä¸ªå­—èŠ‚ï¼Œå¦åˆ™ UI çš„å æ¯”ä¼šç³»ç»Ÿæ€§åä½Žã€‚
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());
        assert!(segments.iter().any(|segment| segment.kind == "skills"));
    }

    #[test]
    fn core_memory_files_become_a_memory_segment_before_the_recall() {
        let directory = tempdir().unwrap();
        let memory_dir = crate::memory_files::memory_dir(directory.path());
        fs::create_dir_all(&memory_dir).unwrap();
        fs::write(memory_dir.join("identity.md"), "You review migrations.").unwrap();
        fs::write(memory_dir.join("state.md"), "Waiting on the schema bump.").unwrap();
        let metadata = serde_json::json!({ "injectedContext": "recalled fragment" });

        let (prompt, segments) = compose(
            AgentMode::Agent,
            Some(directory.path()),
            None,
            Some("You are Reviewer. # Boundaries\nNever push."),
            None,
            Some(&metadata),
        );
        assert!(prompt.contains("You review migrations."), "{prompt}");
        assert!(prompt.contains("Waiting on the schema bump."), "{prompt}");
        // Standing memory must come before the per-turn recall: the other order
        // reads as if a retrieved fragment outranked the working set.
        let core_at = prompt.find("You review migrations.").unwrap();
        let recall_at = prompt.find("recalled fragment").unwrap();
        assert!(core_at < recall_at, "{prompt}");
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len(), "segments must cover the prompt");
    }

    #[test]
    fn a_workspace_without_core_memory_is_unchanged() {
        let directory = tempdir().unwrap();
        let (prompt, _) = compose(AgentMode::Agent, Some(directory.path()), None, None, None, None);
        assert!(!prompt.contains("Core memory"), "{prompt}");
    }

    #[test]
    fn the_pinned_agent_memory_overrides_the_workspace_copy_file_by_file() {
        let directory = tempdir().unwrap();
        let workspace_memory = crate::memory_files::memory_dir(directory.path());
        fs::create_dir_all(&workspace_memory).unwrap();
        fs::write(workspace_memory.join("identity.md"), "shared identity").unwrap();
        fs::write(workspace_memory.join("state.md"), "shared state").unwrap();

        let persona_memory = directory.path().join(".opencot/agents/agent.reviewer/memory");
        fs::create_dir_all(&persona_memory).unwrap();
        // identity is overridden, state is not — one file each way, so the test
        // fails if the rule ever becomes all-or-nothing.
        fs::write(persona_memory.join("identity.md"), "reviewer identity").unwrap();

        let (prompt, _) = compose(
            AgentMode::Agent,
            Some(directory.path()),
            Some(&persona_memory),
            None,
            None,
            None,
        );
        assert!(prompt.contains("reviewer identity"), "{prompt}");
        assert!(!prompt.contains("shared identity"), "{prompt}");
        assert!(prompt.contains("shared state"), "{prompt}");
    }

    #[test]
    fn injected_context_becomes_a_memory_segment() {
        // æ’ä»¶åœ¨æé—®å‰å¬å›žçš„å†…å®¹èµ° `injectedContext`ï¼Œå¿…é¡»è‡ªæˆä¸€æ®µ â€”â€” è¿™æ­£æ˜¯é¢æ¿
        // ä¸Šã€Œè®°å¿†ã€é‚£ä¸€è¡Œçš„å”¯ä¸€æ¥æºï¼Œæ··è¿›æŒ‡ä»¤æ®µå°±ä¼šæ˜¾ç¤ºæˆã€Œç³»ç»Ÿæç¤ºè¯ã€ã€‚
        let metadata = serde_json::json!({
            "injectedContext": "ç”¨æˆ·åå¥½ï¼šå›žç­”ç”¨ä¸­æ–‡ã€‚"
        });
        let (prompt, segments) = compose(AgentMode::Agent, None, None, None, None, Some(&metadata));
        assert!(prompt.contains("Recalled context:"));
        assert!(prompt.contains("ç”¨æˆ·åå¥½"));
        let memory = segments
            .iter()
            .find(|segment| segment.kind == "memory")
            .expect("memory segment");
        assert!(memory.bytes > 0);
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());
    }

    #[test]
    fn oversized_recall_is_truncated_before_it_reaches_the_prompt() {
        let metadata = serde_json::json!({
            "injectedContext": "è®°".repeat(MAX_INJECTED_CONTEXT_CHARS + 500)
        });
        let (prompt, segments) = compose(AgentMode::Agent, None, None, None, None, Some(&metadata));
        // æˆªæ–­åŽä»å¿…é¡»æ˜¯åˆæ³• UTF-8ï¼ˆæŒ‰å­—ç¬¦å–ï¼‰ï¼Œä¸”ä¸è¶…è¿‡é¢„ç®—ã€‚
        let memory = segments
            .iter()
            .find(|segment| segment.kind == "memory")
            .expect("memory segment");
        assert!(memory.bytes as usize <= MAX_INJECTED_CONTEXT_CHARS * 3 + 64);
        assert!(prompt.chars().count() < MAX_INJECTED_CONTEXT_CHARS + 2_000);
    }

    #[test]
    fn knowledge_refs_become_an_instruction_note() {
        let metadata = serde_json::json!({
            "knowledgeRefs": ["星桥计划案例 (10 documents, mode: auto)"]
        });
        let (prompt, segments) = compose(AgentMode::Agent, None, None, None, None, Some(&metadata));
        assert!(prompt.contains("Knowledge bases available to this session"));
        assert!(prompt.contains("星桥计划案例"));
        assert!(prompt.contains("knowledge_search"));
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());
    }

    #[test]
    fn ignores_missing_agents_file() {
        let directory = tempdir().unwrap();
        let (prompt, _) = compose(AgentMode::Plan, Some(directory.path()), None, None, None, None);
        assert!(prompt.contains("Plan mode"));
        assert!(!prompt.contains("Project instructions:"));
    }
}
