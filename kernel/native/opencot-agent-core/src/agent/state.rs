// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::error::{AgentError, AgentResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Accepted,
    Running,
    WaitingTool,
    WaitingApproval,
    WaitingQuestion,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl RunStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Accepted => matches!(
                next,
                Self::Running | Self::Cancelled | Self::Failed | Self::Interrupted
            ),
            Self::Running => matches!(
                next,
                Self::WaitingTool
                    | Self::WaitingApproval
                    | Self::WaitingQuestion
                    | Self::Completed
                    | Self::Failed
                    | Self::Cancelled
                    | Self::Interrupted
            ),
            // A waiting state is not terminal. A tool that suspends for a human
            // goes `waiting_tool -> waiting_approval` here: the runner marks the
            // call in flight, and only the broker knows afterwards that it wants
            // an answer. `completed` is deliberately absent — a suspended wait
            // ends by resuming, failing or being cancelled, never by finishing
            // on the spot.
            Self::WaitingTool | Self::WaitingApproval | Self::WaitingQuestion => matches!(
                next,
                Self::Running
                    | Self::WaitingApproval
                    | Self::WaitingQuestion
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Interrupted
            ),
            Self::Interrupted => matches!(next, Self::Running | Self::Cancelled | Self::Failed),
            Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunState {
    status: RunStatus,
}

impl RunState {
    pub const fn new(status: RunStatus) -> Self {
        Self { status }
    }
    pub const fn status(self) -> RunStatus {
        self.status
    }

    pub fn transition_to(&mut self, next: RunStatus) -> AgentResult<()> {
        if self.status.can_transition_to(next) {
            self.status = next;
            Ok(())
        } else {
            Err(AgentError::InvalidTransition {
                from: self.status,
                to: next,
            })
        }
    }
}
