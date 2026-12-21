// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::types::LlmEvent;

pub fn text_delta(event: &LlmEvent) -> Option<&str> {
    match event {
        LlmEvent::TextDelta { text } => Some(text),
        _ => None,
    }
}
