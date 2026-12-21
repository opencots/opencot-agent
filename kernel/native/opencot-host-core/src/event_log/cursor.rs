// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCursor(pub u64);

impl SessionCursor {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn from_i64(value: i64) -> Result<Self> {
        u64::try_from(value)
            .map(Self)
            .map_err(|_| anyhow!("event cursor must be non-negative"))
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}
