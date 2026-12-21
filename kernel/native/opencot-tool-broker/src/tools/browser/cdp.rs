// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A minimal Chrome DevTools Protocol client.
//!
//! The workspace may not take on new crate dependencies, so the WebSocket
//! half is written out here: the HTTP upgrade handshake, client-side masking,
//! frame decoding, fragment reassembly and the control-frame handling that a
//! CDP session needs — and nothing else. No extensions, no
//! permessage-deflate.
//!
//! `tokio::net` is used rather than `std::net` because the connection lives
//! across awaits. The `net` feature is not listed in this crate's manifest;
//! it is enabled in the resolved feature set by `reqwest` → `hyper-util` →
//! `tokio/net`, which Cargo unifies across the graph (verify with
//! `cargo tree -p opencot-tool-broker -e features -i tokio`).

use crate::tools::browser::contract::{
    BrowserError, ERROR_INTERNAL, ERROR_INVALID_REQUEST, ERROR_NOT_CONNECTED,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// ── SHA-1 ───────────────────────────────────────────────────────────────────

/// SHA-1 digest.
///
/// Only the WebSocket handshake needs it (`Sec-WebSocket-Accept`), and the
/// crate graph carries SHA-256 (`sha2`) rather than SHA-1, so the algorithm
/// is spelled out here instead of pulling in a dependency.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut words = [0u32; 80];
        for (index, word) in chunk.chunks(4).enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut digest = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// The magic GUID from RFC 6455 §1.3.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The `Sec-WebSocket-Accept` value for a given `Sec-WebSocket-Key`.
fn websocket_accept(key: &str) -> String {
    let mut buffer = key.as_bytes().to_vec();
    buffer.extend_from_slice(WS_GUID.as_bytes());
    BASE64_STANDARD.encode(sha1(&buffer))
}

// ── Frames ──────────────────────────────────────────────────────────────────

pub const OP_CONTINUATION: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// One decoded WebSocket frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// Encode a client frame.
///
/// Client frames must be masked (RFC 6455 §5.3), so the mask key is always
/// written out and the payload is XOR-ed with it.
pub fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | len as u8);
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (index, byte) in payload.iter().enumerate() {
        out.push(byte ^ mask[index % 4]);
    }
    out
}

/// Turns a byte stream into frames.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Pull the next complete frame out of the buffer, if there is one.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, BrowserError> {
        if self.buffer.len() < 2 {
            return Ok(None);
        }
        let first = self.buffer[0];
        let second = self.buffer[1];
        let fin = first & 0x80 != 0;
        let opcode = first & 0x0F;
        let masked = second & 0x80 != 0;
        let length_code = (second & 0x7F) as usize;

        let mut offset = 2usize;
        let payload_len = match length_code {
            126 => {
                if self.buffer.len() < offset + 2 {
                    return Ok(None);
                }
                let value = u16::from_be_bytes([self.buffer[offset], self.buffer[offset + 1]]);
                offset += 2;
                value as usize
            }
            127 => {
                if self.buffer.len() < offset + 8 {
                    return Ok(None);
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&self.buffer[offset..offset + 8]);
                offset += 8;
                let value = u64::from_be_bytes(bytes);
                usize::try_from(value).map_err(|_| {
                    BrowserError::transport(ERROR_INTERNAL, "websocket frame is too large")
                })?
            }
            other => other,
        };

        let mask_key = if masked {
            if self.buffer.len() < offset + 4 {
                return Ok(None);
            }
            let key = [
                self.buffer[offset],
                self.buffer[offset + 1],
                self.buffer[offset + 2],
                self.buffer[offset + 3],
            ];
            offset += 4;
            Some(key)
        } else {
            None
        };

        if self.buffer.len() < offset + payload_len {
            return Ok(None);
        }

        let mut payload = self.buffer[offset..offset + payload_len].to_vec();
        if let Some(key) = mask_key {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= key[index % 4];
            }
        }
        self.buffer.drain(..offset + payload_len);

        Ok(Some(Frame {
            fin,
            opcode,
            payload,
        }))
    }
}

/// A reassembled message, or a control frame the caller has to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close { code: u16, reason: String },
}

/// Reassembles fragmented messages.
#[derive(Debug, Default)]
pub struct MessageAssembler {
    fragments: Vec<u8>,
    fragment_opcode: Option<u8>,
}

