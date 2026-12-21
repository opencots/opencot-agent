// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! 摄像头 / 麦克风的桌面端桥。
//!
//! ## 为什么方向是"宿主问桌面端"
//!
//! 这个进程（host-core）跑在无窗口的 Rust 里，**没有任何设备访问能力**。真正能开摄像头
//! 的是桌面端那个 Chromium：它已经处理过设备枚举、分辨率协商、系统权限提示。所以
//! `camera_*` 工具把请求沿同一条 stdio 通道**反向**发回去，和 `tool.external.invoke`
//! 一个方向、一种信封，只是方法名不同。
//!
//! ## 为什么要有自己的 pending 表
//!
//! `ExternalToolStdioExecutor::handle_response_frame` 会**认领每一个回包形状的帧**
//! （包括它不认识的 id），因为它必须是第一个看到回包的人。所以这里不能复用它那张表，
//! 只能自建一张，并且**排在它前面**被问到 —— `runtime/stdio.rs` 里的顺序就是这个原因，
//! delegate / memory 两个桥也是同一个道理。
//!
//! 认领规则和它一致：带 `method` 的帧不是回包；有 `result` 与有 `error` 必须二选一；
//! id 归一化后查表，查不到也返回 true（晚到的回包不能被当成新请求）。

use async_trait::async_trait;
use opencot_tool_broker::error::ToolError;
use opencot_tool_broker::{
    CameraBridge, CameraDevice, CameraFrame, CapturedAudio, RecordRequest, SnapshotRequest,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::adapters::tools::ExternalToolWriter;

/// 桌面端要认的方法名。写在一处，改的时候两边一起改。
pub const CAMERA_CAPTURE_METHOD: &str = "camera/capture";

/// 抓一帧的上限。20s 是采集页自己等"出画"的上限 + 余量。
const FRAME_TIMEOUT: Duration = Duration::from_secs(30);
/// 录音要比请求时长多留出启动与编码的时间。
fn record_timeout(duration_ms: u32) -> Duration {
    Duration::from_millis(u64::from(duration_ms).saturating_add(30_000))
}
const DEVICES_TIMEOUT: Duration = Duration::from_secs(15);

type Pending = oneshot::Sender<Result<Value, ToolError>>;

pub struct DesktopCameraBridge<W = ExternalToolWriter>
where
    W: AsyncWrite + Unpin + Send,
{
    writer: Arc<AsyncMutex<W>>,
    pending: Arc<AsyncMutex<HashMap<String, Pending>>>,
}

impl<W> DesktopCameraBridge<W>
where
    W: AsyncWrite + Unpin + Send,
{
    pub fn new(writer: Arc<AsyncMutex<W>>) -> Self {
        Self {
            writer,
            pending: Arc::new(AsyncMutex::new(HashMap::new())),
        }
    }

    /// 发一个 `camera/capture` 请求并等回包。超时就断掉，别让一次工具调用永远挂着。
    async fn call(&self, params: Value, timeout: Duration) -> Result<Value, ToolError> {
        let id = format!("camera-{}", Uuid::new_v4());
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), sender);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": CAMERA_CAPTURE_METHOD,
            "params": params,
        });
        if let Err(error) = self.write_frame(frame).await {
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&id);
                Err(ToolError::ExecutorUnavailable(
                    "the desktop connection closed while the camera call was in flight".into(),
                ))
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(ToolError::ExecutorUnavailable(format!(
                    "the desktop did not answer the camera call within {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    async fn write_frame(&self, value: Value) -> Result<(), ToolError> {
        let line = serde_json::to_string(&value)?;
        let mut writer = self.writer.lock().await;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(ToolError::Io)?;
        writer.write_all(b"\n").await.map_err(ToolError::Io)?;
        writer.flush().await.map_err(ToolError::Io)?;
        Ok(())
    }

    /// 回包认领。和 `ExternalToolStdioExecutor` 同一套判据，见模块注释。
    pub async fn handle_response_frame(&self, frame: &Value) -> bool {
        if frame.get("method").is_some() || frame.get("id").is_none() {
            return false;
        }
        let has_result = frame.get("result").is_some();
        let has_error = frame.get("error").is_some();
        if has_result == has_error {
            return false;
        }
        let Some(key) = id_key(frame.get("id").unwrap()) else {
            return true;
        };
        let sender = self.pending.lock().await.remove(&key);
        let Some(sender) = sender else {
            // 不认识 id 的回包也要认领：否则它会掉进正常路由，被当成一个没有方法的请求。
            return true;
        };
        let result = if let Some(error) = frame.get("error") {
            Err(ToolError::ExecutorUnavailable(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("the desktop camera handler failed")
                    .to_owned(),
            ))
        } else {
            Ok(frame.get("result").cloned().unwrap_or(Value::Null))
        };
        let _ = sender.send(result);
        true
    }
}

fn id_key(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn read_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn read_u32(value: &Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|number| u32::try_from(number).ok())
}

#[async_trait]
impl<W> CameraBridge for DesktopCameraBridge<W>
where
    W: AsyncWrite + Unpin + Send + Sync,
{
    async fn devices(&self) -> Result<Vec<CameraDevice>, ToolError> {
        let answer = self.call(json!({"op": "devices"}), DEVICES_TIMEOUT).await?;
        let devices = answer
            .get("devices")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ToolError::ExecutorUnavailable("the desktop returned no device list".into())
            })?;
        Ok(devices
            .iter()
            .map(|entry| CameraDevice {
                device_id: read_str(entry, "deviceId").unwrap_or_default(),
                kind: read_str(entry, "kind").unwrap_or_else(|| "videoinput".into()),
                label: read_str(entry, "label").unwrap_or_default(),
            })
            .collect())
    }

    async fn snapshot(&self, request: SnapshotRequest) -> Result<CameraFrame, ToolError> {
        /*
         * 默认 1280×720 JPEG。
         *
         * 这个结果要进模型上下文，一张 1080p PNG 的 base64 会到 8 MB 上下 —— 那是纯
         * 浪费的 token，而且没什么看得更清的好处。调用方显式要更大的时候才给更大。
         */
        let mut params = json!({"op": "frame", "format": "jpeg", "quality": 0.9});
        params["width"] = json!(request.width.unwrap_or(1280));
        params["height"] = json!(request.height.unwrap_or(720));
        if let Some(device_id) = request.device_id {
            params["deviceId"] = Value::String(device_id);
        }
        if request.mirror {
            params["mirror"] = json!(true);
        }
        let answer = self.call(params, FRAME_TIMEOUT).await?;
        let data_url = read_str(&answer, "dataUrl").ok_or_else(|| {
            ToolError::ExecutorUnavailable("the desktop returned no frame".into())
        })?;
        Ok(CameraFrame {
            data_url,
            mime: read_str(&answer, "mime").unwrap_or_else(|| "image/png".into()),
            width: read_u32(&answer, "width").unwrap_or(0),
            height: read_u32(&answer, "height").unwrap_or(0),
            label: read_str(&answer, "label").unwrap_or_default(),
        })
    }

    async fn record(&self, request: RecordRequest) -> Result<CapturedAudio, ToolError> {
        let mut params = json!({"op": "record", "durationMs": request.duration_ms});
        if let Some(device_id) = request.device_id {
            params["deviceId"] = Value::String(device_id);
        }
        let answer = self
            .call(params, record_timeout(request.duration_ms))
            .await?;
        let base64 = read_str(&answer, "base64").ok_or_else(|| {
            ToolError::ExecutorUnavailable("the desktop returned no recording".into())
        })?;
        Ok(CapturedAudio {
            base64,
            mime: read_str(&answer, "mime").unwrap_or_else(|| "audio/webm".into()),
            duration_ms: read_u32(&answer, "durationMs").unwrap_or(request.duration_ms),
            peak: answer.get("peak").and_then(Value::as_f64).unwrap_or(0.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufWriter;

    /// 写端用 sink：这些用例只验认领与唤醒，不验字节长什么样。
    fn bridge() -> DesktopCameraBridge<tokio::io::Sink> {
        DesktopCameraBridge::new(Arc::new(AsyncMutex::new(tokio::io::sink())))
    }

    #[tokio::test]
    async fn a_reply_without_a_matching_id_is_still_claimed() {
        let bridge = bridge();
        let claimed = bridge
            .handle_response_frame(&json!({"jsonrpc": "2.0", "id": "camera-nope", "result": {}}))
            .await;
        assert!(
            claimed,
            "a late reply must not fall through to the request router"
        );
    }

    #[tokio::test]
    async fn request_shaped_frames_are_left_alone() {
        let bridge = bridge();
        let claimed = bridge
            .handle_response_frame(&json!({"jsonrpc": "2.0", "id": 1, "method": "camera/capture"}))
            .await;
        assert!(!claimed);
    }

    /// 走到写盘那一层的帧要能被 reply 唤醒：这里直接对着 pending 表塞一个回包。
    #[tokio::test]
    async fn a_reply_resolves_the_pending_call() {
        let bridge = bridge();
        let pending = bridge.pending.clone();
        let id = "camera-test".to_string();
        let (sender, receiver) = oneshot::channel();
        pending.lock().await.insert(id.clone(), sender);
        let claimed = bridge
            .handle_response_frame(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "devices": [] }
            }))
            .await;
        assert!(claimed);
        let result = receiver.await.expect("reply must arrive").expect("ok");
        assert_eq!(result["devices"], json!([]));
    }

    #[tokio::test]
    async fn an_error_reply_becomes_executor_unavailable() {
        let bridge = bridge();
        let (sender, receiver) = oneshot::channel();
        bridge
            .pending
            .lock()
            .await
            .insert("camera-x".into(), sender);
        bridge
            .handle_response_frame(&json!({
                "jsonrpc": "2.0",
                "id": "camera-x",
                "error": {"message": "NotAllowedError: Permission denied"}
            }))
            .await;
        let error = receiver
            .await
            .expect("reply")
            .expect_err("must be an error");
        assert!(
            format!("{error:?}").contains("NotAllowedError"),
            "{error:?}"
        );
    }
}
