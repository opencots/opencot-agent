// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Run-status transitions, delegated to the protocol's table.
//!
//! This module exists so nobody hand-rolls a status guard. The authority is
//! [`can_transition_crew_run`] and its [`CREW_RUN_TRANSITIONS`] table, which the
//! TypeScript twin in `crew-contract.ts` mirrors; the two are pinned by the same
//! twelve accepted pairs so they cannot drift.
//!
//! What this adds is the *loud* half: [`ensure_transition`] refuses an illegal
//! move with a message naming the run, so a caller cannot persist a status the
//! table forbids and discover it three steps later. A retry that lands on
//! `failed`, or a `cancelled → paused` "fix-up", fails here rather than
//! corrupting a log.

use anyhow::{anyhow, Result};
use crate::crew::model::status_name;
use opencot_protocol::crews::{
    can_transition_crew_run, CrewRunStatus, CREW_RUN_TRANSITIONS,
};
use opencot_protocol::events::CrewEventType;
use opencot_protocol::ids::CrewRunId;

/// The stable error code a caller can branch on, matching the TS `errorCode`
/// union. Kept as a string constant so the RPC surface and the runner cannot
/// drift from each other.
pub const ILLEGAL_TRANSITION: &str = "ILLEGAL_CREW_RUN_TRANSITION";

/// Refuse an illegal run-status move, loudly.
///
/// Called *before* anything is persisted. `None` means "the run has no status
/// yet", which is legal for exactly one target: `queued`. Every other status
/// requires a status to move from, so a caller cannot conjure a `running` run
/// out of nothing.
pub fn ensure_transition(
    run_id: &CrewRunId,
    from: Option<CrewRunStatus>,
    to: CrewRunStatus,
) -> Result<()> {
    match from {
        None if to == CrewRunStatus::Queued => Ok(()),
        None => Err(anyhow!(
            "{ILLEGAL_TRANSITION}: crew run {run_id} cannot become {} without a prior status",
            status_name(to)
        )),
        Some(from) if can_transition_crew_run(from, to) => Ok(()),
        Some(from) => Err(anyhow!(
            "{ILLEGAL_TRANSITION}: crew run {run_id} cannot move {} -> {}; the run is {}",
            status_name(from),
            status_name(to),
            status_note(from)
        )),
    }
}

/// Whether a move is legal. Reads the same table [`ensure_transition`] enforces.
pub fn allows(from: CrewRunStatus, to: CrewRunStatus) -> bool {
    can_transition_crew_run(from, to)
}

/// The event type a run-status change is announced with.
///
/// One table so a status can never move without the event that records it — the
/// pair is what makes the fold total.
pub fn event_type_for(from: CrewRunStatus, to: CrewRunStatus) -> Option<CrewEventType> {
    match (from, to) {
        (_, CrewRunStatus::Queued) => None,
        (CrewRunStatus::Queued, CrewRunStatus::Running) => Some(CrewEventType::RunStarted),
        (CrewRunStatus::Paused, CrewRunStatus::Running) => Some(CrewEventType::RunResumed),
        (CrewRunStatus::WaitingApproval, CrewRunStatus::Running) => {
            Some(CrewEventType::RunResumed)
        }
        (_, CrewRunStatus::Running) => Some(CrewEventType::RunStarted),
        (_, CrewRunStatus::WaitingApproval) => Some(CrewEventType::ApprovalRequested),
        (_, CrewRunStatus::Paused) => Some(CrewEventType::RunPaused),
        (_, CrewRunStatus::Completed) => Some(CrewEventType::RunCompleted),
        (_, CrewRunStatus::Failed) => Some(CrewEventType::RunFailed),
        (_, CrewRunStatus::Cancelled) => Some(CrewEventType::RunCancelled),
    }
}

fn status_note(status: CrewRunStatus) -> &'static str {
    match status {
        CrewRunStatus::Completed => "completed and cannot be re-run",
        CrewRunStatus::Failed => "failed, and `failed -> running` is illegal, so a retryable \
             failure must park the run in `paused` instead",
        CrewRunStatus::Cancelled => "cancelled and terminal",
        _ => "in a status that does not allow this move",
    }
}

/// The transition table, re-exported so a caller auditing a log reads the same
/// data the runner enforces.
pub fn transition_table() -> &'static [(CrewRunStatus, &'static [CrewRunStatus])] {
    CREW_RUN_TRANSITIONS
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::crews::CrewRunStatus::*;

    #[test]
    fn refuses_completed_back_to_running() {
        let run_id = CrewRunId::new("run-1");
        let error = ensure_transition(&run_id, Some(Completed), Running).unwrap_err();
        assert!(error.to_string().contains(ILLEGAL_TRANSITION), "{error}");
        assert!(error.to_string().contains("completed"), "{error}");
    }

    #[test]
    fn refuses_a_terminal_retry() {
        let run_id = CrewRunId::new("run-2");
        for terminal in CrewRunStatus::TERMINAL {
            for to in CrewRunStatus::ALL {
                assert!(ensure_transition(&run_id, Some(terminal), to).is_err());
            }
        }
    }

    #[test]
    fn only_queued_may_be_the_first_status_of_a_run() {
        let run_id = CrewRunId::new("run-3");
        assert!(ensure_transition(&run_id, None, Queued).is_ok());
        for to in CrewRunStatus::ALL.into_iter().filter(|status| *status != Queued) {
            let error = ensure_transition(&run_id, None, to).unwrap_err();
            assert!(error.to_string().contains(ILLEGAL_TRANSITION), "{error}");
        }
    }

    #[test]
    fn every_accepted_pair_has_an_event() {
        for (from, allowed) in transition_table() {
            for to in *allowed {
                assert!(
                    event_type_for(*from, *to).is_some(),
                    "{from:?} -> {to:?} has no event type"
                );
            }
        }
    }
}
