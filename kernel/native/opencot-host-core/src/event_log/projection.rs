// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use opencot_protocol::events::{EventEnvelope, EventType};
use opencot_protocol::{
    errors::{ProtocolError, ProtocolResult},
    ids::{ConversationId, OperationId, ToolInvocationId},
    permissions::{PermissionDecision, PermissionRequest},
    progress::{ProgressPart, RunLifecycleState},
    requests::UsageSummary,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub fn event_to_progress(event: &EventEnvelope) -> ProtocolResult<Option<ProgressPart>> {
    let payload = &event.payload;
    let reason = || field_str(payload, "reason").map(|value| value.map(str::to_owned));
    let part = match event.event_type {
        EventType::RunAccepted => Some(ProgressPart::RunState {
            state: RunLifecycleState::Accepted,
            reason: None,
        }),
        EventType::RunStarted => Some(ProgressPart::RunState {
            state: RunLifecycleState::Started,
            reason: None,
        }),
        EventType::RunCompleted => Some(ProgressPart::RunState {
            state: RunLifecycleState::Completed,
            reason: None,
        }),
        EventType::RunFailed => {
            let error = field_nonblank_str(payload, "error")?;
            let reason = if error.is_some() {
                error
            } else {
                field_nonblank_str(payload, "reason")?
            };
            reason.map(|reason| ProgressPart::RunState {
                state: RunLifecycleState::Failed,
                reason: Some(reason.to_owned()),
            })
        }
        EventType::RunCancelled => Some(ProgressPart::RunState {
            state: RunLifecycleState::Cancelled,
            reason: reason()?,
        }),
        EventType::RunInterrupted => Some(ProgressPart::RunState {
            state: RunLifecycleState::Interrupted,
            reason: reason()?,
        }),
        EventType::ThinkingDelta => {
            match (
                field_nonblank_str(payload, "traceId")?,
                field_nonblank_str(payload, "delta")?,
                field_u32(payload, "tokensSoFar")?,
            ) {
                (Some(trace_id), Some(delta), Some(tokens_so_far)) => {
                    Some(ProgressPart::ReasoningDelta {
                        trace_id: trace_id.to_owned(),
                        delta: delta.to_owned(),
                        tokens_so_far,
                    })
                }
                _ => None,
            }
        }
        EventType::ToolRequested => {
            match (
                field_nonblank_str(payload, "invocationId")?,
                field_nonblank_str(payload, "toolName")?,
                payload
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ) {
                (Some(id), Some(name), arguments) => Some(ProgressPart::ToolProposed {
                    invocation_id: ToolInvocationId::new(id),
                    tool_name: name.to_owned(),
                    arguments,
                }),
                _ => None,
            }
        }
        EventType::ToolStarted => {
            match (
                field_nonblank_str(payload, "invocationId")?,
                field_nonblank_str(payload, "toolName")?,
            ) {
                (Some(id), Some(name)) => Some(ProgressPart::ToolExecuting {
                    invocation_id: ToolInvocationId::new(id),
                    tool_name: name.to_owned(),
                }),
                _ => None,
            }
        }
        EventType::ToolCompleted => {
            let invocation_id = field_nonblank_str(payload, "invocationId")?;
            let tool_name = field_nonblank_str(payload, "toolName")?;
            let is_error = field_bool(payload, "isError")?.unwrap_or(false);
            match (
                invocation_id,
                tool_name,
                payload.get("output"),
                payload.get("outputSummary"),
                field_i64(payload, "durationMs")?,
            ) {
                (Some(id), _, Some(output), _, _) => Some(ProgressPart::ToolOutcome {
                    invocation_id: ToolInvocationId::new(id),
                    output: output.clone(),
                    is_error,
                    operation_id: event.operation_id.clone(),
                }),
                (Some(id), Some(name), None, Some(output_summary), Some(duration_ms)) => {
                    Some(ProgressPart::ToolCompleted {
                        invocation_id: ToolInvocationId::new(id),
                        tool_name: name.to_owned(),
                        output_summary: output_summary.clone(),
                        duration_ms,
                    })
                }
                _ => None,
            }
        }
        EventType::ApprovalRequested => payload
            .get("request")
            .map(|value| {
                serde_json::from_value::<PermissionRequest>(value.clone())
                    .map_err(|_| ProtocolError::invalid_request("request is invalid"))
            })
            .transpose()?
            .map(|request| ProgressPart::PermissionRequested { request }),
        EventType::ApprovalAnswered => {
            let decision = payload
                .get("decision")
                .map(|value| {
                    serde_json::from_value::<PermissionDecision>(value.clone())
                        .map_err(|_| ProtocolError::invalid_request("decision is invalid"))
                })
                .transpose()?;
            match (field_nonblank_str(payload, "operationId")?, decision) {
                (Some(id), Some(decision)) => Some(ProgressPart::PermissionResolved {
                    operation_id: OperationId::new(id),
                    decision,
                }),
                _ => None,
            }
        }
        EventType::AssistantCompleted => {
            let usage = payload
                .get("usage")
                .filter(|value| !value.is_null())
                .map(|value| {
                    serde_json::from_value::<UsageSummary>(value.clone())
                        .map_err(|_| ProtocolError::invalid_request("usage is invalid"))
                })
                .transpose()?;
            let conversation_id = field_str(payload, "conversationId")?;
            let text = field_str(payload, "text")?;
            let tool_only = match payload.get("toolCalls") {
                Some(value) => {
                    let calls = value.as_array().ok_or_else(|| {
                        ProtocolError::invalid_request("toolCalls must be an array")
                    })?;
                    !calls.is_empty()
                }
                None => false,
            };
            if tool_only
                && (conversation_id.is_none()
                    || text.is_none()
                    || text.is_some_and(|value| value.trim().is_empty()))
            {
                None
            } else {
                match (conversation_id, text) {
                    (Some(id), Some(text)) => {
                        if id.trim().is_empty() {
                            return Err(ProtocolError::invalid_request(
                                "conversationId must not be blank",
                            ));
                        }
                        if text.trim().is_empty() {
                            return Err(ProtocolError::invalid_request("text must not be blank"));
                        }
                        Some(ProgressPart::AssistantFinal {
                            conversation_id: ConversationId::new(id),
                            text: text.to_owned(),
                            usage,
                        })
                    }
                    _ => None,
                }
            }
        }
        _ => None,
    };
    if let Some(part) = &part {
        part.validate()?;
    }
    Ok(part)
}

fn field_str<'a>(payload: &'a Value, name: &str) -> ProtocolResult<Option<&'a str>> {
    payload
        .get(name)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| ProtocolError::invalid_request(format!("{name} must be a string")))
        })
        .transpose()
}

