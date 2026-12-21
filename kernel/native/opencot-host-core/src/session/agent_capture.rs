// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Fold agent-run events into the authoritative transcript.
//!
//! ## Why this module exists
//!
//! `AgentRunner` lives in `opencot-agent-core` and knows nothing about SQLite —
//! it emits [`EventType`]s through a port. Host-core's `SqliteEventSink` is
//! where those events meet a `Connection`, and it is therefore the only place
//! that sees a run's `session_id`, its `run_id` and the run's prompt at the same
//! time. This module is the logic that runs there.
//!
//! Before it existed, an agent run wrote *only* to `agent_events`. The
//! transcript tables stayed empty for every agent conversation, which had two
//! consequences:
//!
//! 1. `session.get` — what the VS Code chat panel reads — showed nothing for
//!    anything the agent had said, so a live stream looked correct until the
//!    panel re-hydrated and then went blank.
//! 2. `build_chat_history` had to reach into `conversation_messages`, an
//!    un-schema'd legacy table, to find the request half of a run. Two
//!    authorities for one fact, which is exactly what the transcript migration
//!    set out to remove.
//!
//! ## Why folding, not recording
//!
//! Events are a *stream*; a transcript is *state*. The runner emits one
//! `assistant.delta` per token and re-emits a whole assistant block on resume,
//! so writing a row per event would produce a transcript of fragments that
//! grows on every retry. Instead each event is folded into the message it
//! describes, keyed by a deterministic id, so replaying the same events
//! converges on the same transcript rather than growing it.
//!
//! ## The id scheme
//!
//! Ids derive from `run_id` and the response `generation` — never from a clock
//! or a counter. That is what makes the fold idempotent: a resumed run restarts
//! at the same generation and rewrites the same rows.
//!
//! - `msg:{run}:user` — the request, once per run.
//! - `msg:{run}:a:{generation}` — the assistant block of one LLM round.
//!
//! A run that calls tools has several generations and so several assistant
//! messages, which is the honest shape: each round is a separate thing the
//! model said, separated by tool results.

use anyhow::Result;
use opencot_protocol::EventType;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::store::{self, Part};

/// Fold one agent event into the transcript.
///
/// `prompt` is the run's prompt, read by the caller from the `runs` row: it is
/// not on the event payload, and the request is the one message whose text
/// cannot be recovered from the event itself.
///
/// Returns `Ok(false)` for events carrying no transcript meaning (deltas,
/// lifecycle transitions) and for results with nothing to attach to, so the
/// caller can treat a skip as normal rather than as a failure.
pub fn fold_event(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    prompt: &str,
    event_type: EventType,
    payload: &Value,
    now: i64,
) -> Result<bool> {
    match event_type {
        EventType::RunAccepted | EventType::RunStarted => {
            fold_request(conn, session_id, run_id, prompt, now)
        }
        EventType::AssistantCompleted => fold_assistant(conn, session_id, run_id, payload, now),
        EventType::ToolCompleted => fold_tool_result(conn, session_id, run_id, payload),
        _ => Ok(false),
    }
}

/// The run's prompt, as the transcript's user message.
///
/// Idempotent on `msg:{run}:user`. `RunStarted` is re-emitted on every resume,
/// so without the fixed id each resume would append another copy of the same
/// question.
fn fold_request(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    prompt: &str,
    now: i64,
) -> Result<bool> {
    // A run with an empty prompt has nothing to show as a request bubble.
    if prompt.trim().is_empty() {
        return Ok(false);
    }
    let turn_id = ensure_turn(conn, session_id, run_id, now)?;
    store::upsert_message_for_run(
        conn,
        &user_message_id(run_id),
        session_id,
        &turn_id,
        "user",
        &json!({ "text": prompt }).to_string(),
        Some(run_id),
        now,
    )?;
    Ok(true)
}

