// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::ids::{EventId, RunId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCheckpoint {
    pub run_id: RunId,
    pub last_event_id: EventId,
    pub last_session_seq: u64,
    pub state_json: Value,
}

impl RunCheckpoint {
    pub fn new(
        run_id: RunId,
        last_event_id: EventId,
        last_session_seq: u64,
        state_json: Value,
    ) -> Self {
        Self {
            run_id,
            last_event_id,
            last_session_seq,
            state_json,
        }
    }
}
