// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The crew domain model: projections, folds and the member-execution port.
//!
//! The protocol DTOs in `opencot_protocol::crews` stay the **wire** shape. This
//! module is the host's own vocabulary over them, and it exists so the three
//! places that must agree — the repository, the runner and recovery — share one
//! definition of "what the log says".
//!
//! Three rules are structural here rather than in comments:
//!
//! 1. **The fold is the only state.** [`project_crew_events`] takes a log and
//!    returns a [`CrewRunProjection`]. Nothing reads a status column, because
//!    there is no status column: a run that crashed mid-step is rebuilt by
//!    folding its events, and a step that was `running` when the process died is
//!    still `running` in the fold because nothing ever settled it.
//! 2. **A settled step is never executed again.** [`SETTLED_STEP_STATUSES`] and
//!    [`CrewRunProjection::next_unsettled`] are what make "retry resumes from the
//!    last unsetttled step" precise, and they are the only place a step's
//!    schedulability is decided.
//! 3. **A member is a reference.** [`CrewMemberExecutor`] receives the member as
//!    the protocol defined it — an agent id, a package id + version pin,
//!    or an endpoint id — plus the pinned run snapshot. An executor cannot read
//!    the ambient catalog, so an expert upgrade cannot change a historical run
//!    even by accident.

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use opencot_protocol::crews::{
    can_transition_crew_run, CrewArtifactRef, CrewEdge, CrewMember, CrewMemberKind,
    CrewMemberPermission, CrewOrchestration, CrewRun, CrewRunConfigurationSnapshot,
    CrewRunHandoff, CrewRunResumePoint, CrewRunStatus, CrewRunStep, CrewRunStepStatus,
};
use opencot_protocol::events::{CrewEvent, CrewEventSource, CrewEventType};
use opencot_protocol::ids::{CrewRunId, CrewStepId, SessionId};
use serde::{Deserialize, Serialize};

/// Step statuses that need no further execution.
///
/// `handoff` counts as settled: a member that handed its output to the next
/// member did its work, and re-running it on a retry would redo a completed
/// step. `failed` does *not* — that is what makes a failure retryable.
/// Mirrors the TS `SETTLED_CREW_STEP_STATUSES`.
pub const SETTLED_STEP_STATUSES: [CrewRunStepStatus; 4] = [
    CrewRunStepStatus::Completed,
    CrewRunStepStatus::Handoff,
    CrewRunStepStatus::Skipped,
    CrewRunStepStatus::Cancelled,
];

pub fn is_settled(status: CrewRunStepStatus) -> bool {
    SETTLED_STEP_STATUSES.contains(&status)
}

/// A capability an executor cannot honour, reported rather than emulated.
///
/// A remote agent that cannot take a persona, filter tools or expose a
/// workspace must say so; a locally emulated stand-in would be a lie the UI
/// cannot detect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewUnsupportedOperation {
    pub capability: String,
    pub reason: String,
    /// `remote` | `policy` | `member`, matching the TS union.
    pub origin: String,
}

impl CrewUnsupportedOperation {
    pub fn remote(capability: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            capability: capability.into(),
            reason: reason.into(),
            origin: "remote".into(),
        }
    }
}

/// What one member produced for one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewMemberExecutionOutcome {
    pub status: CrewStepOutcomeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Summaries only. Raw tool traffic and credentials never cross the port.
    #[serde(default)]
    pub tool_call_summaries: Vec<String>,
    #[serde(default)]
    pub artifact_refs: Vec<CrewArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<CrewHandoffRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported: Vec<CrewUnsupportedOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CrewMemberExecutionOutcome {
    pub fn completed(output: impl Into<String>) -> Self {
        Self {
            status: CrewStepOutcomeStatus::Completed,
            output: Some(output.into()),
            tool_call_summaries: Vec::new(),
            artifact_refs: Vec::new(),
            handoff: None,
            unsupported: Vec::new(),
            error: None,
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            status: CrewStepOutcomeStatus::Failed,
            output: None,
            tool_call_summaries: Vec::new(),
            artifact_refs: Vec::new(),
            handoff: None,
            unsupported: Vec::new(),
            error: Some(error.into()),
        }
    }

    /// A refusal that names what is missing. Never a stand-in execution.
    pub fn unsupported(operation: CrewUnsupportedOperation, error: impl Into<String>) -> Self {
        Self {
            status: CrewStepOutcomeStatus::Failed,
            output: None,
            tool_call_summaries: Vec::new(),
            artifact_refs: Vec::new(),
            handoff: None,
            unsupported: vec![operation],
            error: Some(error.into()),
        }
    }

    pub fn with_handoff(mut self, handoff: CrewHandoffRequest) -> Self {
        self.handoff = Some(handoff);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewStepOutcomeStatus {
    Completed,
    Failed,
    Skipped,
    Cancelled,
    Handoff,
}

impl CrewStepOutcomeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
            Self::Handoff => "handoff",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "skipped" => Ok(Self::Skipped),
            "cancelled" => Ok(Self::Cancelled),
            "handoff" => Ok(Self::Handoff),
            other => Err(anyhow!("unknown crew step outcome status: {other}")),
        }
    }
}