/// One completed assistant block: its thinking, its text and its tool calls.
fn fold_assistant(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    payload: &Value,
    now: i64,
) -> Result<bool> {
    let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
    let thinking = payload
        .get("thinking")
        .and_then(Value::as_str)
        .unwrap_or("");
    let calls = payload
        .get("toolCalls")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if text.is_empty() && thinking.is_empty() && calls.is_empty() {
        return Ok(false);
    }
    let turn_id = ensure_turn(conn, session_id, run_id, now)?;
    let message_id = assistant_message_id(run_id, payload);
    store::upsert_message_for_run(
        conn,
        &message_id,
        session_id,
        &turn_id,
        "assistant",
        &json!({ "text": text, "thinking": thinking }).to_string(),
        Some(run_id),
        now,
    )?;

    // Parts are rebuilt wholesale, in the order the renderer draws them:
    // thinking collapsed above the answer, then the answer, then the tools it
    // called. `replace_parts` is replace-not-merge by design, so this is the
    // complete rendered shape every time.
    let mut parts: Vec<Part> = Vec::new();
    if !thinking.is_empty() {
        parts.push(part(
            parts.len() as i64,
            "thinking",
            json!({
                "title": "Thinking",
                "body": thinking,
                "mode": "collapsedPreview",
                "isComplete": true,
            }),
        ));
    }
    if !text.is_empty() {
        parts.push(part(
            parts.len() as i64,
            "markdownContent",
            json!({ "content": text }),
        ));
    }
    for call in calls {
        let invocation_id = call
            .get("invocationId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let tool_name = call
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        // `pending`, not `complete`: the model has *asked* for this tool, but
        // whether it ran is `tool.completed`'s answer. Claiming completion here
        // would make a run that died mid-tool look like a finished one.
        parts.push(part(
            parts.len() as i64,
            "toolInvocation",
            json!({
                "toolName": tool_name,
                "toolId": invocation_id,
                "state": "pending",
                "input": call.get("arguments").map(Value::to_string).unwrap_or_default(),
            }),
        ));
    }
    store::replace_parts(conn, &message_id, &parts)?;
    Ok(true)
}

/// A tool's result, folded back onto the `toolInvocation` part that asked for it.
///
/// This is the one fold that edits rather than rewrites: the invocation part
/// already exists from `assistant.completed` and carries the tool name and
/// input the model chose, neither of which the result event repeats.
fn fold_tool_result(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    payload: &Value,
) -> Result<bool> {
    let invocation_id = payload
        .get("invocationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if invocation_id.is_empty() {
        return Ok(false);
    }
    let is_error = payload
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let output = payload.get("output").cloned().unwrap_or(Value::Null);

    // A result whose `assistant.completed` never landed belongs to a run
    // resumed from a checkpoint taken mid-round. There is no part to update,
    // and inventing a message here would leave a tool result floating with no
    // call above it.
    let Some(message_id) = find_invocation_message(conn, session_id, run_id, invocation_id)?
    else {
        return Ok(false);
    };
    let mut parts = store::list_parts(conn, &message_id)?;
    let mut updated = false;
    for part in parts.iter_mut() {
        if part.kind != "toolInvocation" {
            continue;
        }
        let mut data: Value = serde_json::from_str(&part.data_json).unwrap_or(Value::Null);
        if data.get("toolId").and_then(Value::as_str) != Some(invocation_id) {
            continue;
        }
        if is_error {
            data["state"] = json!("error");
            data["error"] = json!(output_to_string(&output));
        } else {
            data["state"] = json!("complete");
            data["output"] = json!(output_to_string(&output));
        }
        part.data_json = data.to_string();
        updated = true;
        break;
    }
    if !updated {
        return Ok(false);
    }
    store::replace_parts(conn, &message_id, &parts)?;
    Ok(true)
}

/// The assistant message in this run that holds the given invocation.
fn find_invocation_message(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
    invocation_id: &str,
) -> Result<Option<String>> {
    for message in store::list_messages_for_run(conn, run_id)? {
        if message.role != "assistant" || message.session_id != session_id {
            continue;
        }
        for part in &message.parts {
            if part.kind != "toolInvocation" {
                continue;
            }
            let data: Value = serde_json::from_str(&part.data_json).unwrap_or(Value::Null);
            if data.get("toolId").and_then(Value::as_str) == Some(invocation_id) {
                return Ok(Some(message.id));
            }
        }
    }
    Ok(None)
}

/// The turn this run's messages hang off.
///
/// One run is one turn, named after the run. That is load-bearing, not
/// cosmetic: a turn is the unit `session.fork` splits at and
/// `session.checkpoint` restores to, so a run whose messages were scattered
/// across turns would fork mid-answer. The id is stable, so a resumed run
/// rejoins its own turn instead of starting a second one.
fn ensure_turn(conn: &Connection, session_id: &str, run_id: &str, now: i64) -> Result<String> {
    // `turns.session_id` is a foreign key, so the session row has to exist
    // before a turn can hang off it. Several paths create a run without going
    // through `session.create` (a test fixture, a resumed run from a snapshot),
    // and without this the fold would fail the foreign key — and because the
    // fold runs inside `EventSink::emit`, that failure propagates out as a
    // failed emit and the run itself never completes. `append_message` makes the
    // same allowance for the same reason.
    conn.execute(
        "INSERT OR IGNORE INTO logical_sessions (id, runtime, status, created_at, updated_at)
         VALUES (?1, 'opencot', 'idle', ?2, ?2)",
        rusqlite::params![session_id, now],
    )?;
    let turn_id = turn_id_for(run_id);
    store::resolve_turn(conn, session_id, Some(&turn_id), now)?;
    Ok(turn_id)
}

/// The turn id a run writes into.
pub fn turn_id_for(run_id: &str) -> String {
    format!("turn:{run_id}")
}

fn user_message_id(run_id: &str) -> String {
    format!("msg:{run_id}:user")
}

fn assistant_message_id(run_id: &str, payload: &Value) -> String {
    let generation = payload
        .get("generation")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    format!("msg:{run_id}:a:{generation}")
}

fn part(idx: i64, kind: &str, data: Value) -> Part {
    Part {
        idx,
        kind: kind.to_string(),
        data_json: data.to_string(),
    }
}

/// Tool output rendered for display.
///
/// A tool returning a bare string is shown as that string; anything else is
/// pretty-printed. Folding both through `serde_json::to_string` would render a
/// plain `read_file` result as a quoted, escaped one-liner.
fn output_to_string(output: &Value) -> String {
    match output {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}
