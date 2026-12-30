// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified by OpenCoT Agent contributors, 2026-12-23: isolate unanswered attempts.

//! The window of a session that a run actually sends to the model.
//!
//! ## Two different things called "history"
//!
//! The transcript (`session_messages`) is the **record**: every request, every
//! answer, every tool call, kept forever and drawn by the chat panel. A run does
//! not send the record — it sends a window of it, bounded by the context budget.
//! This module builds that window.
//!
//! Before it existed, `start_run_with_id` sent a single user message and nothing
//! else: every turn was stateless, the model could not see what it had just been
//! told, and the only thing `compact_context` ever had to work on was the tool
//! chatter inside one turn. Compaction across turns needs turns to be there.
//!
//! ## Why a mark rather than a deletion
//!
//! When the window gets too long, the oldest part is folded into a summary stored
//! in `session_context_folds`. The transcript is untouched: the panel still shows
//! every message, and the summary is what the model sees *instead of* the folded
//! prefix. That is the difference between "the model forgot" and "the record was
//! lost" — only the first one is acceptable.
//!
//! ## What is carried and what is not
//!
//! Requests and answers travel. Tool calls and their results do not: they are
//! already rendered from parts, they are the largest thing in any transcript
//! (whole files, whole logs), and replaying them needs the call/result ids to
//! pair exactly or the provider rejects the turn. The summary is where their
//! consequences travel instead.

use anyhow::{Context, Result};
use opencot_agent_core::context::compaction::compact_messages;
use opencot_agent_core::context::messages::AgentMessage;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// Default window when the caller has no budget and the model declares none.
///
/// Deliberately small: guessing high is how a session grows until the provider
/// rejects every request, and the rejection names no cause a user can act on.
pub const DEFAULT_CONTEXT_BUDGET: usize = 32_000;

/// How much of a model's window a run is allowed to fill.
///
/// 0.85 rather than 1.0: the estimate is an estimate, and the reply needs room to
/// exist. A window filled to the edge fails on the *next* turn, which is the
/// worst place to discover it.
pub const CONTEXT_WINDOW_FRACTION: f64 = 0.85;

/// Where the model's view of a session was cut, and what replaced the cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMark {
    pub through_message_id: String,
    pub summary: String,
    pub model_id: Option<String>,
    pub tokens_before: i64,
    pub tokens_after: i64,
}

/// One assembled window: what to send, and the id the next mark may stand for.
#[derive(Debug, Clone, Default)]
pub struct SessionWindow {
    pub messages: Vec<AgentMessage>,
    /// Exact source rows in provider order, excluding synthetic system text.
    /// Empty for a lossy window: no contiguous prefix can be certified then.
    pub message_ids: Vec<String>,
    pub branch_id: String,
    /// Last message of the *record* included in this window, in transcript order.
    ///
    /// A summary produced during this run stands for everything up to and
    /// including this id, so it is what the fold records. `None` means the
    /// session had no messages yet and there is nothing to fold.
    pub through_message_id: Option<String>,
    /// The summary this window was built with, if a mark was applied.
    pub summary: Option<String>,
    /// The window was cut to fit the budget, so the oldest part is already gone.
    pub trimmed: bool,
}

pub(crate) fn fold_cost(messages: &[AgentMessage]) -> i64 {
    messages
        .iter()
        .map(opencot_agent_core::context::compaction::estimate_message_tokens)
        .sum::<usize>() as i64
}

impl SessionWindow {
    /// Only a complete window may create a durable cut. A new summary cannot
    /// shrink the protected latest exchange, even if earlier history is tiny.
    pub(crate) fn check_fold(&self, budget: usize) -> std::result::Result<i64, (&'static str, i64)> {
        let before = fold_cost(&self.messages);
        if !self.trimmed && before <= budget as i64 {
            return Ok(before);
        }
        let latest = self.messages.iter().rposition(|m| matches!(m, AgentMessage::User { .. }));
        if latest.is_some_and(|i| fold_cost(&self.messages[i..]) >= budget as i64) {
            return Err(("oversized_turn", before));
        }
        Err(("incomplete_window", before))
    }
}

