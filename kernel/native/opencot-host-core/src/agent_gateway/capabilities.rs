// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::capabilities::Capability;

pub const SUPPORTED: &[&str] = &[
    "session.list",
    "session.snapshot",
    "conversation.sendMessage",
    "run.start",
    "run.cancel",
    "run.resume",
    "event.replay",
    "event.subscribe",
];

pub fn supported() -> Vec<Capability> {
    SUPPORTED
        .iter()
        .copied()
        .map(Capability::from)
        .collect()
}
