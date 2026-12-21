// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde_json::{json, Value};

pub fn stable_code(numeric_code: i64) -> &'static str {
    match numeric_code {
        -32601 => "METHOD_NOT_FOUND",
        -32602 => "INVALID_ARGUMENT",
        -32001 => "STORAGE_ERROR",
        -32003 => "SENSITIVE_CONTENT",
        -32004 | -32007 => "NOT_FOUND",
        -32008 => "INVALID_STATE",
        -32009 => "LEASE_CONFLICT",
        -32010 => "CONFLICT",
        -32012 => "RESOURCE_TOO_LARGE",
        -32013 => "GENERATION_STALE",
        -32014 => "PERMISSION_DENIED",
        _ => "INTERNAL",
    }
}

pub fn retryable(numeric_code: i64) -> bool {
    matches!(numeric_code, -32001 | -32009)
}

pub fn response_error(id: &Value, error: &Value, protocol_version: i64) -> Value {
    let numeric_code = error
        .get("rpcCode")
        .or_else(|| error.get("code"))
        .and_then(Value::as_i64)
        .unwrap_or(-32000);
    let code = error
        .get("errorCode")
        .or_else(|| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| stable_code(numeric_code));
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("request failed");
    let retryable = error
        .get("retryable")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| retryable(numeric_code));
    let details = error.get("details").cloned().unwrap_or_else(|| json!({}));

    json!({
        "jsonrpc": "2.0",
        "id": id,
        "protocolVersion": protocol_version,
        "error": {
            "code": numeric_code,
            "errorCode": code,
            "message": message,
            "retryable": retryable,
            "details": details
        }
    })
}
