// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::{errors::ProtocolErrorCode, initialize::AgentInitialize};
use serde_json::{json, Value};
use std::fmt;

#[derive(Debug)]
pub struct GatewayError {
    code: ProtocolErrorCode,
    message: String,
    retryable: bool,
}

impl GatewayError {
    pub fn new(code: ProtocolErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
        }
    }

    pub fn code(&self) -> ProtocolErrorCode {
        self.code
    }

    pub fn rpc_value(&self) -> Value {
        let rpc_code = match self.code {
            ProtocolErrorCode::InvalidRequest => -32602,
            ProtocolErrorCode::SessionNotFound => -32004,
            ProtocolErrorCode::RunNotFound => -32004,
            ProtocolErrorCode::PermissionDenied => -32014,
            ProtocolErrorCode::DuplicateOperation => -32010,
            ProtocolErrorCode::OperationNotPending => -32008,
            _ => -32000,
        };
        json!({
            "rpcCode": rpc_code,
            "errorCode": self.code.as_str(),
            "message": self.message,
            "retryable": self.retryable,
        })
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for GatewayError {}

pub fn session_not_found(session_id: &str) -> anyhow::Error {
    GatewayError::new(
        ProtocolErrorCode::SessionNotFound,
        format!("session not found: {session_id}"),
    )
    .into()
}

pub fn permission_denied(message: impl Into<String>) -> anyhow::Error {
    GatewayError::new(ProtocolErrorCode::PermissionDenied, message).into()
}

pub fn run_not_found(run_id: &str) -> anyhow::Error {
    GatewayError::new(
        ProtocolErrorCode::RunNotFound,
        format!("run not found: {run_id}"),
    )
    .into()
}

pub fn duplicate_operation(operation_id: &str) -> anyhow::Error {
    GatewayError::new(
        ProtocolErrorCode::DuplicateOperation,
        format!("operation already exists with a different request: {operation_id}"),
    )
    .into()
}

pub fn operation_not_pending(operation_id: &str) -> anyhow::Error {
    GatewayError::new(
        ProtocolErrorCode::OperationNotPending,
        format!("operation is not pending: {operation_id}"),
    )
    .into()
}

pub fn rpc_value(error: &anyhow::Error) -> Option<Value> {
    error
        .downcast_ref::<GatewayError>()
        .map(GatewayError::rpc_value)
}

pub fn validate_initialize(input: &AgentInitialize) -> Result<()> {
    input
        .validate()
        .map_err(|error| anyhow!(error.to_string()))?;
    if !(opencot_protocol::MIN_PROTOCOL_VERSION..=opencot_protocol::PROTOCOL_VERSION)
        .contains(&input.protocol_version)
    {
        return Err(GatewayError::new(
            ProtocolErrorCode::ProtocolVersionUnsupported,
            format!("unsupported protocol version {}", input.protocol_version),
        )
        .into());
    }
    Ok(())
}
