// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    agent::state::{RunState, RunStatus},
    error::AgentResult,
};

pub fn resume_status(status: RunStatus) -> AgentResult<RunState> {
    let mut state = RunState::new(status);
    if status == RunStatus::Interrupted {
        state.transition_to(RunStatus::Running)?;
    }
    Ok(state)
}
