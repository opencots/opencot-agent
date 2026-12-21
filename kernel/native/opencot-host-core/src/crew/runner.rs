// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The sequential crew state machine.
//!
//! ```text
//!                 ┌──────────── cancel ────────────► cancelled
//!                 │
//!  (create) ──► queued ──start──► running ──no step left──► completed
//!                              │  ▲  │
//!                       pause  │  │  └── step failed (retryable) ──► paused
//!                              ▼  │                                  │
//!                            paused ──────── resume / retry ─────────┘
//! ```
//!
//! Six decisions define this file, and each one is a place a caller could
//! plausibly have got it wrong:
//!
//!  1. **The log is the state.** [`drive`] re-projects from the log at the top
//!     of every iteration instead of carrying an in-memory copy. There is no
//!     second copy to fall out of sync, and a fresh [`CrewRunner`] over the same
//!     connection resumes a run a dead process abandoned.
//!  2. **Every status change goes through [`crate::crew::transitions`].** The
//!     event is appended only after the protocol's table agrees, so an illegal
//!     move throws instead of quietly corrupting the log.
//!  3. **A retryable failure parks in `paused`, not `failed`.** `failed` is
//!     terminal and `failed -> running` is illegal, so a failure recorded as
//!     `failed` would be unretryable by construction. This is the one asymmetry
//!     between the TS runner and a naive reading of the status enum, and it is
//!     load-bearing.
//!  4. **A handoff is durably appended before the next step starts.** The
//!     `handoff` event is committed as its own transaction, and the loop only
//!     picks the next step after that returns. A crash in between leaves the
//!     step unsettled, so recovery re-runs it rather than skipping past work that
//!     was never handed on.
//!  5. **Executors are a port, and an executor is told only what its step
//!     needs.** The context carries the pinned snapshot, never a handle to the
//!     installed catalog, so an expert upgrade cannot reach a historical run.
//!  6. **A2A is honest, not emulated.** [`A2AExecutor`] returns an
//!     `a2a-execution` unsupported outcome. A locally faked remote run would be
//!     indistinguishable from a real one at the UI, which is exactly the
//!     "不静默模拟" the spec forbids. Task 7 replaces it with the real bridge.
//!  7. **The broker enforces the step's permissions, this file does not.**
//!     [`crate::crew::policy`] resolves `digital-human ∩ crew ∩ expert ∩ task`
//!     once, at creation, and the resolved policies are *registered with the
//!     tool broker* for the run. Each step then opens and closes its own broker
//!     binding around the executor call, which is what makes "this member may
//!     use this tool" a check the broker performs on every invoke rather than a
//!     value the executor was trusted to honour.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Result};
use opencot_protocol::crews::{
    CrewDefinition, CrewMember, CrewMemberKind, CrewRun, CrewRunStatus,
};
use opencot_protocol::events::{CrewEvent, CrewEventSource, CrewEventType};
use opencot_protocol::ids::{CrewRunId, CrewStepId};
use opencot_protocol::ids::{CrewId, ExpertId, RemoteSessionId};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;

use crate::crew::model::{
    build_step_input, ensure_supported_orchestration, is_settled, source_for, status_name,
    CrewHandoffRequest, CrewMemberExecutionContext, CrewMemberExecutionOutcome,
    CrewMemberExecutor, CrewRunProjection, CrewStepOutcomeStatus, CrewUnsupportedOperation,
};
use crate::crew::policy::{
    self, CrewPolicyResolver, CrewSafetyContext, CrewSafetyGate, CrewSafetyVerdict,
    UndecidedSafetyGate, UnresolvedPolicyResolver,
};
use crate::crew::repository;
use crate::crew::transitions;
use crate::event_log::append::append_crew_event;
use crate::subagent::a2a::{self, A2AStateStore};
use opencot_protocol::a2a::{A2AEndpointHealth, A2ARemoteRunState, A2AStatus, A2AStopReasonKind};
use opencot_tool_broker::policy::CrewToolPolicy;

/// What a step failure does to the run.
///
/// `Paused` (the default) is the only value that keeps a failed step retryable:
/// `Failed` is terminal, so a run that reached it can never legally go back to
/// `running`. Use `Failed` when the failure is not worth retrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureMode {
    Paused,
    Failed,
}

/// The ambient facts a run's snapshot resolves, read once at creation.
pub trait CrewSnapshotResolver: Send + Sync {
    /// The version of `package_id` installed right now. Consulted only while
    /// building a snapshot; afterwards the run reads its own pin.
    fn installed_expert_version(&self, package_id: &str) -> Option<String>;
    /// The content hash of the layer document `package_id` would run, when the
    /// resolver can read it.
    ///
    /// A version is what the CREW file declared; a hash is the bytes on disk,
    /// and an expert layer has no version number to bump. Only a resolver with
    /// a workspace to read can answer, so the default is `None` — "nobody
    /// looked", which is a different fact from `Some("")`, a document whose
    /// content is empty. The runner records whichever it is and never fills the
    /// gap with a version, because a version is not a hash.
    fn installed_expert_content_hash(&self, _package_id: &str) -> Option<String> {
        None
    }
    /// The session's frozen composition, when it has one.
    fn session_model_id(&self, session_id: &str) -> Option<String>;
    /// The agent's configured model, from the `agents` row.
    fn agent_model_id(&self, agent_id: &str) -> Option<String>;
}

/// The resolver used when nothing else is wired: pins what the crew recorded and
/// invents nothing.
///
/// A member that already names a concrete version keeps it, which is the honest
/// default — the crew's own pin is a fact; "whatever is installed" is not. It
/// also records no content hash: this resolver has no workspace to read, so it
/// does not pretend to know which bytes a run will get.
pub struct RecordedPinResolver;

impl CrewSnapshotResolver for RecordedPinResolver {
    fn installed_expert_version(&self, _package_id: &str) -> Option<String> {
        None
    }

    fn session_model_id(&self, _session_id: &str) -> Option<String> {
        None
    }

    fn agent_model_id(&self, _agent_id: &str) -> Option<String> {
        None
    }
}

pub struct CrewRunner {
    executors: Vec<Arc<dyn CrewMemberExecutor>>,
    resolver: Arc<dyn CrewSnapshotResolver>,
    /// The four permission layers per member. The default resolves nothing, so
    /// every member stays deny-by-default rather than default-permissive.
    policies: Arc<dyn CrewPolicyResolver>,
    /// The content safety gate. The default withholds artifacts, because "no
    /// decision exists" is not a licence to finalise.
    safety: Arc<dyn CrewSafetyGate>,
    failure_mode: FailureMode,
    /// Runs with a `drive` in flight. The double-start guard.
    in_flight: Mutex<Vec<CrewRunId>>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    new_id: Box<dyn Fn() -> String + Send + Sync>,
}

impl Default for CrewRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl CrewRunner {
    pub fn new() -> Self {
        Self::with_executors(Vec::new())
    }

