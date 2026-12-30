// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `BackgroundSummarizer` — compacts message history when context usage
//! crosses a threshold.
//!
//! The summarizer is intentionally a *pure helper*, not a runtime: the
//! `ToolCallingLoop` decides when to call it (`should_summarize` →
//! `compact`). This keeps the loop in charge of token budgets and
//! avoids spawning another tokio task that needs to share mutable
//! state with the message history.

use crate::context::messages::AgentMessage;
use crate::ports::LlmPort;
use serde_json::{json, Value};
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct SummarizerConfig {
    /// Total token budget the model can consume. The summarizer kicks in
    /// when the estimated tokens exceed `trigger_ratio * max_tokens`.
    pub max_tokens: usize,
    /// Fraction of `max_tokens` at which summarization triggers. 0.8
    /// = "summarize when we've used 80% of the budget".
    pub trigger_ratio: f64,
    /// Always keep the last `keep_recent` messages verbatim; only
    /// earlier messages get folded into a synthetic `System::summary`.
    pub keep_recent: usize,
    /// Rough character-to-token ratio used for estimation. 4 chars ≈
    /// 1 token is a safe underestimate for English + code.
    pub chars_per_token: usize,
}

impl Default for SummarizerConfig {
    fn default() -> Self {
        Self {
            max_tokens: 12_000,
            trigger_ratio: 0.8,
            keep_recent: 6,
            chars_per_token: 4,
        }
    }
}

#[derive(Debug, Error)]
pub enum SummarizerError {
    #[error("summarizer: nothing to summarize (history too short)")]
    TooShort,
    #[error("summarizer: LLM call failed: {0}")]
    Llm(String),
    #[error("summarizer: cancelled")]
    Cancelled,
    #[error("summarizer: malformed summary response")]
    Malformed,
}

#[derive(Debug, Clone)]
pub struct BackgroundSummarizer {
    config: SummarizerConfig,
    llm_port: Arc<dyn LlmPort>,
}

impl BackgroundSummarizer {
    pub fn new(config: SummarizerConfig, llm_port: Arc<dyn LlmPort>) -> Self {
        Self { config, llm_port }
    }

    /// Estimate token usage using a character ratio. Cheap, no LLM call.
    pub fn estimate_tokens(&self, messages: &[AgentMessage]) -> usize {
        let chars: usize = messages
            .iter()
            .map(|message| match message {
                AgentMessage::User { content, .. } => content.len(),
                AgentMessage::Assistant {
                    content,
                    thinking,
                    tool_calls,
                } => {
                    content.len()
                        + thinking.len()
                        + tool_calls
                            .iter()
                            .map(|tc| tc.tool_name.len() + tc.arguments.to_string().len())
                            .sum::<usize>()
                }
                AgentMessage::Tool {
                    content,
                    tool_name,
                    ..
                } => content.to_string().len() + tool_name.len(),
                AgentMessage::System { content } => content.len(),
            })
            .sum();
        // Round up to avoid div-by-zero and to keep the estimate
        // conservative.
        (chars + self.config.chars_per_token - 1) / self.config.chars_per_token
    }

    pub fn should_summarize(&self, messages: &[AgentMessage]) -> bool {
        if messages.len() <= self.config.keep_recent + 1 {
            return false;
        }
        let tokens = self.estimate_tokens(messages);
        let threshold = (self.config.max_tokens as f64 * self.config.trigger_ratio) as usize;
        tokens >= threshold
    }

    /// Compact `messages` into a shorter history. The oldest messages
    /// are summarised into a synthetic `System` block; the most recent
    /// `keep_recent` messages are kept verbatim. Caller is expected to
    /// have already checked [`Self::should_summarize`].
    pub async fn compact(
        &self,
        messages: Vec<AgentMessage>,
        cancel: CancellationToken,
    ) -> Result<Vec<AgentMessage>, SummarizerError> {
        // The ids below are placeholders: a caller that has a real run in hand
        // should use [`Self::compact_within`] so the summary call is attributed
        // to that run instead of to a session named "summary".
        self.compact_within(
            messages,
            cancel,
            &opencot_protocol::SessionId::new("summary"),
            &opencot_protocol::LaneId::new("summary"),
            &opencot_protocol::RunId::new("summary"),
            None,
        )
        .await
    }

