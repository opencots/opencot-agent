// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! 摄像头 / 麦克风：三个一次性动作，不是"一直看着"。
//!
//! ## 为什么采集不在这个 crate 里
//!
//! 三个平台三套 native 后端（MediaFoundation / AVFoundation / V4L2），每加一个依赖都要
//! 重编，macOS 还要往 Info.plist 里补用途描述。而宿主进程本身没有设备访问能力，**桌面端
//! 的 Chromium 有** —— 它已经处理过设备枚举、分辨率协商和系统权限。所以这里的工具只做
//! 三件事：解析参数、过 [`CameraBridge`]、把结果整理成模型能读的形状。
//!
//! 谁实现 bridge 由 host-core 决定（它有一条通到桌面端的 stdio 通道）。没有 bridge 的
//! 构建（CI、headless）拿到的是 [`UnavailableCameraBridge`]：报的是"这个构建没有采集
//! 后端"，而不是"摄像头坏了"—— 这两种情况在日志里必须分得开。
//!
//! ## 为什么 `mic_record` 会落盘
//!
//! 模型**听不到**音频。把 base64 塞进上下文既贵又没用，所以音频写成
//! `<workspace>/.opencot/media/mic-<毫秒>.webm`，返回路径 + 时长 + `peak`（0–1 的峰值）。
//! `peak` 是唯一能让"到底有没有声音"变成事实的读数：接近 0 时模型该说"这段几乎是静的"，
//! 而不是凭空描述内容。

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
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// 三个工具名。注册处与 agent 的白名单都读这一份。
pub const CAMERA_TOOL_NAMES: [&str; 3] = ["camera_devices", "camera_snapshot", "mic_record"];

pub const CAMERA_DEVICES_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {},
    "additionalProperties": false
}"#;

pub const CAMERA_SNAPSHOT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "deviceId": { "type": "string", "minLength": 1 },
        "width": { "type": "integer", "minimum": 160, "maximum": 3840 },
        "height": { "type": "integer", "minimum": 120, "maximum": 2160 },
        "mirror": { "type": "boolean" }
    },
    "additionalProperties": false
}"#;

pub const MIC_RECORD_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "deviceId": { "type": "string", "minLength": 1 },
        "durationMs": { "type": "integer", "minimum": 200, "maximum": 60000 }
    },
    "additionalProperties": false
}"#;

/// 一次录音的上限。和采集页里的钳制保持一致：两边不同就会一边等一边先停。
pub const MAX_RECORD_MS: u32 = 60_000;
/// 默认录音时长。够听到一句短话，又不至于让一次工具调用卡太久。
pub const DEFAULT_RECORD_MS: u32 = 3_000;
/// 一段音频的上限（解码后 32 MiB）。超过就拒绝，不截断。
pub const MAX_AUDIO_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDevice {
    pub device_id: String,
    /// `videoinput` / `audioinput`（和 DOM 的 `MediaDeviceInfo.kind` 一致）。
    pub kind: String,
    pub label: String,
}

#[derive(Debug, Clone, Default)]
pub struct SnapshotRequest {
    pub device_id: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub mirror: bool,
}

