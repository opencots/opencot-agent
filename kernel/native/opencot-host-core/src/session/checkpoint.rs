// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Handing a long conversation over to a fresh session.
//!
//! ## Two ways to make a long conversation shorter
//!
//! Compaction ([`super::history`]) folds the oldest part of a session into a
//! summary *inside* the same session: the record stays, the window shrinks, and
//! the conversation carries on where it was. Rotation ends that: the session has
//! grown past the point where a summary plus a recent tail is a sane working
//! context, so a **new** session is started, linked to the old one by
//! `parent_session_id`, and the old one is left exactly as it was.
//!
//! The difference that decides the table: a fold is read by `assemble` to build
//! the window of *its own* session. If a rotation were written into
//! `session_context_folds`, the old session's next turn would be assembled from
//! a summary of a conversation it no longer holds. `context_checkpoints` is the
//! separate record — "this conversation continues there, and this is what was
//! carried over" — and it is append-only for the same reason folds are: a second
//! rotation is a second successor, not a correction of the first.
//!
//! ## What travels and what does not
//!
//! Only a written handoff travels. The transcript does not: rotating is not
//! migrating history, and a copy would double every message in the store while
//! making two sessions claim the same turns. See [`handoff_prompt`] for the four
//! sections the brief is forced into, and [`KIND_ROTATE`] for the only `kind`
//! this module writes today — `memory_sync` is the reason the column exists
//! rather than being implied by the table.

use anyhow::{Context, Result, anyhow, bail};
use opencot_agent_core::agent::stream::next_event;
use opencot_agent_core::agent::types::{AgentRunSettings, LlmEvent, LlmRequest};
use opencot_agent_core::background::summarizer::carry_over_identifiers;
use opencot_agent_core::context::messages::AgentMessage;
use opencot_agent_core::ports::LlmPort;
use opencot_protocol::{LaneId, RunId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// A checkpoint that started a successor session.
///
/// The only kind written today. `kind` is a column rather than a convention so a
/// later `memory_sync` — a checkpoint that records a memory handoff with no new
/// session — lands in the same table without a second one to read.
pub const KIND_ROTATE: &str = "rotate";

/// How many identifiers are carried into the handoff brief.
///
/// The same cap the compactor uses: the list is a safety net for names the prose
/// dropped, not a second transcript.
const CARRY_OVER_LIMIT: usize = 40;

/// Where a conversation was handed over, and what the successor was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// Row id, assigned by the table. Ignored by [`save_checkpoint`].
    pub id: i64,
    /// The session that was rotated *from*.
    pub session_id: String,
    /// The session it continues in, for `kind = rotate`.
    pub next_session_id: Option<String>,
    pub kind: String,
    /// Last transcript message the brief stands for.
    pub through_message_id: Option<String>,
    /// The handoff brief itself, exactly as the successor received it.
    pub summary: String,
    pub model_id: Option<String>,
    pub tokens_before: i64,
    pub tokens_after: i64,
    /// How many transcript messages the brief was written from.
    pub message_count: i64,
    pub created_at: i64,
}

impl Checkpoint {
    /// The wire shape. `camelCase` because every other RPC result is, and the
    /// renderer reads one spelling of a field, not two.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "sessionId": self.session_id,
            "nextSessionId": self.next_session_id,
            "kind": self.kind,
            "throughMessageId": self.through_message_id,
            "summary": self.summary,
            "modelId": self.model_id,
            "tokensBefore": self.tokens_before,
            "tokensAfter": self.tokens_after,
            "messageCount": self.message_count,
            "createdAt": self.created_at,
        })
    }
}

const COLUMNS: &str = "id, session_id, next_session_id, kind, through_message_id, summary, \
                       model_id, tokens_before, tokens_after, message_count, created_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Checkpoint> {
    Ok(Checkpoint {
        id: row.get(0)?,
        session_id: row.get(1)?,
        next_session_id: row.get(2)?,
        kind: row.get(3)?,
        through_message_id: row.get(4)?,
        summary: row.get(5)?,
        model_id: row.get(6)?,
        tokens_before: row.get(7)?,
        tokens_after: row.get(8)?,
        message_count: row.get(9)?,
        created_at: row.get(10)?,
    })
}