/// Where a member hands its output to the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewHandoffRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
    pub to_member_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Everything an executor is allowed to know about the step it is running.
///
/// Deliberately closed: the pinned snapshot, the member reference, the resolved
/// input and the attempt number. There is no handle to the installed catalog, so
/// an executor physically cannot pick up a newer expert version than the run
/// pinned.
#[derive(Debug, Clone)]
pub struct CrewMemberExecutionContext {
    pub run_id: CrewRunId,
    pub step_id: CrewStepId,
    pub member: CrewMember,
    pub input: String,
    pub policy: CrewMemberPermission,
    pub attempt: u32,
    /// The run's pinned configuration. Read-only by construction.
    pub snapshot: CrewRunConfigurationSnapshot,
    /// The durable session this member talks into, when it has one.
    pub session_id: Option<SessionId>,
    /// The model resolved for this member at capture time.
    pub model_id: Option<String>,
    /// For an expert member, the pinned version. Never a floating version.
    pub pinned_expert_version: Option<String>,
}

/// The port every member kind implements.
///
/// One trait, three implementations, and a `can_handle` that is the *only*
/// discriminator: an executor is never handed a member kind it did not declare.
/// That is what makes "local session, expert and A2A are distinct"
/// structural rather than a comment.
pub trait CrewMemberExecutor: Send + Sync {
    fn kind(&self) -> CrewMemberKind;

    fn can_handle(&self, kind: CrewMemberKind) -> bool {
        self.kind() == kind
    }

    fn execute(&self, context: &CrewMemberExecutionContext) -> Result<CrewMemberExecutionOutcome>;
}

/// The current state of a run, folded from its event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewRunProjection {
    pub run_id: CrewRunId,
    pub crew_id: String,
    pub status: Option<CrewRunStatus>,
    /// Present as soon as the `run-queued` event has been read.
    pub configuration_snapshot: Option<CrewRunConfigurationSnapshot>,
    pub steps: Vec<CrewRunStep>,
    pub handoffs: Vec<CrewRunHandoff>,
    pub artifact_refs: Vec<CrewArtifactRef>,
    pub resume_point: Option<CrewRunResumePoint>,
    pub error: Option<String>,
    pub created_at: Option<i64>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    /// Unsupported capabilities members reported, with the step that reported
    /// them. Surfaced so a UI can render "this crew cannot do X" instead of
    /// guessing.
    pub unsupported: Vec<(CrewStepId, CrewUnsupportedOperation)>,
    /// Step id → attempts started. Bounded by retrying, not by member count.
    pub attempts: BTreeMap<CrewStepId, u32>,
    /// Every `(from, to)` run-status pair the log actually asserts. Recovery and
    /// the test suite walk this to prove no illegal transition was ever written.
    pub status_transitions: Vec<(Option<CrewRunStatus>, CrewRunStatus)>,
    /// Whether a terminal event has landed. Nothing may follow it.
    pub terminal: bool,
}

impl Default for CrewRunProjection {
    fn default() -> Self {
        Self {
            run_id: CrewRunId::new(""),
            crew_id: String::new(),
            status: None,
            configuration_snapshot: None,
            steps: Vec::new(),
            handoffs: Vec::new(),
            artifact_refs: Vec::new(),
            resume_point: None,
            error: None,
            created_at: None,
            started_at: None,
            finished_at: None,
            unsupported: Vec::new(),
            attempts: BTreeMap::new(),
            status_transitions: Vec::new(),
            terminal: false,
        }
    }
}

