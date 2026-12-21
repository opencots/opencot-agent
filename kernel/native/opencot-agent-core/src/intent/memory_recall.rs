// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Built-in [`MemoryRecallIntent`] — pulls relevant notes out of the
//! workspace memory bank and injects them as a system-prompt prefix.
//!
//! This intent does **not** talk to the broker at render time. The
//! caller (typically `host-core`) pre-loads `Vec<MemoryNote>` once when
//! the workspace opens and feeds it into `MemoryRecallIntent::new`.
//! That keeps `agent-core` independent of `opencot-tool-broker` and
//! avoids disk I/O on the hot render path.
//!
//! ## Scoring
//!
//! Tokens are produced by lowercasing the current turn and splitting on
//! `char::is_alphanumeric` boundaries — non-ASCII alphanumerics count,
//! punctuation never does. A note's score is the count of distinct
//! tokens it contains. Tie-breaker: `updated_at_ms` descending
//! (newer wins).
//!
//! ## Output
//!
//! When at least one note scores ≥ 1 we emit a system-prompt section
//! titled `## Recalled memory` followed by per-note blocks
//! `### <id> (updated <unix-ms>)` and the note content verbatim. With
//! no matches, system stays empty and the caller can fall through to
//! the underlying intent unchanged.

use crate::agent::types::LlmRequest;
use crate::context::messages::AgentMessage;
use crate::intent::expert::{
    IntentContext, IntentExpert, IntentPolicy, IntentRequest, IntentResult, IntentTurnResult,
    LoopKind,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// One memory record. Shape mirrors `MemoryNote` in
/// `opencot-tool-broker::tools::memory` so host-core can project
/// `Vec<MemoryNote>` → `Vec<MemoryRecallNote>` without conversion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallNote {
    pub id: String,
    pub content: String,
    pub updated_at_ms: i64,
}

const DEFAULT_TOP_K: usize = 5;
const DEFAULT_MAX_BYTES: usize = 8 * 1024;

/// Built-in intent id. Stable; surfaced to picker / telemetry.
pub const MEMORY_RECALL_ID: &str = "memory_recall";

/// Drop the broker's `memory` tool from this intent's render — we don't
/// want a recall pass to recursively write more notes.
const MEMORY_RECALL_DENYLIST: &[&str] = &["memory", "resolve_memory_file_uri"];

#[derive(Debug)]
pub struct MemoryRecallIntent {
    id: String,
    notes: Vec<MemoryRecallNote>,
    top_k: usize,
    max_bytes: usize,
    denied_cache: Vec<String>,
}

impl MemoryRecallIntent {
    pub fn new(notes: Vec<MemoryRecallNote>) -> Self {
        let denied_cache: Vec<String> = MEMORY_RECALL_DENYLIST
            .iter()
            .map(|s| s.to_string())
            .collect();
        Self {
            id: MEMORY_RECALL_ID.to_string(),
            notes,
            top_k: DEFAULT_TOP_K,
            max_bytes: DEFAULT_MAX_BYTES,
            denied_cache,
        }
    }

    pub fn with_top_k(mut self, k: usize) -> Self {
        self.top_k = k.max(1);
        self
    }

    pub fn with_max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes.max(256);
        self
    }

    pub fn notes(&self) -> &[MemoryRecallNote] {
        &self.notes
    }

    fn render_recall_section(&self, turn: &str) -> IntentResult<String> {
        if self.notes.is_empty() || turn.trim().is_empty() {
            return Ok(String::new());
        }
        let query_tokens = tokenize(turn);
        if query_tokens.is_empty() {
            return Ok(String::new());
        }

        let mut scored: Vec<(usize, i64, &MemoryRecallNote)> = self
            .notes
            .iter()
            .filter_map(|note| {
                let score = score_note(&query_tokens, note);
                if score == 0 {
                    return None;
                }
                Some((score, note.updated_at_ms, note))
            })
            .collect();
        // Higher score first; on tie, newer (larger updated_at_ms) first.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        scored.truncate(self.top_k);

        if scored.is_empty() {
            return Ok(String::new());
        }

        let mut out = String::from("## Recalled memory\n");
        for (_, _updated_at, note) in scored {
            let id_line = format!("### {} (updated {})", note.id, note.updated_at_ms);
            out.push_str(&id_line);
            out.push('\n');
            out.push_str(note.content.trim_end());
            out.push('\n');
        }
        // Truncate the whole section to max_bytes; keep the prefix intact
        // so the heading is never lost mid-word.
        if out.len() > self.max_bytes {
            let mut cut = self.max_bytes;
            // step back to a char boundary — char_indices gives byte
            // offsets; pick the largest one ≤ cut.
            while cut > 0 && !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n…\n");
        }
        Ok(out)
    }
}