/// Record a handoff. Returns the row id the table assigned.
///
/// Append-only on purpose: the second rotation of one session is a second
/// successor, and replacing the first row would erase where that successor came
/// from.
pub fn save_checkpoint(conn: &Connection, checkpoint: &Checkpoint) -> Result<i64> {
    conn.execute(
        "INSERT INTO context_checkpoints
            (session_id, next_session_id, kind, through_message_id, summary, model_id,
             tokens_before, tokens_after, message_count, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            &checkpoint.session_id,
            checkpoint.next_session_id.as_deref(),
            &checkpoint.kind,
            checkpoint.through_message_id.as_deref(),
            &checkpoint.summary,
            checkpoint.model_id.as_deref(),
            checkpoint.tokens_before,
            checkpoint.tokens_after,
            checkpoint.message_count,
            checkpoint.created_at,
        ],
    )
    .context("write context_checkpoints")?;
    Ok(conn.last_insert_rowid())
}

/// Every handoff this session has been through, oldest first.
pub fn load_checkpoints(conn: &Connection, session_id: &str) -> Result<Vec<Checkpoint>> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM context_checkpoints WHERE session_id = ?1
             ORDER BY created_at ASC, id ASC"
        ))
        .context("prepare load_checkpoints")?;
    let rows = statement
        .query_map(params![session_id], from_row)
        .context("read context_checkpoints")?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("collect context_checkpoints")
}

/// The newest handoff of a session, if it has one.
///
/// One row per rotation, unlike folds: a session that rotated twice has two
/// successors, and the latest is the one that is still live.
pub fn latest_checkpoint(conn: &Connection, session_id: &str) -> Result<Option<Checkpoint>> {
    conn.query_row(
        &format!(
            "SELECT {COLUMNS} FROM context_checkpoints WHERE session_id = ?1
             ORDER BY created_at DESC, id DESC LIMIT 1"
        ),
        params![session_id],
        from_row,
    )
    .optional()
    .context("read latest context_checkpoint")
}

/// The four things a successor session cannot re-derive on its own.
///
/// The order is the order a person would use when taking over a piece of work,
/// and each section answers a failure that actually happens when a session
/// starts from a summary alone:
///
/// 1. **What we are doing** — without it the successor greets the user and asks
///    what they want, which reads as amnesia and costs a turn to repair.
/// 2. **Decisions already made** — the expensive part. A decision that is not
///    carried is re-litigated: the successor proposes the option that was
///    already rejected, and the user has to win the same argument twice.
/// 3. **Next step** — the only actionable section, and the one a generic summary
///    reliably drops in favour of describing the past.
/// 4. **Unverified suspicions** — claims that were believed but never checked.
///    Merged into "what we are doing" they are indistinguishable from fact, so
///    the successor either builds on an unchecked assumption or silently redoes
///    verified work. Separating them is what lets it choose.
///
/// The brief is deliberately *not* a neutral paragraph (which is what
/// [`opencot_agent_core::background::summarizer::BackgroundSummarizer`] writes):
/// a fold continues the same conversation, so a description is enough, while a
/// rotation starts a new one, which needs instructions.
const HANDOFF_SECTIONS: [&str; 4] = [
    "## What we are doing",
    "## Decisions already made",
    "## Next step",
    "## Unverified suspicions",
];

/// The prompt the brief is written from.
fn handoff_prompt(transcript: &str) -> String {
    let sections = HANDOFF_SECTIONS.join("\n");
    format!(
        "This conversation is being handed over to a fresh session that will continue the work \
         with no memory of it. Write a handoff brief with exactly these four sections, in this \
         order, and nothing else:\n\n{sections}\n\n\
         Rules:\n\
         - Under \"What we are doing\": the goal, the current state, and which files or systems \
         are involved. Two to five sentences.\n\
         - Under \"Decisions already made\": decisions that are settled and must not be revisited, \
         each with the reason it was chosen. Say \"none\" if there are none.\n\
         - Under \"Next step\": the single next action, concrete enough to start without asking.\n\
         - Under \"Unverified suspicions\": claims that were assumed or guessed but never actually \
         checked, and what would check them. Say \"none\" if everything was verified.\n\
         - Facts only. No greeting, no apology, no offer to help, no bullet list of everything \
         that happened.\n\
         - Keep every file path, function name and error message exact.\n\
         - Answer in the language the conversation is in.\n\n\
         Transcript:\n{transcript}"
    )
}