impl CrewRunProjection {
    /// The step a paused, failed or interrupted run resumes at: the first step in
    /// order that is not settled. Derived from the fold, never stored, so it
    /// always matches the steps the log actually describes.
    pub fn next_unsettled(&self, from_order: u32) -> Option<&CrewRunStep> {
        self.steps
            .iter()
            .filter(|step| step.order >= from_order && !is_settled(step.status))
            .min_by_key(|step| step.order)
    }

    pub fn resume_point(&self) -> Option<CrewRunResumePoint> {
        let step = self.next_unsettled(0)?;
        Some(CrewRunResumePoint {
            step_id: step.id.clone(),
            member_id: step.member_id.clone(),
            order: step.order,
            completed_handoff_ids: self.handoffs.iter().map(|handoff| handoff.id.clone()).collect(),
        })
    }

    pub fn step(&self, step_id: &CrewStepId) -> Option<&CrewRunStep> {
        self.steps.iter().find(|step| &step.id == step_id)
    }

    pub fn member(&self, member_id: &str) -> Option<&CrewMember> {
        self.configuration_snapshot
            .as_ref()?
            .crew_definition
            .members
            .iter()
            .find(|member| member.member_id() == member_id)
    }

    /// Permission for a member, deny-by-default.
    ///
    /// A member the snapshot says nothing about gets an empty allow list, which
    /// is a refusal rather than a gap: an unresolvable policy cannot widen access.
    pub fn permission_for(&self, member_id: &str) -> CrewMemberPermission {
        self.configuration_snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .effective_permissions
                    .iter()
                    .find(|permission| permission.member_id == member_id)
            })
            .cloned()
            .unwrap_or_else(|| CrewMemberPermission {
                member_id: member_id.to_string(),
                tool_names: Vec::new(),
                effects: BTreeMap::new(),
                sources: vec!["host-core:no-resolved-policy".into()],
            })
    }

    /// The wire `CrewRun`. Lossless by construction: the projection holds the
    /// protocol's own step and handoff types.
    pub fn to_run(&self) -> Result<CrewRun> {
        let run_id = self.run_id.clone();
        let crew_id = self.crew_id.clone();
        let status = self
            .status
            .ok_or_else(|| anyhow!("crew run {run_id} was never queued"))?;
        let snapshot = self
            .configuration_snapshot
            .clone()
            .ok_or_else(|| anyhow!("crew run {run_id} has no configuration snapshot"))?;
        let created_at = self
            .created_at
            .ok_or_else(|| anyhow!("crew run {run_id} has no creation time"))?;
        Ok(CrewRun {
            id: run_id,
            crew_id: opencot_protocol::ids::CrewId::new(&crew_id),
            status,
            configuration_snapshot: snapshot,
            steps: self.steps.clone(),
            handoffs: self.handoffs.clone(),
            artifact_refs: self.artifact_refs.clone(),
            resume_point: self.resume_point.clone(),
            error: self.error.clone(),
            created_at,
            started_at: self.started_at,
            finished_at: self.finished_at,
        })
    }
}

/// The wire name of a run status.
///
/// `CrewRunStatus` has no `Display`, and the protocol crate is not mine to
/// change, so every message and log line in the crew modules goes through here.
pub fn status_name(status: CrewRunStatus) -> &'static str {
    match status {
        CrewRunStatus::Queued => "queued",
        CrewRunStatus::Running => "running",
        CrewRunStatus::WaitingApproval => "waiting_approval",
        CrewRunStatus::Paused => "paused",
        CrewRunStatus::Completed => "completed",
        CrewRunStatus::Failed => "failed",
        CrewRunStatus::Cancelled => "cancelled",
    }
}

/// Fold one run's events into its current state.
///
/// Pure and order-dependent but not stateful: the same log always folds to the
/// same projection, which is the whole recovery mechanism. An event belonging to
/// another run is skipped rather than misapplied.
pub fn project_crew_events(run_id: &CrewRunId, events: &[CrewEvent]) -> CrewRunProjection {
    let mut projection = CrewRunProjection {
        run_id: run_id.clone(),
        ..CrewRunProjection::default()
    };
    for event in events {
        if &event.run_id != run_id {
            continue;
        }
        apply_crew_event(&mut projection, event);
    }
    projection
}

