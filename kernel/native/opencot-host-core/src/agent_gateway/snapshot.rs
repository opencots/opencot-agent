// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{Result, anyhow};
use opencot_protocol::{ids::SessionId, snapshots::SessionSnapshot};
use serde_json::{Value, json};

use crate::{agent_gateway::session::session_value, runtime::host::HostRuntime};

pub fn build(
    runtime: &HostRuntime,
    session_id: SessionId,
    workspace_id: Option<&str>,
) -> Result<SessionSnapshot> {
    let state_handle = runtime.state();
    let mut state = state_handle
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let projection = session_value(&mut state, &session_id, workspace_id)?;
    let session = projection
        .get("session")
        .cloned()
        .ok_or_else(|| anyhow!("session.get returned no session"))?;

    let mut runs = Vec::new();
    let mut statement = state.runtime.prepare(
        "SELECT id, session_id, lane_id, status, prompt, created_at, updated_at,
                COALESCE(request_metadata_json, '{}')
         FROM runs WHERE session_id=?1 ORDER BY created_at ASC",
    )?;
    let rows = statement.query_map([session_id.as_str()], |row| {
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "sessionId": row.get::<_, String>(1)?,
            "laneId": row.get::<_, String>(2)?,
            "status": row.get::<_, String>(3)?,
            "prompt": row.get::<_, String>(4)?,
            "createdAt": row.get::<_, i64>(5)?,
            "updatedAt": row.get::<_, i64>(6)?,
            "requestMetadata": serde_json::from_str::<Value>(&row.get::<_, String>(7)?).unwrap_or_else(|_| json!({})),
        }))
    })?;
    for row in rows {
        runs.push(row?);
    }

    let chat_history = build_chat_history(&state.runtime, &runs)?;

    let mut messages = projection
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Tag the transcript so a consumer can tell the sources apart.
    //
    // This array is a union of three shapes that mean different things, and only
    // two of them are a *transcript*. Rows tagged `transcript` come from
    // `session_messages` and include agent output, because
    // [`agent_capture`](crate::session::agent_capture) folds each agent event
    // into the transcript as it streams. The other two are run-scoped detail a
    // consumer can ask for but must not draw as conversation: a mid-run
    // checkpoint's in-memory message list, and the raw event tail used to
    // resume a live stream. Tagging is what keeps the union readable now that
    // the transcript alone is no longer half-empty.
    for message in messages.iter_mut() {
        if let Some(object) = message.as_object_mut() {
            object
                .entry("source")
                .or_insert_with(|| Value::String("transcript".to_owned()));
        }
    }
    let mut checkpoint_statement = state.runtime.prepare(        "SELECT r.id, c.state_json FROM runs r
         JOIN run_checkpoints c ON c.run_id=r.id
         WHERE r.session_id=?1 ORDER BY r.created_at ASC",
    )?;
    let checkpoints = checkpoint_statement
        .query_map([session_id.as_str()], |row| {
            let run_id: String = row.get(0)?;
            let state_json: String = row.get(1)?;
            Ok((run_id, state_json))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (run_id, state_json) in checkpoints {
        let checkpoint: Value = serde_json::from_str(&state_json)?;
        if let Some(runtime_messages) = checkpoint.get("messages").and_then(Value::as_array) {
            for message in runtime_messages {
                messages.push(json!({
                    "source": "runtime_checkpoint",
                    "runId": run_id,
                    "message": message,
                }));
            }
        }
    }
    let mut event_statement = state.runtime.prepare(
        "SELECT event_id, run_id, session_seq, event_type, payload_json
         FROM agent_events WHERE session_id=?1
           AND event_type IN ('\"assistant.delta\"', '\"tool.completed\"')
         ORDER BY session_seq ASC",
    )?;
    let deltas = event_statement
        .query_map([session_id.as_str()], |row| {
            let payload: String = row.get(4)?;
            Ok(json!({
                "source": "runtime_event",
                "eventId": row.get::<_, String>(0)?,
                "runId": row.get::<_, String>(1)?,
                "sessionSeq": row.get::<_, i64>(2)?,
                "type": row.get::<_, String>(3)?,
                "payload": serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null),
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    messages.extend(deltas);
    let last_cursor: u64 = state
        .runtime
        .query_row(
            "SELECT COALESCE(MAX(session_seq), 0) FROM agent_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )?
        .try_into()?;
    let revision = last_cursor.max(1);
    let snapshot = SessionSnapshot {
        session,
        runs,
        messages,
        chat_history,
        branch_id: projection
            .get("branchId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        /*
         * 待处理操作（工具批准 / 反问）必须出现在快照里。
         *
         * 之前这里是 `Vec::new()` —— 也就是说宿主明明把批准请求存进了
         * `agent_pending_operations`，却没有任何读回来的路径。表现是：会话停在
         * `waiting_approval`，界面上只知道"这一轮卡住了"，永远看不到卡在哪个工具上，
         * 也就无从批准。批准入口要做的第一件事就是把这个列表填上。
         *
         * `list_for_session` 只返回**活着的 run** 的待处理项：被中断的运行留下的批准
         * 记录若也出现在这里，界面会一直显示"需要你批准"，而点它什么也不会发生。
         */
        pending_operations: crate::agent_gateway::operations::PendingOperationStore::list_for_session(
            &state.runtime,
            session_id.as_str(),
        )?
        .into_iter()
        .map(|operation| serde_json::to_value(operation).unwrap_or(Value::Null))
        .collect(),
        last_cursor,
        revision,
    };
    snapshot
        .validate()
        .map_err(|error| anyhow!(error.to_string()))?;
    Ok(snapshot)
}

/// Build the serializable request/response model consumed by ChatPanel.
///
/// Both halves come from the same authority now. The request is the run's
/// transcript message (joined on `session_messages.run_id`) and the response is
/// the assistant message's parts, so a run and what it said cannot disagree.
///
/// This used to read `conversation_messages` for the request and `agent_events`
/// for the response — two stores, neither schema'd, free to disagree. That is
/// gone: [`agent_capture`](crate::session::agent_capture) writes agent output
/// into the transcript as it streams, and this reads it back from there.
///
/// Event rows are still read for the response, because `chat_history`'s
/// `response.parts` is an *event* shape (`{type, payload, occurredAt}`) that
/// `chat-session-reducer` keys deltas by, not a content-part shape. The events
/// are the only record of what happened during a run; the transcript is the
/// record of what was said.
fn build_chat_history(connection: &rusqlite::Connection, runs: &[Value]) -> Result<Vec<Value>> {
    let mut history = Vec::with_capacity(runs.len());
    let mut events = connection.prepare(
        "SELECT event_id, session_seq, event_type, payload_json, occurred_at
         FROM agent_events WHERE run_id=?1 ORDER BY session_seq ASC",
    )?;

    for run in runs {
        let run_id = run.get("id").and_then(Value::as_str).unwrap_or_default();
        if run_id.is_empty() {
            continue;
        }
        // The run's messages, oldest first. The user message is the request;
        // an assistant message with no request still yields a response row so a
        // run that was resumed mid-flight is not rendered as nothing at all.
        let transcript = crate::session::store::list_messages_for_run(connection, run_id)?;
        let request = transcript
            .iter()
            .find(|message| message.role == "user")
            .map(|message| {
                let content: Value =
                    serde_json::from_str(&message.content_json).unwrap_or(Value::Null);
                json!({
                    "id": message.id,
                    "runId": run_id,
                    "role": message.role,
                    "text": content.get("text").and_then(Value::as_str).unwrap_or_default(),
                    "content": content,
                    "seq": message.seq,
                    "createdAt": message.created_at,
                    "metadata": run.get("requestMetadata").cloned().unwrap_or_else(|| json!({})),
                })
            })
            .unwrap_or_else(|| json!({
                "runId": run_id,
                "role": "user",
                "text": run.get("prompt").cloned().unwrap_or(Value::Null),
                "metadata": run.get("requestMetadata").cloned().unwrap_or_else(|| json!({})),
            }));

        let mut parts = Vec::new();
        let rows = events.query_map([run_id], |row| {
            let event_type_json: String = row.get(2)?;
            let event_type =
                serde_json::from_str::<String>(&event_type_json).unwrap_or(event_type_json);
            let payload_json: String = row.get(3)?;
            let payload = serde_json::from_str::<Value>(&payload_json).unwrap_or(Value::Null);
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "sequence": row.get::<_, i64>(1)?,
                "type": event_type,
                "payload": payload,
                "occurredAt": row.get::<_, i64>(4)?,
            }))
        })?;
        for row in rows {
            parts.push(row?);
        }

        let response = json!({
            "runId": run_id,
            "status": run.get("status").cloned().unwrap_or(Value::Null),
            "parts": parts,
            // The rendered shape, straight from the transcript. A consumer that
            // wants to draw a turn without replaying events reads this.
            "messages": transcript
                .iter()
                .filter(|message| message.role == "assistant")
                .map(|message| {
                    let content: Value =
                        serde_json::from_str(&message.content_json).unwrap_or(Value::Null);
                    json!({
                        "id": message.id,
                        "role": message.role,
                        "text": content.get("text").and_then(Value::as_str).unwrap_or_default(),
                        "thinking": content.get("thinking").and_then(Value::as_str).unwrap_or_default(),
                        "parts": message.parts.iter().map(|part| {
                            let data: Value = serde_json::from_str(&part.data_json).unwrap_or(Value::Null);
                            json!({"id": format!("{}-{}-{}", message.id, part.idx, part.kind),
                                   "kind": part.kind, "data": data})
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
            "createdAt": run.get("createdAt").cloned().unwrap_or(Value::Null),
            "updatedAt": run.get("updatedAt").cloned().unwrap_or(Value::Null),
        });
        history.push(json!({
            "id": run_id,
            "request": request,
            "response": response,
        }));
    }
    Ok(history)
}
