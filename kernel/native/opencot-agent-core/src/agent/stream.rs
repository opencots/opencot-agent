// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{agent::types::LlmEvent, error::AgentError, ports::LlmStream};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

pub async fn next_event(
    stream: &mut LlmStream,
    cancel: &CancellationToken,
) -> Result<Option<LlmEvent>, AgentError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(AgentError::Cancelled),
        item = stream.next() => item.transpose(),
    }
}
