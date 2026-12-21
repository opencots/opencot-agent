// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::utils::headers::normalize_headers;
use reqwest::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub json: Option<Value>,
}

#[derive(Clone)]
pub struct HttpTransport {
    client: reqwest::Client,
    timeout: Duration,
}

impl HttpTransport {
    pub fn new(timeout: Duration) -> Result<Self, LlmError> {
        let client = reqwest::Client::builder()
            .connect_timeout(timeout)
            .build()
            .map_err(|error| LlmError::Transport(error.to_string()))?;
        Ok(Self { client, timeout })
    }

    pub async fn post_json(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: &Value,
        signal: Option<&tokio::sync::watch::Receiver<bool>>,
    ) -> Result<HttpResponse, LlmError> {
        if signal.is_some_and(|receiver| *receiver.borrow()) {
            return Err(LlmError::Cancelled);
        }

        let mut request = self
            .client
            .post(url)
            .timeout(self.timeout)
            .header(CONTENT_TYPE, "application/json")
            .header("connection", "close")
            .json(body);
        let mut normalized = headers.clone();
        normalize_headers(&mut normalized);
        for (name, value) in normalized {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| LlmError::InvalidRequest(error.to_string()))?;
            request = request.header(name, value);
        }

        let response = request
            .send()
            .await
            .map_err(|error| LlmError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let mut response_headers = BTreeMap::new();
        for (name, value) in response.headers() {
            if let Ok(value) = value.to_str() {
                response_headers.insert(name.as_str().to_string(), value.to_string());
            }
        }
        let body = response
            .text()
            .await
            .map_err(|error| LlmError::Transport(error.to_string()))?;
        let json = serde_json::from_str(&body).ok();
        Ok(HttpResponse {
            status,
            headers: response_headers,
            body,
            json,
        })
    }
}
