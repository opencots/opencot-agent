// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    error::ToolError,
    invocation::{ExternalToolRequest, ToolInvocation, ToolResult},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use tokio_util::sync::CancellationToken;
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError>;
    async fn cancel(&self, id: &ToolInvocationId) -> Result<(), ToolError>;

    /// Cheap, side-effect-free checks that can decide a call is impossible before
    /// anybody is asked to approve it.
    ///
    /// Runs *before* the approval gate. Asking a person to approve a coordinate
    /// click that will be refused for a missing screenshot spends their attention
    /// on nothing, and the same approval then has to be asked for again after the
    /// screenshot — one intention, two interruptions.
    ///
    /// This is not a substitute for checking again at dispatch: an approval answers
    /// "yes, do it", not "the world has not changed since". Implementations keep
    /// their own guard in [`ToolExecutor::invoke`]; this only moves the refusal
    /// earlier when it can be decided from the request alone. The default has no
    /// opinion, which is what every tool that cannot decide locally should say.
    fn precheck(&self, _request: &ToolInvocation) -> Result<(), ToolError> {
        Ok(())
    }
}
#[async_trait]
pub trait ExternalToolExecutor: Send + Sync {
    async fn invoke_external(&self, request: ExternalToolRequest) -> Result<ToolResult, ToolError>;

    async fn invoke_external_with_cancel(
        &self,
        request: ExternalToolRequest,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        self.invoke_external(request).await
    }

    async fn cancel_external(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}
