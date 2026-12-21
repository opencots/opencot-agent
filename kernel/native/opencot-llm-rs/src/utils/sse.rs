// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use crate::error::LlmError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: String,
}

impl SseEvent {
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

pub fn parse_sse(input: &str) -> Result<Vec<SseEvent>, LlmError> {
    let mut events = Vec::new();
    let mut event: Option<String> = None;
    let mut id: Option<String> = None;
    let mut data = Vec::new();

    let flush = |events: &mut Vec<SseEvent>,
                 event: &mut Option<String>,
                 id: &mut Option<String>,
                 data: &mut Vec<String>| {
        if event.is_some() || id.is_some() || !data.is_empty() {
            events.push(SseEvent {
                event: event.take(),
                id: id.take(),
                data: data.join("\n"),
            });
            data.clear();
        }
    };

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            flush(&mut events, &mut event, &mut id, &mut data);
            continue;
        }
        if line.starts_with(':') {
            continue;
        }

        let (field, value) = line
            .split_once(':')
            .map(|(field, value)| (field, value.strip_prefix(' ').unwrap_or(value)))
            .unwrap_or((line, ""));
        match field {
            "event" => event = Some(value.to_string()),
            "id" => id = Some(value.to_string()),
            "data" => data.push(value.to_string()),
            _ => {}
        }
    }
    flush(&mut events, &mut event, &mut id, &mut data);
    Ok(events)
}
