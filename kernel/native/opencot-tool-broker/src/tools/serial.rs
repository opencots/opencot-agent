// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! 串口：列端口、读一段、写一段。
//!
//! ## 为什么 I/O 在 PowerShell 里
//!
//! Rust 侧没有串口支持，加 `serialport` 就是又一条 native 依赖（Linux 还要 libudev，
//! 三平台各自编译）。而 Windows 自带 `System.IO.Ports.SerialPort`，一个一次性脚本就能
//! 开端口、写字节、按时间读回。和 `computer_*` 用 PowerShell 桥 COM/UIA 是同一个取舍：
//! 平台负责设备，我们只说 JSON。
//!
//! ## 为什么每个调用都开关端口
//!
//! 这里没有"会话"概念。`serial_read` 打开 → 读 durationMs → 关掉，`serial_write`
//! 打开 → 写 → 关掉。代价是两次调用之间设备是空闲的（别的程序可能抢走），好处是
//! 不存在"忘了关、端口被一个死掉的会话占着"这种更难排查的状态。
//!
//! 需要**同时**读写的场景（比如串口命令行）本来就该用终端工具，不该硬塞进这两个口子。
//!
//! ## 参数怎么进脚本
//!
//! 数值与端口名先做严格校验（`COM\\d+` / `\\\\.\\COM\\d+`、波特率 50..=4_000_000、
//! base64 只含合法字符），再内联进脚本文本。整段脚本走 `-EncodedCommand`（base64
//! UTF-16LE）而不是命令行参数，避免引号与编码在 Windows 上被两次解释。

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use opencot_protocol::ToolInvocationId;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SERIAL_TOOL_NAMES: [&str; 3] = ["serial_ports", "serial_read", "serial_write"];

pub const SERIAL_PORTS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {},
    "additionalProperties": false
}"#;

pub const SERIAL_READ_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "port": { "type": "string", "minLength": 1 },
        "baud": { "type": "integer", "minimum": 50, "maximum": 4000000 },
        "durationMs": { "type": "integer", "minimum": 50, "maximum": 10000 }
    },
    "required": ["port"],
    "additionalProperties": false
}"#;

pub const SERIAL_WRITE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "port": { "type": "string", "minLength": 1 },
        "baud": { "type": "integer", "minimum": 50, "maximum": 4000000 },
        "text": { "type": "string" },
        "hex": { "type": "string" },
        "newline": { "type": "boolean" }
    },
    "required": ["port"],
    "additionalProperties": false
}"#;

/// 一次读的上限。串口没人发数据时不该把调用挂在那儿。
pub const MAX_READ_MS: u32 = 10_000;
/// 默认读多久：够看到一段回显或一帧报文。
pub const DEFAULT_READ_MS: u32 = 1_000;
/// 常见波特率默认 115200。
pub const DEFAULT_BAUD: u32 = 115_200;
/// 一次写的上限。
pub const MAX_WRITE_BYTES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialRead {
    pub bytes: Vec<u8>,
    pub port: String,
    pub baud: u32,
}

pub struct SerialWriteResult {
    pub bytes_written: usize,
    pub port: String,
    pub baud: u32,
}

/// 平台那一半。
#[async_trait]
pub trait SerialTransport: Send + Sync {
    async fn ports(&self) -> Result<Vec<String>, ToolError>;
    async fn read(&self, port: &str, baud: u32, duration_ms: u32) -> Result<SerialRead, ToolError>;
    async fn write(
        &self,
        port: &str,
        baud: u32,
        payload: &[u8],
    ) -> Result<SerialWriteResult, ToolError>;
}

/// 端口名：`COM3` 或 `\\.\COM10`（后者才支持两位数以上的端口号）。
pub fn validate_port(raw: &str) -> Result<String, ToolError> {
    let value = raw.trim();
    let ok = {
        let upper = value.to_ascii_uppercase();
        let rest = upper
            .strip_prefix("\\\\.\\")
            .or_else(|| upper.strip_prefix("//.//"))
            .unwrap_or(upper.as_str());
        rest.strip_prefix("COM")
            .map(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false)
    };
    if !ok {
        return Err(ToolError::InvalidArguments(format!(
            "port must look like COM3 or \\\\.\\COM10, got {value:?}"
        )));
    }
    /*
     * 一律交普通形式 `COMxx`，**不带** `\\.\` 前缀。
     *
     * 直觉上两位以上的端口号需要设备路径形式，但 .NET 的 `SerialPort` 自己会拼，
     * 传进去反而报 "The port name cannot start with '\'." —— 真机实测踩到的（COM21）。
     * 所以调用方写 `\\.\COM21` 也接受，只是在这里归一化掉。
     */
    let upper = value.to_ascii_uppercase();
    let digits = upper
        .strip_prefix("\\\\.\\")
        .unwrap_or(upper.as_str())
        .trim_start_matches("COM");
    Ok(format!("COM{digits}"))
}

