// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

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
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Running => "running",
            Self::WaitingTool => "waiting_tool",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingQuestion => "waiting_question",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "accepted" => Ok(Self::Accepted),
            "running" => Ok(Self::Running),
            "waiting_tool" => Ok(Self::WaitingTool),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "waiting_question" => Ok(Self::WaitingQuestion),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "interrupted" => Ok(Self::Interrupted),
            other => Err(anyhow!("unknown run status: {other}")),
        }
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub fn validate_transition(current: RunStatus, next: RunStatus) -> Result<()> {
    let allowed = match current {
        RunStatus::Accepted => matches!(next, RunStatus::Running | RunStatus::Cancelled),
        RunStatus::Running => matches!(
            next,
            RunStatus::WaitingTool
                | RunStatus::WaitingApproval
                | RunStatus::WaitingQuestion
                | RunStatus::Completed
                | RunStatus::Failed
                | RunStatus::Cancelled
                | RunStatus::Interrupted
        ),
        // A waiting state is not terminal: the same things that can happen to a
        // running run can happen to it. In particular a tool that suspends for
        // approval goes `waiting_tool -> waiting_approval` (the runner marks the
        // tool as in-flight before invoking it, and only then learns that the
        // broker wants a human), and a wait that ends badly must be recordable
        // as `failed` rather than leaving a run that nothing can move again.
        // `completed` is deliberately absent — a suspended wait ends by
        // resuming, failing or being cancelled, never by finishing on the spot.
        RunStatus::WaitingTool | RunStatus::WaitingApproval | RunStatus::WaitingQuestion => {
            matches!(
                next,
                RunStatus::Running
                    | RunStatus::WaitingApproval
                    | RunStatus::WaitingQuestion
                    | RunStatus::Failed
                    | RunStatus::Cancelled
                    | RunStatus::Interrupted
            )
        }
        RunStatus::Interrupted => matches!(next, RunStatus::Running | RunStatus::Cancelled),
        RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(anyhow!("INVALID_RUN_TRANSITION: {current} -> {next}"))
    }
}