fn apply_crew_event(projection: &mut CrewRunProjection, event: &CrewEvent) {
    // A terminal event ends the log. Anything after it is a producer bug, and
    // applying it would resurrect a run the table says is over.
    if projection.terminal {
        return;
    }
    let payload = event.payload.clone().unwrap_or(serde_json::Value::Null);
    match event.event_type {
        CrewEventType::RunQueued => {
            // The wire shape is `{ run: {...} }`, the same one the TS
            // `crew-event-store` writes, so both projections read one event.
            let body = payload
                .get("run")
                .cloned()
                .unwrap_or_else(|| payload.clone());
            let Some(queued) = read_payload::<RunQueuedPayload>(&body) else {
                return;
            };
            projection.crew_id = queued.crew_id.clone();
            projection.configuration_snapshot = Some(queued.configuration_snapshot);
            projection.steps = queued.steps;
            projection.created_at = Some(queued.created_at);
            set_status(projection, CrewRunStatus::Queued);
        }
        CrewEventType::RunStarted => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Running);
            if projection.started_at.is_none() {
                projection.started_at = Some(event.timestamp);
            }
        }
        CrewEventType::RunResumed => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Running);
            projection.resume_point = read_resume_point(&payload);
        }
        CrewEventType::RunPaused => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Paused);
            projection.error = read_string(&payload, "error");
            projection.resume_point = read_resume_point(&payload);
        }
        CrewEventType::RunCompleted => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Completed);
            projection.finished_at = Some(event.timestamp);
            projection.resume_point = None;
        }
        CrewEventType::RunFailed => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Failed);
            projection.error = read_string(&payload, "error");
            projection.finished_at = Some(event.timestamp);
            projection.resume_point = read_resume_point(&payload);
        }
        CrewEventType::RunCancelled => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::Cancelled);
            projection.error = read_string(&payload, "reason");
            projection.finished_at = Some(event.timestamp);
            projection.resume_point = None;
        }
        CrewEventType::StepStarted => {
            let Some(step_id) = event.step_id.clone() else {
                return;
            };
            let input_summary = read_string(&payload, "inputSummary");
            *projection.attempts.entry(step_id.clone()).or_insert(0) += 1;
            upsert_step(
                projection,
                move |step| {
                    step.status = CrewRunStepStatus::Running;
                    if let Some(summary) = input_summary {
                        step.input_summary = Some(summary);
                    }
                    if step.started_at.is_none() {
                        step.started_at = Some(event.timestamp);
                    }
                },
                &step_id,
            );
        }
        CrewEventType::StepCompleted => {
            let Some(step_id) = event.step_id.clone() else {
                return;
            };
            let status = read_string(&payload, "status")
                .and_then(|value| CrewStepOutcomeStatus::parse(&value).ok())
                .unwrap_or(CrewStepOutcomeStatus::Completed);
            let artifacts = read_artifacts(&payload, "artifactRefs");
            let status = match status {
                CrewStepOutcomeStatus::Skipped => CrewRunStepStatus::Skipped,
                CrewStepOutcomeStatus::Handoff => CrewRunStepStatus::Completed,
                _ => CrewRunStepStatus::Completed,
            };
            let output = read_string(&payload, "output");
            let summaries = read_string_array(&payload, "toolCallSummaries");
            let artifacts_for_step = artifacts.clone();
            upsert_step(
                projection,
                move |step| {
                    step.status = status;
                    if let Some(output) = output.clone() {
                        step.output = Some(output);
                    }
                    if !summaries.is_empty() {
                        step.tool_call_summaries = summaries.clone();
                    }
                    if !artifacts_for_step.is_empty() {
                        step.artifact_refs
                            .extend(artifacts_for_step.iter().cloned());
                    }
                    if step.started_at.is_none() {
                        step.started_at = Some(event.timestamp);
                    }
                    step.finished_at = Some(event.timestamp);
                },
                &step_id,
            );
            for operation in read_unsupported(&payload) {
                projection.unsupported.push((step_id.clone(), operation));
            }
            for artifact in artifacts {
                if !projection
                    .artifact_refs
                    .iter()
                    .any(|existing| existing.artifact_id == artifact.artifact_id)
                {
                    projection.artifact_refs.push(artifact);
                }
            }
        }
        CrewEventType::StepFailed => {
            let Some(step_id) = event.step_id.clone() else {
                return;
            };
            // The event union has no step-cancelled type, so a cancelled step
            // rides in the failure event with an explicit status.
            let status = match read_string(&payload, "status")
                .as_deref()
                .and_then(|value| CrewStepOutcomeStatus::parse(value).ok())
            {
                Some(CrewStepOutcomeStatus::Cancelled) => CrewRunStepStatus::Cancelled,
                Some(CrewStepOutcomeStatus::Skipped) => CrewRunStepStatus::Skipped,
                _ => CrewRunStepStatus::Failed,
            };
            let error = read_string(&payload, "error");
            let output = read_string(&payload, "output");
            upsert_step(projection, move |step| {
                step.status = status;
                if let Some(error) = error.clone() {
                    step.error = Some(error);
                }
                if let Some(output) = output.clone() {
                    step.output = Some(output);
                }
                step.finished_at = Some(event.timestamp);
            }, &step_id);
            for operation in read_unsupported(&payload) {
                projection.unsupported.push((step_id.clone(), operation));
            }
        }
        CrewEventType::Handoff => {
            let (Some(from_step_id), Some(to_step_id)) = (
                read_string(&payload, "fromStepId").map(CrewStepId::new),
                read_string(&payload, "toStepId").map(CrewStepId::new),
            ) else {
                return;
            };
            let handoff = CrewRunHandoff {
                id: read_string(&payload, "id").unwrap_or_default(),
                from_step_id: from_step_id.clone(),
                to_step_id,
                edge_id: read_string(&payload, "edgeId"),
                summary: read_string(&payload, "summary"),
                at: event.timestamp,
            };
            if !projection
                .handoffs
                .iter()
                .any(|existing| existing.id == handoff.id)
            {
                projection.handoffs.push(handoff);
            }
            // The last thing that happened to the from-step was a handoff, so
            // that is the status it keeps -- and `handoff` is settled, which is
            // what stops a retry from re-executing a completed step.
            upsert_step(
                projection,
                |step| step.status = CrewRunStepStatus::Handoff,
                &from_step_id,
            );
        }
        CrewEventType::ArtifactProduced => {
            for artifact in read_artifacts(&payload, "artifacts") {
                if !projection
                    .artifact_refs
                    .iter()
                    .any(|existing| existing.artifact_id == artifact.artifact_id)
                {
                    projection.artifact_refs.push(artifact);
                }
            }
        }
        CrewEventType::ApprovalRequested => {
            if projection.status.is_none() {
                return;
            }
            set_status(projection, CrewRunStatus::WaitingApproval);
        }
        CrewEventType::SafetyDecision => {
            // The gate's verdict stays on the event; a blocked verdict withdraws
            // the step's artifacts from the projection so a consumer can never
            // render one the host refused.
            let allows = payload
                .get("allowsArtifact")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if allows {
                return;
            }
            if let Some(step_id) = event.step_id.clone() {
                if let Some(step) = projection.steps.iter_mut().find(|step| step.id == step_id) {
                    step.artifact_refs.clear();
                }
                projection
                    .artifact_refs
                    .retain(|artifact| artifact.source_member_id.as_deref()
                        != event.member_id.as_deref());
            }
        }
    }
}