impl MessageAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one frame in. Returns a message when the frame completes one.
    pub fn accept(&mut self, frame: Frame) -> Result<Option<WsMessage>, BrowserError> {
        match frame.opcode {
            OP_PING => Ok(Some(WsMessage::Ping(frame.payload))),
            OP_PONG => Ok(Some(WsMessage::Pong(frame.payload))),
            OP_CLOSE => {
                let code = if frame.payload.len() >= 2 {
                    u16::from_be_bytes([frame.payload[0], frame.payload[1]])
                } else {
                    1005
                };
                let reason = if frame.payload.len() > 2 {
                    String::from_utf8_lossy(&frame.payload[2..]).to_string()
                } else {
                    String::new()
                };
                Ok(Some(WsMessage::Close { code, reason }))
            }
            OP_TEXT | OP_BINARY => {
                if frame.fin {
                    Ok(Some(match frame.opcode {
                        OP_TEXT => WsMessage::Text(String::from_utf8_lossy(&frame.payload).to_string()),
                        _ => WsMessage::Binary(frame.payload),
                    }))
                } else {
                    self.fragments = frame.payload;
                    self.fragment_opcode = Some(frame.opcode);
                    Ok(None)
                }
            }
            OP_CONTINUATION => {
                let opcode = self.fragment_opcode.ok_or_else(|| {
                    BrowserError::transport(ERROR_INTERNAL, "continuation frame without a start")
                })?;
                self.fragments.extend_from_slice(&frame.payload);
                if !frame.fin {
                    return Ok(None);
                }
                let payload = std::mem::take(&mut self.fragments);
                self.fragment_opcode = None;
                Ok(Some(match opcode {
                    OP_TEXT => WsMessage::Text(String::from_utf8_lossy(&payload).to_string()),
                    _ => WsMessage::Binary(payload),
                }))
            }
            other => Err(BrowserError::transport(
                ERROR_INTERNAL,
                format!("unknown websocket opcode {other}"),
            )),
        }
    }
}

// ── Connection ──────────────────────────────────────────────────────────────

/// The pieces of a `ws://` URL the client needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// Parse a `ws://host:port/path` URL.
pub fn parse_ws_url(url: &str) -> Result<WsUrl, BrowserError> {
    let rest = url.strip_prefix("ws://").ok_or_else(|| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("unsupported websocket URL `{url}`: only ws:// is supported"),
        )
    })?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let parsed = port.parse::<u16>().map_err(|_| {
                BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    format!("invalid websocket port in `{url}`"),
                )
            })?;
            (host.to_string(), parsed)
        }
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("invalid websocket host in `{url}`"),
        ));
    }
    Ok(WsUrl { host, port, path })
}

/// A masked-key source for outgoing frames.
///
/// The mask only has to differ between frames; RFC 6455 asks for
/// unpredictable values, so the counter is mixed with an OS-seeded hash.
fn next_mask(counter: &mut u64) -> [u8; 4] {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    *counter = counter.wrapping_add(1);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(*counter);
    hasher.write_u32(std::process::id());
    (hasher.finish() as u32).to_be_bytes()
}

/// An open WebSocket connection.
pub struct WsConnection {
    stream: TcpStream,
    decoder: FrameDecoder,
    assembler: MessageAssembler,
    mask_counter: u64,
}

impl WsConnection {
    /// Open a connection and perform the HTTP upgrade.
    pub async fn connect(url: &str) -> Result<Self, BrowserError> {
        let parsed = parse_ws_url(url)?;
        let mut stream = TcpStream::connect((parsed.host.as_str(), parsed.port))
            .await
            .map_err(|error| {
                BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    format!("cannot reach the devtools socket at {url}: {error}"),
                )
            })?;

