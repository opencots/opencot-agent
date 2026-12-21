// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The Codex-style thread title: one background LLM call after the first user
//! message, capped input, a short result, and a deterministic fallback.
//!
//! Naming a session after the *verbatim first message* reads like a transcript,
//! not a topic — "你好 你现在能做什么事情。" is not what the rail should say.
//! Codex fixes it by asking a model for a title whenever an unnamed thread gets
//! its first completed user message: the whole prompt is capped at 960 bytes,
//! the reply is structured, and the title is "preferably under five words or 36
//! characters". This mirrors that: `retitle_session` is fire-and-forget after
//! the placeholder title is written, and a failed call leaves the placeholder
//! in place rather than blanking the row.

use anyhow::{anyhow, bail, Result};
use opencot_agent_core::agent::stream::next_event;
use opencot_agent_core::agent::types::{AgentRunSettings, LlmEvent, LlmRequest};
use opencot_agent_core::context::messages::AgentMessage;
use opencot_agent_core::ports::LlmPort;
use opencot_protocol::{LaneId, RunId, SessionId};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::adapters::SharedHostState;
use crate::now_ms;

/// Codex caps the naming prompt at 960 bytes. A title does not need the rest.
pub const TITLE_INPUT_BYTES: usize = 960;
/// Codex asks for "under five words or 36 characters"; 36 is the ceiling.
pub const TITLE_MAX_CHARS: usize = 36;

/// The instruction the model gets. It must return *only* the title: a model
/// that explains itself produces a title the rail has to ellipsise anyway.
fn title_prompt(prompt: &str) -> String {
    format!(
        "Give this conversation a short title, preferably under five words or {TITLE_MAX_CHARS} characters. \
         Reply with only the title itself — no quotes, no trailing punctuation, no explanation.\n\n\
         Conversation: {prompt}"
    )
}

/// Cut `text` to at most `max` bytes on a UTF-8 boundary.
fn truncate_to_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Turn the model's raw answer into a rail title: strip wrapper quotes, trailing
/// punctuation, and clamp to the character ceiling.
pub fn clean_title(raw: &str) -> String {
    let mut title = raw.trim().to_string();
    let pairs = [('"', '"'), ('\'', '\''), ('「', '」'), ('“', '”'), ('‘', '’')];
    for (open, close) in pairs {
        if title.starts_with(open) && title.ends_with(close) && title.len() >= 2 {
            title = title[open.len_utf8()..title.len() - close.len_utf8()].to_string();
            break;
        }
    }
    title = title
        .trim_matches(|c: char| {
            c.is_ascii_punctuation() || matches!(c, '，' | '。' | '、' | '！' | '？' | '：' | '；' | ' ')
        })
        .to_string();
    title.chars().take(TITLE_MAX_CHARS).collect()
}

/// Ask the model for a title and write it over the placeholder.
///
/// `llm` and `prompt` come from the run that just started; the model used is
/// the session's own, which is exactly Codex's fallback when its preferred
/// cheap naming model is not available. Failure is returned, not swallowed, so
/// the caller can log it and keep the placeholder.
pub async fn retitle_session(
    state: &SharedHostState,
    llm: &Arc<dyn LlmPort>,
    session_id: &SessionId,
    prompt: &str,
) -> Result<()> {
    let input = truncate_to_bytes(prompt, TITLE_INPUT_BYTES);
    /*
     * 用**会话自己的模型**（注释一直这么说，代码此前传的是 `None`）。
     *
     * `None` 在适配器里的语义是"用 provider 记录里的第一个模型"（`adapters/llm.rs:511`），
     * 于是每次生成标题都会绕过会话 pin —— trace 里那些"不明 model"就是它。
     * 锁只在这个作用域里持有：`stream()` 是 await，握着锁过 await 会死锁。
     */
    let pinned_model = match state.lock() {
        Ok(guard) => crate::session::composition::load(&guard.runtime, session_id.as_str())
            .ok()
            .and_then(|composition| composition.snapshot.model_id),
        // 锁中毒（别处 panic 过）就退回旧行为：让 provider 用默认模型，
        // 总好过因为一个标题把整轮拖红。
        Err(_) => None,
    };
    let request = LlmRequest {
        session_id: session_id.clone(),
        lane_id: LaneId::new("title"),
        run_id: RunId::new(format!("title-{}", uuid::Uuid::new_v4())),
        messages: vec![AgentMessage::user(title_prompt(input))],
        tools: Vec::new(),
        model: pinned_model,
        settings: AgentRunSettings::default(),
    };
    let cancel = CancellationToken::new();
    let mut stream = llm
        .stream(request, cancel.clone())
        .await
        .map_err(|error| anyhow!("title generation failed: {error}"))?;
    let mut raw = String::new();
    loop {
        match next_event(&mut stream, &cancel)
            .await
            .map_err(|error| anyhow!("title generation failed: {error}"))?
        {
            Some(LlmEvent::TextDelta { text }) => raw.push_str(&text),
            Some(LlmEvent::ThinkingDelta { .. }) | Some(LlmEvent::Usage { .. }) => {}
            Some(LlmEvent::ToolCall { .. }) => {
                bail!("title generation failed: the model asked for a tool call");
            }
            Some(LlmEvent::Completed) | None => break,
        }
    }
    let title = clean_title(&raw);
    if title.is_empty() {
        bail!("the model returned no title");
    }
    let state = state
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    state.runtime.execute(
        "UPDATE logical_sessions SET title = ?2, updated_at = ?3 WHERE id = ?1",
        rusqlite::params![session_id.as_str(), title, now_ms()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_cuts_on_a_utf8_boundary() {
        let long = "你".repeat(2000);
        let cut = truncate_to_bytes(&long, TITLE_INPUT_BYTES);
        assert!(cut.len() <= TITLE_INPUT_BYTES);
        assert!(cut.is_char_boundary(cut.len()), "never split a char");
    }

    #[test]
    fn clean_strips_quotes_and_punctuation() {
        assert_eq!(clean_title("\"Fix the login bug\""), "Fix the login bug");
        assert_eq!(clean_title("「修复登录问题」"), "修复登录问题");
        assert_eq!(clean_title("Fix the login bug."), "Fix the login bug");
        assert_eq!(clean_title("  你好。  "), "你好");
    }

    #[test]
    fn clean_clamps_to_the_character_ceiling() {
        let long = clean_title(&"词".repeat(100));
        assert_eq!(long.chars().count(), TITLE_MAX_CHARS);
    }
}