/// Render the window as the plain text the brief is written from.
///
/// Requests and answers only. A tool result is JSON that would swamp the prompt,
/// and the summarizer that reads it already writes down the identifiers worth
/// keeping — see [`carry_over_identifiers`].
fn render_transcript(messages: &[AgentMessage]) -> String {
    let mut out = String::new();
    for message in messages {
        match message {
            AgentMessage::User { content, .. } => {
                out.push_str(&format!("[user]: {content}\n\n"));
            }
            AgentMessage::Assistant { content, .. } => {
                if !content.is_empty() {
                    out.push_str(&format!("[assistant]: {content}\n\n"));
                }
            }
            AgentMessage::System { content } => {
                out.push_str(&format!("[summary so far]: {content}\n\n"));
            }
            AgentMessage::Tool { .. } => {}
        }
    }
    out
}

/// Ask the model for the handoff brief over the whole window.
///
/// The same plumbing a compaction uses — one `LlmPort` call, `TextDelta` only,
/// thinking discarded — but *not*
/// [`BackgroundSummarizer::compact_within`], for two reasons that both matter
/// here: it keeps the newest `keep_recent` messages verbatim (a rotation must
/// fold all of them, or the successor inherits a fragment quoted out of context),
/// and its prompt asks for a neutral paragraph rather than the four sections
/// [`handoff_prompt`] explains.
///
/// No LLM available is a hard error, and it is raised *before* anything is
/// written: a rotation that created a session and then failed to fill it would
/// leave an empty conversation in the rail that nothing points back from.
pub async fn summarize_handoff(
    llm: Arc<dyn LlmPort>,
    messages: &[AgentMessage],
    session_id: &SessionId,
    model: Option<&str>,
) -> Result<String> {
    let transcript = render_transcript(messages);
    let request = LlmRequest {
        session_id: session_id.clone(),
        lane_id: LaneId::new("rotate"),
        run_id: RunId::new(format!("rotate-{}", uuid::Uuid::new_v4())),
        messages: vec![AgentMessage::user(handoff_prompt(&transcript))],
        tools: Vec::new(),
        model: model.map(str::to_owned),
        settings: AgentRunSettings::default(),
    };
    let cancel = CancellationToken::new();
    let mut stream = llm
        .stream(request, cancel.clone())
        .await
        .map_err(|error| anyhow!("handoff summary failed: {error}"))?;
    let mut summary = String::new();
    loop {
        match next_event(&mut stream, &cancel)
            .await
            .map_err(|error| anyhow!("handoff summary failed: {error}"))?
        {
            Some(LlmEvent::TextDelta { text }) => summary.push_str(&text),
            // A reasoning model narrates its instructions before it answers;
            // folding that in writes the prompt back out as if it were the
            // conversation. Only the answer is the brief.
            Some(LlmEvent::ThinkingDelta { .. }) | Some(LlmEvent::Usage { .. }) => {}
            Some(LlmEvent::ToolCall { .. }) => {
                bail!("handoff summary failed: the summariser asked for a tool call");
            }
            Some(LlmEvent::Completed) | None => break,
        }
    }
    let summary = summary.trim();
    if summary.is_empty() {
        bail!("the summariser returned no summary");
    }
    // Appended deterministically from the text being folded, not from the
    // model's memory of it: a rewrite is exactly where a path disappears.
    let carried = carry_over_identifiers(messages, CARRY_OVER_LIMIT);
    if carried.is_empty() {
        Ok(summary.to_owned())
    } else {
        Ok(format!("{summary}\n\n{carried}"))
    }
}

/// The first message of the successor session.
///
/// *Not* a system message, although a handoff is closer to an instruction than
/// to a request: [`super::history::to_agent_message`] maps only `user` and
/// `assistant`, so a row written as `system` would be stored, drawn by nobody,
/// and silently dropped from the successor's first window — the worst of both
/// outcomes. A `user` row with an explicit "this is a handoff, not a new request"
/// marker is the honest spelling of the same thing, and it survives the reader.
pub fn handoff_content(from_session_id: &str, summary: &str) -> Value {
    json!({
        "text": format!(
            "# Context handoff from session {from_session_id}\n\n\
             This is not a new request. It is what the previous session handed over before it \
             grew too long to continue, so that this one can carry on without re-reading it. \
             Continue from the last section when the user speaks.\n\n{}",
            summary.trim()
        )
    })
}