fn field_nonblank_str<'a>(payload: &'a Value, name: &str) -> ProtocolResult<Option<&'a str>> {
    let value = field_str(payload, name)?;
    if value.is_some_and(|text| text.trim().is_empty()) {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(value)
}

fn field_u32(payload: &Value, name: &str) -> ProtocolResult<Option<u32>> {
    payload
        .get(name)
        .map(|value| {
            let number = value.as_u64().ok_or_else(|| {
                ProtocolError::invalid_request(format!("{name} must be a nonnegative integer"))
            })?;
            u32::try_from(number)
                .map_err(|_| ProtocolError::invalid_request(format!("{name} exceeds u32 range")))
        })
        .transpose()
}

fn field_i64(payload: &Value, name: &str) -> ProtocolResult<Option<i64>> {
    payload
        .get(name)
        .map(|value| {
            value
                .as_i64()
                .ok_or_else(|| ProtocolError::invalid_request(format!("{name} must be an integer")))
        })
        .transpose()
}

fn field_bool(payload: &Value, name: &str) -> ProtocolResult<Option<bool>> {
    payload
        .get(name)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| ProtocolError::invalid_request(format!("{name} must be a boolean")))
        })
        .transpose()
}

pub fn project_run_event(connection: &Connection, event: &EventEnvelope) -> Result<()> {
    let status = match event.event_type {
        EventType::RunAccepted => Some("accepted"),
        EventType::RunStarted => Some("running"),
        EventType::RunCancelled => Some("cancelled"),
        EventType::RunCompleted => Some("completed"),
        EventType::RunFailed => Some("failed"),
        EventType::RunInterrupted => Some("interrupted"),
        _ => None,
    };
    if let Some(status) = status {
        connection.execute(
            "UPDATE runs SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![event.run_id.as_str(), status, event.occurred_at_ms],
        )?;
    }
    Ok(())
}
