// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{
    AgentMode, PermissionMode, ThinkingLevel,
    commands::ConversationSendMessage,
    ids::{ConversationId, MessageId, RunId},
};
use rusqlite::TransactionBehavior;
use serde_json::Value;
use uuid::Uuid;

use crate::HostState;

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "conversation.create" => Some(create(state, params)),
        "conversation.get" => Some(get(state, params)),
        "conversation.update" => Some(update(state, params)),
        "conversation.message.append" => Some(append_message(state, params)),
        "conversation.message.list" => Some(list_messages(state, params)),
        "conversation.message.search" => Some(search_messages(state, params)),
        "turn.begin" => Some(crate::begin_turn(state, params)),
        "turn.origin.upsert" => Some(crate::upsert_turn_origin(state, params)),
        "turn.capture" | "turn.capture.retry" => Some(crate::capture_turn(state, params)),
        "message.append" => Some(crate::append_message(state, params)),
        "turn.finish" => Some(crate::finish_turn(state, params)),
        "conversation.crewResult.append" => Some(append_crew_result(state, params)),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRunSeed {
    pub conversation_id: ConversationId,
    pub workspace_id: String,
    pub message_id: MessageId,
    pub run_id: RunId,
    pub prompt: String,
    pub attachments: Vec<opencot_protocol::Attachment>,
    pub mode: AgentMode,
    pub thinking_level: ThinkingLevel,
    pub permission_mode: PermissionMode,
}

