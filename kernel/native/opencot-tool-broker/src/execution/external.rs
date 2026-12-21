// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::executor::ExternalToolExecutor;
use crate::{
    error::ToolError,
    invocation::{ExternalToolRequest, ToolResult},
};
use async_trait::async_trait;
pub struct NoopExternalExecutor;
#[async_trait]
impl ExternalToolExecutor for NoopExternalExecutor {
    async fn invoke_external(&self, _: ExternalToolRequest) -> Result<ToolResult, ToolError> {
        Err(ToolError::ExecutorUnavailable(
            "external executor not configured".into(),
        ))
    }
}