fn tokenize(turn: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut buf = String::new();
    for ch in turn.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                buf.push(lower);
            }
        } else if !buf.is_empty() {
            out.insert(std::mem::take(&mut buf));
        }
    }
    if !buf.is_empty() {
        out.insert(buf);
    }
    out
}

fn score_note(query: &BTreeSet<String>, note: &MemoryRecallNote) -> usize {
    let note_tokens = tokenize(&note.content);
    query.intersection(&note_tokens).count()
}

#[async_trait]
impl IntentExpert for MemoryRecallIntent {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        // Same as id for the picker until the registry projects a display name.
        &self.id
    }

    fn description(&self) -> &str {
        "Recall workspace memory notes that match the current turn and inject them as system context."
    }

    fn system_prompt(&self) -> &str {
        // No prompt of its own; the section is built dynamically per turn.
        ""
    }

    fn allowed_tools(&self) -> &[String] {
        // Memory recall is just a context injection — no tool calls.
        &[]
    }

    fn policy(&self) -> IntentPolicy {
        // Drop the broker's memory tool so we don't recursively trigger more notes.
        IntentPolicy {
            denied_tools: self.denied_cache.clone(),
            ..IntentPolicy::default()
        }
    }

    fn loop_kind(&self) -> LoopKind {
        LoopKind::Ask
    }

    async fn build_prompt(
        &self,
        mut base: LlmRequest,
        request: &IntentRequest,
        _ctx: &IntentContext,
    ) -> IntentResult<LlmRequest> {
        let section = match &request.current_turn {
            Some(turn) => self.render_recall_section(turn)?,
            None => String::new(),
        };
        if !section.is_empty() {
            // Memory recall always prepends its recall section to whatever
            // the base already has. We keep the existing message order and
            // insert the recall system block at the very front so it lands
            // as the dominant context for the next LLM turn.
            base.messages
                .insert(0, AgentMessage::System { content: section });
        }
        // Always preserve the current turn; the host loop relies on a
        // populated user message to drive the loop.
        if let Some(turn) = request.current_turn.as_ref() {
            if !turn.is_empty() {
                base.messages.push(AgentMessage::user(turn.clone()));
            }
        }
        Ok(base)
    }

    fn is_complete(&self, result: &IntentTurnResult) -> bool {
        // Ask-mode: always defer to the default `is_terminal` check.
        result.is_terminal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{AgentRunSettings, LlmRequest};
    use opencot_protocol::{LaneId, RunId, SessionId};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn note(id: &str, content: &str, updated_at_ms: i64) -> MemoryRecallNote {
        MemoryRecallNote {
            id: id.into(),
            content: content.into(),
            updated_at_ms,
        }
    }

    fn ctx() -> IntentContext {
        IntentContext {
            cancel: CancellationToken::new(),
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

    fn req(turn: Option<&str>) -> IntentRequest {
        IntentRequest {
            inputs: json!({}),
            current_turn: turn.map(str::to_owned),
        }
    }

    #[test]
    fn tokenize_splits_on_non_alphanumeric_and_lowercases() {
        let toks = tokenize("Hello, World!  Rust-2024 (v2)");
        assert!(toks.contains("hello"));
        assert!(toks.contains("world"));
        assert!(toks.contains("rust"));
        assert!(toks.contains("2024"));
        assert!(toks.contains("v2"));
        // Hyphen is a separator, not part of either token.
        assert!(!toks.contains("rust-2024"));
        // Punctuation never appears.
        assert!(!toks.iter().any(|t| t.contains(',') || t.contains('!')));
    }

    #[test]
    fn score_note_counts_distinct_token_overlap() {
        let query: BTreeSet<String> = ["rust", "async", "tokio"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let n = note("a", "rust async await runtime tokio future", 1);
        // "rust", "async", "tokio" all hit once → score = 3 (distinct only).
        assert_eq!(score_note(&query, &n), 3);
    }

    #[tokio::test]
    async fn build_prompt_with_no_notes_returns_only_user_message() {
        let intent = MemoryRecallIntent::new(vec![]);
        let out = intent
            .build_prompt(base(), &req(Some("anything")), &ctx())
            .await
            .unwrap();
        // No notes → no System section, just the user turn appended.
        assert_eq!(out.messages.len(), 1);
        match &out.messages[0] {
            AgentMessage::User { content, .. } => assert_eq!(content, "anything"),
            other => panic!("expected User, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn build_prompt_with_empty_turn_returns_empty_section() {
        let intent = MemoryRecallIntent::new(vec![note("a", "some content", 1)]);
        let out = intent
            .build_prompt(base(), &req(Some("   ")), &ctx())
            .await
            .unwrap();
        // Whitespace-only turn triggers no section; the turn itself is
        // appended verbatim.
        assert_eq!(out.messages.len(), 1);
        match &out.messages[0] {
            AgentMessage::User { content, .. } => assert_eq!(content, "   "),
            other => panic!("expected User, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn build_prompt_with_no_current_turn_returns_empty_messages() {
        let intent = MemoryRecallIntent::new(vec![note("a", "some content", 1)]);
        let out = intent
            .build_prompt(base(), &req(None), &ctx())
            .await
            .unwrap();
        assert!(out.messages.is_empty());
    }

    #[tokio::test]
    async fn build_prompt_picks_top_match_and_emits_section() {
        let intent = MemoryRecallIntent::new(vec![
            note(
                "rust-once",
                "I tried rust async with tokio and it worked.",
                100,
            ),
            note("python", "Python decorators are first-class.", 200),
            note("rust-again", "rust async runtime discussion part two.", 300),
        ]);
        let out = intent
            .build_prompt(base(), &req(Some("Tell me about rust async")), &ctx())
            .await
            .unwrap();
        // First message must be the System section.
        let system_content = match &out.messages[0] {
            AgentMessage::System { content } => content.clone(),
            other => panic!("expected System first, got {other:?}"),
        };
        assert!(system_content.starts_with("## Recalled memory"));
        // Newest rust note wins over older one (same score, tie-break on
        // updated_at_ms desc).
        assert!(system_content.contains("rust-again"));
        // Python note never matches → not present.
        assert!(!system_content.contains("python"));
    }

    #[tokio::test]
    async fn build_prompt_respects_top_k() {
        let notes: Vec<_> = (0..20)
            .map(|i| {
                note(
                    &format!("n{i:02}"),
                    "rust async memory recall scoring test fixture",
                    i as i64,
                )
            })
            .collect();
        let intent = MemoryRecallIntent::new(notes).with_top_k(3);
        let out = intent
            .build_prompt(base(), &req(Some("rust async recall")), &ctx())
            .await
            .unwrap();
        // First message is the recall system; 3 note headings.
        let system_content = match &out.messages[0] {
            AgentMessage::System { content } => content.clone(),
            other => panic!("expected System first, got {other:?}"),
        };
        let heading_count = system_content.matches("### n").count();
        assert_eq!(heading_count, 3);
    }

    #[tokio::test]
    async fn build_prompt_truncates_at_max_bytes_with_ellipsis() {
        let huge = "rust ".repeat(800); // ~4 KB
        let intent = MemoryRecallIntent::new(vec![note("big", &huge, 1)]).with_max_bytes(256);
        let out = intent
            .build_prompt(base(), &req(Some("rust")), &ctx())
            .await
            .unwrap();
        let system_content = match &out.messages[0] {
            AgentMessage::System { content } => content.clone(),
            other => panic!("expected System first, got {other:?}"),
        };
        // "\n…\n" = '\n'(1) + '…'(3 bytes UTF-8) + '\n'(1) = 5 bytes
        assert!(
            system_content.len() <= 256 + 5,
            "system len {} > 261",
            system_content.len()
        );
        assert!(system_content.ends_with("…\n"));
    }

    #[test]
    fn description_describes_recall_intent() {
        let intent = MemoryRecallIntent::new(vec![]);
        assert!(intent.description().contains("workspace memory"));
        // Denylist flows through `policy()` rather than `allowed_tools`
        // post-refactor — verify it lands there.
        let deny = intent.policy().denied_tools;
        assert!(deny.iter().any(|d| d == "memory"));
        assert!(deny.iter().any(|d| d == "resolve_memory_file_uri"));
    }
}