/// Read the session's mark, if it has one.
pub fn load_mark(conn: &Connection, session_id: &str) -> Result<Option<ContextMark>> {
    // The newest row is the one the window obeys: each fold covers everything the
    // previous one did, plus whatever was added since.
    conn.query_row(
        "SELECT through_message_id, summary, model_id, tokens_before, tokens_after
         FROM session_context_folds WHERE session_id = ?1
         ORDER BY created_at DESC, id DESC LIMIT 1",
        params![session_id],
        |row| {
            Ok(ContextMark {
                through_message_id: row.get(0)?,
                summary: row.get(1)?,
                model_id: row.get(2)?,
                tokens_before: row.get(3)?,
                tokens_after: row.get(4)?,
            })
        },
    )
    .optional()
    .context("read session_context_folds")
}

/// Every fold this session has been through, oldest first.
///
/// The window only obeys the newest one; the rest exist so the transcript can
/// show each place it was cut. A session that compacted twice has two boundaries,
/// and hiding the older one makes the earlier half look like it was never folded.
pub fn load_marks(conn: &Connection, session_id: &str) -> Result<Vec<ContextMark>> {
    let mut statement = conn
        .prepare(
            "SELECT through_message_id, summary, model_id, tokens_before, tokens_after
             FROM session_context_folds WHERE session_id = ?1
             ORDER BY created_at ASC, id ASC",
        )
        .context("prepare load_marks")?;
    let rows = statement
        .query_map(params![session_id], |row| {
            Ok(ContextMark {
                through_message_id: row.get(0)?,
                summary: row.get(1)?,
                model_id: row.get(2)?,
                tokens_before: row.get(3)?,
                tokens_after: row.get(4)?,
            })
        })
        .context("read session_context_folds")?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect session_context_folds")
}

/// Record where the model's view was cut and what stands in for the cut.
///
/// One row per session: a second compaction replaces the first. Keeping the old
/// mark would mean two summaries, and the older one describes messages the newer
/// one already covers.
pub fn save_mark(
    conn: &Connection,
    session_id: &str,
    mark: &ContextMark,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO session_context_folds
            (session_id, through_message_id, summary, model_id, tokens_before, tokens_after,
             created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            session_id,
            &mark.through_message_id,
            &mark.summary,
            mark.model_id.as_deref(),
            mark.tokens_before,
            mark.tokens_after,
            now,
        ],
    )
    .context("write session_context_folds")?;
    Ok(())
}

/// Delete a session's mark — the transcript is now the whole story again.
pub fn clear_mark(conn: &Connection, session_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM session_context_folds WHERE session_id = ?1",
        params![session_id],
    )
    .context("delete session_context_folds")?;
    Ok(())
}

