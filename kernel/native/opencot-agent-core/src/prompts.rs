// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::types::ContextSegment;

pub use opencot_protocol::{AgentMode, ThinkingLevel};

pub const BASE_SYSTEM_PROMPT: &str =
    "You are OpenCoT, a local-first coding agent. Use structured tools when action is required.";

pub fn compose_system_prompt(
    mode: AgentMode,
    base: Option<&str>,
    project_instructions: Option<&str>,
    skills: &[&str],
) -> String {
    compose_system_prompt_with_segments(mode, base, None, project_instructions, skills, None, &[]).0
}

/// 同一份拼装，但把每一段的字节数留出来。
///
/// 拼完之后的字符串里已经没有边界了 —— 想给用户看「系统提示词 / 技能 / 记忆」
/// 各占多少，就必须在**合并之前**记账。字节而不是 token：分词器各provider不同，
/// 字节数是所有 provider 都精确的那个量，渲染层再按 provider 给的 `input` 缩放。
///
/// `persona` 是会话 pin 的那个 agent 的人格正文（`AGENT.md`）。它排在 base 和
/// mode 之后、项目指令之前：先"我是谁"、再"这个仓库怎么做事"，顺序反了会让仓库
/// 约定盖过身份。
///
/// `recalled` 是插件在提问前召回的内容（记忆），每条独立成段。它排在其他段之后：
/// 召回内容与本轮提问最相关，放在末尾离提问最近，也最容易被模型当成"当前上下文"。
///
/// 这个函数是纯的，长度按 UTF-8 字节算（`str::len`），和 JSON 里落盘的口径一致。
pub fn compose_system_prompt_with_segments(
    mode: AgentMode,
    base: Option<&str>,
    persona: Option<&str>,
    project_instructions: Option<&str>,
    skills: &[&str],
    core_memory: Option<&str>,
    recalled: &[&str],
) -> (String, Vec<ContextSegment>) {
    let mut sections: Vec<(String, &'static str)> = Vec::new();
    sections.push((
        base.unwrap_or(BASE_SYSTEM_PROMPT).trim().to_owned(),
        "base",
    ));
    sections.push((
        match mode {
            AgentMode::Plan => "Plan mode: inspect and explain the work first; request approval before mutations.",
            AgentMode::Goal => "Goal mode: pursue the requested outcome and report progress without inventing unrelated work.",
            AgentMode::Agent => "Agent mode: execute the requested work through the available structured tools.",
        }
        .to_owned(),
        "mode",
    ));
    if let Some(persona) = persona.filter(|value| !value.trim().is_empty()) {
        sections.push((persona.trim().to_owned(), "persona"));
    }
    if let Some(instructions) = project_instructions.filter(|value| !value.trim().is_empty()) {
        sections.push((
            format!("Project instructions:\n{}", instructions.trim()),
            "instructions",
        ));
    }
    for skill in skills.iter().copied().filter(|value| !value.trim().is_empty()) {
        sections.push((format!("Skill:\n{}", skill.trim()), "skills"));
    }
    // Core memory comes before per-turn recall: it is the standing working set
    // (who the agent is, what is in flight), while recall is whatever this one
    // question turned up. Reversing them makes the transcript read as if the
    // retrieved fragment outranked the instructions.
    if let Some(memory) = core_memory.filter(|value| !value.trim().is_empty()) {
        sections.push((format!("Memory:\n{}", memory.trim()), "memory"));
    }
    for memory in recalled.iter().copied().filter(|value| !value.trim().is_empty()) {
        sections.push((format!("Recalled context:\n{}", memory.trim()), "memory"));
    }

    // 段与段之间的空行也计入前一节，于是「各段之和 == 拼出来的字符串长度」恒成立
    // —— UI 的占比不会被系统性地低估 2 字节/段。
    let mut segments = Vec::<ContextSegment>::new();
    let mut joined = String::new();
    for (index, (text, kind)) in sections.iter().enumerate() {
        let mut bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
        if index > 0 {
            joined.push_str("\n\n");
            bytes = bytes.saturating_add(2);
        }
        joined.push_str(text);
        match segments.last_mut() {
            Some(last) if last.kind == *kind => last.bytes = last.bytes.saturating_add(bytes),
            _ => segments.push(ContextSegment {
                kind: (*kind).to_owned(),
                bytes,
            }),
        }
    }
    (joined, segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_account_for_every_byte_of_the_joined_prompt() {
        let skills = ["first skill", "second skill"];
        let (prompt, segments) =
            compose_system_prompt_with_segments(AgentMode::Agent, None, None, Some("be brief"), &skills, None, &[]);

        // 各段之和必须等于拼出来的字符串（段间空行已计入前一节）。
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());

        assert_eq!(
            segments.iter().map(|segment| segment.kind.as_str()).collect::<Vec<_>>(),
            vec!["base", "mode", "instructions", "skills"]
        );
        // 两条技能合并成一个 kind，否则图例里会出现两行同名项。
        // 每条技能都带着自己前面那个空行（2 字节）。
        let expected_skill_bytes = "Skill:\nfirst skill".len()
            + 2
            + "Skill:\nsecond skill".len()
            + 2;
        assert_eq!(segments[3].bytes as usize, expected_skill_bytes);
    }

    #[test]
    fn no_instructions_and_no_skills_drops_those_segments_entirely() {
        let (_, segments) = compose_system_prompt_with_segments(AgentMode::Plan, None, None, None, &[], None, &[]);
        assert_eq!(
            segments.iter().map(|segment| segment.kind.as_str()).collect::<Vec<_>>(),
            vec!["base", "mode"]
        );
    }

    #[test]
    fn plain_compose_matches_the_segmented_one() {
        let skills = ["a skill"];
        let plain = compose_system_prompt(AgentMode::Goal, None, Some("rules"), &skills);
        let (segmented, _) =
            compose_system_prompt_with_segments(AgentMode::Goal, None, None, Some("rules"), &skills, None, &[]);
        assert_eq!(plain, segmented);
    }

    #[test]
    fn recalled_memory_is_its_own_segment_and_comes_last() {
        // 记忆排在技能之后：离本轮提问最近，模型更容易把它当"当前上下文"。
        let recalled = ["用户偏好：回答用中文。\n项目：OpenCoT。"];
        let (prompt, segments) = compose_system_prompt_with_segments(
            AgentMode::Agent,
            None,
            None,
            Some("rules"),
            &["a skill"],
            None,
            &recalled,
        );

        assert_eq!(
            segments.iter().map(|segment| segment.kind.as_str()).collect::<Vec<_>>(),
            vec!["base", "mode", "instructions", "skills", "memory"]
        );
        assert!(prompt.contains("Recalled context:"));
        assert!(prompt.contains("用户偏好"));
        // 字节仍然守恒：加了记忆也不能让占比加起来对不上。
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());
    }

    #[test]
    fn no_recall_means_no_memory_segment() {
        let (_, segments) =
            compose_system_prompt_with_segments(AgentMode::Agent, None, None, None, &[], None, &["   "]);
        assert!(
            segments.iter().all(|segment| segment.kind != "memory"),
            "blank recall must not create an empty section"
        );
    }

    /// 身份在仓库约定之前：先"我是谁"，再"这个仓库怎么做事"。反过来的话，
    /// 一份写得比较强势的 AGENTS.md 会把 agent 的人格压过去。
    #[test]
    fn the_persona_comes_before_the_project_instructions() {
        let (prompt, segments) = compose_system_prompt_with_segments(
            AgentMode::Agent,
            None,
            Some("You are Reviewer. # Boundaries\nNever push."),
            Some("Use pnpm."),
            &[],
            None,
            &[],
        );
        assert_eq!(
            segments
                .iter()
                .map(|segment| segment.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["base", "mode", "persona", "instructions"]
        );
        let persona_at = prompt.find("You are Reviewer.").expect("persona");
        let instructions_at = prompt.find("Use pnpm.").expect("instructions");
        assert!(persona_at < instructions_at, "{prompt}");
        let measured: usize = segments.iter().map(|segment| segment.bytes as usize).sum();
        assert_eq!(measured, prompt.len());
    }

    #[test]
    fn a_blank_persona_adds_no_section() {
        let (prompt, segments) = compose_system_prompt_with_segments(
            AgentMode::Agent,
            None,
            Some("   "),
            None,
            &[],
            None,
            &[],
        );
        assert!(segments.iter().all(|segment| segment.kind != "persona"));
        assert!(!prompt.is_empty());
    }
}
