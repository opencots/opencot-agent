// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;

pub const MAX_JSON_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("JSON serialization failed: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error("JSON deserialization failed: {0}")]
    Deserialize(#[source] serde_json::Error),
    #[error("JSON frame is empty")]
    EmptyFrame,
    #[error("JSON frame exceeds {MAX_JSON_LINE_BYTES} bytes")]
    FrameTooLarge,
}

pub fn encode_json_line<T: Serialize>(value: &T) -> Result<String, TransportError> {
    let mut line = serde_json::to_string(value).map_err(TransportError::Serialize)?;
    line.push('\n');
    if line.len() > MAX_JSON_LINE_BYTES {
        return Err(TransportError::FrameTooLarge);
    }
    Ok(line)
}

pub fn decode_json_line<T: DeserializeOwned>(line: &str) -> Result<T, TransportError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(TransportError::EmptyFrame);
    }
    if trimmed.len() > MAX_JSON_LINE_BYTES {
        return Err(TransportError::FrameTooLarge);
    }
    serde_json::from_str(trimmed).map_err(TransportError::Deserialize)
}
