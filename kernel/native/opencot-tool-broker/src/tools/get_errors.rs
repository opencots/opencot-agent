// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `get_errors` — query the host's LSP bridge for diagnostics on a
//! specific file. The bridge is supplied by host-core (or the
//! `NoopLspBridge` in tests). When the bridge returns an empty
//! vector we surface a `systemNotice`-style flag so the LLM knows
//! diagnostics may be unavailable rather than mistaking silence for
//! "no errors".

use crate::{
    bridges::{LspBridge, NoopLspBridge},
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const GET_ERRORS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {"type": "string", "minLength": 1},
        "maxResults": {"type": "integer", "default": 50, "minimum": 1, "maximum": 1000}
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

const DEFAULT_MAX_RESULTS: usize = 50;
const HARD_MAX_RESULTS: usize = 1000;

pub struct GetErrorsTool {
    bridge: Arc<dyn LspBridge>,
}

impl GetErrorsTool {
    pub fn new(bridge: Arc<dyn LspBridge>) -> Self {
        Self { bridge }
    }
}

impl Default for GetErrorsTool {
    fn default() -> Self {
        Self::new(Arc::new(NoopLspBridge))
    }
}

#[async_trait]
impl ToolExecutor for GetErrorsTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let path = request
            .arguments
            .get("filePath")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("get_errors requires filePath".into()))?;
        let max_results = request
            .arguments
            .get("maxResults")
            .and_then(|value| value.as_u64())
            .map(|value| value.min(HARD_MAX_RESULTS as u64) as usize)
            .unwrap_or(DEFAULT_MAX_RESULTS);
        let uri = path_to_uri(path);
        let mut diagnostics = self.bridge.diagnostics(&uri, cancel.child_token()).await?;
        diagnostics.truncate(max_results);
        let truncated = diagnostics.len() == max_results && max_results < HARD_MAX_RESULTS;
        let empty = diagnostics.is_empty();
        Ok(ToolResult::json(json!({
            "uri": uri,
            "diagnostics": diagnostics,
            "count": diagnostics.len(),
            "truncated": truncated,
            "notice": if empty { Some("LSP bridge returned no diagnostics; verify the host has a language server registered for this file type") } else { None },
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn path_to_uri(path: &str) -> String {
    // Path may be absolute or workspace-relative; either way we
    // normalise to a `file://` URI so the host can resolve it
    // against its mount token map.
    let absolute = Path::new(path);
    let normalised: String = if absolute.is_absolute() {
        path.replace('\\', "/")
    } else {
        // Workspace-relative; prefix with `file://./` so the bridge
        // can disambiguate from an absolute path.
        format!("./{}", path.replace('\\', "/"))
    };
    if normalised.starts_with("file://") {
        normalised
    } else {
        format!("file://{normalised}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridges::LspDiagnostic;
    use async_trait::async_trait;
    use opencot_protocol::ToolInvocationId;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    struct StubBridge {
        diagnostics: Vec<LspDiagnostic>,
    }

    #[async_trait]
    impl LspBridge for StubBridge {
        async fn diagnostics(
            &self,
            _uri: &str,
            _cancel: CancellationToken,
        ) -> Result<Vec<LspDiagnostic>, ToolError> {
            Ok(self.diagnostics.clone())
        }
    }

    #[tokio::test]
    async fn returns_diagnostics_for_known_uri() {
        let tool = GetErrorsTool::new(Arc::new(StubBridge {
            diagnostics: vec![LspDiagnostic {
                severity: 1,
                message: "unused variable".into(),
                source: "rustc".into(),
                code: Some("W0001".into()),
                start_line: 4,
                end_line: 4,
                start_column: 5,
                end_column: 9,
            }],
        }));
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_errors",
                    json!({"filePath": "src/main.rs"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["count"], json!(1));
        let first = &result.output["diagnostics"][0];
        assert_eq!(first["message"], json!("unused variable"));
        assert_eq!(first["source"], json!("rustc"));
        assert!(result.output["notice"].is_null());
    }

    #[tokio::test]
    async fn surfaces_a_notice_when_no_diagnostics_returned() {
        let tool = GetErrorsTool::new(Arc::new(StubBridge {
            diagnostics: vec![],
        }));
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_errors",
                    json!({"filePath": "src/main.rs"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(result.output["notice"]
            .as_str()
            .unwrap()
            .contains("LSP bridge"));
    }

    #[tokio::test]
    async fn truncates_at_max_results() {
        let diags: Vec<LspDiagnostic> = (0..5)
            .map(|i| LspDiagnostic {
                severity: 1,
                message: format!("msg {i}"),
                source: String::new(),
                code: None,
                start_line: i,
                end_line: i,
                start_column: 1,
                end_column: 2,
            })
            .collect();
        let tool = GetErrorsTool::new(Arc::new(StubBridge { diagnostics: diags }));
        let result = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_errors",
                    json!({"filePath": "src/main.rs", "maxResults": 2}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["count"], json!(2));
        assert_eq!(result.output["truncated"], json!(true));
    }

    #[test]
    fn path_to_uri_handles_absolute_and_relative() {
        let abs = path_to_uri(r"C:\Users\foo\bar.rs");
        assert!(abs.starts_with("file://"));
        assert!(abs.ends_with("bar.rs"));
        let rel = path_to_uri("src/main.rs");
        assert!(rel.starts_with("file://./"));
        assert!(rel.ends_with("src/main.rs"));
    }
}