fn validate_baud(baud: u32) -> Result<u32, ToolError> {
    if !(50..=4_000_000).contains(&baud) {
        return Err(ToolError::InvalidArguments(format!(
            "baud must be between 50 and 4000000, got {baud}"
        )));
    }
    Ok(baud)
}

/// 十六进制字面量 → 字节。允许空格、`-`、`0x` 前缀。
pub fn parse_hex(raw: &str) -> Result<Vec<u8>, ToolError> {
    let cleaned: String = raw
        .replace("0x", "")
        .replace("0X", "")
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != ':')
        .collect();
    if cleaned.is_empty() {
        return Err(ToolError::InvalidArguments("hex is empty".into()));
    }
    if cleaned.len() % 2 != 0 {
        return Err(ToolError::InvalidArguments(
            "hex must have an even number of digits".into(),
        ));
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    let bytes = cleaned.as_bytes();
    for index in (0..bytes.len()).step_by(2) {
        let pair = std::str::from_utf8(&bytes[index..index + 2])
            .map_err(|_| ToolError::InvalidArguments("hex contains non-ASCII digits".into()))?;
        let value = u8::from_str_radix(pair, 16)
            .map_err(|_| ToolError::InvalidArguments(format!("invalid hex byte {pair:?}")))?;
        out.push(value);
    }
    Ok(out)
}

/// PowerShell 那一半。
///
/// 所有输入先过校验，再内联进脚本；脚本以 base64(UTF-16LE) 交给 `-EncodedCommand`。
pub struct PowerShellSerial {
    powershell: String,
}

impl Default for PowerShellSerial {
    fn default() -> Self {
        Self::new("powershell.exe")
    }
}

impl PowerShellSerial {
    pub fn new(powershell: impl Into<String>) -> Self {
        Self {
            powershell: powershell.into(),
        }
    }

