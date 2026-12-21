// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::agent::state::{RunState, RunStatus};
use crate::error::AgentResult;

pub fn apply_transition(state: &mut RunState, next: RunStatus) -> AgentResult<()> {
    state.transition_to(next)
}
