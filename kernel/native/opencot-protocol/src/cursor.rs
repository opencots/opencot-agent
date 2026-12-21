// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::errors::{ProtocolError, ProtocolResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventCursor(u64);

impl EventCursor {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

impl TryFrom<i64> for EventCursor {
    type Error = ProtocolError;

    fn try_from(value: i64) -> ProtocolResult<Self> {
        u64::try_from(value)
            .map(Self::new)
            .map_err(|_| ProtocolError::invalid_request("event cursor must be non-negative"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayWindow {
    pub after_seq: i64,
    pub limit: u32,
}

impl ReplayWindow {
    pub fn validate(self) -> ProtocolResult<EventCursor> {
        let cursor = EventCursor::try_from(self.after_seq)?;
        if self.limit == 0 {
            return Err(ProtocolError::invalid_request(
                "replay limit must be greater than zero",
            ));
        }
        Ok(cursor)
    }
}