        let mut counter = 0u64;
        let key = BASE64_STANDARD.encode(next_mask(&mut counter));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            path = parsed.path,
            host = parsed.host,
            port = parsed.port,
            key = key
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| {
                BrowserError::transport(ERROR_NOT_CONNECTED, format!("handshake write failed: {error}"))
            })?;

        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        let connection = loop {
            let read = stream.read(&mut chunk).await.map_err(|error| {
                BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    format!("handshake read failed: {error}"),
                )
            })?;
            if read == 0 {
                return Err(BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    "devtools socket closed during the handshake",
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..position]).to_string();
                let rest = buffer[position + 4..].to_vec();
                verify_handshake(&head, &key)?;
                let mut connection = Self {
                    stream,
                    decoder: FrameDecoder::new(),
                    assembler: MessageAssembler::new(),
                    mask_counter: counter,
                };
                connection.decoder.push(&rest);
                break connection;
            }
            if buffer.len() > 64 * 1024 {
                return Err(BrowserError::transport(
                    ERROR_INTERNAL,
                    "devtools handshake response is too large",
                ));
            }
        };
        Ok(connection)
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), BrowserError> {
        let mask = next_mask(&mut self.mask_counter);
        let frame = encode_frame(opcode, payload, mask);
        self.stream.write_all(&frame).await.map_err(|error| {
            BrowserError::transport(ERROR_NOT_CONNECTED, format!("websocket write failed: {error}"))
        })?;
        self.stream.flush().await.map_err(|error| {
            BrowserError::transport(ERROR_NOT_CONNECTED, format!("websocket flush failed: {error}"))
        })?;
        Ok(())
    }

    /// Send a text message.
    pub async fn write_text(&mut self, text: &str) -> Result<(), BrowserError> {
        self.write_frame(OP_TEXT, text.as_bytes()).await
    }

    /// Read the next complete message, answering pings on the way.
    pub async fn read_message(&mut self) -> Result<WsMessage, BrowserError> {
        loop {
            let frame = match self.decoder.next_frame()? {
                Some(frame) => frame,
                None => {
                    let mut chunk = [0u8; 8192];
                    let read = self.stream.read(&mut chunk).await.map_err(|error| {
                        BrowserError::transport(
                            ERROR_NOT_CONNECTED,
                            format!("websocket read failed: {error}"),
                        )
                    })?;
                    if read == 0 {
                        return Err(BrowserError::transport(
                            ERROR_NOT_CONNECTED,
                            "devtools socket closed",
                        ));
                    }
                    self.decoder.push(&chunk[..read]);
                    continue;
                }
            };
            match self.assembler.accept(frame)? {
                Some(WsMessage::Ping(payload)) => {
                    self.write_frame(OP_PONG, &payload).await?;
                    continue;
                }
                Some(message) => return Ok(message),
                None => continue,
            }
        }
    }
}

/// Find a byte pattern inside a buffer.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Check the handshake response and the `Sec-WebSocket-Accept` header.
fn verify_handshake(head: &str, key: &str) -> Result<(), BrowserError> {
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    if !status.contains(" 101") {
        return Err(BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("devtools refused the websocket upgrade: {status}"),
        ));
    }
    let expected = websocket_accept(key);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("sec-websocket-accept")
            && value.trim() == expected
        {
            return Ok(());
        }
    }
    Err(BrowserError::transport(
        ERROR_NOT_CONNECTED,
        "devtools returned a bad Sec-WebSocket-Accept header",
    ))
}

// ── CDP session ─────────────────────────────────────────────────────────────

/// A DevTools Protocol session over one page target.
pub struct CdpClient {
    connection: WsConnection,
    next_id: u64,
}

impl CdpClient {
    /// Connect to a page target's WebSocket endpoint.
    pub async fn connect(ws_url: &str) -> Result<Self, BrowserError> {
        Ok(Self {
            connection: WsConnection::connect(ws_url).await?,
            next_id: 1,
        })
    }

    /// Call one CDP method and wait for its answer.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, BrowserError> {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "id": id, "method": method, "params": params });
        self.connection.write_text(&message.to_string()).await?;

