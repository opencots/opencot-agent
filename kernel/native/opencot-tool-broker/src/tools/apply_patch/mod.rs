// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `apply_patch` — multi-file edit primitive modelled on
//! [`srd/patch.go`](https://github.com/stumble/axe/blob/main/code/srd/patch.go).
//!
//! Three-module pipeline:
//!
//! | module   | responsibility |
//! |----------|----------------|
//! | `parser` | line splitting, `peek_next_section` single-pass chunk scan, `text_to_patch` |
//! | `commit` | `Patch → Commit`, `get_updated_file` (chunk materialisation), `apply_commit` |
//! | `applier`| async `FileSystem` trait, `SecureFs` (path + ignore guard), top-level `apply_patch` |
//!
//! Lenient semantics (matching `srd/patch.go`):
//! * missing `*** Begin Patch` / `*** End Patch` are auto-prepended
//!   / appended;
//! * lines without `+`/`-`/`<space>` prefix are folded into context;
//! * unknown `*** …` lines and bare `@@` lines are silently
//!   skipped inside an Update body;
//! * `*** End of File` is accepted as an EOF anchor for the
//!   current section;
//! * `*** Update File:` on a missing file with only-additions is
//!   converted to `*** Add File:`;
//! * `*** Add File:` may overwrite an existing file (captures
//!   `old_content` for the change record).
//!
//! The `ToolExecutor` surface stays the same as the M3 v1 tool:
//! a single `patch` argument carrying the pseudo-diff text; the
//! result is `{"applied": true, "summary": {...}}`.

pub mod applier;
pub mod commit;
pub mod parser;

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::{paths::canonical_root, IgnorePatternSet},
};
use applier::{apply_patch as run_patch, SecureFs};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const APPLY_PATCH_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "patch": {"type": "string", "minLength": 1}
    },
    "required": ["patch"],
    "additionalProperties": false
}"#;

pub struct ApplyPatchTool {
    fs: SecureFs,
}

impl ApplyPatchTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        let root: PathBuf = canonical_root(root)?;
        Ok(Self {
            fs: SecureFs { root, ignore },
        })
    }
}

#[async_trait]
impl ToolExecutor for ApplyPatchTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let patch = request
            .arguments
            .get("patch")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArguments("apply_patch requires patch".into()))?;
        if patch.is_empty() {
            return Err(ToolError::InvalidArguments(
                "apply_patch requires non-empty patch".into(),
            ));
        }
        let summary = run_patch(&self.fs, patch).await?;
        Ok(ToolResult::json(json!({
            "applied": true,
            "summary": summary.into_json(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

// Re-export public types so the broker / dispatcher code can
// refer to the parser surface without depending on `parser` directly.
pub use applier::{identify_files_needed, ApplyOutcome, FileSystem};
pub use parser::{text_to_patch, ActionType, Chunk, Patch, PatchAction};