/// Only a terminal, user-only attempt may be excluded from future prompts.
/// Preserve incomplete tool exchanges, work receipts, imports and running turns.
pub(crate) fn unanswered(
    conn: &Connection,
    session_id: &str,
) -> Result<std::collections::HashMap<String, String>> {
    let mut query = conn.prepare(
        "SELECT m.turn_id, r.status FROM session_messages m
         JOIN runs r ON m.run_id = r.id AND m.session_id = r.session_id
         WHERE m.session_id = ?1 AND m.role = 'user' AND r.id GLOB 'run-*'
           AND m.turn_id = 'turn:' || r.id
           AND r.status IN ('failed', 'cancelled', 'interrupted')
           AND NOT EXISTS (SELECT 1 FROM session_messages other
                           WHERE other.turn_id = m.turn_id AND other.id <> m.id)",
    )?;
    let rows = query.query_map([session_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Build the window for a run: the summary (if any) plus everything after the cut.
///
/// `budget` is a token estimate, not a provider count — see
/// [`opencot_agent_core::context::compaction::compact_messages`], which is used
/// as the last line of defence so a window can never exceed what it was given.
pub fn assemble(conn: &Connection, session_id: &str, budget: usize) -> Result<SessionWindow> {
    let mark = load_mark(conn, session_id)?;
    // The window follows the branch, not the session.
    //
    // Reading every message of the session is what a fork's sibling turns rode
    // in on: the branch was answered with the conversation *plus* whatever had
    // been said on the branch it forked from afterwards, so two branches of one
    // conversation were each sent the other's latest turn. The fallback is for a
    // session whose branch tree predates this reader (no head at all): there is
    // nothing to scope by, and sending the transcript is better than sending
    // none.
    let branch = super::store::current_branch(conn, session_id)?;
    let transcript = if branch.head_turn_id.is_some() {
        super::store::list_branch_transcript(conn, session_id)?
    } else {
        super::store::list_messages(conn, session_id)?
    };
    // A mark that names a message this session no longer holds (a fork, an
    // import, a truncation) is not a reason to send nothing: fall back to the
    // whole transcript rather than to an empty conversation.
    let placed = mark.as_ref().and_then(|mark| {
        transcript
            .iter()
            .position(|message| message.id == mark.through_message_id)
            .map(|index| index + 1)
    });
    let start = placed.unwrap_or(0);

    let mut messages: Vec<AgentMessage> = Vec::new();
    let mut message_ids = Vec::new();
    if let (Some(mark), Some(_)) = (mark.as_ref(), placed) {
        const HEADER: &str = "# Conversation summary so far\n\n";
        let body = mark.summary.trim().trim_start_matches(HEADER);
        messages.push(AgentMessage::System {
            content: format!("{HEADER}{body}"),
        });
    }
    let mut through = None;
    let skipped = unanswered(conn, session_id)?;
    for message in &transcript[start.min(transcript.len())..] {
        if skipped.contains_key(&message.turn_id) {
            continue;
        }
        let Some(converted) = to_agent_message(message) else {
            continue;
        };
        through = Some(message.id.clone());
        message_ids.push(message.id.clone());
        messages.push(converted);
    }

    let count = messages.len();
    let messages = compact_messages(&messages, budget);
    let trimmed = messages.len() != count;
    if trimmed {
        message_ids.clear();
    }
    Ok(SessionWindow {
        messages,
        branch_id: branch.branch_id,
        message_ids,
        through_message_id: through,
        summary: mark
            .filter(|_| placed.is_some())
            .map(|mark| mark.summary),
        trimmed,
    })
}

/// One transcript row as the provider transcript sees it.
///
/// Returns `None` for anything that must not travel: tool results (replaying
/// them needs exact call/result pairing and they are the bulk of the bytes), and
/// empty answers (an assistant turn with no text is a bubble, not content).
fn to_agent_message(message: &super::store::Message) -> Option<AgentMessage> {
    let content: Value = serde_json::from_str(&message.content_json).unwrap_or(Value::Null);
    let text = content
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| content.get("content").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_owned();
    match message.role.as_str() {
        "user" => (!text.is_empty()).then(|| AgentMessage::user(text)),
        // Keep the generated handoff out of user bubbles. Project only the
        // kernel-created brief as historical model text, never as privileged
        // system instructions. Arbitrary system rows remain excluded.
        "assistant" | "system" if message.role == "assistant"
            || (message.turn_id == format!("{}-handoff", message.session_id)
                && message.id == format!("{}-handoff-1", message.session_id)) =>
            (!text.is_empty()).then(|| AgentMessage::Assistant {
            content: text,
            // Thinking is not replayed: it was a scratchpad for that turn, and
            // carrying it forward doubles the prompt with reasoning the model
            // does not need to re-read to answer the next question.
            thinking: String::new(),
            tool_calls: Vec::new(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_agent_core::context::compaction::estimate_message_tokens;

    #[test]
    fn fold_requires_a_complete_window_and_distinguishes_an_oversized_turn() {
        let mut window = SessionWindow::default();
        window.messages.push(AgentMessage::user("large".repeat(300)));
        let before = fold_cost(&window.messages);
        assert_eq!(window.check_fold(100), Err(("oversized_turn", before)));
        window.messages.push(AgentMessage::user("new"));
        let total = fold_cost(&window.messages);
        assert_eq!(window.check_fold(100), Err(("incomplete_window", total)));
        assert_eq!(window.check_fold(total as usize), Ok(total));
        window.trimmed = true;
        assert_eq!(window.check_fold(total as usize), Err(("incomplete_window", total)));
    }

    /// The transcript tables come from different places — `logical_sessions` is
    /// bootstrapped by `HostState::open`, the rest by the migration ledger — so
    /// the fixture opens a real host rather than replaying DDL by hand.
    fn open() -> (tempfile::TempDir, crate::HostState) {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO logical_sessions (id, runtime, status, created_at, updated_at)
                 VALUES ('s1', 'opencot', 'idle', 1, 1)",
                [],
            )
            .unwrap();
        (directory, state)
    }

    fn say(conn: &Connection, id: &str, turn: &str, role: &str, text: &str, created: i64) {
        // `seq` is per turn (`UNIQUE (turn_id, seq)`), so the fixture derives it
        // from the clock it is already passing in rather than hardcoding 1.
        conn.execute(
            "INSERT INTO session_messages (id, session_id, turn_id, role, seq, content_json, created_at)
             VALUES (?1, 's1', ?2, ?3, ?5, ?4, ?5)",
            params![id, turn, role, serde_json::json!({ "text": text }).to_string(), created],
        )
        .unwrap();
    }

    #[test]
    fn unanswered_attempts_stay_in_audit_but_not_in_the_next_prompt() {
        let (_directory, state) = open();
        let conn = &state.runtime;
        for (i, status) in ["failed", "cancelled", "interrupted", "completed", "completed", "failed"]
            .iter()
            .enumerate()
        {
            let run = format!("run-{i}");
            let turn = format!("turn:{run}");
            let id = format!("m{i}");
            conn.execute(
                "INSERT INTO runs(id,session_id,lane_id,status,prompt,created_at,updated_at)
                 VALUES (?1,'s1','l',?2,'hi',1,1)",
                params![run, status],
            ).unwrap();
            say(conn, &id, &turn, "user", "hi", i as i64 + 1);
            conn.execute("UPDATE session_messages SET run_id=?1 WHERE id=?2", params![run,id]).unwrap();
        }
        say(conn, "reply", "turn:run-5", "assistant", "partial", 10);
        assert_eq!(unanswered(conn, "s1").unwrap().len(), 3);
        assert_eq!(assemble(conn, "s1", DEFAULT_CONTEXT_BUDGET).unwrap().messages.len(), 4);
        assert_eq!(crate::session::store::list_messages(conn, "s1").unwrap().len(), 7);
    }

    #[test]
    fn an_empty_session_produces_an_empty_window() {
        let (_directory, state) = open();
        let window = assemble(&state.runtime, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        assert!(window.messages.is_empty());
        assert_eq!(window.through_message_id, None);
        assert!(!window.trimmed);
    }

    #[test]
    fn requests_and_answers_travel_in_transcript_order() {
        let (_directory, state) = open();
        say(&state.runtime, "m1", "t1", "user", "看看目录", 1);
        say(&state.runtime, "m2", "t1", "assistant", "有 3 个文件", 2);
        say(&state.runtime, "m3", "t2", "user", "第一个是什么", 3);

        let window = assemble(&state.runtime, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        assert_eq!(window.messages.len(), 3);
        assert_eq!(window.through_message_id.as_deref(), Some("m3"));
        assert!(!window.trimmed);
        assert_eq!(window.message_ids, ["m1", "m2", "m3"]);
        match &window.messages[0] {
            AgentMessage::User { content, .. } => assert_eq!(content, "看看目录"),
            other => panic!("expected a user turn, got {other:?}"),
        }
        match &window.messages[1] {
            AgentMessage::Assistant {
                content,
                thinking,
                tool_calls,
            } => {
                assert_eq!(content, "有 3 个文件");
                assert!(thinking.is_empty(), "thinking is not replayed");
                assert!(tool_calls.is_empty(), "tool calls are not replayed as calls");
            }
            other => panic!("expected an assistant turn, got {other:?}"),
        }
    }

    #[test]
    fn tool_rows_and_empty_answers_are_not_sent() {
        let (_directory, state) = open();
        say(&state.runtime, "m1", "t1", "user", "读一下 q.txt", 1);
        say(&state.runtime, "m2", "t1", "tool", "hello world", 2);
        say(&state.runtime, "m3", "t1", "assistant", "", 3);

        let window = assemble(&state.runtime, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        assert_eq!(window.messages.len(), 1, "{:?}", window.messages);
        // The tool row is skipped but it is still part of the record the next
        // mark may cover, so the window remembers where it got to.
        assert_eq!(window.through_message_id.as_deref(), Some("m1"));
    }

    /// A branch is answered with its own conversation.
    ///
    /// `assemble` used to read every message of the session, so a fork was sent
    /// the turns of the branch it forked from — including ones written *after*
    /// the fork. Two branches of one conversation each answered with the other's
    /// latest turn, and nothing about the prompt said so: it was about twice the
    /// size of the transcript the person was looking at.
    #[test]
    fn the_window_follows_the_branch_not_the_session() {
        let (_directory, state) = open();
        let conn = &state.runtime;
        crate::session::store::insert_turn(conn, "s1", "t1", None, 1).unwrap();
        crate::session::store::insert_turn(conn, "s1", "t2", Some("t1"), 2).unwrap();
        say(conn, "m1", "t1", "user", "主线第一句", 1);
        say(conn, "m2", "t2", "assistant", "主线回答", 2);

        crate::session::store::fork_at(conn, "s1", "t2", "alt", Some("fork"), 100).unwrap();
        crate::session::store::set_current_branch(conn, "s1", "alt").unwrap();
        crate::session::store::resolve_turn(conn, "s1", Some("t3"), 200).unwrap();
        say(conn, "m3", "t3", "user", "分叉里的问题", 200);
        // The sibling branch keeps talking after the fork. None of it belongs to
        // the branch we are reading — and it has to be written *on that branch*,
        // because a turn extends whichever branch is current.
        crate::session::store::set_current_branch(conn, "s1", "main").unwrap();
        crate::session::store::insert_turn(conn, "s1", "t4", Some("t2"), 300).unwrap();
        say(conn, "m4", "t4", "assistant", "主线后来的一句", 300);
        crate::session::store::set_current_branch(conn, "s1", "alt").unwrap();

        let window = assemble(conn, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        let texts: Vec<&str> = window
            .messages
            .iter()
            .map(|message| match message {
                AgentMessage::User { content, .. } => content.as_str(),
                AgentMessage::Assistant { content, .. } => content.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(texts, vec!["主线第一句", "主线回答", "分叉里的问题"], "{texts:?}");
        assert_eq!(window.through_message_id.as_deref(), Some("m3"));
    }

    #[test]
    fn a_mark_sends_the_summary_and_only_what_follows_it() {
        let (_directory, state) = open();
        say(&state.runtime, "m1", "t1", "user", "很久以前的问题", 1);
        say(&state.runtime, "m2", "t1", "assistant", "很久以前的回答", 2);
        say(&state.runtime, "m3", "t2", "user", "新的问题", 3);
        save_mark(
            &state.runtime,
            "s1",
            &ContextMark {
                through_message_id: "m2".to_owned(),
                summary: "用户问了一个很久以前的问题，回答是……".to_owned(),
                model_id: None,
                tokens_before: 100,
                tokens_after: 20,
            },
            10,
        )
        .unwrap();

        let window = assemble(&state.runtime, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        assert_eq!(window.messages.len(), 2);
        assert_eq!(
            window.summary.as_deref(),
            Some("用户问了一个很久以前的问题，回答是……")
        );
        match &window.messages[0] {
            AgentMessage::System { content } => {
                assert!(content.contains("summary so far"));
                assert!(content.contains("很久以前"));
            }
            other => panic!("expected the summary first, got {other:?}"),
        }
        match &window.messages[1] {
            AgentMessage::User { content, .. } => assert_eq!(content, "新的问题"),
            other => panic!("expected the new question, got {other:?}"),
        }
    }

    #[test]
    fn a_mark_that_names_a_missing_message_falls_back_to_the_transcript() {
        // A fork, an import, or a truncated session can leave a mark pointing at
        // a row that is gone. Sending nothing would look like an empty
        // conversation; sending everything is the honest recovery.
        let (_directory, state) = open();
        say(&state.runtime, "m1", "t1", "user", "还在的问题", 1);
        save_mark(
            &state.runtime,
            "s1",
            &ContextMark {
                through_message_id: "gone".to_owned(),
                summary: "旧摘要".to_owned(),
                model_id: None,
                tokens_before: 0,
                tokens_after: 0,
            },
            10,
        )
        .unwrap();

        let window = assemble(&state.runtime, "s1", DEFAULT_CONTEXT_BUDGET).unwrap();
        assert_eq!(window.messages.len(), 1);
        assert_eq!(window.summary, None, "a summary we cannot place is not sent");
    }

    #[test]
    fn the_window_never_exceeds_the_budget() {
        let (_directory, state) = open();
        for index in 0..40 {
            say(
                &state.runtime,
                &format!("m{index}"),
                &format!("t{index}"),
                if index % 2 == 0 { "user" } else { "assistant" },
                &"字".repeat(400),
                index as i64,
            );
        }
        let budget = 500;
        let window = assemble(&state.runtime, "s1", budget).unwrap();
        let used: usize = window.messages.iter().map(estimate_message_tokens).sum();
        assert!(used <= budget, "window used {used} > budget {budget}");
        assert!(window.trimmed);
        assert!(window.message_ids.is_empty());
        // The newest turn survives: dropping the tail would make the model
        // answer the wrong question.
        assert_eq!(window.through_message_id.as_deref(), Some("m39"));
    }

    #[test]
    fn a_second_fold_is_recorded_alongside_the_first() {
        // Both boundaries are kept: the earlier one still marks a real place the
        // conversation was cut, and erasing it made the first half look unfolded.
        let (_directory, state) = open();
        let mark = |through: &str, summary: &str| ContextMark {
            through_message_id: through.to_owned(),
            summary: summary.to_owned(),
            model_id: None,
            tokens_before: 1,
            tokens_after: 1,
        };
        save_mark(&state.runtime, "s1", &mark("m1", "第一版"), 10).unwrap();
        save_mark(&state.runtime, "s1", &mark("m5", "第二版"), 20).unwrap();

        let all = load_marks(&state.runtime, "s1").unwrap();
        assert_eq!(all.len(), 2, "both folds survive");
        assert_eq!(all[0].summary, "第一版");
        assert_eq!(all[1].summary, "第二版");

        // The window still obeys only the newest one: it already covers the first.
        let newest = load_mark(&state.runtime, "s1").unwrap().expect("mark");
        assert_eq!(newest.through_message_id, "m5");
        assert_eq!(newest.summary, "第二版");
    }
}
