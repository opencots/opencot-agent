// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    errors::ProtocolResult,
    ids::{CrewRunId, CrewStepId, EventId, LaneId, OperationId, PluginGeneration, RunId, SessionId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EVENT_NOTIFICATION_METHOD: &str = "event.notification";

pub type EventPayload = Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventType {
    #[serde(rename = "run.accepted")]
    RunAccepted,
    #[serde(rename = "run.started")]
    RunStarted,
    #[serde(rename = "run.input")]
    RunInput,
    #[serde(rename = "run.completed")]
    RunCompleted,
    #[serde(rename = "run.failed")]
    RunFailed,
    #[serde(rename = "run.cancelled")]
    RunCancelled,
    #[serde(rename = "run.interrupted")]
    RunInterrupted,
    #[serde(rename = "assistant.delta")]
    AssistantDelta,
    #[serde(rename = "response.started")]
    ResponseStarted,
    #[serde(rename = "thinking.delta")]
    ThinkingDelta,
    #[serde(rename = "tool_call.started")]
    ToolCallStarted,
    #[serde(rename = "tool_call.delta")]
    ToolCallDelta,
    #[serde(rename = "tool_call.completed")]
    ToolCallCompleted,
    #[serde(rename = "response.completed")]
    ResponseCompleted,
    #[serde(rename = "response.failed")]
    ResponseFailed,
    #[serde(rename = "context.compacted")]
    ContextCompacted,
    #[serde(rename = "assistant.completed")]
    AssistantCompleted,
    #[serde(rename = "tool.requested")]
    ToolRequested,
    #[serde(rename = "tool.started")]
    ToolStarted,
    #[serde(rename = "tool.progress")]
    ToolProgress,
    #[serde(rename = "tool.completed")]
    ToolCompleted,
    #[serde(rename = "approval.requested")]
    ApprovalRequested,
    #[serde(rename = "approval.answered")]
    ApprovalAnswered,
    #[serde(rename = "question.requested")]
    QuestionRequested,
    #[serde(rename = "question.answered")]
    QuestionAnswered,
    #[serde(rename = "plugin.registered")]
    PluginRegistered,
    #[serde(rename = "plugin.disposed")]
    PluginDisposed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEnvelope {
    pub event_id: EventId,
    pub session_id: SessionId,
    pub run_id: RunId,
    pub lane_id: LaneId,
    pub operation_id: Option<OperationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<PluginGeneration>,
    pub session_seq: u64,
    #[serde(rename = "occurredAt")]
    pub occurred_at_ms: i64,
    #[serde(rename = "type")]
    pub event_type: EventType,
    pub payload: EventPayload,
}

impl EventEnvelope {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("eventId", &self.event_id)?;
        require_id("sessionId", &self.session_id)?;
        require_id("runId", &self.run_id)?;
        require_id("laneId", &self.lane_id)?;
        if let Some(operation_id) = &self.operation_id {
            require_id("operationId", operation_id)?;
        }
        if let Some(aggregate_id) = &self.aggregate_id {
            require_id("aggregateId", aggregate_id)?;
        }
        Ok(())
    }
}

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(crate::errors::ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Crew events — the unified envelope every crew member kind funnels into.
//
// A local session, an expert execution, an A2A bridge and the host itself all
// emit the *same* event shape here; there is no second event model for remote
// or expert traffic. `source` records which of the four produced it, and
// `sequence` is monotonic **per run**: replay and de-duplication are keyed on
// it, so a consumer that already applied `sequence = n` drops any redelivery.
//
// The wire strings are the TS `CrewEventType` / `CrewEventSource` unions from
// `crew-contract.ts`, which are kebab-case — hence the explicit per-variant
// renames, the same convention `EventType` above uses.
// ---------------------------------------------------------------------------

/// Where a crew event came from. A2A events are semantic, never raw remote
/// frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CrewEventSource {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "expert")]
    Expert,
    #[serde(rename = "a2a")]
    A2A,
    #[serde(rename = "system")]
    System,
}

impl CrewEventSource {
    pub const ALL: [Self; 4] = [Self::Local, Self::Expert, Self::A2A, Self::System];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CrewEventType {
    #[serde(rename = "run-queued")]
    RunQueued,
    #[serde(rename = "run-started")]
    RunStarted,
    #[serde(rename = "step-started")]
    StepStarted,
    #[serde(rename = "step-completed")]
    StepCompleted,
    #[serde(rename = "step-failed")]
    StepFailed,
    #[serde(rename = "handoff")]
    Handoff,
    #[serde(rename = "run-completed")]
    RunCompleted,
    #[serde(rename = "run-failed")]
    RunFailed,
    #[serde(rename = "run-paused")]
    RunPaused,
    #[serde(rename = "run-resumed")]
    RunResumed,
    #[serde(rename = "run-cancelled")]
    RunCancelled,
    #[serde(rename = "approval-requested")]
    ApprovalRequested,
    #[serde(rename = "artifact-produced")]
    ArtifactProduced,
    #[serde(rename = "safety-decision")]
    SafetyDecision,
}

impl CrewEventType {
    pub const ALL: [Self; 14] = [
        Self::RunQueued,
        Self::RunStarted,
        Self::StepStarted,
        Self::StepCompleted,
        Self::StepFailed,
        Self::Handoff,
        Self::RunCompleted,
        Self::RunFailed,
        Self::RunPaused,
        Self::RunResumed,
        Self::RunCancelled,
        Self::ApprovalRequested,
        Self::ArtifactProduced,
        Self::SafetyDecision,
    ];

    /// Terminal event types: once one of these lands, the run is over and no
    /// further event may follow it.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::RunCompleted | Self::RunFailed | Self::RunCancelled
        )
    }
}