    /// [`Self::compact`], but attributed to the run that asked for it.
    ///
    /// The summarisation prompt is a real provider call. Sending it under a
    /// made-up run id means its tokens are counted against nothing, and a host
    /// that records usage per run cannot attribute the cost of compaction to the
    /// conversation that caused it.
    #[allow(clippy::too_many_arguments)]
    pub async fn compact_within(
        &self,
        messages: Vec<AgentMessage>,
        cancel: CancellationToken,
        session_id: &opencot_protocol::SessionId,
        lane_id: &opencot_protocol::LaneId,
        run_id: &opencot_protocol::RunId,
        model: Option<&str>,
    ) -> Result<Vec<AgentMessage>, SummarizerError> {
        if cancel.is_cancelled() {
            return Err(SummarizerError::Cancelled);
        }
        let keep = self.config.keep_recent;
        if messages.len() <= keep + 1 {
            return Err(SummarizerError::TooShort);
        }
        let split_at = messages.len() - keep;
        let (old, recent) = messages.split_at(split_at);

        // Build the summarisation request.
        let transcript = render_transcript(old);
        let prompt = format!(
            "Summarise the following conversation history in a compact, \
             neutral third-person paragraph (no markdown, no bullet points). \
             Preserve key facts: file paths, function names, error messages, \
             and unresolved questions. Keep under 400 words.\n\n{transcript}"
        );

        // Ask the LLM port to summarise. We synthesise a minimal
        // LlmRequest so the port can ignore everything except the
        // last user message.
        let request = crate::agent::types::LlmRequest {
            session_id: session_id.clone(),
            lane_id: lane_id.clone(),
            run_id: run_id.clone(),
            messages: vec![AgentMessage::user(prompt)],
            tools: Vec::new(),
            // The model the conversation is on. Without it the host's routed
            // port has nothing to route on and falls back to the environment
            // default, which fails with MISSING_CREDENTIAL on a desktop where the
            // user has configured a provider but no env vars.
            model: model.map(str::to_owned),
            settings: crate::agent::types::AgentRunSettings::default(),
        };
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SummarizerError::Cancelled),
            stream = self.llm_port.stream(request, cancel.clone()) => {
                stream.map_err(|error| SummarizerError::Llm(error.to_string()))?
            }
        };

        let mut summary = String::new();
        loop {
            let event = crate::agent::stream::next_event(&mut stream, &cancel)
                .await
                .map_err(|error| SummarizerError::Llm(error.to_string()))?;
            match event {
                Some(crate::agent::types::LlmEvent::TextDelta { text }) => {
                    summary.push_str(&text);
                }
                Some(crate::agent::types::LlmEvent::ThinkingDelta { .. }) => {
                    // A reasoning model narrates its instructions before it
                    // answers. Folding that into the summary produced text like
                    // "We need answer summarize conversation in compact neutral
                    // third-person paragraph…" — the prompt read back as if it
                    // were the conversation. Only the answer is the summary.
                }
                Some(crate::agent::types::LlmEvent::ToolCall { .. }) => {
                    return Err(SummarizerError::Malformed);
                }
                Some(crate::agent::types::LlmEvent::Usage { .. }) => {}
                Some(crate::agent::types::LlmEvent::Completed) => break,
                // A dropped transport may end after only a partial delta. It
                // must never become the durable replacement for the history.
                None => return Err(SummarizerError::Malformed),
            }
        }
        if cancel.is_cancelled() {
            return Err(SummarizerError::Cancelled);
        }
        if summary.trim().is_empty() {
            return Err(SummarizerError::Malformed);
        }

        // Re-assemble: System summary + recent messages.
        //
        // The identifiers are appended *deterministically*, from the messages
        // being dropped rather than from the model's memory of them. A summary
        // is a rewrite, and a rewrite is exactly where a path or a function name
        // quietly disappears; the list below cannot, because nothing generated
        // it but a scan of the text that is about to be folded away.
        let carried = carry_over_identifiers(old, CARRY_OVER_LIMIT);
        let mut out = Vec::with_capacity(1 + recent.len());
        out.push(AgentMessage::System {
            content: if carried.is_empty() {
                format!("# Conversation summary so far\n\n{summary}")
            } else {
                format!("# Conversation summary so far\n\n{summary}\n\n{carried}")
            },
        });
        out.extend(recent.iter().cloned());
        Ok(out)
    }
}