    async fn run(&self, script: &str) -> Result<Value, ToolError> {
        let utf16: Vec<u8> = script
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let encoded = BASE64_STANDARD.encode(utf16);
        let output = tokio::process::Command::new(&self.powershell)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                &encoded,
            ])
            .output()
            .await
            .map_err(|error| {
                ToolError::ExecutorUnavailable(format!(
                    "could not start {} for the serial port: {error}",
                    self.powershell
                ))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ToolError::ExecutorUnavailable(format!(
                "serial helper exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let line = stdout
            .lines()
            .rev()
            .find(|line| line.trim_start().starts_with('{'))
            .ok_or_else(|| {
                ToolError::ExecutorUnavailable(format!(
                    "serial helper printed no JSON: {}",
                    stdout.trim()
                ))
            })?;
        let parsed: Value = serde_json::from_str(line).map_err(|error| {
            ToolError::ExecutorUnavailable(format!("serial helper JSON is invalid: {error}"))
        })?;
        if parsed.get("ok").and_then(Value::as_bool) == Some(false) {
            let message = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("the serial port reported an error");
            return Err(ToolError::ExecutorUnavailable(message.to_owned()));
        }
        Ok(parsed)
    }
}

#[async_trait]
impl SerialTransport for PowerShellSerial {
    async fn ports(&self) -> Result<Vec<String>, ToolError> {
        let answer = self
            .run(
                "$ErrorActionPreference='Stop'; \
try { $ports = [System.IO.Ports.SerialPort]::GetPortNames(); \
@{ ok = $true; ports = @($ports) } | ConvertTo-Json -Compress } \
catch { @{ ok = $false; error = $_.Exception.Message } | ConvertTo-Json -Compress }",
            )
            .await?;
        Ok(answer
            .get("ports")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn read(&self, port: &str, baud: u32, duration_ms: u32) -> Result<SerialRead, ToolError> {
        let port = validate_port(port)?;
        let baud = validate_baud(baud)?;
        let duration_ms = duration_ms.clamp(50, MAX_READ_MS);
        let script = format!(
            "$ErrorActionPreference='Stop'; \
$port={port_json}; $baud={baud}; $duration={duration_ms};\
try {{\
 $sp = New-Object System.IO.Ports.SerialPort($port, $baud, 'None', 8, 'One');\
 $sp.ReadTimeout = 200; $sp.Open();\
 $buffer = New-Object System.Collections.Generic.List[byte];\
 $deadline = (Get-Date).AddMilliseconds($duration);\
 while ((Get-Date) -lt $deadline) {{\
   try {{ $b = $sp.ReadByte(); if ($b -ge 0) {{ $buffer.Add([byte]$b) }} }} catch [System.TimeoutException] {{ }}\
 }}\
 $sp.Close();\
 $bytes = $buffer.ToArray();\
 $hex = ([BitConverter]::ToString($bytes)) -replace '-','';\
 $ascii = -join ($bytes | ForEach-Object {{ if ($_ -ge 32 -and $_ -lt 127) {{ [char]$_ }} else {{ '.' }} }});\
 @{{ ok = $true; bytes = $bytes.Length; hex = $hex; ascii = $ascii }} | ConvertTo-Json -Compress\
}} catch {{ @{{ ok = $false; error = $_.Exception.Message }} | ConvertTo-Json -Compress }}",
            port_json = serde_json::to_string(&port).unwrap_or_else(|_| "\"\"".into()),
        );
        let answer = self.run(&script).await?;
        let hex = answer.get("hex").and_then(Value::as_str).unwrap_or("");
        let bytes = if hex.is_empty() {
            Vec::new()
        } else {
            parse_hex(hex).unwrap_or_default()
        };
        Ok(SerialRead { bytes, port, baud })
    }

    async fn write(
        &self,
        port: &str,
        baud: u32,
        payload: &[u8],
    ) -> Result<SerialWriteResult, ToolError> {
        let port = validate_port(port)?;
        let baud = validate_baud(baud)?;
        if payload.is_empty() {
            return Err(ToolError::InvalidArguments("nothing to write".into()));
        }
        if payload.len() > MAX_WRITE_BYTES {
            return Err(ToolError::OutputLimit {
                limit: MAX_WRITE_BYTES,
                actual: payload.len(),
            });
        }
        let encoded = BASE64_STANDARD.encode(payload);
        let script = format!(
            "$ErrorActionPreference='Stop'; \
$port={port_json}; $baud={baud}; $payload=[Convert]::FromBase64String({payload_json});\
try {{\
 $sp = New-Object System.IO.Ports.SerialPort($port, $baud, 'None', 8, 'One');\
 $sp.Open(); $sp.Write($payload, 0, $payload.Length); $sp.BaseStream.Flush(); $sp.Close();\
 @{{ ok = $true; written = $payload.Length }} | ConvertTo-Json -Compress\
}} catch {{ @{{ ok = $false; error = $_.Exception.Message }} | ConvertTo-Json -Compress }}",
            port_json = serde_json::to_string(&port).unwrap_or_else(|_| "\"\"".into()),
            payload_json = serde_json::to_string(&encoded).unwrap_or_else(|_| "\"\"".into()),
        );
        let answer = self.run(&script).await?;
        Ok(SerialWriteResult {
            bytes_written: answer
                .get("written")
                .and_then(Value::as_u64)
                .unwrap_or(payload.len() as u64) as usize,
            port,
            baud,
        })
    }
}

pub struct SerialPortsTool {
    transport: Arc<dyn SerialTransport>,
}

impl SerialPortsTool {
    pub fn new(transport: Arc<dyn SerialTransport>) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl ToolExecutor for SerialPortsTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let ports = self.transport.ports().await?;
        Ok(ToolResult::json(json!({
            "ports": ports,
            "count": ports.len(),
            "note": if ports.is_empty() {
                "No COM port is present. Plug the device in (or create a virtual pair) and call again."
            } else {
                "Pass one of these to serial_read / serial_write."
            },
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

pub struct SerialReadTool {
    transport: Arc<dyn SerialTransport>,
}

impl SerialReadTool {
    pub fn new(transport: Arc<dyn SerialTransport>) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl ToolExecutor for SerialReadTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let port = request
            .arguments
            .get("port")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("serial_read requires a port".into()))?;
        let baud = request
            .arguments
            .get("baud")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(DEFAULT_BAUD);
        let duration_ms = request
            .arguments
            .get("durationMs")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(DEFAULT_READ_MS)
            .clamp(50, MAX_READ_MS);
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let read = self.transport.read(port, baud, duration_ms).await?;
        let hex = read
            .bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        let ascii: String = read
            .bytes
            .iter()
            .map(|byte| {
                if (32..127).contains(byte) {
                    *byte as char
                } else {
                    '.'
                }
            })
            .collect();
        Ok(ToolResult::json(json!({
            "port": read.port,
            "baud": read.baud,
            "bytes": read.bytes.len(),
            "hex": hex,
            "ascii": ascii,
            "note": if read.bytes.is_empty() {
                "Nothing arrived in that window: the peer is silent, or the wiring/baud is wrong."
            } else {
                "Raw bytes as read; framing/checksum is the caller's business."
            },
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

pub struct SerialWriteTool {
    transport: Arc<dyn SerialTransport>,
}

impl SerialWriteTool {
    pub fn new(transport: Arc<dyn SerialTransport>) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl ToolExecutor for SerialWriteTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let port = request
            .arguments
            .get("port")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("serial_write requires a port".into()))?;
        let baud = request
            .arguments
            .get("baud")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(DEFAULT_BAUD);
        let text = request.arguments.get("text").and_then(Value::as_str);
        let hex = request.arguments.get("hex").and_then(Value::as_str);
        if text.is_some() == hex.is_some() {
            return Err(ToolError::InvalidArguments(
                "serial_write takes exactly one of `text` or `hex`".into(),
            ));
        }
        let mut payload = match (text, hex) {
            (Some(text), None) => {
                let mut bytes = text.as_bytes().to_vec();
                if request
                    .arguments
                    .get("newline")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    bytes.push(b'\n');
                }
                bytes
            }
            (None, Some(hex)) => parse_hex(hex)?,
            _ => unreachable!(),
        };
        if payload.is_empty() {
            return Err(ToolError::InvalidArguments("nothing to write".into()));
        }
        payload.truncate(MAX_WRITE_BYTES);
        let written = self.transport.write(port, baud, &payload).await?;
        Ok(ToolResult::json(json!({
            "port": written.port,
            "baud": written.baud,
            "bytesWritten": written.bytes_written,
            "hex": payload.iter().map(|byte| format!("{byte:02X}")).collect::<String>(),
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTransport {
        ports: Vec<String>,
        reply: Vec<u8>,
        written: std::sync::Mutex<Vec<u8>>,
    }

    impl FakeTransport {
        fn new(reply: &[u8]) -> Self {
            Self {
                ports: vec!["COM21".into(), "COM22".into()],
                reply: reply.to_vec(),
                written: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl SerialTransport for FakeTransport {
        async fn ports(&self) -> Result<Vec<String>, ToolError> {
            Ok(self.ports.clone())
        }
        async fn read(&self, port: &str, baud: u32, _: u32) -> Result<SerialRead, ToolError> {
            Ok(SerialRead {
                bytes: self.reply.clone(),
                port: port.to_owned(),
                baud,
            })
        }
        async fn write(
            &self,
            port: &str,
            baud: u32,
            payload: &[u8],
        ) -> Result<SerialWriteResult, ToolError> {
            *self.written.lock().unwrap() = payload.to_vec();
            Ok(SerialWriteResult {
                bytes_written: payload.len(),
                port: port.to_owned(),
                baud,
            })
        }
    }

    fn invocation(arguments: Value) -> ToolInvocation {
        ToolInvocation::new(ToolInvocationId::new("i"), "serial", arguments)
    }

    fn payload(result: ToolResult) -> Value {
        serde_json::to_value(result).expect("a tool result must serialize")
    }

    #[test]
    fn port_names_are_normalized_and_validated() {
        assert_eq!(validate_port("com3").unwrap(), "COM3");
        assert_eq!(validate_port("COM21").unwrap(), "COM21");
        assert_eq!(validate_port("\\\\.\\COM9").unwrap(), "COM9");
        assert!(validate_port("ttyS0").is_err());
        assert!(validate_port("COM").is_err());
        assert!(validate_port("COM1; rm -rf").is_err());
    }

    #[test]
    fn hex_accepts_the_usual_spellings_and_rejects_bad_input() {
        assert_eq!(parse_hex("0x41 42-43").unwrap(), b"ABC".to_vec());
        assert_eq!(parse_hex("41:42").unwrap(), b"AB".to_vec());
        assert!(parse_hex("4").is_err());
        assert!(parse_hex("zz").is_err());
    }

    #[tokio::test]
    async fn ports_are_listed_with_a_count() {
        let result = SerialPortsTool::new(Arc::new(FakeTransport::new(b"")))
            .invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect("ports");
        let text = payload(result).to_string();
        assert!(text.contains("COM21"), "{text}");
        assert!(text.contains("\"count\":2"), "{text}");
    }

    #[tokio::test]
    async fn read_reports_hex_and_ascii() {
        let result = SerialReadTool::new(Arc::new(FakeTransport::new(b"OK\r\n")))
            .invoke(
                invocation(json!({"port": "COM21", "durationMs": 300})),
                CancellationToken::new(),
            )
            .await
            .expect("read");
        let text = payload(result).to_string();
        assert!(text.contains("4F4B0D0A"), "{text}");
        assert!(text.contains("OK.."), "{text}");
    }

    #[tokio::test]
    async fn read_clamps_the_window() {
        let transport = Arc::new(FakeTransport::new(b""));
        let ok = SerialReadTool::new(transport.clone())
            .invoke(
                invocation(json!({"port": "COM21", "durationMs": 999_999})),
                CancellationToken::new(),
            )
            .await;
        assert!(ok.is_ok(), "an out-of-range window is clamped, not refused");
    }

    #[tokio::test]
    async fn write_takes_text_or_hex_but_not_both() {
        let transport = Arc::new(FakeTransport::new(b""));
        let both = SerialWriteTool::new(transport.clone())
            .invoke(
                invocation(json!({"port": "COM21", "text": "a", "hex": "41"})),
                CancellationToken::new(),
            )
            .await;
        assert!(both.is_err(), "text and hex together must be refused");

        let written = SerialWriteTool::new(transport.clone())
            .invoke(
                invocation(json!({"port": "COM21", "text": "hi", "newline": true})),
                CancellationToken::new(),
            )
            .await
            .expect("write");
        assert!(payload(written).to_string().contains("\"bytesWritten\":3"));
        assert_eq!(transport.written.lock().unwrap().as_slice(), b"hi\n");
    }

    /// 真机：`COM21` 写、`COM22` 读（一对 com0com 虚拟串口）。
    ///
    /// 默认 `#[ignore]` —— 只在装了这两个端口的机器上有意义，CI 上必须跳过。
    /// 本机跑：`cargo test -p opencot-tool-broker --lib serial_loopback -- --ignored --nocapture`
    ///
    /// 它走的是工具 → 传输 → PowerShell 的完整那条路，不是另写一份等价脚本。
    #[tokio::test]
    #[ignore = "needs a real or virtual COM21<->COM22 pair"]
    async fn serial_loopback_through_powershell() {
        let transport: Arc<dyn SerialTransport> = Arc::new(PowerShellSerial::default());
        let ports = transport.ports().await.expect("list ports");
        assert!(
            ports.iter().any(|port| port.contains("COM21")),
            "COM21 not present: {ports:?}"
        );

        let written = payload(
            SerialWriteTool::new(transport.clone())
                .invoke(
                    invocation(json!({"port": "COM21", "text": "HELLO"})),
                    CancellationToken::new(),
                )
                .await
                .expect("write to COM21"),
        );
        assert!(
            written.to_string().contains("\"bytesWritten\":5"),
            "{written}"
        );

        let read = SerialReadTool::new(transport)
            .invoke(
                invocation(json!({"port": "COM22", "durationMs": 800})),
                CancellationToken::new(),
            )
            .await
            .expect("read from COM22");
        let text = payload(read).to_string();
        assert!(
            text.contains("48454C4C4F"),
            "expected HELLO bytes, got {text}"
        );
        assert!(text.contains("HELLO"), "{text}");
    }

    #[tokio::test]
    async fn an_unwired_platform_says_so() {
        struct NoPlatform;
        #[async_trait]
        impl SerialTransport for NoPlatform {
            async fn ports(&self) -> Result<Vec<String>, ToolError> {
                Err(ToolError::ExecutorUnavailable(
                    "this host build has no serial backend".into(),
                ))
            }
            async fn read(&self, _: &str, _: u32, _: u32) -> Result<SerialRead, ToolError> {
                Err(ToolError::ExecutorUnavailable("no serial backend".into()))
            }
            async fn write(
                &self,
                _: &str,
                _: u32,
                _: &[u8],
            ) -> Result<SerialWriteResult, ToolError> {
                Err(ToolError::ExecutorUnavailable("no serial backend".into()))
            }
        }
        let error = SerialPortsTool::new(Arc::new(NoPlatform))
            .invoke(invocation(json!({})), CancellationToken::new())
            .await
            .expect_err("must refuse");
        assert!(
            format!("{error:?}").contains("no serial backend"),
            "{error:?}"
        );
    }
}
