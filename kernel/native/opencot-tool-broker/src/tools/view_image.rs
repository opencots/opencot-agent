// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `view_image` — load an image file and return a base64 payload + mime.
//!
//! The broker never decodes pixels; it only reads the bytes, derives the
//! MIME type from the file extension, and emits a `data:` URL the model
//! can consume directly. Decode happens on the model side. This keeps
//! the broker dependency-free (no `image` crate) and avoids trusting the
//! model with arbitrary input parsing.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub const VIEW_IMAGE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "filePath": {
            "type": "string",
            "minLength": 1
        }
    },
    "required": ["filePath"],
    "additionalProperties": false
}"#;

/// Hard cap on image size — 20 MiB. Larger payloads should be rejected
/// rather than truncated so we never feed the model half an image.
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Extension → mime. Lower-cased, without the leading dot.
fn mime_for_extension(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "tiff" | "tif" => Some("image/tiff"),
        "avif" => Some("image/avif"),
        "heic" | "heif" => Some("image/heic"),
        _ => None,
    }
}

pub struct ViewImageTool {
    root: PathBuf,
}

impl ViewImageTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for ViewImageTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        // The scope carries the workspace this call belongs to; the field is
        // only the directory the host process happened to start in.
        let scope_root = request.workspace_root_or(&self.root);
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let relative = request
            .arguments
            .get("filePath")
            .or_else(|| request.arguments.get("path"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("view_image requires a filePath string".into())
            })?;
        let full = secure_path(&scope_root, relative)?;
        let metadata = tokio::fs::metadata(&full).await?;
        if metadata.len() > MAX_IMAGE_BYTES {
            return Err(ToolError::OutputLimit {
                limit: MAX_IMAGE_BYTES as usize,
                actual: metadata.len() as usize,
            });
        }
        let extension = full
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mime = mime_for_extension(&extension).ok_or_else(|| {
            let display = full.display().to_string();
            ToolError::InvalidArguments(format!(
                "view_image: unsupported image extension `.{extension}` for {display}"
            ))
        })?;
        let bytes = tokio::fs::read(&full).await?;
        let encoded = BASE64_STANDARD.encode(&bytes);
        let data_url = format!("data:{mime};base64,{encoded}");
        Ok(ToolResult::json(json!({
            "path": relative,
            "mime": mime,
            "sizeBytes": bytes.len(),
            "dataUrl": data_url,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    async fn invoke(tool: &ViewImageTool, args: serde_json::Value) -> serde_json::Value {
        let result = tool
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "view_image", args),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        result.output
    }

    #[tokio::test]
    async fn reads_png_and_emits_data_url() {
        let dir = tempdir().unwrap();
        // Tiny 1x1 PNG.
        let bytes: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(dir.path().join("dot.png"), bytes).unwrap();
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let out = invoke(&tool, json!({"filePath": "dot.png"})).await;
        assert_eq!(out["mime"], json!("image/png"));
        assert_eq!(out["sizeBytes"], json!(bytes.len()));
        assert!(out["dataUrl"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
    }

    #[tokio::test]
    async fn reads_jpeg_with_alternate_path_argument() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("photo.jpg"), b"\xFF\xD8\xFFfake").unwrap();
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let out = invoke(&tool, json!({"path": "photo.jpg"})).await;
        assert_eq!(out["mime"], json!("image/jpeg"));
    }

    #[tokio::test]
    async fn rejects_unknown_extension() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("doc.pdf"), b"PDF").unwrap();
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "view_image",
                    json!({"filePath": "doc.pdf"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("unsupported"));
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let dir = tempdir().unwrap();
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "view_image",
                    json!({"filePath": "../escape.png"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::PathDenied { .. }));
    }

    #[tokio::test]
    async fn rejects_oversized_image() {
        let dir = tempdir().unwrap();
        // Use set_len to allocate the file cheaply.
        let file = std::fs::File::create(dir.path().join("big.png")).unwrap();
        file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        drop(file);
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "view_image",
                    json!({"filePath": "big.png"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::OutputLimit { .. }));
    }

    #[tokio::test]
    async fn missing_file_path_is_rejected() {
        let dir = tempdir().unwrap();
        let tool = ViewImageTool::new(dir.path()).unwrap();
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "view_image",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}