/// Atomically creates the run accepted by the run gateway and appends its
/// initial user message. The caller starts the asynchronous agent only after
/// this transaction commits, so replay always sees a complete pair.
pub(crate) fn create_run_with_user_message(
    state: &mut HostState,
    input: &ConversationSendMessage,
    run_id: RunId,
) -> Result<ConversationRunSeed, Value> {
    input
        .validate()
        .map_err(|error| serde_json::json!({"code":-32602,"message":error.to_string()}))?;
    let message_id = input
        .message_id
        .clone()
        .unwrap_or_else(|| MessageId::new(format!("message-{}", Uuid::new_v4())));
    let lane_id = input
        .lane_id
        .clone()
        .unwrap_or_else(|| opencot_protocol::ids::LaneId::new("main"));
    let now = now_ms();
    let transaction = state
        .runtime
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let (workspace_id, mode, thinking_level, permission_mode): (String, String, String, String) = transaction
        .query_row(
            "SELECT workspace_id, mode, thinking_level, permission_mode FROM conversations WHERE id=?1",
            [input.conversation_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|error| {
            serde_json::json!({"code":-32004,"message":format!("conversation not found: {error}")})
        })?;
    let seq: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM conversation_messages WHERE conversation_id=?1",
            [input.conversation_id.as_str()],
            |row| row.get(0),
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let persisted_attachments = input
        .attachments
        .iter()
        .map(|attachment| {
            serde_json::json!({
                "name": attachment.name,
                "mimeType": attachment.mime_type,
                "sizeBytes": attachment.size_bytes,
                "path": attachment.path,
                "hasInlineData": attachment.data.as_ref().is_some_and(|data| !data.is_empty()),
            })
        })
        .collect::<Vec<_>>();
    let content_json = serde_json::json!({
        "text": input.text,
        "attachments": persisted_attachments,
    });
    let request_metadata = serde_json::json!({
        "intentId": input.metadata.as_ref().and_then(|value| value.get("intentId")).cloned().unwrap_or(Value::Null),
        "skillId": input.metadata.as_ref().and_then(|value| value.get("skillId")).cloned().unwrap_or(Value::Null),
        "expertId": input.metadata.as_ref().and_then(|value| value.get("expertId")).cloned().unwrap_or(Value::Null),
        "model": input.model,
        "mode": mode,
        "attachments": serde_json::from_str::<Value>(&content_json.to_string()).ok().and_then(|value| value.get("attachments").cloned()).unwrap_or_else(|| serde_json::json!([])),
        "metadata": input.metadata.clone().unwrap_or_else(|| serde_json::json!({})),
    });
    transaction
        .execute(
            "INSERT INTO runs
                (id, session_id, lane_id, status, prompt, workspace_id,
                 request_metadata_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'accepted', ?4, ?5, ?6, ?7, ?7)",
            rusqlite::params![
                run_id.as_str(),
                input.conversation_id.as_str(),
                lane_id.as_str(),
                &input.text,
                workspace_id,
                request_metadata.to_string(),
                now
            ],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .execute(
            "INSERT INTO conversation_messages
                (id, conversation_id, run_id, seq, role, is_error, text, content_json, created_at)
             VALUES (?1, ?2, ?3, ?4, 'user', 0, ?5, ?6, ?7)",
            rusqlite::params![
                message_id.as_str(),
                input.conversation_id.as_str(),
                run_id.as_str(),
                seq,
                &input.text,
                content_json.to_string(),
                now
            ],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .execute(
            "UPDATE conversations SET updated_at=?1 WHERE id=?2",
            rusqlite::params![now, input.conversation_id.as_str()],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .commit()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(ConversationRunSeed {
        conversation_id: input.conversation_id.clone(),
        workspace_id,
        message_id,
        run_id,
        prompt: input.text.clone(),
        attachments: input.attachments.clone(),
        mode: parse_mode(&mode),
        thinking_level: parse_thinking_level(&thinking_level),
        permission_mode: parse_permission_mode(&permission_mode),
    })
}

fn parse_mode(value: &str) -> AgentMode {
    match value {
        "plan" => AgentMode::Plan,
        "goal" => AgentMode::Goal,
        _ => AgentMode::Agent,
    }
}

fn parse_thinking_level(value: &str) -> ThinkingLevel {
    match value {
        "minimal" => ThinkingLevel::Minimal,
        "low" => ThinkingLevel::Low,
        "medium" => ThinkingLevel::Medium,
        "high" => ThinkingLevel::High,
        "xhigh" => ThinkingLevel::Xhigh,
        "max" => ThinkingLevel::Max,
        _ => ThinkingLevel::Off,
    }
}

fn parse_permission_mode(value: &str) -> PermissionMode {
    match value {
        "ask" => PermissionMode::Ask,
        "accept-edits" => PermissionMode::AcceptEdits,
        "auto" => PermissionMode::Auto,
        "plan" => PermissionMode::Plan,
        _ => PermissionMode::Inherit,
    }
}

fn conversation_json(state: &HostState, id: &str) -> Result<Value, Value> {
    state.runtime.query_row(
        "SELECT id, workspace_id, title, mode, thinking_level, permission_mode, created_at, updated_at FROM conversations WHERE id=?1",
        [id],
        |row| Ok(serde_json::json!({
            "id": row.get::<_, String>(0)?, "workspaceId": row.get::<_, String>(1)?,
            "title": row.get::<_, String>(2)?, "mode": row.get::<_, String>(3)?,
            "thinkingLevel": row.get::<_, String>(4)?, "permissionMode": row.get::<_, String>(5)?,
            "createdAt": row.get::<_, i64>(6)?, "updatedAt": row.get::<_, i64>(7)?
        })),
    ).map_err(|error| serde_json::json!({"code":-32004,"message":error.to_string()}))
}

fn get(state: &HostState, params: &Value) -> Result<Value, Value> {
    conversation_json(state, &required(params, "conversationId")?)
}

fn update(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = required(params, "conversationId")?;
    let now = now_ms();
    let title = params.get("title").and_then(Value::as_str);
    let mode = params.get("mode").and_then(Value::as_str);
    let thinking = params.get("thinkingLevel").and_then(Value::as_str);
    let permission = params.get("permissionMode").and_then(Value::as_str);
    let changed = state.runtime.execute(
        "UPDATE conversations SET title=COALESCE(?1,title), mode=COALESCE(?2,mode), thinking_level=COALESCE(?3,thinking_level), permission_mode=COALESCE(?4,permission_mode), updated_at=?5 WHERE id=?6",
        rusqlite::params![title, mode, thinking, permission, now, id],
    ).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    if changed == 0 {
        return Err(serde_json::json!({"code":-32004,"message":"conversation not found"}));
    }
    conversation_json(state, &id)
}

fn required(params: &Value, name: &str) -> Result<String, Value> {
    params
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| serde_json::json!({"code":-32602,"message":format!("{name} is required")}))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn create(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = params
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = if id.is_empty() {
        format!("conversation-{}", now_ms())
    } else {
        id.to_owned()
    };
    let workspace_id = required(params, "workspaceId")?;
    let title = params
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mode = params
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let thinking_level = params
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .unwrap_or("off");
    let permission_mode = params
        .get("permissionMode")
        .and_then(Value::as_str)
        .unwrap_or("inherit");
    let now = now_ms();
    state.runtime.execute(
        "INSERT INTO conversations (id, workspace_id, title, mode, thinking_level, permission_mode, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        rusqlite::params![id, workspace_id, title, mode, thinking_level, permission_mode, now],
    ).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(
        serde_json::json!({"id":id,"workspaceId":workspace_id,"title":title,"mode":mode,"thinkingLevel":thinking_level,"permissionMode":permission_mode}),
    )
}

fn append_message(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let conversation_id = required(params, "conversationId")?;
    let message_id = required(params, "messageId")?;
    let role = required(params, "role")?;
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let content = params
        .get("content")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({"text":text}));
    let tool_name = params.get("toolName").and_then(Value::as_str);
    let is_error = params
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let now = now_ms();
    let transaction = state
        .runtime
        .transaction()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let seq: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM conversation_messages WHERE conversation_id=?1",
            [&conversation_id],
            |row| row.get(0),
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction.execute(
        "INSERT INTO conversation_messages (id, conversation_id, run_id, seq, role, tool_name, is_error, text, content_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        rusqlite::params![message_id, conversation_id, params.get("runId").and_then(Value::as_str), seq, role, tool_name, is_error as i64, text, content.to_string(), now],
    ).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .execute(
            "UPDATE conversations SET updated_at=?1 WHERE id=?2",
            rusqlite::params![now, conversation_id],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .commit()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(serde_json::json!({"id":message_id,"conversationId":conversation_id,"seq":seq}))
}

fn list_messages(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let conversation_id = required(params, "conversationId")?;
    let mut statement = state.runtime.prepare(
        "SELECT id, role, text, content_json, seq, tool_name, is_error FROM conversation_messages WHERE conversation_id=?1 ORDER BY seq",
    ).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let rows = statement.query_map([conversation_id.as_str()], |row| {
        let content: String = row.get(3)?;
        Ok(serde_json::json!({"id":row.get::<_,String>(0)?,"role":row.get::<_,String>(1)?,"text":row.get::<_,String>(2)?,"content":serde_json::from_str::<Value>(&content).unwrap_or(Value::Null),"seq":row.get::<_,i64>(4)?,"toolName":row.get::<_,Option<String>>(5)?,"isError":row.get::<_,i64>(6)? != 0}))
    }).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let messages = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(serde_json::json!({"messages":messages}))
}

fn search_messages(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let conversation_id = required(params, "conversationId")?;
    let query = required(params, "query")?;
    let mut statement = state.runtime.prepare(
        "SELECT m.id, m.role, m.text, m.seq FROM conversation_messages_fts f JOIN conversation_messages m ON m.mid=f.rowid WHERE m.conversation_id=?1 AND f.text MATCH ?2 ORDER BY m.seq",
    ).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let rows = statement.query_map(rusqlite::params![conversation_id, query], |row| {
        Ok(serde_json::json!({"id":row.get::<_,String>(0)?,"role":row.get::<_,String>(1)?,"text":row.get::<_,String>(2)?,"seq":row.get::<_,i64>(3)?}))
    }).map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let messages = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(serde_json::json!({"messages":messages}))
}

/// A finished crew run written into a conversation.
///
/// The payload is built by the crew writeback module in
/// `crate::session::service`, so this landing spot and the session one persist
/// the same bytes: the same safety gate decides which artifacts survive, the
/// same `runId` travels in `run_id`, and the same run-derived message id makes
/// a second append for the same run a no-op — `conversation_messages.id` is
/// UNIQUE, so the insert is `ON CONFLICT DO NOTHING` and the reply says
/// `duplicate`.
fn append_crew_result(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let conversation_id = required(params, "conversationId")?;
    let run_id = required(params, "crewRunId")?;
    let now = now_ms();
    let transaction = state
        .runtime
        .transaction()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    // The run is the idempotence key here: a conversation already holding this
    // run's result is left exactly as it is.
    let existing: Option<i64> = transaction
        .query_row(
            "SELECT seq FROM conversation_messages WHERE conversation_id = ?1 AND run_id = ?2 ORDER BY seq LIMIT 1",
            rusqlite::params![&conversation_id, &run_id],
            |row| row.get(0),
        )
        .ok();
    if let Some(seq) = existing {
        transaction
            .commit()
            .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
        return Ok(serde_json::json!({
            "id": serde_json::Value::Null,
            "conversationId": conversation_id,
            "runId": run_id,
            "seq": seq,
            "duplicate": true,
        }));
    }
    let seq: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM conversation_messages WHERE conversation_id=?1",
            [&conversation_id],
            |row| row.get(0),
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    let writeback = crate::session::service::crew_writeback::build(params, seq)?;
    let summary = serde_json::from_str::<Value>(&writeback.content_json)
        .ok()
        .and_then(|content| {
            content
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    transaction
        .execute(
            "INSERT INTO conversation_messages
                (id, conversation_id, run_id, seq, role, is_error, text, content_json, created_at)
             VALUES (?1, ?2, ?3, ?4, 'assistant', 0, ?5, ?6, ?7)
             ON CONFLICT(id) DO NOTHING",
            rusqlite::params![
                writeback.message_id,
                &conversation_id,
                &run_id,
                writeback.seq,
                &summary,
                writeback.content_json,
                now
            ],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .execute(
            "UPDATE conversations SET updated_at=?1 WHERE id=?2",
            rusqlite::params![now, &conversation_id],
        )
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    transaction
        .commit()
        .map_err(|error| serde_json::json!({"code":-32000,"message":error.to_string()}))?;
    Ok(serde_json::json!({
        "id": writeback.message_id,
        "conversationId": conversation_id,
        "runId": run_id,
        "seq": writeback.seq,
        "duplicate": false,
        "artifactsEmitted": writeback.artifacts_emitted,
        "artifactsSuppressed": writeback.artifacts_suppressed,
    }))
}
