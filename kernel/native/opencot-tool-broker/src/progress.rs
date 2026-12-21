// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{error::ToolError, invocation::ToolInvocation};
use opencot_protocol::progress::{self, ProgressPart};
use serde_json::Value;

fn validated(part: ProgressPart) -> Result<ProgressPart, ToolError> {
    part.validate()
        .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
    Ok(part)
}

pub fn tool_proposed(invocation: &ToolInvocation) -> Result<ProgressPart, ToolError> {
    let part = progress::tool_proposed(
        invocation.invocation_id.clone(),
        &invocation.tool_name,
        invocation.arguments.clone(),
    )
    .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
    validated(part)
}

pub fn tool_executing(invocation: &ToolInvocation) -> Result<ProgressPart, ToolError> {
    validated(progress::tool_executing(
        invocation.invocation_id.clone(),
        invocation.tool_name.clone(),
    ))
}

pub fn tool_completed(
    invocation: &ToolInvocation,
    output_summary: Value,
    duration_ms: i64,
) -> Result<ProgressPart, ToolError> {
    if duration_ms < 0 {
        return Err(ToolError::InvalidArguments(
            "duration must not be negative".into(),
        ));
    }
    validated(progress::tool_completed(
        invocation.invocation_id.clone(),
        invocation.tool_name.clone(),
        output_summary,
        duration_ms,
    ))
}

pub fn tool_failed(
    invocation: &ToolInvocation,
    error_message: impl Into<String>,
) -> Result<ProgressPart, ToolError> {
    validated(progress::tool_failed(
        invocation.invocation_id.clone(),
        invocation.tool_name.clone(),
        error_message,
    ))
}