    pub fn with_executors(executors: Vec<Arc<dyn CrewMemberExecutor>>) -> Self {
        Self {
            executors,
            resolver: Arc::new(RecordedPinResolver),
            policies: Arc::new(UnresolvedPolicyResolver),
            safety: Arc::new(UndecidedSafetyGate),
            failure_mode: FailureMode::Paused,
            in_flight: Mutex::new(Vec::new()),
            now: Box::new(crate::now_ms),
            new_id: Box::new(new_crew_id),
        }
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn CrewSnapshotResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// Resolve each member's four permission layers. Consulted once, at
    /// [`CrewRunner::create_run`]; the run reads its own pinned result
    /// afterwards, so a later change to a policy cannot reach a live run.
    pub fn with_policy_resolver(mut self, policies: Arc<dyn CrewPolicyResolver>) -> Self {
        self.policies = policies;
        self
    }

    /// The content safety gate. Consulted once per step, before its artifacts
    /// are recorded.
    pub fn with_safety_gate(mut self, safety: Arc<dyn CrewSafetyGate>) -> Self {
        self.safety = safety;
        self
    }

    pub fn with_failure_mode(mut self, mode: FailureMode) -> Self {
        self.failure_mode = mode;
        self
    }

    pub fn with_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    pub fn with_id_factory(mut self, new_id: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.new_id = Box::new(new_id);
        self
    }

    /* ------------------------------------------------------------------ */
    /* Read side                                                          */
    /* ------------------------------------------------------------------ */

    /// The run as its event log describes it.
    pub fn get_run(&self, connection: &Connection, run_id: &CrewRunId) -> Result<Option<CrewRun>> {
        repository::load_run(connection, run_id)
    }

    /// The projection, which also carries attempts and unsupported capabilities.
    pub fn project(
        &self,
        connection: &Connection,
        run_id: &CrewRunId,
    ) -> Result<Option<CrewRunProjection>> {
        repository::project_run(connection, run_id)
    }

    pub fn events(
        &self,
        connection: &Connection,
        run_id: &CrewRunId,
        after_sequence: u64,
    ) -> Result<Vec<CrewEvent>> {
        repository::load_events(connection, run_id, after_sequence)
    }

    /* ------------------------------------------------------------------ */
    /* Creation                                                           */
    /* ------------------------------------------------------------------ */

    /// Create a run: resolve, pin, persist, queue.
    ///
    /// It does not start executing. Creating a run and spending a member's
    /// tokens are two different user actions, so execution begins only on
    /// [`start_run`].
    pub fn create_run(
        &self,
        connection: &mut Connection,
        definition: &CrewDefinition,
        input: &str,
        session_id: Option<&str>,
        model_id: Option<&str>,
        now: i64,
    ) -> Result<CrewRun> {
        // A crew the host cannot execute is refused here, before a run exists.
        // Downgrading `parallel` to `sequential` would hand the caller a
        // different execution than the one it asked for.
        ensure_supported_orchestration(definition.orchestration)
            .map_err(|error| anyhow!("{error}"))?;
        let report = repository::validate_for_execution(definition);
        if !report.valid {
            bail!("crew {} cannot run: {}", definition.id, report.problems.join("; "));
        }

        let run_id = CrewRunId::new((self.new_id)());
        let (snapshot, member_policies) =
            self.build_snapshot(definition, input, session_id, model_id, now)?;
        let steps = repository::build_steps(&run_id, definition)?;
        let run = CrewRun {
            id: run_id.clone(),
            crew_id: definition.id.clone(),
            status: CrewRunStatus::Queued,
            configuration_snapshot: snapshot,
            steps,
            handoffs: Vec::new(),
            artifact_refs: Vec::new(),
            resume_point: None,
            error: None,
            created_at: now,
            started_at: None,
            finished_at: None,
        };

        let transaction = connection.transaction()?;
        repository::persist_run_creation(&transaction, &run)?;
        transaction.commit()?;

        self.transition(connection, &run_id, None, CrewRunStatus::Queued, json!({
            "run": repository::run_queued_payload(&run),
        }))?;
        // The run's permissions are pinned and handed to the broker now, before
        // any step can start. A run whose policies are registered but whose
        // members the host could not resolve simply grants nothing: an
        // unresolved policy cannot widen access.
        policy::register_run(
            run_id.as_str(),
            definition.id.as_str(),
            member_policies,
            now,
        )?;
        Ok(run)
    }

    /// Build the immutable snapshot. Every ambient read happens here, once.
    ///
    /// Returns the snapshot plus the per-member policies the broker enforces.
    /// A member whose four layers did not resolve is absent from that map and
    /// keeps the deny-by-default record in `effective_permissions`, which is the
    /// one combination that cannot be mistaken for a grant.
    fn build_snapshot(
        &self,
        definition: &CrewDefinition,
        input: &str,
        session_id: Option<&str>,
        model_id: Option<&str>,
        captured_at: i64,
    ) -> Result<(
        opencot_protocol::crews::CrewRunConfigurationSnapshot,
        BTreeMap<String, CrewToolPolicy>,
    )> {
        let mut session_ids = BTreeMap::new();
        let mut model_ids = BTreeMap::new();
        let mut expert_versions = Vec::new();
        let mut effective_permissions = Vec::new();
        let mut member_policies = BTreeMap::new();

        for member in &definition.members {
            let member_id = member.member_id().to_string();
            match member {
                CrewMember::Agent { reference, .. } => {
                    // A member talks into its own durable session; the run's
                    // originating session is a fallback for the lead member only,
                    // so two agents never share a conversation by accident.
                    let resolved = reference
                        .session_id
                        .as_ref()
                        .map(|id| id.as_str().to_string())
                        .or_else(|| {
                            let is_lead = definition
                                .members
                                .iter()
                                .find(|candidate| candidate.member_id() == member_id)
                                .map(|candidate| candidate.is_lead())
                                .unwrap_or(false);
                            if is_lead {
                                session_id.map(str::to_string)
                            } else {
                                None
                            }
                        });
                    if let Some(session) = &resolved {
                        session_ids.insert(member_id.clone(), opencot_protocol::ids::SessionId::new(session));
                    }
                    let resolved_model = model_id
                        .map(str::to_string)
                        .or_else(|| {
                            resolved
                                .as_deref()
                                .and_then(|session| self.resolver.session_model_id(session))
                        })
                        .or_else(|| {
                            self.resolver.agent_model_id(reference.agent_id.as_str())
                        })
                        .unwrap_or_else(|| "default".to_string());
                    model_ids.insert(member_id.clone(), resolved_model);
                }
                CrewMember::Expert { reference, .. } => {
                    expert_versions.push(self.resolve_pinned_expert(reference)?);
                    model_ids.insert(
                        member_id.clone(),
                        model_id.map(str::to_string).unwrap_or_else(|| "default".into()),
                    );
                }
                CrewMember::A2A { .. } => {
                    model_ids.insert(
                        member_id.clone(),
                        model_id.map(str::to_string).unwrap_or_else(|| "default".into()),
                    );
                }
            }
            // The effective permission is the four-layer intersection the
            // broker enforces. When this host has resolved no layers at all the
            // member keeps the deny-by-default record — a refusal, not a gap.
            match self.policies.layers(member) {
                Some(layers) => {
                    let resolved = policy::resolve_crew_tool_policy(&layers);
                    effective_permissions.push(policy::to_crew_member_permission(
                        &member_id,
                        &resolved,
                        None,
                    ));
                    member_policies.insert(member_id, resolved);
                }
                None => effective_permissions
                    .push(opencot_protocol::crews::CrewMemberPermission {
                        member_id,
                        tool_names: Vec::new(),
                        effects: BTreeMap::new(),
                        sources: vec!["host-core:deny-by-default".into()],
                    }),
            }
        }

        Ok((
            opencot_protocol::crews::CrewRunConfigurationSnapshot {
                crew_id: definition.id.clone(),
                crew_definition: definition.clone(),
                session_ids,
                expert_versions,
                effective_permissions,
                model_ids,
                input: input.to_string(),
                captured_at,
            },
            member_policies,
        ))
    }

    /// The pin an expert member runs at, in priority order: the installed
    /// version, then the crew's own pin. A floating "latest" is refused outright
    /// — a run must be reproducible.
    ///
    /// The pin also records the layer's content hash when the resolver can read
    /// it. This runner has no workspace root of its own: the root a layer lives
    /// under arrives with the session a crew run was started from, and this
    /// snapshot builder is not given one. So a resolver that cannot look answers
    /// `None`, and the pin carries no hash — not the version dressed up as one,
    /// and not an empty string, which would claim a document with no content.
    fn resolve_pinned_expert(
        &self,
        reference: &opencot_protocol::crews::ExpertMemberRef,
    ) -> Result<opencot_protocol::agents::SessionExpertRef> {
        let installed = self
            .resolver
            .installed_expert_version(reference.package_id.as_str());
        let version = installed.unwrap_or_else(|| reference.package_version.as_str().to_string());
        let pinned = opencot_protocol::ids::ExpertVersionId::new(&version);
        if !pinned.is_valid_pin() {
            bail!(
                "crew run cannot pin a concrete expert version for {}: got \"{version}\"",
                reference.package_id
            );
        }
        let content_hash = self
            .resolver
            .installed_expert_content_hash(reference.package_id.as_str());
        Ok(
            opencot_protocol::agents::SessionExpertRef::new(
                reference.package_id.clone(),
                pinned,
            )
            .with_content_hash(content_hash),
        )
    }

    /* ------------------------------------------------------------------ */
    /* Control surface                                                    */
    /* ------------------------------------------------------------------ */

    /// `queued -> running`, then drive to completion or a pause.
    pub fn start_run(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
    ) -> Result<CrewRun> {
        let projection = self.require_run(connection, run_id)?;
        if projection.status == Some(CrewRunStatus::Running) {
            // A run left `running` by a dead process has no execution in flight
            // here, so it is adopted rather than transitioned: no status change,
            // no event, and the loop picks up at the first unsettled step.
            return self.drive(connection, run_id, 0);
        }
        let status = projection.status.ok_or_else(|| {
            anyhow!("crew run {run_id} was never queued")
        })?;
        if status != CrewRunStatus::Queued {
            bail!(
                "crew run {run_id} cannot start from {}",
                status_name(status)
            );
        }
        self.transition(connection, run_id, Some(status), CrewRunStatus::Running, json!({}))?;
        self.drive(connection, run_id, 0)
    }

    /// `paused -> running`, and the adoption path for an interrupted run.
    pub fn resume_run(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
    ) -> Result<CrewRun> {
        let projection = self.require_run(connection, run_id)?;
        let status = projection
            .status
            .ok_or_else(|| anyhow!("crew run {run_id} was never queued"))?;
        if status == CrewRunStatus::Running {
            return self.drive(connection, run_id, 0);
        }
        let resume_point = projection.resume_point();
        if status != CrewRunStatus::Paused {
            bail!(
                "crew run {run_id} cannot resume from {}",
                status_name(status)
            );
        }
        self.transition(
            connection,
            run_id,
            Some(status),
            CrewRunStatus::Running,
            json!({ "resumePoint": resume_point }),
        )?;
        let from_order = resume_point.map(|point| point.order).unwrap_or(0);
        self.drive(connection, run_id, from_order)
    }

    /// Cancel. Idempotent: cancelling an over run is a no-op, because a terminal
    /// status accepts no transition and there is nothing left to stop.
    pub fn cancel_run(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        reason: &str,
    ) -> Result<CrewRun> {
        let projection = self.require_run(connection, run_id)?;
        let status = projection
            .status
            .ok_or_else(|| anyhow!("crew run {run_id} was never queued"))?;
        if status.is_terminal() {
            return Ok(projection.to_run()?);
        }
        self.transition(
            connection,
            run_id,
            Some(status),
            CrewRunStatus::Cancelled,
            json!({ "reason": reason }),
        )?;
        self.require_run(connection, run_id)?.to_run()
    }

    /// `running -> paused` at a step boundary, with the resume point recorded.
    pub fn pause_run(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
    ) -> Result<CrewRun> {
        let projection = self.require_run(connection, run_id)?;
        let status = projection
            .status
            .ok_or_else(|| anyhow!("crew run {run_id} was never queued"))?;
        if status == CrewRunStatus::Paused {
            return Ok(projection.to_run()?);
        }
        let resume_point = projection.resume_point();
        transitions::ensure_transition(run_id, Some(status), CrewRunStatus::Paused)?;
        self.transition(
            connection,
            run_id,
            Some(status),
            CrewRunStatus::Paused,
            json!({ "resumePoint": resume_point }),
        )?;
        self.require_run(connection, run_id)?.to_run()
    }

    /// Re-run one step from the last successful handoff.
    ///
    /// Steps before the target that are already settled are skipped by
    /// [`CrewRunProjection::next_unsettled`], so their executors are never
    /// dispatched again and their handoffs are not re-emitted. A settled target
    /// is refused: retrying a completed step is not a resume.
    pub fn retry_step(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        step_id: &CrewStepId,
    ) -> Result<CrewRun> {
        let projection = self.require_run(connection, run_id)?;
        let status = projection
            .status
            .ok_or_else(|| anyhow!("crew run {run_id} was never queued"))?;
        if status.is_terminal() {
            bail!(
                "crew run {run_id} is {}; a terminal run cannot be retried",
                status_name(status)
            );
        }
        let step = projection
            .step(step_id)
            .ok_or_else(|| anyhow!("crew run {run_id} has no step {step_id}"))?;
        if is_settled(step.status) {
            bail!("step {step_id} is {:?} and does not need a retry", step.status);
        }
        let order = step.order;
        if status == CrewRunStatus::Paused {
            self.transition(
                connection,
                run_id,
                Some(status),
                CrewRunStatus::Running,
                json!({ "resumePoint": projection.resume_point() }),
            )?;
        } else if status != CrewRunStatus::Running {
            bail!(
                "crew run {run_id} cannot retry from {}",
                status_name(status)
            );
        }
        self.drive(connection, run_id, order)
    }

    /* ------------------------------------------------------------------ */
    /* The state machine                                                  */
    /* ------------------------------------------------------------------ */

    /// The sequential loop.
    ///
    /// One step per non-skipped member, in order. The projection is re-read at
    /// the top of every iteration so a control transition taken from another
    /// thread is honoured at the next boundary.
    fn drive(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        from_order: u32,
    ) -> Result<CrewRun> {
        self.guard_in_flight(run_id)?;
        let outcome = self.drive_inner(connection, run_id, from_order);
        // Released on every exit path. A guard that leaks would make the next
        // resume fail for a reason that has nothing to do with the run's state.
        self.release_in_flight(run_id);
        outcome
    }

    fn drive_inner(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        from_order: u32,
    ) -> Result<CrewRun> {
        loop {
            let projection = self.require_run(connection, run_id)?;
            let Some(status) = projection.status else {
                bail!("crew run {run_id} was never queued");
            };
            if status.is_terminal() {
                return Ok(projection.to_run()?);
            }
            if status != CrewRunStatus::Running {
                // paused / queued / waiting_approval: wait for an explicit
                // resume, retry or approval rather than spending another member.
                return Ok(projection.to_run()?);
            }
            let Some(step) = projection.next_unsettled(from_order).cloned() else {
                self.transition(
                    connection,
                    run_id,
                    Some(status),
                    CrewRunStatus::Completed,
                    json!({ "handoffCount": projection.handoffs.len() }),
                )?;
                return self.require_run(connection, run_id)?.to_run();
            };
            self.execute_step(connection, &projection, &step)?;
        }
    }

    fn execute_step(
        &self,
        connection: &mut Connection,
        projection: &CrewRunProjection,
        step: &opencot_protocol::crews::CrewRunStep,
    ) -> Result<()> {
        let run_id = projection.run_id.clone();
        let attempt = projection.attempts.get(&step.id).copied().unwrap_or(0) + 1;
        let Some(member) = projection.member(&step.member_id).cloned() else {
            self.transition(
                connection,
                &run_id,
                projection.status,
                CrewRunStatus::Running,
                json!({}),
            )?;
            self.append(
                connection,
                &run_id,
                CrewEventType::StepStarted,
                CrewEventSource::System,
                Some(&step.id),
                Some(&step.member_id),
                json!({ "order": step.order, "attempt": attempt }),
            )?;
            self.record_failure(
                connection,
                &run_id,
                projection.status,
                &step.id,
                &step.member_id,
                step.order,
                format!(
                    "member {} is not in the pinned crew definition",
                    step.member_id
                ),
            )?;
            return Ok(());
        };

        let input = build_step_input(projection, step);
        let snapshot = projection
            .configuration_snapshot
            .clone()
            .ok_or_else(|| anyhow!("crew run {run_id} has no configuration snapshot"))?;
        self.append(
            connection,
            &run_id,
            CrewEventType::StepStarted,
            source_for(member.kind()),
            Some(&step.id),
            Some(&step.member_id),
            json!({
                "order": step.order,
                "attempt": attempt,
                "inputSummary": summarize(&input),
            }),
        )?;

        let kind = member.kind();
        let role_name = member.role_name().to_string();
        let context = self.execution_context(projection, step, member, input, attempt, &snapshot)?;
        // Open the step's binding in the broker *before* the executor is
        // called. From here until `end_step` every tool invoke is re-checked
        // against this member's pinned policy, and any approval the step raises
        // is correlated to this run / step / member / expert.
        policy::begin_step(
            run_id.as_str(),
            step.id.as_str(),
            &context.member,
            context.pinned_expert_version.as_deref(),
        )
        .map_err(|error| {
            anyhow!(
                "crew run {run_id} cannot start step {}: {error}",
                step.id.as_str()
            )
        })?;
        let outcome = match self.executor_for(kind) {
            Some(executor) => executor
                .execute(&context)
                .unwrap_or_else(|error| CrewMemberExecutionOutcome::failed(error.to_string())),
            None => CrewMemberExecutionOutcome::unsupported(
                CrewUnsupportedOperation {
                    capability: format!("{}-execution", kind.as_str()),
                    reason: format!("no executor is wired for {} members", kind.as_str()),
                    origin: "member".into(),
                },
                format!("{role_name}: no executor is wired"),
            ),
        };
        let safety = self.safety.evaluate(&CrewSafetyContext {
            run_id: run_id.as_str().to_string(),
            step_id: step.id.as_str().to_string(),
            member_id: step.member_id.clone(),
            input: context.input.clone(),
            artifact_refs: outcome.artifact_refs.clone(),
        });
        let member = context.member;
        let recorded = self.record_outcome(connection, projection, step, member, outcome, &safety);
        // Closed on every path, including the one that failed: a step that is no
        // longer executing must not keep the run's policy open.
        policy::end_step(run_id.as_str(), step.id.as_str());
        recorded
    }

    fn execution_context(
        &self,
        projection: &CrewRunProjection,
        step: &opencot_protocol::crews::CrewRunStep,
        member: CrewMember,
        input: String,
        attempt: u32,
        snapshot: &opencot_protocol::crews::CrewRunConfigurationSnapshot,
    ) -> Result<CrewMemberExecutionContext> {
        let session_id = snapshot.session_ids.get(&step.member_id).cloned();
        let model_id = snapshot.model_ids.get(&step.member_id).cloned();
        let pinned_expert_version = match &member {
            CrewMember::Expert { reference, .. } => snapshot
                .pinned_expert_version(reference.package_id.as_str())
                .ok()
                .map(str::to_string),
            _ => None,
        };
        Ok(CrewMemberExecutionContext {
            run_id: projection.run_id.clone(),
            step_id: step.id.clone(),
            member,
            input,
            policy: projection.permission_for(&step.member_id),
            attempt,
            snapshot: snapshot.clone(),
            session_id,
            model_id,
            pinned_expert_version,
        })
    }

    fn executor_for(&self, kind: CrewMemberKind) -> Option<&Arc<dyn CrewMemberExecutor>> {
        self.executors
            .iter()
            .find(|executor| executor.can_handle(kind))
    }

    /* ------------------------------------------------------------------ */
    /* Event + transition plumbing                                        */
    /* ------------------------------------------------------------------ */

    /// The only place a run status changes.
    ///
    /// The event is appended only after the protocol's transition table agrees,
    /// so an illegal move throws instead of quietly corrupting the log. A
    /// terminal status additionally drops the run's broker policy registration:
    /// an over run holds no permissions.
    fn transition(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        from: Option<CrewRunStatus>,
        to: CrewRunStatus,
        payload: serde_json::Value,
    ) -> Result<()> {
        transitions::ensure_transition(run_id, from, to)?;
        let event_type = transitions::event_type_for(
            from.unwrap_or(CrewRunStatus::Queued),
            to,
        )
        .unwrap_or(CrewEventType::RunQueued);
        self.append(
            connection,
            run_id,
            event_type,
            CrewEventSource::System,
            None,
            None,
            payload,
        )?;
        if to.is_terminal() {
            policy::clear_run(run_id.as_str());
        }
        Ok(())
    }

    /// Append one event, allocating the next per-run sequence.
    fn append(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        event_type: CrewEventType,
        source: CrewEventSource,
        step_id: Option<&CrewStepId>,
        member_id: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let sequence =
            crate::event_log::append::next_crew_sequence(connection, run_id)?;
        let event = CrewEvent {
            run_id: run_id.clone(),
            step_id: step_id.cloned(),
            member_id: member_id.map(str::to_string),
            sequence,
            timestamp: (self.now)(),
            source,
            event_type,
            payload: Some(payload),
        };
        append_crew_event(connection, &event)?;
        Ok(())
    }

    /// Apply a failed step and the run-status move that follows it.
    fn record_outcome(
        &self,
        connection: &mut Connection,
        projection: &CrewRunProjection,
        step: &opencot_protocol::crews::CrewRunStep,
        member: CrewMember,
        outcome: CrewMemberExecutionOutcome,
        safety: &CrewSafetyVerdict,
    ) -> Result<()> {
        let run_id = projection.run_id.clone();
        let source = source_for(member.kind());

        match outcome.status {
            CrewStepOutcomeStatus::Failed => {
                self.append(
                    connection,
                    &run_id,
                    CrewEventType::StepFailed,
                    source,
                    Some(&step.id),
                    Some(&step.member_id),
                    json!({
                        "order": step.order,
                        "status": outcome.status.as_str(),
                        "output": outcome.output,
                        "toolCallSummaries": outcome.tool_call_summaries,
                        "error": outcome.error,
                        "unsupported": outcome.unsupported,
                    }),
                )?;
                self.record_failure(
                    connection,
                    &run_id,
                    projection.status,
                    &step.id,
                    &step.member_id,
                    step.order,
                    outcome.error.unwrap_or_else(|| "step failed".into()),
                )
            }
            CrewStepOutcomeStatus::Cancelled => {
                // The event union has no step-cancelled type, so the step status
                // rides in the payload of the one failure event.
                self.append(
                    connection,
                    &run_id,
                    CrewEventType::StepFailed,
                    source,
                    Some(&step.id),
                    Some(&step.member_id),
                    json!({
                        "order": step.order,
                        "status": outcome.status.as_str(),
                        "toolCallSummaries": outcome.tool_call_summaries,
                        "error": outcome.error,
                    }),
                )?;
                self.transition(
                    connection,
                    &run_id,
                    projection.status,
                    CrewRunStatus::Cancelled,
                    json!({ "reason": outcome.error.unwrap_or_else(|| "cancelled".into()) }),
                )?;
                Ok(())
            }
            CrewStepOutcomeStatus::Skipped => self.append(
                connection,
                &run_id,
                CrewEventType::StepCompleted,
                source,
                Some(&step.id),
                Some(&step.member_id),
                json!({
                    "order": step.order,
                    "status": outcome.status.as_str(),
                    "toolCallSummaries": outcome.tool_call_summaries,
                }),
            ),
            CrewStepOutcomeStatus::Completed | CrewStepOutcomeStatus::Handoff => {
                // Only a clean `pass` may finalise. `needs_revision` is not
                // finalisation, and `block` never is — so both withhold the
                // artifacts, and the withholding is recorded rather than
                // dropped, because a silently missing artifact reads as "this
                // member produced nothing".
                let (emitted, withheld) =
                    policy::partition_artifacts(safety, &outcome.artifact_refs);
                if !emitted.is_empty() {
                    self.append(
                        connection,
                        &run_id,
                        CrewEventType::ArtifactProduced,
                        source,
                        Some(&step.id),
                        Some(&step.member_id),
                        json!({ "artifacts": emitted }),
                    )?;
                }
                self.append(
                    connection,
                    &run_id,
                    CrewEventType::StepCompleted,
                    source,
                    Some(&step.id),
                    Some(&step.member_id),
                    json!({
                        "order": step.order,
                        "status": "completed",
                        "output": outcome.output,
                        "toolCallSummaries": outcome.tool_call_summaries,
                        "artifactRefs": emitted,
                        "artifactsWithheld": withheld,
                        "safety": safety.to_payload(),
                        "unsupported": outcome.unsupported,
                    }),
                )?;
                if outcome.status == CrewStepOutcomeStatus::Handoff {
                    if let Some(handoff) = outcome.handoff {
                        self.emit_handoff(connection, projection, step, handoff)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Append the handoff and commit it before the next step may start.
    fn emit_handoff(
        &self,
        connection: &mut Connection,
        projection: &CrewRunProjection,
        step: &opencot_protocol::crews::CrewRunStep,
        handoff: CrewHandoffRequest,
    ) -> Result<()> {
        let definition = &projection
            .configuration_snapshot
            .as_ref()
            .ok_or_else(|| anyhow!("crew run {} has no snapshot", projection.run_id))?
            .crew_definition;
        let to_step = projection
            .steps
            .iter()
            .filter(|candidate| {
                candidate.order > step.order && candidate.member_id == handoff.to_member_id
            })
            .min_by_key(|candidate| candidate.order)
            .or_else(|| {
                projection
                    .steps
                    .iter()
                    .filter(|candidate| candidate.order > step.order)
                    .min_by_key(|candidate| candidate.order)
            });
        // The last member of a crew has nobody to hand to. A member that
        // volunteered a handoff anyway is not an error -- its work is simply
        // done, and the run completes on the next loop iteration. Inventing a
        // handoff target would be worse than dropping it.
        let Some(to_step) = to_step else {
            return Ok(());
        };
        let edge_id = handoff.edge_id.clone().or_else(|| {
            definition
                .edges
                .iter()
                .find(|edge| {
                    edge.from_member_id == step.member_id
                        && edge.to_member_id == to_step.member_id
                })
                .map(|edge| edge.id.clone())
        });
        self.append(
            connection,
            &projection.run_id,
            CrewEventType::Handoff,
            CrewEventSource::System,
            Some(&step.id),
            Some(&step.member_id),
            json!({
                "id": format!("handoff-{}", (self.new_id)()),
                "fromStepId": step.id.as_str(),
                "toStepId": to_step.id.as_str(),
                "toMemberId": to_step.member_id,
                "edgeId": edge_id,
                "summary": handoff.summary,
            }),
        )
    }

    /// Apply the configured failure policy after a failed step.
    fn record_failure(
        &self,
        connection: &mut Connection,
        run_id: &CrewRunId,
        current: Option<CrewRunStatus>,
        step_id: &CrewStepId,
        member_id: &str,
        order: u32,
        error: String,
    ) -> Result<()> {
        let projection = self.require_run(connection, run_id)?;
        if projection.status.map(CrewRunStatus::is_terminal).unwrap_or(false) {
            return Ok(());
        }
        let resume_point = projection.resume_point().or(Some(
            opencot_protocol::crews::CrewRunResumePoint {
                step_id: step_id.clone(),
                member_id: member_id.to_string(),
                order,
                completed_handoff_ids: projection
                    .handoffs
                    .iter()
                    .map(|handoff| handoff.id.clone())
                    .collect(),
            },
        ));
        match self.failure_mode {
            FailureMode::Failed => {
                let status = current.unwrap_or(CrewRunStatus::Running);
                self.transition(
                    connection,
                    run_id,
                    Some(status),
                    CrewRunStatus::Failed,
                    json!({ "error": error, "resumePoint": resume_point }),
                )
            }
            // The default: park the run in `paused`. `failed` is terminal and
            // could not legally return to `running`, which would make a failed
            // step unretryable.
            FailureMode::Paused => {
                let status = current.unwrap_or(CrewRunStatus::Running);
                self.transition(
                    connection,
                    run_id,
                    Some(status),
                    CrewRunStatus::Paused,
                    json!({ "error": error, "resumePoint": resume_point, "failedStepId": step_id.as_str() }),
                )
            }
        }
    }

    fn require_run(
        &self,
        connection: &Connection,
        run_id: &CrewRunId,
    ) -> Result<CrewRunProjection> {
        repository::project_run(connection, run_id)?
            .ok_or_else(|| anyhow!("crew run {run_id} was not found"))
    }

    /// Refuse a second concurrent drive of the same run.
    fn guard_in_flight(&self, run_id: &CrewRunId) -> Result<()> {
        let mut in_flight = self
            .in_flight
            .lock()
            .map_err(|_| anyhow!("crew runner in-flight lock is poisoned"))?;
        if in_flight.iter().any(|held| held == run_id) {
            bail!("crew run {run_id} is already executing");
        }
        in_flight.push(run_id.clone());
        Ok(())
    }

    fn release_in_flight(&self, run_id: &CrewRunId) {
        if let Ok(mut in_flight) = self.in_flight.lock() {
            in_flight.retain(|held| held != run_id);
        }
    }
}

fn summarize(text: &str) -> String {
    const LIMIT: usize = 200;
    if text.chars().count() > LIMIT {
        let truncated: String = text.chars().take(LIMIT).collect();
        format!("{truncated}…")
    } else {
        text.to_string()
    }
}

fn new_crew_id() -> String {
    format!("crew-run-{}", uuid::Uuid::new_v4())
}

/* -------------------------------------------------------------------------- */
/* Executors: three distinct implementations of one port                      */
/* -------------------------------------------------------------------------- */

/// A digital human continues its own durable session — never a new one.
pub struct LocalSessionExecutor {
    /// Submits the step into the member's existing session. Injected, because
    /// the session controller is the runtime's business, not the crew's.
    #[allow(dead_code)]
    submit: Option<Arc<dyn LocalSessionPort>>,
}

/// The narrow surface a local-session executor needs from the session layer.
pub trait LocalSessionPort: Send + Sync {
    fn submit(&self, context: &CrewMemberExecutionContext) -> Result<CrewMemberExecutionOutcome>;
}

impl LocalSessionExecutor {
    pub fn new(submit: Arc<dyn LocalSessionPort>) -> Self {
        Self { submit: Some(submit) }
    }

    /// The fail-closed default for a build with no session bridge.
    pub fn unavailable() -> Self {
        Self { submit: None }
    }
}

impl CrewMemberExecutor for LocalSessionExecutor {
    fn kind(&self) -> CrewMemberKind {
        CrewMemberKind::Agent
    }

    fn execute(
        &self,
        context: &CrewMemberExecutionContext,
    ) -> Result<CrewMemberExecutionOutcome> {
        let Some(submit) = &self.submit else {
            return Ok(CrewMemberExecutionOutcome::unsupported(
                CrewUnsupportedOperation {
                    capability: "agent-execution".into(),
                    reason: "no session bridge is wired into this host build".into(),
                    origin: "member".into(),
                },
                "no local session executor is available",
            ));
        };
        // An agent with no session has nothing to continue. Refused,
        // rather than started on a fresh session that would silently be a
        // different conversation from the one the crew member references.
        if context.session_id.is_none() {
            return Ok(CrewMemberExecutionOutcome::failed(format!(
                "{}: no durable session is bound to this member",
                context.member.role_name()
            )));
        }
        submit.submit(context)
    }
}

/// An expert runs in an isolated, per-step execution context.
///
/// The context id and pinned version are read from the run snapshot, never from
/// the installed catalog, so an expert upgrade cannot reach a historical run.
/// The handle is scoped to the step: it is never stored on the run.
pub struct ExpertExecutor {
    #[allow(dead_code)]
    runtime: Option<Arc<dyn ExpertExecutionPort>>,
}

pub trait ExpertExecutionPort: Send + Sync {
    fn prepare(
        &self,
        package_id: &ExpertId,
        version: &str,
    ) -> Result<String>;
    fn execute(&self, context: &CrewMemberExecutionContext) -> Result<CrewMemberExecutionOutcome>;
    fn dispose(&self, context_id: &str);
}

impl ExpertExecutor {
    pub fn new(runtime: Arc<dyn ExpertExecutionPort>) -> Self {
        Self {
            runtime: Some(runtime),
        }
    }

    pub fn unavailable() -> Self {
        Self { runtime: None }
    }
}

impl CrewMemberExecutor for ExpertExecutor {
    fn kind(&self) -> CrewMemberKind {
        CrewMemberKind::Expert
    }

    fn execute(
        &self,
        context: &CrewMemberExecutionContext,
    ) -> Result<CrewMemberExecutionOutcome> {
        let Some(runtime) = &self.runtime else {
            return Ok(CrewMemberExecutionOutcome::unsupported(
                CrewUnsupportedOperation {
                    capability: "expert-execution".into(),
                    reason: "no expert runtime is wired into this host build".into(),
                    origin: "member".into(),
                },
                "no expert executor is available",
            ));
        };
        let CrewMember::Expert { reference, .. } = &context.member else {
            return Ok(CrewMemberExecutionOutcome::failed(
                "expert executor was handed a non-expert member",
            ));
        };
        // The snapshot is the only source of the version. Falling back to the
        // member's own pin would still be a pin, but reading the snapshot first
        // is what makes the upgrade-proof property unconditional.
        let version = context
            .pinned_expert_version
            .clone()
            .unwrap_or_else(|| reference.package_version.as_str().to_string());
        let pinned = opencot_protocol::ids::ExpertVersionId::new(&version);
        if !pinned.is_valid_pin() {
            return Ok(CrewMemberExecutionOutcome::failed(format!(
                "cannot prepare expert {} at floating version \"{version}\"",
                reference.package_id
            )));
        }
        // `prepare` is scoped to this step and `dispose` runs whether the step
        // completed, failed or threw, so an expert can never become a long-lived
        // session.
        let context_id = runtime.prepare(&reference.package_id, &version)?;
        let outcome = runtime.execute(context);
        runtime.dispose(&context_id);
        outcome
    }
}

/// The four remote capabilities a local policy would need the remote to honour.
///
/// The same set as the TS `A2AExecutionRequirements` and the protocol's
/// `A2AUnsupportedCapability`. `persona_injection` is never inferred from a
/// policy — an A2A member has no local persona by contract — so only an
/// explicit caller option can require one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct A2AExecutionRequirements {
    pub persona_injection: bool,
    pub tool_filtering: bool,
    pub remote_workspace: bool,
    pub transcript_replay: bool,
}

/// Tool-name fragments that imply handing the remote a local workspace.
///
/// A coarse, *name-based* approximation of the TS `dimensionForTool` mapping,
/// and deliberately on the permissive side of doubt: naming `bash` or a file
/// read means the local policy wanted a local capability the remote boundary
/// cannot provide, so the step is refused rather than run with a capability the
/// user did not grant. Over-refusing is a visible, correctable failure; under-
/// refusing would be a silent widening.
fn requires_remote_workspace(tool_name: &str) -> bool {
    let lowered = tool_name.to_ascii_lowercase();
    [
        "bash", "shell", "exec", "terminal", "command", "file", "read", "write", "glob", "grep",
    ]
    .iter()
    .any(|fragment| lowered.contains(fragment))
}

/// Derive the requirements from a member's effective permission.
pub fn requirements_from_policy(
    policy: &opencot_protocol::crews::CrewMemberPermission,
) -> A2AExecutionRequirements {
    A2AExecutionRequirements {
        persona_injection: false,
        tool_filtering: !policy.tool_names.is_empty(),
        remote_workspace: policy
            .tool_names
            .iter()
            .any(|name| requires_remote_workspace(name)),
        transcript_replay: false,
    }
}

/// The port the Electron main bridge satisfies.
///
/// This is the whole network boundary: **main performs the HTTP, native owns
/// the state.** The executor never opens a socket, so a build with no bridge
/// wired cannot accidentally reach a remote agent, and the renderer never does
/// either — it has no path to this trait at all.
///
/// Four methods, and the params are deliberately minimal: an endpoint id, a
/// remote session id, the run/step/member ids and the prompt. No local session
/// id, no transcript, no tool list and no credential ever crosses in a submit
/// payload; `authRef` is resolved inside main at the last possible moment.
pub trait A2ARemoteBridge: Send + Sync {
    /// `a2a.probe` → `{ status, capabilities?, reason?, cursor? }`
    fn probe(&self, endpoint_id: &str) -> Result<serde_json::Value>;
    /// `a2a.session.open` → `{ remoteSessionId, protocolVersion?, cursor? }`
    fn open_session(&self, endpoint_id: &str, protocol_version: &str) -> Result<serde_json::Value>;
    /// `a2a.run.submit` → `{ status, finalText?, stopReason?, structuredArtifacts?,
    ///                      safetyDiagnostics?, cursor? }`
    fn submit_run(&self, request: &A2ASubmitRequest) -> Result<serde_json::Value>;
    /// `a2a.run.cancel` → `{}`. A best-effort unwind of a run in flight.
    fn cancel_run(&self, remote_session_id: &str) -> Result<serde_json::Value>;
}

/// The only payload that crosses into the bridge. Every field is a fact the
/// remote needs; there is no field that could carry a local session id, a
/// transcript, a tool list or a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct A2ASubmitRequest {
    pub remote_session_id: String,
    pub run_id: String,
    pub step_id: String,
    pub member_id: String,
    pub prompt: String,
}

/// A remote A2A member, backed by the native state store and the main bridge.
///
/// Seven decisions define this executor, and each is a place the older
/// "always unsupported" placeholder could have gone wrong:
///
/// 1. **The endpoint's stored health decides first.** An endpoint the host has
///    never configured, or whose last probe left it `unreachable`,
///    `incompatible` or `denied`, fails the step *with that status*. The three
///    are never collapsed, because they are three different user actions.
/// 2. **A fresh probe overwrites the stored health.** main reports what the
///    remote said, and that report is written back into the native store, so a
///    restart reads the same status a UI would have shown.
/// 3. **Gating happens before a remote session exists.** An unmet requirement
///    returns the honest unsupported outcome, and the refusal is *recorded* as
///    a remote run with [`A2AStopReasonKind::UnsupportedCapability`], no
///    artifacts and no final text. There is no branch that runs the step
///    locally instead.
/// 4. **One endpoint, one remote session.** A resumable session for the
///    endpoint is reused from the store with no bridge call at all; otherwise
///    exactly one is opened. Two submits therefore converge on one conversation.
/// 5. **The remote's answer is persisted before it is returned.** The store
///    write happens first, so a process that dies mid-step still leaves a
///    recoverable last result, and the event the runner appends carries the
///    same facts.
/// 6. **Cancellation is a distinct fact.** A bridge answer whose stop reason is
///    `remote-cancelled` and one that is `locally-cancelled` become two
///    different stored stop reasons and two different step statuses; neither is
///    reported as a generic failure.
/// 7. **No state store, no remote run.** An executor built without a store
///    refuses with `a2a-state`, because "persist nothing" is not an option the
///    boundary can offer.
pub struct A2AExecutor {
    state: Arc<dyn A2AStateStore>,
    bridge: Arc<dyn A2ARemoteBridge>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    /// The remote session with a submit in flight, so a cancel has something to
    /// address and a test can prove nothing dangles afterwards.
    in_flight: Mutex<Option<(String, String)>>,
}

impl A2AExecutor {
    /// The real executor.
    pub fn new(
        state: Arc<dyn A2AStateStore>,
        bridge: Arc<dyn A2ARemoteBridge>,
    ) -> Self {
        Self {
            state,
            bridge,
            now: Box::new(crate::now_ms),
            in_flight: Mutex::new(None),
        }
    }

    pub fn with_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    /// The refusal an unwired host reports. Honest, and never a stand-in run.
    pub fn refusing(reason: impl Into<String>) -> Self {
        Self {
            state: Arc::new(UnavailableA2AState),
            bridge: Arc::new(UnavailableA2ABridge::new(reason)),
            now: Box::new(crate::now_ms),
            in_flight: Mutex::new(None),
        }
    }

    /// Ask the remote to unwind whatever it is doing for one remote session.
    ///
    /// Only the *remote* can unwind a tool call it is mid-way through, so a
    /// local cancel of a remote run is a cancel request. A session with nothing
    /// in flight is a no-op rather than a fabricated cancellation.
    pub fn cancel(&self, remote_session_id: &str) -> Result<()> {
        let in_flight = {
            let guard = self.in_flight.lock().expect("a2a in-flight mutex");
            guard.clone()
        };
        let Some((session, _run)) = in_flight else {
            return Ok(());
        };
        if session != remote_session_id {
            return Ok(());
        }
        self.bridge.cancel_run(remote_session_id)?;
        Ok(())
    }

    /// The remote session with a submit in flight, if any. Exposed so a test can
    /// assert that an aborted run leaves nothing behind.
    pub fn pending(&self) -> Option<String> {
        self.in_flight
            .lock()
            .expect("a2a in-flight mutex")
            .as_ref()
            .map(|(session, _run)| session.clone())
    }
}

impl Default for A2AExecutor {
    fn default() -> Self {
        Self::refusing(
            "the A2A adapter is not available in this build; a remote member is not emulated \
             locally",
        )
    }
}

impl A2AExecutionRequirements {
    /// The requirement each structurally unsupported capability would satisfy.
    fn satisfied_by(&self, capability: &str) -> bool {
        match capability {
            "persona-injection" => self.persona_injection,
            "tool-filtering" => self.tool_filtering,
            "remote-workspace" => self.remote_workspace,
            "transcript-replay" => self.transcript_replay,
            _ => false,
        }
    }
}

/// The gate. Returns one refusal per unmet requirement, in the protocol's
/// declared order, so the report is deterministic and a UI can render it.
pub fn gate_a2a_execution(
    capabilities: &opencot_protocol::a2a::A2ACapabilities,
    requirements: A2AExecutionRequirements,
) -> Vec<CrewUnsupportedOperation> {
    let mut unsupported = Vec::new();
    for capability in opencot_protocol::a2a::A2AUnsupportedCapability::ALL {
        if !capabilities
            .unsupported
            .iter()
            .any(|entry| entry == capability.as_str())
        {
            continue;
        }
        if !requirements.satisfied_by(capability.as_str()) {
            continue;
        }
        unsupported.push(CrewUnsupportedOperation::remote(
            capability.as_str(),
            reason_for(capability),
        ));
    }
    unsupported
}

fn reason_for(capability: opencot_protocol::a2a::A2AUnsupportedCapability) -> String {
    use opencot_protocol::a2a::A2AUnsupportedCapability as C;
    match capability {
        C::PersonaInjection => {
            "the remote agent runs as its own identity and does not accept a local persona \
             injection"
                .into()
        }
        C::ToolFiltering => {
            "the remote agent decides its own tool set and does not accept a local tool filter"
                .into()
        }
        C::RemoteWorkspace => {
            "the remote agent has no local workspace; only the authorised input is sent".into()
        }
        C::TranscriptReplay => {
            "the remote agent does not return its internal transcript; only the final semantic \
             result comes back"
                .into()
        }
    }
}

impl CrewMemberExecutor for A2AExecutor {
    fn kind(&self) -> CrewMemberKind {
        CrewMemberKind::A2A
    }

    fn execute(
        &self,
        context: &CrewMemberExecutionContext,
    ) -> Result<CrewMemberExecutionOutcome> {
        let CrewMember::A2A {
            member_id,
            role_name,
            reference,
            ..
        } = &context.member
        else {
            return Ok(CrewMemberExecutionOutcome::failed(
                "a2a executor was handed a non-a2a member",
            ));
        };
        let endpoint_id = reference.endpoint_id.as_str();
        let now = (self.now)();

        // 1. The stored health decides, and its status stays distinguishable.
        //    A store that cannot answer is an honest failure, never a silent
        //    "assume it is fine".
        let stored = match self.state.endpoint(&reference.endpoint_id) {
            Ok(Some(health)) => health,
            Ok(None) => {
                return Ok(self.refuse(
                    context,
                    &reference.endpoint_id,
                    &RemoteSessionId::new("remote-unresolved"),
                    A2AStopReasonKind::UnsupportedCapability,
                    A2AStatus::Configured,
                    vec![CrewUnsupportedOperation::remote(
                        "a2a-endpoint",
                        format!("a2a endpoint {endpoint_id} is not configured on this host"),
                    )],
                    format!("{role_name}: a2a endpoint {endpoint_id} is not configured"),
                ))
            }
            Err(error) => {
                return Ok(self.refuse(
                    context,
                    &reference.endpoint_id,
                    &RemoteSessionId::new("remote-unresolved"),
                    A2AStopReasonKind::UnsupportedCapability,
                    A2AStatus::Configured,
                    vec![CrewUnsupportedOperation::remote(
                        "a2a-state",
                        a2a::sanitise(&error.to_string()),
                    )],
                    format!(
                        "{role_name}: the native a2a state is unavailable — {}",
                        a2a::sanitise(&error.to_string())
                    ),
                ))
            }
        };
        if !stored.status.is_usable() {
            return Ok(self.refuse(
                context,
                &reference.endpoint_id,
                &RemoteSessionId::new("remote-unresolved"),
                A2AStopReasonKind::from_probe_status(stored.status),
                stored.status,
                vec![CrewUnsupportedOperation::remote(
                    "a2a-endpoint",
                    format!(
                        "{}: {}; the member is not emulated locally",
                        a2a::status_str(stored.status),
                        stored.reason.as_deref().unwrap_or("no reason recorded")
                    ),
                )],
                format!(
                    "{role_name}: a2a {} — {}",
                    a2a::status_str(stored.status),
                    stored.reason.as_deref().unwrap_or("no reason recorded")
                ),
            ));
        }

        // 2. Probe through main and write the answer back natively.
        let probe = self
            .bridge
            .probe(endpoint_id)
            .map_err(|error| anyhow!("a2a probe of {endpoint_id} failed: {}", a2a::sanitise(&error.to_string())))?;
        let probe_status = a2a::status_from_wire(&read_str(&probe, "status").unwrap_or_default());
        let mut health = stored.clone();
        health.status = probe_status;
        health.capabilities = read_capabilities(&probe);
        health.reason = read_str(&probe, "reason").map(|value| a2a::sanitise(&value));
        health.cursor = read_str(&probe, "cursor").map(|value| a2a::sanitise(&value));
        health.checked_at = now;
        self.state
            .record_health(&health)
            .map_err(|error| anyhow!("a2a endpoint {endpoint_id} health cannot be stored: {error}"))?;
        if !probe_status.is_usable() {
            return Ok(self.refuse(
                context,
                &reference.endpoint_id,
                &RemoteSessionId::new("remote-unresolved"),
                A2AStopReasonKind::from_probe_status(probe_status),
                probe_status,
                vec![CrewUnsupportedOperation::remote(
                    "a2a-endpoint",
                    format!(
                        "{}: {}; the member is not emulated locally",
                        a2a::status_str(probe_status),
                        health.reason.as_deref().unwrap_or("no reason recorded")
                    ),
                )],
                format!(
                    "{role_name}: a2a {} — {}",
                    a2a::status_str(probe_status),
                    health.reason.as_deref().unwrap_or("no reason recorded")
                ),
            ));
        }

        // 3. Gate before a remote session exists. The four structural
        //    impossibilities are always present, even when the remote claims
        //    otherwise: the honest report wins.
        let protocol_version = self
            .state
            .endpoint_protocol_version(&reference.endpoint_id)
            .map_err(|error| anyhow!("{error}"))?;
        let capabilities = health.capabilities.clone().unwrap_or_else(|| {
            // An endpoint that declared nothing is reported as *unknown*, and
            // unknown is treated as unsupported — never as available.
            opencot_protocol::a2a::A2ACapabilities {
                capabilities: Vec::new(),
                unsupported: opencot_protocol::a2a::A2AUnsupportedCapability::ALL
                    .iter()
                    .map(|cap| cap.as_str().to_string())
                    .collect(),
                streaming: None,
                artifacts: None,
                protocol_version: Some(protocol_version.clone()),
            }
        });
        let unsupported = gate_a2a_execution(&capabilities, requirements_from_policy(&context.policy));
        if !unsupported.is_empty() {
            let names: Vec<String> = unsupported
                .iter()
                .map(|entry| entry.capability.clone())
                .collect();
            let detail = format!(
                "{role_name}: the remote agent cannot honour {}; it is not emulated locally",
                names.join(", ")
            );
            return Ok(self.refuse(
                context,
                &reference.endpoint_id,
                &RemoteSessionId::new("remote-unresolved"),
                A2AStopReasonKind::UnsupportedCapability,
                probe_status,
                unsupported,
                detail,
            ));
        }

        // 4. One endpoint, one remote session.
        let remote = match a2a_resumable_session(&*self.state, &reference.endpoint_id) {
            Ok(Some(record)) => record,
            Ok(None) => {
                let opened = self
                    .bridge
                    .open_session(endpoint_id, &protocol_version)
                    .map_err(|error| {
                        anyhow!(
                            "a2a session open on {endpoint_id} failed: {}",
                            a2a::sanitise(&error.to_string())
                        )
                    })?;
                let remote_session_id = read_str(&opened, "remoteSessionId").ok_or_else(|| {
                    anyhow!("a2a session open on {endpoint_id} returned no remoteSessionId")
                })?;
                let negotiated = read_str(&opened, "protocolVersion")
                    .unwrap_or_else(|| protocol_version.clone());
                self.state
                    .open_remote_session(&remote_session_id, &reference.endpoint_id, &negotiated, now)
                    .map_err(|error| anyhow!("{error}"))?
            }
            Err(error) => return Ok(CrewMemberExecutionOutcome::failed(error.to_string())),
        };

        // 5. Submit, and clear the in-flight marker on every path — including a
        //    panic-free early return — so nothing dangles.
        *self.in_flight.lock().expect("a2a in-flight mutex") = Some((
            remote.remote_session_id.as_str().to_string(),
            format!("{}-{}", context.run_id, context.step_id),
        ));
        let request = A2ASubmitRequest {
            remote_session_id: remote.remote_session_id.as_str().to_string(),
            run_id: context.run_id.as_str().to_string(),
            step_id: context.step_id.as_str().to_string(),
            member_id: member_id.clone(),
            prompt: context.input.clone(),
        };
        let response = self.bridge.submit_run(&request);
        *self.in_flight.lock().expect("a2a in-flight mutex") = None;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                return Ok(self.refuse(
                    context,
                    &reference.endpoint_id,
                    &remote.remote_session_id,
                    A2AStopReasonKind::RemoteUnreachable,
                    probe_status,
                    vec![CrewUnsupportedOperation::remote(
                        "a2a-submit",
                        a2a::sanitise(&error.to_string()),
                    )],
                    format!(
                        "{role_name}: the remote agent could not be reached: {}",
                        a2a::sanitise(&error.to_string())
                    ),
                ));
            }
        };

        // 6. Translate, persist, and hand back.
        let stop_reason = A2AStopReasonKind::from_wire(
            &read_str(&response, "stopReason").unwrap_or_else(|| "completed".to_string()),
        );
        let status = a2a::run_status_from_wire(
            &read_str(&response, "status").unwrap_or_else(|| "completed".to_string()),
        );
        let artifacts: Vec<opencot_protocol::a2a::RemoteStructuredArtifact> =
            read_artifacts(&response);
        let diagnostics: Vec<opencot_protocol::a2a::RemoteSafetyDiagnostic> =
            read_diagnostics(&response);
        let final_text = read_str(&response, "finalText").map(|value| a2a::sanitise(&value));
        let state = A2ARemoteRunState {
            run_id: context.run_id.clone(),
            step_id: context.step_id.clone(),
            member_id: member_id.clone(),
            endpoint_id: reference.endpoint_id.clone(),
            remote_session_id: remote.remote_session_id.clone(),
            status,
            stop_reason,
            remote_stop_reason: read_str(&response, "stopReason")
                .map(|value| a2a::sanitise(&value)),
            safety_diagnostics: diagnostics.clone(),
            structured_artifacts: artifacts.clone(),
            final_text: final_text.clone(),
            cursor: read_str(&response, "cursor")
                .or_else(|| health.cursor.clone())
                .map(|value| a2a::sanitise(&value)),
            updated_at: now,
        };
        self.state
            .record_run(&state)
            .map_err(|error| anyhow!("a2a remote run cannot be stored: {error}"))?;
        // The outcome is projected from what was *persisted*, not from what the
        // bridge claimed. That is what makes a blocked run and a remote-path
        // artifact disappear at the step level too, rather than only in the
        // table.
        let persisted = self
            .state
            .run(&context.run_id, &context.step_id)?
            .unwrap_or(state.clone());
        Ok(outcome_from_remote_run(&persisted, role_name, context))
    }
}

impl A2AExecutor {
    /// The honest refusal path: no remote session was created, no artifact was
    /// produced, and the refusal itself is persisted so a restart can explain
    /// the step.
    #[allow(clippy::too_many_arguments)]
    fn refuse(
        &self,
        context: &CrewMemberExecutionContext,
        endpoint_id: &opencot_protocol::ids::A2AEndpointId,
        remote_session_id: &RemoteSessionId,
        stop_reason: A2AStopReasonKind,
        status: A2AStatus,
        unsupported: Vec<CrewUnsupportedOperation>,
        error: String,
    ) -> CrewMemberExecutionOutcome {
        let member_id = context.member.member_id().to_string();
        let state = A2ARemoteRunState {
            run_id: context.run_id.clone(),
            step_id: context.step_id.clone(),
            member_id: member_id.clone(),
            endpoint_id: endpoint_id.clone(),
            remote_session_id: remote_session_id.clone(),
            status: match stop_reason {
                A2AStopReasonKind::RemoteDenied => opencot_protocol::a2a::RemoteRunStatus::Denied,
                A2AStopReasonKind::RemoteCancelled
                | A2AStopReasonKind::LocallyCancelled => {
                    opencot_protocol::a2a::RemoteRunStatus::Cancelled
                }
                _ => opencot_protocol::a2a::RemoteRunStatus::Failed,
            },
            stop_reason,
            remote_stop_reason: Some(error.clone()),
            // A refusal produces no artifact and no output, so recording either
            // would be the beginning of a local emulation.
            safety_diagnostics: unsupported
                .iter()
                .map(|entry| opencot_protocol::a2a::RemoteSafetyDiagnostic {
                    code: format!("a2a.unsupported.{}", entry.capability),
                    severity: opencot_protocol::a2a::DiagnosticSeverity::Block,
                    message: a2a::sanitise(&entry.reason),
                })
                .collect(),
            structured_artifacts: Vec::new(),
            final_text: None,
            cursor: None,
            updated_at: (self.now)(),
        };
        // A store failure must not turn a refusal into a run; the step still
        // fails, and the missing row is the visible symptom.
        let _ = self.state.record_run(&state);
        CrewMemberExecutionOutcome {
            status: CrewStepOutcomeStatus::Failed,
            output: None,
            tool_call_summaries: Vec::new(),
            artifact_refs: Vec::new(),
            handoff: None,
            unsupported,
            error: Some(format!("{error} (a2a {})", a2a::status_str(status))),
        }
    }
}

/// The wire form of a probe, the way the main bridge reports it.
fn read_str(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn read_capabilities(value: &serde_json::Value) -> Option<opencot_protocol::a2a::A2ACapabilities> {
    let raw = value.get("capabilities")?;
    serde_json::from_value(raw.clone()).ok()
}

fn read_artifacts(
    value: &serde_json::Value,
) -> Vec<opencot_protocol::a2a::RemoteStructuredArtifact> {
    value
        .get("structuredArtifacts")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn read_diagnostics(
    value: &serde_json::Value,
) -> Vec<opencot_protocol::a2a::RemoteSafetyDiagnostic> {
    value
        .get("safetyDiagnostics")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn a2a_resumable_session(
    state: &dyn A2AStateStore,
    endpoint_id: &opencot_protocol::ids::A2AEndpointId,
) -> Result<Option<opencot_protocol::a2a::RemoteSessionRecord>> {
    Ok(state
        .list_sessions(endpoint_id)?
        .into_iter()
        .find(|record| a2a::resumable(record)))
}

/// Project a recorded remote run onto the crew step outcome.
///
/// `tool_call_summaries` is always empty: remote tool traffic does not cross
/// the boundary, and an empty list is the honest answer rather than a
/// summarised lie. The stop reason keeps its kind, so a remote cancellation and
/// a local one read differently in the run log.
fn outcome_from_remote_run(
    state: &A2ARemoteRunState,
    role_name: &str,
    context: &CrewMemberExecutionContext,
) -> CrewMemberExecutionOutcome {
    let artifact_refs: Vec<opencot_protocol::crews::CrewArtifactRef> = state
        .structured_artifacts
        .iter()
        .map(|artifact| {
            let name = artifact.name.clone();
            opencot_protocol::crews::CrewArtifactRef {
                artifact_id: format!("{}-{name}", context.step_id),
                kind: opencot_protocol::crews::CrewArtifactKind::Other,
                uri: artifact.uri.clone(),
                mime_type: artifact.mime_type.clone(),
                source_member_id: Some(state.member_id.clone()),
                created_at: state.updated_at,
            }
        })
        .collect();
    let status = match state.status {
        opencot_protocol::a2a::RemoteRunStatus::Completed => CrewStepOutcomeStatus::Completed,
        opencot_protocol::a2a::RemoteRunStatus::Cancelled => CrewStepOutcomeStatus::Cancelled,
        _ => CrewStepOutcomeStatus::Failed,
    };
    let detail = format!(
        "{role_name}: {} ({}){}",
        a2a::run_status_str(state.status),
        state.stop_reason.as_str(),
        state
            .remote_stop_reason
            .as_deref()
            .filter(|reason| !reason.is_empty())
            .map(|reason| format!(" — {reason}"))
            .unwrap_or_default()
    );
    CrewMemberExecutionOutcome {
        status,
        output: state.final_text.clone(),
        tool_call_summaries: Vec::new(),
        artifact_refs,
        handoff: None,
        unsupported: Vec::new(),
        error: (status != CrewStepOutcomeStatus::Completed).then_some(detail),
    }
}

/// The state store an unwired host reports: every read is empty and every write
/// is a refusal, so "no persistence" is visible rather than silent.
struct UnavailableA2AState;

impl A2AStateStore for UnavailableA2AState {
    fn endpoint(
        &self,
        endpoint_id: &opencot_protocol::ids::A2AEndpointId,
    ) -> Result<Option<A2AEndpointHealth>> {
        Err(anyhow!(
            "a2a-state: no native A2A state store is wired, so endpoint {endpoint_id} cannot \
             be read and a remote member is not emulated locally"
        ))
    }
    fn list_endpoints(&self) -> Result<Vec<A2AEndpointHealth>> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn record_endpoint(
        &self,
        _endpoint: &opencot_protocol::a2a::A2AEndpoint,
        _health: &A2AEndpointHealth,
    ) -> Result<()> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn record_health(&self, _health: &A2AEndpointHealth) -> Result<()> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn endpoint_protocol_version(
        &self,
        _endpoint_id: &opencot_protocol::ids::A2AEndpointId,
    ) -> Result<String> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn session(
        &self,
        _remote_session_id: &RemoteSessionId,
    ) -> Result<Option<opencot_protocol::a2a::RemoteSessionRecord>> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn list_sessions(
        &self,
        _endpoint_id: &opencot_protocol::ids::A2AEndpointId,
    ) -> Result<Vec<opencot_protocol::a2a::RemoteSessionRecord>> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn open_remote_session(
        &self,
        _remote_session_id: &str,
        _endpoint_id: &opencot_protocol::ids::A2AEndpointId,
        _protocol_version: &str,
        _now: i64,
    ) -> Result<opencot_protocol::a2a::RemoteSessionRecord> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn record_run(&self, _run: &A2ARemoteRunState) -> Result<()> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn run(
        &self,
        _run_id: &CrewRunId,
        _step_id: &CrewStepId,
    ) -> Result<Option<A2ARemoteRunState>> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn runs_for_run(&self, _run_id: &CrewRunId) -> Result<Vec<A2ARemoteRunState>> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
    fn replay(&self) -> Result<opencot_protocol::a2a::A2AReplayState> {
        Err(anyhow!("a2a-state: no native A2A state store is wired"))
    }
}

/// The bridge an unwired host reports: every call is a refusal, so no socket is
/// ever opened.
struct UnavailableA2ABridge {
    reason: String,
}

impl UnavailableA2ABridge {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    fn refuse(&self) -> anyhow::Error {
        anyhow!("a2a-bridge: {}", a2a::sanitise(&self.reason))
    }
}

impl A2ARemoteBridge for UnavailableA2ABridge {
    fn probe(&self, _endpoint_id: &str) -> Result<serde_json::Value> {
        Err(self.refuse())
    }
    fn open_session(&self, _endpoint_id: &str, _protocol_version: &str) -> Result<serde_json::Value> {
        Err(self.refuse())
    }
    fn submit_run(&self, _request: &A2ASubmitRequest) -> Result<serde_json::Value> {
        Err(self.refuse())
    }
    fn cancel_run(&self, _remote_session_id: &str) -> Result<serde_json::Value> {
        Err(self.refuse())
    }
}

/// The default executor set: honest refusals for all three member kinds.
///
/// Used when a caller has not wired real ports, so "no executor" is a reported
/// capability rather than a silent skip.
pub fn default_executors() -> Vec<Arc<dyn CrewMemberExecutor>> {
    vec![
        Arc::new(LocalSessionExecutor::unavailable()),
        Arc::new(ExpertExecutor::unavailable()),
        Arc::new(A2AExecutor::default()),
    ]
}

/// A crew id helper for callers that only have a string.
pub fn crew_id(value: &str) -> CrewId {
    CrewId::new(value)
}
