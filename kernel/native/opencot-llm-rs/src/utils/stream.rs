// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;
use crate::types::{AssistantMessage, StreamEvent};
use futures_core::Stream;
use std::pin::Pin;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::task::{Context, Poll};
use tokio::sync::mpsc;

pub type LlmStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, LlmError>> + Send>>;

struct ChannelStream {
    receiver: mpsc::UnboundedReceiver<Result<StreamEvent, LlmError>>,
}

impl Stream for ChannelStream {
    type Item = Result<StreamEvent, LlmError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}

struct StreamState {
    terminal: AtomicBool,
    cancelled: AtomicBool,
}

pub struct StreamController {
    sender: Option<mpsc::UnboundedSender<Result<StreamEvent, LlmError>>>,
    state: Arc<StreamState>,
}

impl Default for StreamController {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamController {
    pub fn new() -> Self {
        Self {
            sender: None,
            state: Arc::new(StreamState {
                terminal: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
            }),
        }
    }

    pub fn channel() -> (Self, LlmStream) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Self {
                sender: Some(sender),
                state: Arc::new(StreamState {
                    terminal: AtomicBool::new(false),
                    cancelled: AtomicBool::new(false),
                }),
            },
            Box::pin(ChannelStream { receiver }),
        )
    }

    pub fn push(&self, event: StreamEvent) -> Result<(), LlmError> {
        if self.state.terminal.load(Ordering::Acquire) {
            return Err(LlmError::InvalidRequest(
                "stream already has a terminal event".to_string(),
            ));
        }
        if let Some(sender) = &self.sender {
            sender.send(Ok(event)).map_err(|_| LlmError::Cancelled)?;
        }
        Ok(())
    }

    pub fn finish(&self, event: StreamEvent) {
        if self.state.terminal.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(sender) = &self.sender {
            let _ = sender.send(Ok(event));
        }
    }

    pub fn cancel(&self) {
        if self.state.terminal.swap(true, Ordering::AcqRel) {
            return;
        }
        self.state.cancelled.store(true, Ordering::Release);
        if let Some(sender) = &self.sender {
            let _ = sender.send(Err(LlmError::Cancelled));
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Acquire)
    }
}

impl Drop for StreamController {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn reduce_events(events: Vec<StreamEvent>) -> Result<AssistantMessage, LlmError> {
    let mut started = false;
    let mut latest: Option<AssistantMessage> = None;
    for event in events {
        match event {
            StreamEvent::Start { partial } => {
                started = true;
                latest = Some(partial);
            }
            StreamEvent::TextStart { partial, .. }
            | StreamEvent::TextDelta { partial, .. }
            | StreamEvent::TextEnd { partial, .. }
            | StreamEvent::ThinkingStart { partial, .. }
            | StreamEvent::ThinkingDelta { partial, .. }
            | StreamEvent::ThinkingEnd { partial, .. }
            | StreamEvent::ToolCallStart { partial, .. }
            | StreamEvent::ToolCallDelta { partial, .. }
            | StreamEvent::ToolCallEnd { partial, .. } => {
                if !started {
                    return Err(LlmError::InvalidRequest(
                        "stream update appeared before start".to_string(),
                    ));
                }
                latest = Some(partial);
            }
            StreamEvent::Done {
                reason,
                mut message,
            } => {
                if !started {
                    return Err(LlmError::InvalidRequest(
                        "stream done appeared before start".to_string(),
                    ));
                }
                message.stop_reason = reason;
                return Ok(message);
            }
            StreamEvent::Error { reason, mut error } => {
                error.stop_reason = reason;
                return Ok(error);
            }
        }
    }
    latest.ok_or_else(|| LlmError::InvalidRequest("stream has no assistant message".to_string()))
}