/// Findings that must survive the rewrite, taken from the text itself.
const CARRY_OVER_LIMIT: usize = 40;

/// Paths and backticked identifiers from the messages about to be folded.
///
/// Two kinds only, because they are the ones whose loss is silent: a file path
/// the assistant can no longer name has to be found again, and a function name
/// it half-remembers becomes a guess. Prose is the summary's job; this is the
/// part the summary is not trusted with.
pub fn carry_over_identifiers(messages: &[AgentMessage], limit: usize) -> String {
    fn scan(text: &str, paths: &mut Vec<String>, names: &mut Vec<String>) {
        // Paths: something with a slash or a known source extension. Delimited by
        // whitespace and common punctuation so a sentence does not glue onto it.
        for token in text.split(|ch: char| {
            ch.is_whitespace() || matches!(ch, '(' | ')' | ',' | ';' | ':' | '"' | '\'' | '`')
        }) {
            let token = token.trim_matches(|ch: char| {
                matches!(ch, '.' | '!' | '?' | '[' | ']' | '{' | '}' | '<' | '>' | '*')
            });
            if token.len() < 4 || token.len() > 160 {
                continue;
            }
            let looks_like_path = (token.contains('/') || token.contains('\\'))
                && !token.starts_with("http")
                && token
                    .rsplit('.')
                    .next()
                    .is_some_and(|ext| {
                        matches!(
                            ext,
                            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "json" | "md" | "sql"
                                | "toml" | "yaml" | "yml" | "css" | "html"
                        )
                    });
            if looks_like_path {
                paths.push(token.to_string());
            }
        }
        // Backticked names: how a code-talking assistant marks an identifier.
        let mut rest = text;
        while let Some(start) = rest.find('`') {
            rest = &rest[start + 1..];
            let Some(end) = rest.find('`') else { break };
            let name = rest[..end].trim();
            if name.len() >= 3 && name.len() <= 80 && !name.contains(' ') {
                names.push(name.to_string());
            }
            rest = &rest[end + 1..];
        }
    }

    let mut paths: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for message in messages {
        match message {
            AgentMessage::User { content, .. } | AgentMessage::System { content } => {
                scan(content, &mut paths, &mut names);
            }
            AgentMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                scan(content, &mut paths, &mut names);
                for call in tool_calls {
                    let arguments = call.arguments.to_string();
                    scan(&arguments, &mut paths, &mut names);
                }
            }
            AgentMessage::Tool { content, .. } => {
                // Tool results are JSON in this type; scanning the serialised
                // form finds the paths inside `{"path": "..."}` too.
                let text = content.to_string();
                scan(&text, &mut paths, &mut names);
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    for path in paths.into_iter().filter(|path| seen.insert(path.clone())) {
        if lines.len() >= limit {
            break;
        }
        lines.push(format!("- {path}"));
    }
    for name in names.into_iter().filter(|name| seen.insert(name.clone())) {
        if lines.len() >= limit {
            break;
        }
        lines.push(format!("- `{name}`"));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "## Identifiers carried over\n\nThese were named in the folded history; keep them exact.\n{}",
        lines.join("\n")
    )
}

fn render_transcript(messages: &[AgentMessage]) -> String {
    let mut out = String::new();
    for (index, message) in messages.iter().enumerate() {
        match message {
            AgentMessage::User { content, .. } => {
                out.push_str(&format!("[user #{index}]: {content}\n\n"));
            }
            AgentMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                if !content.is_empty() {
                    out.push_str(&format!("[assistant #{index}]: {content}\n\n"));
                }
                for tc in tool_calls {
                    let args = tc
                        .arguments
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .map(|(k, v)| format!("{k}={}", short_value(v)))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_else(|| short_value(&tc.arguments));
                    out.push_str(&format!(
                        "[assistant #{index} tool_call]: {}({args})\n\n",
                        tc.tool_name
                    ));
                }
            }
            AgentMessage::Tool {
                content,
                tool_name,
                is_error,
                ..
            } => {
                let tag = if *is_error { "tool-error" } else { "tool-result" };
                out.push_str(&format!(
                    "[{tag} #{index} from {tool_name}]: {}\n\n",
                    short_value(content)
                ));
            }
            AgentMessage::System { content } => {
                out.push_str(&format!("[system #{index}]: {content}\n\n"));
            }
        }
    }
    out
}

/// The value as text, cut to a readable length.
///
/// The cut is on a **character** boundary, not a byte one. `&s[..200]` panics
/// the moment byte 200 lands inside a multi-byte character — which is every
/// Chinese, Japanese or Korean tool result past 200 bytes, and it does not
/// surface as an error: the panic kills the task that was summarising, and the
/// run it belonged to then has no terminal event at all. That is a session that
/// stops mid-turn with no message, which is the hardest kind of failure to
/// diagnose from the outside.
fn short_value(value: &Value) -> String {
    const MAX: usize = 200;
    let s = value.to_string();
    if s.len() <= MAX {
        return s;
    }
    let mut end = MAX;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_carry_over_list_names_paths_and_identifiers_from_the_dropped_turns() {
        let messages = vec![
            AgentMessage::user("look at src/session/store.rs and `fork_at` please"),
            AgentMessage::user("also src/session/store.rs — twice is still once"),
            AgentMessage::user("nothing to carry here"),
        ];
        let block = carry_over_identifiers(&messages, 40);
        assert!(block.contains("- src/session/store.rs"), "{block}");
        assert!(block.contains("- `fork_at`"), "{block}");
        assert_eq!(
            block.matches("src/session/store.rs").count(),
            1,
            "a path mentioned twice is listed once: {block}"
        );
    }

    #[test]
    fn the_carry_over_list_is_empty_when_there_is_nothing_to_carry() {
        let messages = vec![AgentMessage::user("just chatting, no names")];
        assert!(carry_over_identifiers(&messages, 40).is_empty());
    }

    #[test]
    fn the_carry_over_list_respects_its_cap() {
        let messages: Vec<AgentMessage> = (0..50)
            .map(|index| AgentMessage::user(format!("src/module_{index}.rs")))
            .collect();
        let block = carry_over_identifiers(&messages, 5);
        assert_eq!(block.matches("\n- ").count(), 5, "{block}");
    }
    use crate::agent::types::{AgentRunSettings, LlmEvent, LlmRequest, ToolCallRequest};
    use crate::ports::{LlmPort, LlmStream, ToolPort};
    use crate::agent::types::{ToolDefinition, ToolResult, ToolScope};
    use async_trait::async_trait;
    use futures_util::stream::iter;
    use opencot_protocol::{
        LaneId, PermissionMode, RunId, SessionId, ToolInvocationId,
    };
    use serde_json::{json, Value};
    use std::sync::Mutex;

    #[derive(Debug)]
    struct StubLlm {
        responses: Mutex<Vec<String>>,
    }

    impl StubLlm {
        fn new(responses: Vec<String>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl LlmPort for StubLlm {
        async fn stream(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmStream, crate::error::AgentError> {
            let next = self.responses.lock().unwrap().remove(0);
            let events = vec![
                LlmEvent::TextDelta { text: next },
                LlmEvent::Completed,
            ];
            let stream: LlmStream = Box::pin(iter(events.into_iter().map(Ok)));
            Ok(stream)
        }
    }

    fn history() -> Vec<AgentMessage> {
        (0..30)
            .map(|i| {
                if i % 2 == 0 {
                    AgentMessage::user(format!("user turn {i}"))
                } else {
                    AgentMessage::assistant_with_tool_calls(
                        format!("assistant turn {i}"),
                        vec![ToolCallRequest {
                            invocation_id: ToolInvocationId::new(format!("inv-{i}")),
                            tool_name: "read_file".into(),
                            arguments: json!({"path": format!("/file/{i}.txt")}),
                            permission_mode: PermissionMode::Inherit,
                        }],
                    )
                }
            })
            .collect()
    }

    /// The bug this guards: `&s[..200]` panicked on the first CJK tool result
    /// longer than 200 bytes, which killed the summarising task and left the run
    /// with no terminal event — a turn that stopped mid-way and said nothing.
    #[test]
    fn a_long_cjk_value_is_cut_on_a_character_boundary() {
        let value = serde_json::json!({ "content": "为".repeat(300) });
        let shortened = short_value(&value);
        assert!(shortened.ends_with('…'), "{shortened}");
        assert!(shortened.chars().count() > 1);
        // Building it would have panicked already; this proves the prefix is
        // still valid UTF-8 and shorter than the input.
        assert!(shortened.len() < value.to_string().len());
    }

    #[test]
    fn a_short_value_is_left_alone() {
        let value = serde_json::json!({ "content": "ok" });
        assert_eq!(short_value(&value), value.to_string());
    }

    #[tokio::test]
    async fn estimate_tokens_grows_with_history_size() {        let llm = Arc::new(StubLlm::new(Vec::new()));
        let summarizer = BackgroundSummarizer::new(SummarizerConfig::default(), llm);
        let small = vec![AgentMessage::user("hi")];
        let large = history();
        assert!(
            summarizer.estimate_tokens(&large)
                > summarizer.estimate_tokens(&small)
        );
    }

    #[tokio::test]
    async fn short_history_is_not_compacted() {
        let llm = Arc::new(StubLlm::new(Vec::new()));
        let summarizer = BackgroundSummarizer::new(SummarizerConfig::default(), llm);
        assert!(!summarizer.should_summarize(&history()[..5]));
    }

    #[tokio::test]
    async fn long_history_triggers_summarise() {
        let llm = Arc::new(StubLlm::new(Vec::new()));
        // Tight budget so 30 messages blow past 80% of 200 tokens.
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                max_tokens: 200,
                ..SummarizerConfig::default()
            },
            llm,
        );
        let messages = history();
        assert!(summarizer.should_summarize(&messages));
    }

    #[tokio::test]
    async fn compact_returns_summary_then_recent() {
        let llm = Arc::new(StubLlm::new(vec!["This is a summary.".into()]));
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                max_tokens: 200,
                keep_recent: 3,
                ..SummarizerConfig::default()
            },
            llm,
        );
        let messages = history();
        let original_len = messages.len();
        let compacted = summarizer
            .compact(messages, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(compacted.len(), 1 + 3);
        assert!(matches!(compacted[0], AgentMessage::System { .. }));
        // Recent tail must include the last user turn verbatim.
        let recent_contains_user_28 = compacted.iter().any(|m| match m {
            AgentMessage::User { content, .. } => content.contains("user turn 28"),
            _ => false,
        });
        assert!(recent_contains_user_28);
        assert!(original_len > 4);
    }

    #[tokio::test]
    async fn compact_rejects_history_too_short() {
        let llm = Arc::new(StubLlm::new(Vec::new()));
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                keep_recent: 10,
                ..SummarizerConfig::default()
            },
            llm,
        );
        let err = summarizer
            .compact(vec![AgentMessage::user("hi")], CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, SummarizerError::TooShort));
    }

    #[tokio::test]
    async fn compact_rejects_empty_summary() {
        let llm = Arc::new(StubLlm::new(vec![String::new()]));
        let summarizer = BackgroundSummarizer::new(
            SummarizerConfig {
                keep_recent: 3,
                ..SummarizerConfig::default()
            },
            llm,
        );
        let err = summarizer
            .compact(history(), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, SummarizerError::Malformed));
    }
}