#[derive(Debug, Clone)]
pub struct CameraFrame {
    pub data_url: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct RecordRequest {
    pub device_id: Option<String>,
    pub duration_ms: u32,
}

#[derive(Debug, Clone)]
pub struct CapturedAudio {
    pub base64: String,
    pub mime: String,
    pub duration_ms: u32,
    /// 0–1 的响度峰值。全静音时接近 0。
    pub peak: f64,
}

/// 桌面端那一半。实现者负责真的去开设备。
#[async_trait]
pub trait CameraBridge: Send + Sync {
    async fn devices(&self) -> Result<Vec<CameraDevice>, ToolError>;
    async fn snapshot(&self, request: SnapshotRequest) -> Result<CameraFrame, ToolError>;
    async fn record(&self, request: RecordRequest) -> Result<CapturedAudio, ToolError>;
}

/// 没有采集后端的构建。
#[derive(Debug, Default)]
pub struct UnavailableCameraBridge;

impl UnavailableCameraBridge {
    fn refuse() -> ToolError {
        ToolError::ExecutorUnavailable(
            "this host build has no camera backend: capture needs the desktop app's renderer, \
             and this process was started without a bridge to it"
                .into(),
        )
    }
}

#[async_trait]
impl CameraBridge for UnavailableCameraBridge {
    async fn devices(&self) -> Result<Vec<CameraDevice>, ToolError> {
        Err(Self::refuse())
    }
    async fn snapshot(&self, _: SnapshotRequest) -> Result<CameraFrame, ToolError> {
        Err(Self::refuse())
    }
    async fn record(&self, _: RecordRequest) -> Result<CapturedAudio, ToolError> {
        Err(Self::refuse())
    }
}

fn optional_string(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `min..=max` 的整数；越界直接拒绝，而不是悄悄夹一下 —— 夹一下等于模型以为它设置了。
fn bounded_u32(arguments: &Value, key: &str, min: u32, max: u32) -> Result<Option<u32>, ToolError> {
    let Some(value) = arguments.get(key) else {
        return Ok(None);
    };
    let number = value.as_u64().ok_or_else(|| {
        ToolError::InvalidArguments(format!("{key} must be an integer between {min} and {max}"))
    })?;
    if number < u64::from(min) || number > u64::from(max) {
        return Err(ToolError::InvalidArguments(format!(
            "{key} must be between {min} and {max}, got {number}"
        )));
    }
    Ok(Some(number as u32))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

pub struct CameraDevicesTool {
    bridge: Arc<dyn CameraBridge>,
}

impl CameraDevicesTool {
    pub fn new(bridge: Arc<dyn CameraBridge>) -> Self {
        Self { bridge }
    }
}

#[async_trait]
impl ToolExecutor for CameraDevicesTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let devices = self.bridge.devices().await?;
        Ok(ToolResult::json(json!({
            "devices": devices
                .into_iter()
                .map(|device| json!({
                    "deviceId": device.device_id,
                    "kind": device.kind,
                    "label": device.label,
                }))
                .collect::<Vec<_>>(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

pub struct CameraSnapshotTool {
    bridge: Arc<dyn CameraBridge>,
}

impl CameraSnapshotTool {
    pub fn new(bridge: Arc<dyn CameraBridge>) -> Self {
        Self { bridge }
    }
}

#[async_trait]
impl ToolExecutor for CameraSnapshotTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let snapshot = SnapshotRequest {
            device_id: optional_string(&request.arguments, "deviceId"),
            width: bounded_u32(&request.arguments, "width", 160, 3840)?,
            height: bounded_u32(&request.arguments, "height", 120, 2160)?,
            mirror: request
                .arguments
                .get("mirror")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        let device_id = snapshot.device_id.clone();
        let frame = self.bridge.snapshot(snapshot).await?;
        if !frame.data_url.starts_with("data:image/") {
            return Err(ToolError::ExecutorUnavailable(
                "the capture backend returned something that is not an image".into(),
            ));
        }
        Ok(ToolResult::json(json!({
            "dataUrl": frame.data_url,
            "mime": frame.mime,
            "width": frame.width,
            "height": frame.height,
            "deviceId": device_id,
            "label": frame.label,
            "capturedAtMs": now_ms(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

pub struct MicRecordTool {
    bridge: Arc<dyn CameraBridge>,
    root: PathBuf,
}

impl MicRecordTool {
    pub fn new(root: impl AsRef<Path>, bridge: Arc<dyn CameraBridge>) -> Result<Self, ToolError> {
        Ok(Self {
            bridge,
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for MicRecordTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let duration_ms = bounded_u32(&request.arguments, "durationMs", 200, MAX_RECORD_MS)?
            .unwrap_or(DEFAULT_RECORD_MS);
        let record = RecordRequest {
            device_id: optional_string(&request.arguments, "deviceId"),
            duration_ms,
        };
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let audio = self.bridge.record(record).await?;
        if audio.base64.trim().is_empty() {
            return Err(ToolError::ExecutorUnavailable(
                "the capture backend returned an empty recording".into(),
            ));
        }
        if audio.base64.len() / 4 * 3 > MAX_AUDIO_BYTES {
            return Err(ToolError::OutputLimit {
                limit: MAX_AUDIO_BYTES,
                actual: audio.base64.len() / 4 * 3,
            });
        }
        let bytes = BASE64_STANDARD
            .decode(audio.base64.as_bytes())
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!(
                    "the recording was not valid base64: {error}"
                ))
            })?;

        // 路径由这里生成，不接受任何目录参数 —— 写口子别留给调用方。
        let scope_root = request.workspace_root_or(&self.root);
        let dir = secure_path(&scope_root, ".opencot/media")?;
        tokio::fs::create_dir_all(&dir).await?;
        let name = format!("mic-{}.webm", now_ms());
        let target = dir.join(&name);
        tokio::fs::write(&target, &bytes).await?;

        Ok(ToolResult::json(json!({
            "path": format!(".opencot/media/{name}"),
            "absolutePath": target.display().to_string(),
            "bytes": bytes.len(),
            "durationMs": audio.duration_ms,
            "mime": audio.mime,
            "peak": audio.peak,
            "note": "音频文件已保存；模型无法直接听到内容，peak 接近 0 表示这段几乎是静的。",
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

    struct FakeBridge {
        devices: Vec<CameraDevice>,
        frame: CameraFrame,
        audio: CapturedAudio,
        seen_snapshot: std::sync::Mutex<Option<SnapshotRequest>>,
        seen_record: std::sync::Mutex<Option<RecordRequest>>,
    }

    impl FakeBridge {
        fn new() -> Self {
            Self {
                devices: vec![CameraDevice {
                    device_id: "cam-1".into(),
                    kind: "videoinput".into(),
                    label: "Fake Cam".into(),
                }],
                frame: CameraFrame {
                    data_url: "data:image/png;base64,AAAA".into(),
                    mime: "image/png".into(),
                    width: 640,
                    height: 480,
                    label: "Fake Cam".into(),
                },
                audio: CapturedAudio {
                    base64: BASE64_STANDARD.encode(b"opus-ish bytes"),
                    mime: "audio/webm".into(),
                    duration_ms: 1_200,
                    peak: 0.42,
                },
                seen_snapshot: std::sync::Mutex::new(None),
                seen_record: std::sync::Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl CameraBridge for FakeBridge {
        async fn devices(&self) -> Result<Vec<CameraDevice>, ToolError> {
            Ok(self.devices.clone())
        }
        async fn snapshot(&self, request: SnapshotRequest) -> Result<CameraFrame, ToolError> {
            *self.seen_snapshot.lock().unwrap() = Some(request);
            Ok(self.frame.clone())
        }
        async fn record(&self, request: RecordRequest) -> Result<CapturedAudio, ToolError> {
            *self.seen_record.lock().unwrap() = Some(request);
            Ok(self.audio.clone())
        }
    }

    fn invocation(arguments: Value) -> ToolInvocation {
        ToolInvocation::new(ToolInvocationId::new("i"), "camera", arguments)
    }

    fn payload(result: ToolResult) -> Value {
        serde_json::to_value(result).expect("a tool result must serialize")
    }

    #[tokio::test]
    async fn devices_project_id_kind_and_label() {
        let bridge = Arc::new(FakeBridge::new());
        let result = CameraDevicesTool::new(bridge)
            .invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect("devices");
        let text = payload(result).to_string();
        assert!(text.contains("cam-1"), "{text}");
        assert!(text.contains("videoinput"), "{text}");
        assert!(text.contains("Fake Cam"), "{text}");
    }

    #[tokio::test]
    async fn snapshot_passes_the_arguments_through_and_reports_the_frame() {
        let bridge = Arc::new(FakeBridge::new());
        let result = CameraSnapshotTool::new(bridge.clone())
            .invoke(
                invocation(
                    json!({"deviceId": "cam-1", "width": 800, "height": 600, "mirror": true}),
                ),
                CancellationToken::new(),
            )
            .await
            .expect("snapshot");
        let text = payload(result).to_string();
        assert!(text.contains("data:image/png;base64,AAAA"), "{text}");
        assert!(text.contains("\"width\":640"), "{text}");
        let seen = bridge
            .seen_snapshot
            .lock()
            .unwrap()
            .clone()
            .expect("bridge called");
        assert_eq!(seen.device_id.as_deref(), Some("cam-1"));
        assert_eq!(seen.width, Some(800));
        assert_eq!(seen.height, Some(600));
        assert!(seen.mirror);
    }

    #[tokio::test]
    async fn out_of_range_dimensions_are_refused_not_clamped() {
        let bridge = Arc::new(FakeBridge::new());
        let error = CameraSnapshotTool::new(bridge)
            .invoke(
                invocation(json!({"width": 20_000})),
                CancellationToken::new(),
            )
            .await
            .expect_err("must refuse");
        assert!(
            matches!(error, ToolError::InvalidArguments(ref message) if message.contains("width")),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn mic_record_writes_a_file_under_the_workspace() {
        let workspace = tempdir().expect("tempdir");
        let bridge = Arc::new(FakeBridge::new());
        let tool = MicRecordTool::new(workspace.path(), bridge.clone()).expect("tool");
        let result = tool
            .invoke(
                invocation(json!({"durationMs": 1200})),
                CancellationToken::new(),
            )
            .await
            .expect("record");
        let text = payload(result).to_string();
        assert!(text.contains(".opencot/media/mic-"), "{text}");
        assert!(text.contains("\"bytes\":14"), "{text}");
        assert!(text.contains("\"peak\":0.42"), "{text}");

        let dir = workspace.path().join(".opencot").join("media");
        let entries = std::fs::read_dir(&dir).expect("media dir");
        let files: Vec<_> = entries.filter_map(Result::ok).collect();
        assert_eq!(files.len(), 1, "exactly one recording");
        let bytes = std::fs::read(files[0].path()).expect("read");
        assert_eq!(bytes, b"opus-ish bytes");
        assert_eq!(
            bridge
                .seen_record
                .lock()
                .unwrap()
                .clone()
                .map(|r| r.duration_ms),
            Some(1200)
        );
    }

    #[tokio::test]
    async fn mic_record_defaults_the_duration_and_clamps_the_ceiling() {
        let workspace = tempdir().expect("tempdir");
        let bridge = Arc::new(FakeBridge::new());
        let tool = MicRecordTool::new(workspace.path(), bridge.clone()).expect("tool");
        tool.invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect("record");
        assert_eq!(
            bridge
                .seen_record
                .lock()
                .unwrap()
                .clone()
                .map(|r| r.duration_ms),
            Some(DEFAULT_RECORD_MS)
        );
        let error = tool
            .invoke(
                invocation(json!({"durationMs": 600_000})),
                CancellationToken::new(),
            )
            .await
            .expect_err("must refuse");
        assert!(matches!(error, ToolError::InvalidArguments(_)), "{error:?}");
    }

    #[tokio::test]
    async fn an_unwired_build_says_so_instead_of_pretending_the_device_is_broken() {
        let bridge: Arc<dyn CameraBridge> = Arc::new(UnavailableCameraBridge);
        let error = CameraSnapshotTool::new(bridge)
            .invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect_err("must refuse");
        let message = format!("{error:?}");
        assert!(message.contains("no camera backend"), "{message}");
    }
}
