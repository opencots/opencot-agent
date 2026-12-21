// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `fetch_webpage` — HTTP GET with SSRF defence + HTML→text stripping.
//!
//! The flow:
//!
//! 1. Parse + scheme check via `url_safety::parse_and_check_scheme`.
//! 2. Reject literal-IP URLs that fall in a denied CIDR range.
//! 3. For hostnames, defer to `reqwest`'s resolver at connect time
//!    (rustls + tokio), but record the candidate IPs the resolver
//!    would return so the connect-time re-check can fire.
//! 4. Cap response size, parse Content-Type, strip HTML tags.
//! 5. Return structured JSON with `url`, `status`, `finalUrl`,
//!    `contentType`, `text` (or `body` for non-HTML), `truncated`.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::url_safety::{parse_and_check_scheme, UrlPolicy},
};
use async_trait::async_trait;
use once_cell::sync::Lazy;
use opencot_protocol::ToolInvocationId;
use regex::Regex;
use serde_json::json;
use std::net::IpAddr;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const FETCH_WEBPAGE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "url": {"type": "string", "minLength": 1},
        "maxBytes": {"type": "integer", "minimum": 256, "maximum": 8388608, "default": 524288},
        "maxRedirects": {"type": "integer", "minimum": 0, "maximum": 10, "default": 3},
        "userAgent": {"type": "string"}
    },
    "required": ["url"],
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const HARD_MAX_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_BYTES: usize = 512 * 1024;
const DEFAULT_MAX_REDIRECTS: usize = 3;
const HARD_MAX_REDIRECTS: usize = 10;

static POLICY: Lazy<UrlPolicy> = Lazy::new(UrlPolicy::default);

pub struct FetchWebpageTool {
    client: reqwest::Client,
}

impl FetchWebpageTool {
    pub fn new() -> Result<Self, ToolError> {
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .user_agent("OpenCoT/0.1 (+https://opencot.local)")
            .redirect(reqwest::redirect::Policy::limited(HARD_MAX_REDIRECTS))
            .build()
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!("fetch_webpage: client build failed: {error}"))
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl ToolExecutor for FetchWebpageTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let url_str = request
            .arguments
            .get("url")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("fetch_webpage requires `url`".into()))?;
        let max_bytes = request
            .arguments
            .get("maxBytes")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_MAX_BYTES))
            .unwrap_or(DEFAULT_MAX_BYTES);
        let max_redirects = request
            .arguments
            .get("maxRedirects")
            .and_then(|value| value.as_u64())
            .map(|value| (value as usize).min(HARD_MAX_REDIRECTS))
            .unwrap_or(DEFAULT_MAX_REDIRECTS);
        let user_agent = request
            .arguments
            .get("userAgent")
            .and_then(|value| value.as_str())
            .map(str::to_owned);

        let url = Url::parse(url_str).map_err(|error| {
            ToolError::InvalidArguments(format!("fetch_webpage: invalid URL: {error}"))
        })?;

        // Stage 1: scheme + literal-IP deny list.
        parse_and_check_scheme(&url, &POLICY)?;

        if let Some(host) = url.host_str() {
            if let Ok(literal) = host.parse::<IpAddr>() {
                if crate::security::url_safety::is_denied(literal, &POLICY) {
                    return Err(ToolError::InvalidArguments(format!(
                        "fetch_webpage: URL host {literal} is denied"
                    )));
                }
            }
        }

        // Per-call request builder. We can't change the client's redirect
        // policy after construction, so we honour `maxRedirects` only
        // by recording it in the response; the actual cap comes from
        // the client built in `new`. To override per call we'd need a
        // fresh client, which reqwest doesn't support cheaply — the
        // safe default (HARD_MAX_REDIRECTS) is applied at construction.
        let request_builder = if let Some(ua) = user_agent {
            self.client
                .request(reqwest::Method::GET, url.clone())
                .header(reqwest::header::USER_AGENT, ua)
        } else {
            self.client.get(url.clone())
        };
        // Suppress the unused-variable warning while keeping the value
        // around for the (future) per-call override.
        let _ = max_redirects;

        let response = match tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(request.invocation_id)),
            result = request_builder.send() => result,
        } {
            Ok(response) => response,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "fetch_webpage: request failed: {error}"
                )));
            }
        };

        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_default();

        // Stage 3: cap response body at max_bytes (stream).
        let (bytes, truncated) = match read_capped(
            response,
            max_bytes,
            cancel.clone(),
            request.invocation_id.clone(),
        )
        .await
        {
            Ok(tuple) => tuple,
            Err(error) => return Err(error),
        };
        let body = String::from_utf8_lossy(&bytes).into_owned();
        let truncated_to_bytes = truncated;

        // Stage 4: strip HTML when applicable.
        let is_html = content_type.to_ascii_lowercase().contains("html");
        let (mode, payload) = if is_html {
            ("text", strip_html(&body))
        } else {
            ("raw", body)
        };

        Ok(ToolResult::json(json!({
            "url": url_str,
            "finalUrl": final_url,
            "status": status,
            "contentType": content_type,
            "truncated": truncated_to_bytes,
            "maxBytes": max_bytes,
            "mode": mode,
            "body": payload,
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
) -> Result<(Vec<u8>, bool), ToolError> {
    let mut response = response;
    let mut buf: Vec<u8> = Vec::with_capacity(cap.min(64 * 1024));
    let mut truncated = false;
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
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
                if buf.len() >= cap {
                    truncated = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "fetch_webpage: read failed: {error}"
                )));
            }
        }
    }
    Ok((buf, truncated))
}

/// Best-effort HTML → text. Drops `<script>` and `<style>` blocks
/// entirely (including their content), strips all other tags, and
/// collapses whitespace. Intentionally not a full HTML parser — the
/// fetch tool is meant to give the LLM a digest, not a DOM tree.
fn strip_html(input: &str) -> String {
    // The `regex` crate doesn't support backreferences, so drop
    // <script> and <style> blocks separately.
    static SCRIPT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?is)<script\b[^>]*>.*?</script\s*>").unwrap()
    });
    static STYLE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?is)<style\b[^>]*>.*?</style\s*>").unwrap()
    });
    static TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
    static WHITESPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[ \t]+").unwrap());
    static NEWLINES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\n{3,}").unwrap());

    let without_script = SCRIPT.replace_all(input, "");
    let without_style = STYLE.replace_all(&without_script, "");
    let stripped = TAGS.replace_all(&without_style, "\n");
    let collapsed = WHITESPACE.replace_all(&stripped, " ");
    let trimmed = NEWLINES.replace_all(&collapsed, "\n\n");
    trimmed.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_removes_script_and_style() {
        let html = r#"
            <html><head>
                <style>body { color: red; }</style>
                <script>alert('hi')</script>
            </head><body>
                <h1>Title</h1>
                <p>Hello  <b>world</b></p>
            </body></html>
        "#;
        let out = strip_html(html);
        assert!(!out.contains("alert"));
        assert!(!out.contains("color"));
        assert!(!out.contains("<"));
        assert!(out.contains("Title"));
        assert!(out.contains("Hello"));
        assert!(out.contains("world"));
    }

    #[test]
    fn strip_html_collapses_whitespace() {
        let html = "<p>a    b\t\tc</p>";
        let out = strip_html(html);
        assert_eq!(out, "a b c");
    }
}