/// The single event shape every member kind funnels into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewEvent {
    pub run_id: CrewRunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<CrewStepId>,
    /// Crew member id. A plain string, matching `CrewMember.memberId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    /// Monotonic within a run, starting at 1.
    pub sequence: u64,
    /// Epoch millis.
    pub timestamp: i64,
    pub source: CrewEventSource,
    #[serde(rename = "type")]
    pub event_type: CrewEventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl CrewEvent {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("runId", &self.run_id)?;
        if self.sequence == 0 {
            return Err(crate::errors::ProtocolError::invalid_request(
                "sequence must start at 1",
            ));
        }
        if let Some(step_id) = &self.step_id {
            require_id("stepId", step_id)?;
        }
        if let Some(member_id) = &self.member_id {
            require_id("memberId", member_id)?;
        }
        Ok(())
    }
}

/// Monotonicity check for a replayed slice of one run's events.
///
/// Returns the first out-of-order or duplicated sequence, if any. Kept as a
/// free function so the host can validate a replayed page without collecting
/// the whole run into memory.
pub fn first_crew_event_sequence_break(events: &[CrewEvent]) -> Option<(usize, u64, u64)> {
    let mut previous = 0u64;
    for (index, event) in events.iter().enumerate() {
        if event.sequence <= previous {
            return Some((index, previous, event.sequence));
        }
        previous = event.sequence;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(sequence: u64, event_type: CrewEventType) -> CrewEvent {
        CrewEvent {
            run_id: CrewRunId::new("run-1"),
            step_id: Some(CrewStepId::new("step-1")),
            member_id: Some("m-lead".into()),
            sequence,
            timestamp: 1_700_000_000_000,
            source: CrewEventSource::Local,
            event_type,
            payload: None,
        }
    }

    #[test]
    fn event_type_uses_the_ts_kebab_wire_strings() {
        assert_eq!(
            serde_json::to_string(&CrewEventType::RunQueued).unwrap(),
            "\"run-queued\""
        );
        assert_eq!(
            serde_json::to_string(&CrewEventType::ArtifactProduced).unwrap(),
            "\"artifact-produced\""
        );
        assert_eq!(
            serde_json::to_string(&CrewEventSource::A2A).unwrap(),
            "\"a2a\""
        );
    }

    #[test]
    fn envelope_serializes_step_id_as_camel_case() {
        let json = serde_json::to_value(event(1, CrewEventType::RunStarted)).unwrap();
        assert_eq!(json["stepId"], "step-1");
        assert_eq!(json["runId"], "run-1");
        assert_eq!(json["memberId"], "m-lead");
        assert_eq!(json["type"], "run-started");
        // Optional fields stay absent rather than becoming explicit nulls.
        assert!(json.get("payload").is_none());
        assert_eq!(
            serde_json::from_value::<CrewEvent>(json).unwrap(),
            event(1, CrewEventType::RunStarted)
        );
    }

    #[test]
    fn sequence_zero_is_rejected() {
        assert!(event(0, CrewEventType::RunQueued).validate().is_err());
        assert!(event(1, CrewEventType::RunQueued).validate().is_ok());
    }

    #[test]
    fn replayed_sequences_must_strictly_increase() {
        let ordered = vec![
            event(1, CrewEventType::RunQueued),
            event(2, CrewEventType::RunStarted),
            event(3, CrewEventType::StepStarted),
        ];
        assert_eq!(first_crew_event_sequence_break(&ordered), None);
        let duplicated = vec![
            event(1, CrewEventType::RunQueued),
            event(1, CrewEventType::RunStarted),
        ];
        assert_eq!(first_crew_event_sequence_break(&duplicated), Some((1, 1, 1)));
    }
}
