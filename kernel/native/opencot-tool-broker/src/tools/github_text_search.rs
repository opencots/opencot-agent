// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `github_text_search` — code search via GitHub's REST search API.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::url_safety::{parse_and_check_scheme, UrlPolicy},
};
use async_trait::async_trait;
use once_cell::sync::Lazy;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const GITHUB_TEXT_SEARCH_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1},
        "owner": {"type": "string"},
        "repo": {"type": "string"},
        "language": {"type": "string"},
        "extension": {"type": "string"},
        "maxResults": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}
    },
    "required": ["query"],
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const HARD_MAX_BYTES: usize = 4 * 1024 * 1024;

static POLICY: Lazy<UrlPolicy> = Lazy::new(UrlPolicy::default);

pub struct GitHubTextSearchTool {
    client: reqwest::Client,
}

impl GitHubTextSearchTool {
    pub fn new() -> Result<Self, ToolError> {
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .user_agent("OpenCoT/0.1 (+https://opencot.local)")
            .build()
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!(
                    "github_text_search: client build: {error}"
                ))
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl ToolExecutor for GitHubTextSearchTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let query = request
            .arguments
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("github_text_search requires `query`".into())
            })?
            .to_owned();
        let owner = request
            .arguments
            .get("owner")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let repo = request
            .arguments
            .get("repo")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let language = request
            .arguments
            .get("language")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let extension = request
            .arguments
            .get("extension")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(100))
            .unwrap_or(20);

        // Build the qualified query: q = "<user input>" + qualifiers.
        let mut q = query.clone();
        if let Some(o) = &owner {
            q.push_str(&format!(" user:{o}"));
        }
        if let Some(r) = &repo {
            q.push_str(&format!(" repo:{r}"));
        }
        if let Some(lang) = &language {
            q.push_str(&format!(" language:\"{lang}\""));
        }
        if let Some(ext) = &extension {
            q.push_str(&format!(" extension:{ext}"));
        }

        let url = Url::parse(&format!(
            "https://api.github.com/search/code?q={}&per_page={max_results}",
            urlencoding::encode(&q)
        ))
        .map_err(|error| {
            ToolError::InvalidArguments(format!(
                "github_text_search: url build failed: {error}"
            ))
        })?;
        parse_and_check_scheme(&url, &POLICY)?;

        let mut builder = self.client.get(url.clone());
        builder = builder.header(reqwest::header::ACCEPT, "application/vnd.github.text-match+json");
        if let Ok(token) = std::env::var("OPENCOT_GITHUB_TOKEN") {
            if !token.is_empty() {
                builder = builder.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
            }
        }

        let response = match tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(request.invocation_id)),
            result = builder.send() => result,
        } {
            Ok(r) => r,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "github_text_search: request failed: {error}"
                )));
            }
        };
        let status = response.status().as_u16();
        let body_bytes = read_capped(response, HARD_MAX_BYTES, cancel.clone(), request.invocation_id.clone()).await?;
        let body: serde_json::Value = serde_json::from_slice(&body_bytes)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&body_bytes).into_owned()));

        Ok(ToolResult::json(json!({
            "query": q,
            "status": status,
            "url": url.as_str(),
            "body": body,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

async fn read_capped(
    response: reqwest::Response,
    cap: usize,
    cancel: CancellationToken,
    invocation_id: ToolInvocationId,
) -> Result<Vec<u8>, ToolError> {
    let mut response = response;
    let mut buf: Vec<u8> = Vec::with_capacity(cap.min(16 * 1024));
    loop {
        let chunk_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(invocation_id)),
            chunk = response.chunk() => chunk,
        };
        match chunk_result {
            Ok(Some(chunk)) => {
                if buf.len() + chunk.len() > cap {
                    let remaining = cap - buf.len();
                    buf.extend_from_slice(&chunk[..remaining]);
                    break;
                }
                buf.extend_from_slice(&chunk);
                if buf.len() >= cap {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "github_text_search: read failed: {error}"
                )));
            }
        }
    }
    Ok(buf)
}