        loop {
            let text = match self.connection.read_message().await? {
                WsMessage::Text(text) => text,
                WsMessage::Binary(bytes) => String::from_utf8_lossy(&bytes).to_string(),
                WsMessage::Close { code, reason } => {
                    return Err(BrowserError::transport(
                        ERROR_NOT_CONNECTED,
                        format!("devtools socket closed: {code} {reason}"),
                    ))
                }
                WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            // Events carry no id; keep waiting for the answer.
            let Some(message_id) = value.get("id").and_then(Value::as_u64) else {
                continue;
            };
            if message_id != id {
                continue;
            }
            if let Some(error) = value.get("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or_default();
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown devtools error");
                return Err(BrowserError::transport(
                    ERROR_INTERNAL,
                    format!("{method} failed ({code}): {message}"),
                ));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Evaluate an expression in the page and return its value.
    pub async fn evaluate(&mut self, expression: &str) -> Result<Value, BrowserError> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await?;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .get("exception")
                .and_then(|exception| exception.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("the expression threw");
            return Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("page evaluation failed: {text}"),
            ));
        }
        Ok(result
            .get("result")
            .and_then(|value| value.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_the_published_vectors() {
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&sha1(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn websocket_accept_matches_the_rfc_example() {
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn frames_are_masked_on_the_way_out() {
        let frame = encode_frame(OP_TEXT, b"hello", [0x01, 0x02, 0x03, 0x04]);
        assert_eq!(frame[0], 0x81);
        assert_eq!(frame[1], 0x80 | 5, "the mask bit must be set");
        assert_eq!(&frame[2..6], &[0x01, 0x02, 0x03, 0x04]);
        let payload: Vec<u8> = frame[6..]
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ [0x01, 0x02, 0x03, 0x04][index % 4])
            .collect();
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn extended_lengths_are_encoded() {
        let frame = encode_frame(OP_TEXT, &vec![0u8; 200], [0, 0, 0, 0]);
        assert_eq!(frame[1], 0x80 | 126);
        assert_eq!(u16::from_be_bytes([frame[2], frame[3]]), 200);

        let frame = encode_frame(OP_TEXT, &vec![0u8; 70_000], [0, 0, 0, 0]);
        assert_eq!(frame[1], 0x80 | 127);
        assert_eq!(
            u64::from_be_bytes(frame[2..10].try_into().unwrap()),
            70_000
        );
    }

    #[test]
    fn decoder_reassembles_a_split_frame() {
        let mut decoder = FrameDecoder::new();
        let frame = encode_frame(OP_TEXT, b"hello", [0x11, 0x22, 0x33, 0x44]);
        decoder.push(&frame[..3]);
        assert!(decoder.next_frame().unwrap().is_none());
        decoder.push(&frame[3..]);
        let decoded = decoder.next_frame().unwrap().unwrap();
        assert!(decoded.fin);
        assert_eq!(decoded.opcode, OP_TEXT);
        assert_eq!(decoded.payload, b"hello");
    }

    #[test]
    fn decoder_unmasks_server_frames() {
        let mut decoder = FrameDecoder::new();
        // A server frame is not masked.
        let mut frame = vec![0x81, 0x05];
        frame.extend_from_slice(b"hello");
        decoder.push(&frame);
        let decoded = decoder.next_frame().unwrap().unwrap();
        assert_eq!(decoded.payload, b"hello");
    }

    #[test]
    fn assembler_rejoins_fragments() {
        let mut assembler = MessageAssembler::new();
        let first = Frame {
            fin: false,
            opcode: OP_TEXT,
            payload: b"hel".to_vec(),
        };
        let second = Frame {
            fin: false,
            opcode: OP_CONTINUATION,
            payload: b"lo ".to_vec(),
        };
        let third = Frame {
            fin: true,
            opcode: OP_CONTINUATION,
            payload: b"world".to_vec(),
        };
        assert!(assembler.accept(first).unwrap().is_none());
        assert!(assembler.accept(second).unwrap().is_none());
        match assembler.accept(third).unwrap() {
            Some(WsMessage::Text(text)) => assert_eq!(text, "hello world"),
            other => panic!("expected a text message, got {other:?}"),
        }
    }

    #[test]
    fn assembler_reports_control_frames() {
        let mut assembler = MessageAssembler::new();
        assert_eq!(
            assembler
                .accept(Frame {
                    fin: true,
                    opcode: OP_PING,
                    payload: b"ping".to_vec()
                })
                .unwrap(),
            Some(WsMessage::Ping(b"ping".to_vec()))
        );
        assert_eq!(
            assembler
                .accept(Frame {
                    fin: true,
                    opcode: OP_PONG,
                    payload: Vec::new()
                })
                .unwrap(),
            Some(WsMessage::Pong(Vec::new()))
        );
        assert_eq!(
            assembler
                .accept(Frame {
                    fin: true,
                    opcode: OP_CLOSE,
                    payload: vec![0x03, 0xE8, b'b', b'y', b'e']
                })
                .unwrap(),
            Some(WsMessage::Close {
                code: 1000,
                reason: "bye".to_string()
            })
        );
    }

    #[test]
    fn ws_urls_are_parsed() {
        let parsed = parse_ws_url("ws://127.0.0.1:9222/devtools/page/ABC").unwrap();
        assert_eq!(parsed.host, "127.0.0.1");
        assert_eq!(parsed.port, 9222);
        assert_eq!(parsed.path, "/devtools/page/ABC");

        let parsed = parse_ws_url("ws://127.0.0.1:9222").unwrap();
        assert_eq!(parsed.path, "/");
        assert_eq!(parsed.port, 9222);

        assert!(parse_ws_url("wss://example.com/devtools").is_err());
        assert!(parse_ws_url("http://example.com").is_err());
    }

    #[test]
    fn handshake_verification_rejects_a_bad_accept_header() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let good = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\n",
            websocket_accept(key)
        );
        assert!(verify_handshake(&good, key).is_ok());

        let bad = "HTTP/1.1 101 Switching Protocols\r\nSec-WebSocket-Accept: nope\r\n";
        assert!(verify_handshake(bad, key).is_err());

        let refused = "HTTP/1.1 400 Bad Request\r\n";
        assert!(verify_handshake(refused, key).is_err());
    }
}
