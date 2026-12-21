// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `github_repo` — read-only GitHub REST queries (file content, repo
//! metadata, issue search). All requests go through `url_safety`.
//!
//! Auth uses a Personal Access Token supplied via the `OPENCOT_GITHUB_TOKEN`
//! environment variable; the tool does not surface the token to the
//! model.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::url_safety::{parse_and_check_scheme, UrlPolicy},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const GITHUB_REPO_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "operation": {
            "type": "string",
            "enum": ["repo", "file", "issues", "pulls"],
            "default": "repo"
        },
        "owner": {"type": "string", "minLength": 1},
        "repo": {"type": "string", "minLength": 1},
        "path": {"type": "string"},
        "issueState": {"type": "string", "enum": ["open", "closed", "all"]},
        "maxResults": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}
    },
    "required": ["owner", "repo"],
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const HARD_MAX_BYTES: usize = 4 * 1024 * 1024;

static POLICY: Lazy<UrlPolicy> = Lazy::new(UrlPolicy::default);

use once_cell::sync::Lazy;

pub struct GitHubRepoTool {
    client: reqwest::Client,
}

impl GitHubRepoTool {
    pub fn new() -> Result<Self, ToolError> {
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .user_agent("OpenCoT/0.1 (+https://opencot.local)")
            .build()
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!("github_repo: client build: {error}"))
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl ToolExecutor for GitHubRepoTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let owner = required_str(&request, "owner")?;
        let repo = required_str(&request, "repo")?;
        let operation = request
            .arguments
            .get("operation")
            .and_then(|v| v.as_str())
            .unwrap_or("repo");
        let path = request
            .arguments
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let issue_state = request
            .arguments
            .get("issueState")
            .and_then(|v| v.as_str())
            .unwrap_or("open");
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).min(100))
            .unwrap_or(20);

        let url = match operation {
            "repo" => Url::parse(&format!("https://api.github.com/repos/{owner}/{repo}")).unwrap(),
            "file" => {
                let p = path.as_deref().unwrap_or("");
                Url::parse(&format!(
                    "https://api.github.com/repos/{owner}/{repo}/contents/{p}"
                ))
                .unwrap()
            }
            "issues" => Url::parse(&format!(
                "https://api.github.com/repos/{owner}/{repo}/issues?state={issue_state}&per_page={max_results}"
            ))
            .unwrap(),
            "pulls" => Url::parse(&format!(
                "https://api.github.com/repos/{owner}/{repo}/pulls?state={issue_state}&per_page={max_results}"
            ))
            .unwrap(),
            other => {
                return Err(ToolError::InvalidArguments(format!(
                    "github_repo: unsupported operation `{other}`"
                )));
            }
        };
        parse_and_check_scheme(&url, &POLICY)?;

        let mut request_builder = self.client.get(url.clone());
        request_builder = request_builder.header(reqwest::header::ACCEPT, "application/vnd.github+json");
        if let Ok(token) = std::env::var("OPENCOT_GITHUB_TOKEN") {
            if !token.is_empty() {
                request_builder =
                    request_builder.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
            }
        }

        let response = match tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(request.invocation_id)),
            result = request_builder.send() => result,
        } {
            Ok(r) => r,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "github_repo: request failed: {error}"
                )));
            }
        };
        let status = response.status().as_u16();
        let body_bytes = match read_capped(response, HARD_MAX_BYTES, cancel.clone(), request.invocation_id.clone()).await {
            Ok(bytes) => bytes,
            Err(error) => return Err(error),
        };
        let body: serde_json::Value = match serde_json::from_slice(&body_bytes) {
            Ok(v) => v,
            Err(_) => serde_json::Value::String(String::from_utf8_lossy(&body_bytes).into_owned()),
        };

        Ok(ToolResult::json(json!({
            "operation": operation,
            "owner": owner,
            "repo": repo,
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
                    "github_repo: read failed: {error}"
                )));
            }
        }
    }
    Ok(buf)
}

fn required_str(request: &ToolInvocation, key: &str) -> Result<String, ToolError> {
    request
        .arguments
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::InvalidArguments(format!("github_repo requires `{key}`")))
}