/// Record a status change, refusing an illegal one.
///
/// The refusal is the point: a log that already contains an illegal transition is
/// corrupt, and the honest response is to stop rather than keep folding a state
/// the transition table forbids. Legal transitions are also recorded so a caller
/// can audit the whole log afterwards.
fn set_status(projection: &mut CrewRunProjection, next: CrewRunStatus) {
    let previous = projection.status;
    if previous.is_some() && !can_transition_crew_run(previous.expect("checked"), next) {
        return;
    }
    projection
        .status_transitions
        .push((previous, next));
    projection.status = Some(next);
    if next.is_terminal() {
        projection.terminal = true;
    }
}

/// Insert or update the step `step_id` names, or do nothing if the run has no
/// such step. An event for an unknown step is ignored rather than invented into
/// a step the roster never declared.
fn upsert_step<F>(projection: &mut CrewRunProjection, apply: F, step_id: &CrewStepId)
where
    F: FnOnce(&mut CrewRunStep),
{
    if let Some(step) = projection.steps.iter_mut().find(|step| &step.id == step_id) {
        apply(step);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunQueuedPayload {
    crew_id: String,
    configuration_snapshot: CrewRunConfigurationSnapshot,
    steps: Vec<CrewRunStep>,
    created_at: i64,
}

fn read_payload<T: for<'de> Deserialize<'de>>(payload: &serde_json::Value) -> Option<T> {
    serde_json::from_value(payload.clone()).ok()
}

fn read_string(payload: &serde_json::Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn read_string_array(payload: &serde_json::Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn read_artifacts(payload: &serde_json::Value, key: &str) -> Vec<CrewArtifactRef> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| serde_json::from_value(value.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn read_unsupported(payload: &serde_json::Value) -> Vec<CrewUnsupportedOperation> {
    payload
        .get("unsupported")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| serde_json::from_value(value.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn read_resume_point(payload: &serde_json::Value) -> Option<CrewRunResumePoint> {
    serde_json::from_value(payload.get("resumePoint")?.clone()).ok()
}

/// The event source a member kind reports under. One member kind, one source, so
/// a consumer can attribute an event without inspecting the payload.
pub fn source_for(kind: CrewMemberKind) -> CrewEventSource {
    match kind {
        CrewMemberKind::Agent => CrewEventSource::Local,
        CrewMemberKind::Expert => CrewEventSource::Expert,
        CrewMemberKind::A2A => CrewEventSource::A2A,
    }
}

/// Original input plus what every settled prior step produced.
pub fn build_step_input(projection: &CrewRunProjection, step: &CrewRunStep) -> String {
    let input = projection
        .configuration_snapshot
        .as_ref()
        .map(|snapshot| snapshot.input.clone())
        .unwrap_or_default();
    let mut prior: Vec<&CrewRunStep> = projection
        .steps
        .iter()
        .filter(|candidate| {
            candidate.order < step.order && is_settled(candidate.status)
        })
        .collect();
    prior.sort_by_key(|candidate| candidate.order);
    let outputs: Vec<&str> = prior
        .iter()
        .filter_map(|candidate| candidate.output.as_deref())
        .collect();
    if outputs.is_empty() {
        return input;
    }
    let mut sections = vec![input];
    for candidate in prior {
        if let Some(output) = candidate.output.as_deref() {
            sections.push(format!("## {}\n{output}", candidate.member_id));
        }
    }
    sections.join("\n\n")
}

/// The edge that connects `from` to `to`, if the definition declares one.
pub fn edge_between<'a>(
    definition: &'a opencot_protocol::crews::CrewDefinition,
    from: &str,
    to: &str,
) -> Option<&'a CrewEdge> {
    definition
        .edges
        .iter()
        .find(|edge| edge.from_member_id == from && edge.to_member_id == to)
}

/// A run's orchestration is executable only if the host implements it.
///
/// A `parallel` or `hierarchical` crew is refused here, loudly and by name. The
/// spec's rule is 不静默模拟: the host must not quietly run such a crew as a
/// sequential one, because a caller that asked for parallel work and got a serial
/// chain has been lied to in the one way that is impossible to detect downstream.
pub fn ensure_supported_orchestration(orchestration: CrewOrchestration) -> Result<()> {
    if orchestration.is_enabled() {
        return Ok(());
    }
    Err(anyhow!(
        "UNSUPPORTED_ORCHESTRATION: the host executes {} crews only; {} is \
         retained in the DTO but this build cannot run it",
        orchestration_name(CrewOrchestration::Sequential),
        orchestration_name(orchestration)
    ))
}

/// The wire name of an orchestration mode.
pub fn orchestration_name(orchestration: CrewOrchestration) -> &'static str {
    match orchestration {
        CrewOrchestration::Sequential => "sequential",
        CrewOrchestration::Parallel => "parallel",
        CrewOrchestration::Hierarchical => "hierarchical",
    }
}
