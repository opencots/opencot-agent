// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Durable storage for crews, crew runs and their step/handoff/artifact records.
//!
//! What lives here, and what deliberately does not:
//!
//! * **Definitions** (`crews` / `crew_members` / `crew_edges`) are stored whole
//!   and normalised, both in one transaction, so either side reads back the same
//!   graph.
//! * **Runs** (`crew_runs` / `crew_run_steps`) store only the *creation record*:
//!   the immutable configuration snapshot and the step roster. There is no
//!   status column, on purpose — see [`crate::crew::model`]. A run's state is
//!   whatever [`load_run`] folds out of the event log.
//! * **Events** are never written here. They go through
//!   [`crate::event_log::append::append_crew_event`], i.e. the same `agent_events`
//!   table the agent run log uses. Adding a `crew_run_events` table would create
//!   a second authority, which is the one thing this design must not do.

use anyhow::{anyhow, bail, Context, Result};
use opencot_protocol::crews::{
    CrewDefinition, CrewEdge, CrewMember, CrewOrchestration, CrewRun, CrewRunStatus, CrewRunStep,
    CrewRunStepStatus,
};
use opencot_protocol::ids::{CrewRunId, CrewStepId};
use opencot_protocol::events::first_crew_event_sequence_break;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::json;

use crate::crew::model::{project_crew_events, CrewRunProjection};
use crate::event_log::replay::ReplayStore;

/// Save a definition, replacing any previous version of the same crew.
///
/// The definition is validated first: a crew with duplicate member ids, a dangling
/// edge, an embedded agent identity or a cycle is refused before it can
/// reach a run.
pub fn save_definition(
    connection: &mut Connection,
    definition: &CrewDefinition,
    now: i64,
) -> Result<CrewDefinition> {
    let mut stored = definition.clone();
    stored
        .validate()
        .map_err(|error| anyhow!("invalid crew definition: {error}"))?;
    let report = validate_for_execution(&stored);
    if !report.valid {
        bail!(
            "crew {} cannot be saved: {}",
            stored.id,
            report.problems.join("; ")
        );
    }
    let created_at = existing_created_at(connection, stored.id.as_str())?.unwrap_or_else(|| {
        if stored.created_at == 0 {
            now
        } else {
            stored.created_at
        }
    });
    stored.created_at = created_at;
    stored.updated_at = now;

    let transaction = connection.transaction()?;
    let definition_json = serde_json::to_string(&stored)?;
    transaction.execute(
        "INSERT INTO crews (id, name, orchestration, definition_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
           name = excluded.name,
           orchestration = excluded.orchestration,
           definition_json = excluded.definition_json,
           updated_at = excluded.updated_at",
        params![
            stored.id.as_str(),
            stored.name,
            orchestration_name(stored.orchestration),
            definition_json,
            created_at,
            now,
        ],
    )?;
    transaction.execute(
        "DELETE FROM crew_members WHERE crew_id = ?1",
        params![stored.id.as_str()],
    )?;
    transaction.execute(
        "DELETE FROM crew_edges WHERE crew_id = ?1",
        params![stored.id.as_str()],
    )?;
    for (position, member) in stored.members.iter().enumerate() {
        transaction.execute(
            "INSERT INTO crew_members
                (crew_id, member_id, position, kind, role_name, enabled, lead, member_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                stored.id.as_str(),
                member.member_id(),
                i64::try_from(position)?,
                member.kind().as_str(),
                member.role_name(),
                i64::from(member.is_enabled()),
                i64::from(member.is_lead()),
                serde_json::to_string(member)?,
            ],
        )?;
    }
    for edge in &stored.edges {
        transaction.execute(
            "INSERT INTO crew_edges
                (crew_id, edge_id, from_member_id, to_member_id, condition_expr)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                stored.id.as_str(),
                edge.id,
                edge.from_member_id,
                edge.to_member_id,
                edge.condition,
            ],
        )?;
    }
    transaction.commit()?;
    Ok(stored)
}

pub fn get_definition(connection: &Connection, crew_id: &str) -> Result<Option<CrewDefinition>> {
    let raw = connection
        .query_row(
            "SELECT definition_json FROM crews WHERE id = ?1",
            params![crew_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    raw.map(|raw| {
        serde_json::from_str(&raw)
            .with_context(|| format!("parse stored crew definition {crew_id}"))
    })
    .transpose()
}

pub fn list_definitions(connection: &Connection) -> Result<Vec<CrewDefinition>> {
    let mut statement = connection.prepare("SELECT definition_json FROM crews ORDER BY id ASC")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut definitions = Vec::new();
    for row in rows {
        let raw = row?;
        definitions.push(serde_json::from_str(&raw).with_context(|| {
            format!("parse stored crew definition {raw}")
        })?);
    }
    Ok(definitions)
}

pub fn delete_definition(connection: &Connection, crew_id: &str) -> Result<bool> {
    let removed = connection.execute(
        "DELETE FROM crews WHERE id = ?1",
        params![crew_id],
    )?;
    Ok(removed > 0)
}

/// Persist a run's creation record: the immutable snapshot and the step roster.
///
/// Written before the `run-queued` event, in the caller's transaction, so a run
/// either has both or neither. Nothing about the run's *state* goes here — a
/// step's status is whatever the log says, which is why a process that dies
/// mid-step leaves nothing for recovery to misread.
pub fn persist_run_creation(
    transaction: &Transaction<'_>,
    run: &CrewRun,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO crew_runs (id, crew_id, configuration_snapshot_json, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO NOTHING",
        params![
            run.id.as_str(),
            run.crew_id.as_str(),
            serde_json::to_string(&run.configuration_snapshot)?,
            run.created_at,
        ],
    )?;
    for step in &run.steps {
        transaction.execute(
            "INSERT INTO crew_run_steps (run_id, step_id, member_id, step_order)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(run_id, step_id) DO NOTHING",
            params![
                run.id.as_str(),
                step.id.as_str(),
                step.member_id,
                i64::try_from(step.order)?,
            ],
        )?;
    }
    Ok(())
}

/// Every crew event of one run, oldest first.
///
/// The recovered `sequence` is checked with the protocol's own monotonicity
/// helper before it is returned, so a caller never folds a log it has not been
/// told is intact.
pub fn load_events(
    connection: &Connection,
    run_id: &CrewRunId,
    after_sequence: u64,
) -> Result<Vec<opencot_protocol::events::CrewEvent>> {
    let page = ReplayStore::replay_crew(connection, run_id, after_sequence, 10_000)?;
    if let Some((index, previous, sequence)) = first_crew_event_sequence_break(&page.events) {
        bail!(
            "crew run {run_id} has a broken event log at index {index}: \
             sequence {sequence} follows {previous}"
        );
    }
    Ok(page.events)
}

/// Rebuild a run by folding its event log.
///
/// This is the read path for run state, and the only one. A run whose `run-queued`
/// event is missing has no snapshot, so there is nothing to rebuild and the
/// answer is `None` rather than a half-populated record.
pub fn load_run(connection: &Connection, run_id: &CrewRunId) -> Result<Option<CrewRun>> {
    let events = load_events(connection, run_id, 0)?;
    let projection: CrewRunProjection = project_crew_events(run_id, &events);
    if projection.configuration_snapshot.is_none() {
        return Ok(None);
    }
    Ok(Some(projection.to_run()?))
}

/// The run as the log describes it, steps and handoffs included.
///
/// The projection is the richer view (attempts, unsupported capabilities, the
/// recorded status transitions); [`load_run`] is the DTO view built from it.
pub fn project_run(connection: &Connection, run_id: &CrewRunId) -> Result<Option<CrewRunProjection>> {
    let events = load_events(connection, run_id, 0)?;
    let projection = project_crew_events(run_id, &events);
    if projection.configuration_snapshot.is_none() {
        return Ok(None);
    }
    Ok(Some(projection))
}

pub fn list_run_ids(connection: &Connection) -> Result<Vec<String>> {
    ReplayStore::list_crew_run_ids(connection)
}

/// The artifacts a run recorded, read from the index the events maintain.
pub fn list_artifacts(
    connection: &Connection,
    run_id: &CrewRunId,
) -> Result<Vec<opencot_protocol::crews::CrewArtifactRef>> {
    let mut statement = connection.prepare(
        "SELECT artifact_id, kind, uri, mime_type, source_member_id, created_at
         FROM crew_run_artifacts WHERE run_id = ?1 ORDER BY created_at ASC, artifact_id ASC",
    )?;
    let rows = statement.query_map(params![run_id.as_str()], |row| {
        let kind_json: String = row.get(1)?;
        let kind = serde_json::from_str(&kind_json).unwrap_or(opencot_protocol::crews::CrewArtifactKind::Other);
        Ok(opencot_protocol::crews::CrewArtifactRef {
            artifact_id: row.get(0)?,
            kind,
            uri: row.get(2)?,
            mime_type: row.get(3)?,
            source_member_id: row.get(4)?,
            created_at: row.get(5)?,
        })
    })?;
    let mut artifacts = Vec::new();
    for row in rows {
        artifacts.push(row?);
    }
    Ok(artifacts)
}

/// The step roster recorded at creation, in orchestration order.
pub fn list_steps(connection: &Connection, run_id: &CrewRunId) -> Result<Vec<(CrewStepId, String, u32)>> {
    let mut statement = connection.prepare(
        "SELECT step_id, member_id, step_order FROM crew_run_steps
         WHERE run_id = ?1 ORDER BY step_order ASC",
    )?;
    let rows = statement.query_map(params![run_id.as_str()], |row| {
        Ok((
            CrewStepId::new(row.get::<_, String>(0)?),
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)? as u32,
        ))
    })?;
    let mut steps = Vec::new();
    for row in rows {
        steps.push(row?);
    }
    Ok(steps)
}

/// The member ids a cycle runs through, if the graph has one.
///
/// Three-colour depth-first search: a member that is *on the current stack* when
/// it is reached again is what closes a cycle, and the stack prefix up to that
/// member is the cycle. A member already fully explored is skipped, so a shared
/// node reached from two roots is not mistaken for a cycle.
/// Marks a member carries during the cycle search.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Unvisited,
    OnStack,
    Done,
}

pub fn find_cycle(definition: &CrewDefinition) -> Option<Vec<String>> {
    let mut marks: std::collections::BTreeMap<&str, Mark> = definition
        .members
        .iter()
        .map(|member| (member.member_id(), Mark::Unvisited))
        .collect();
    for member in &definition.members {
        if let Some(cycle) = visit_member(member.member_id(), definition, &mut marks, &mut Vec::new())
        {
            return Some(cycle);
        }
    }
    None
}

fn visit_member<'a>(
    member_id: &'a str,
    definition: &'a CrewDefinition,
    marks: &mut std::collections::BTreeMap<&'a str, Mark>,
    stack: &mut Vec<String>,
) -> Option<Vec<String>> {
    match marks.get(member_id).copied().unwrap_or(Mark::Unvisited) {
        Mark::Done => return None,
        Mark::OnStack => {
            let start = stack
                .iter()
                .position(|seen| seen == member_id)
                .unwrap_or(0);
            let mut cycle = stack[start..].to_vec();
            cycle.push(member_id.to_string());
            return Some(cycle);
        }
        Mark::Unvisited => {}
    }
    marks.insert(member_id, Mark::OnStack);
    stack.push(member_id.to_string());
    for edge in &definition.edges {
        if edge.from_member_id == member_id {
            if let Some(cycle) = visit_member(&edge.to_member_id, definition, marks, stack) {
                return Some(cycle);
            }
        }
    }
    stack.pop();
    marks.insert(member_id, Mark::Done);
    None
}

/// The result of checking a definition against what the host can execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReport {
    pub valid: bool,
    pub duplicate_member_ids: Vec<String>,
    pub dangling_edge_ids: Vec<String>,
    /// Orchestration modes the host cannot run. Reported, never downgraded.
    pub unsupported_orchestrations: Vec<CrewOrchestration>,
    pub cycle: Option<Vec<String>>,
    pub problems: Vec<String>,
}

/// Everything that would stop this crew from running, checked before a step is
/// spent. A cycle lands here, so a cyclic graph never reaches an executor.
pub fn validate_for_execution(definition: &CrewDefinition) -> ExecutionReport {
    let duplicate_member_ids = definition.duplicate_member_ids();
    let dangling_edge_ids = definition.dangling_edge_ids();
    let unsupported_orchestrations: Vec<CrewOrchestration> = CrewOrchestration::ALL
        .into_iter()
        .filter(|mode| !mode.is_enabled())
        .filter(|mode| *mode == definition.orchestration)
        .collect();
    let cycle = find_cycle(definition);
    let mut problems = Vec::new();
    if !duplicate_member_ids.is_empty() {
        problems.push(format!("duplicate member ids: {}", duplicate_member_ids.join(", ")));
    }
    if !dangling_edge_ids.is_empty() {
        problems.push(format!("dangling edge ids: {}", dangling_edge_ids.join(", ")));
    }
    if let Some(cycle) = &cycle {
        problems.push(format!("member graph has a cycle: {}", cycle.join(" -> ")));
    }
    if !unsupported_orchestrations.is_empty() {
        problems.push(format!(
            "host cannot execute {} orchestration",
            crate::crew::model::orchestration_name(definition.orchestration)
        ));
    }
    if definition.members.is_empty() {
        problems.push("a crew needs at least one member".to_string());
    }
    ExecutionReport {
        valid: problems.is_empty(),
        duplicate_member_ids,
        dangling_edge_ids,
        unsupported_orchestrations,
        cycle,
        problems,
    }
}

fn existing_created_at(connection: &Connection, crew_id: &str) -> Result<Option<i64>> {
    Ok(connection
        .query_row(
            "SELECT created_at FROM crews WHERE id = ?1",
            params![crew_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?)
}

fn orchestration_name(orchestration: CrewOrchestration) -> &'static str {
    crate::crew::model::orchestration_name(orchestration)
}

/// The status recorded for a run in the fold, for a caller that only needs it.
pub fn run_status(connection: &Connection, run_id: &CrewRunId) -> Result<Option<CrewRunStatus>> {
    Ok(project_run(connection, run_id)?.map(|projection| {
        projection
            .status
            .unwrap_or(CrewRunStatus::Queued)
    }))
}

/// The `run-queued` payload: the snapshot plus the roster, so a replay from
/// sequence 1 rebuilds the run without consulting any other table.
pub fn run_queued_payload(run: &CrewRun) -> serde_json::Value {
    json!({
        "crewId": run.crew_id.as_str(),
        "configurationSnapshot": run.configuration_snapshot,
        "steps": run.steps,
        "createdAt": run.created_at,
    })
}

/// Build the step roster for a definition: one step per member, in member order,
/// with a disabled member pre-settled as `skipped` so the timeline keeps its slot
/// and the loop walks straight past it.
pub fn build_steps(run_id: &CrewRunId, definition: &CrewDefinition) -> Result<Vec<CrewRunStep>> {
    let mut steps = Vec::with_capacity(definition.members.len());
    for (position, member) in definition.members.iter().enumerate() {
        steps.push(CrewRunStep {
            id: CrewStepId::new(format!("{}-s{}", run_id.as_str(), position + 1)),
            run_id: run_id.clone(),
            member_id: member.member_id().to_string(),
            order: u32::try_from(position)
                .map_err(|_| anyhow!("a crew with more than u32::MAX members is not supported"))?,
            status: if member.is_enabled() {
                CrewRunStepStatus::Pending
            } else {
                CrewRunStepStatus::Skipped
            },
            input_summary: None,
            output: None,
            tool_call_summaries: Vec::new(),
            artifact_refs: Vec::new(),
            error: None,
            started_at: None,
            finished_at: None,
        });
    }
    Ok(steps)
}

/// The `steps[].memberId` list a definition implies, for validation messages.
pub fn member_ids(definition: &CrewDefinition) -> Vec<String> {
    definition
        .members
        .iter()
        .map(|member: &CrewMember| member.member_id().to_string())
        .collect()
}

/// Edge endpoints, for validation messages.
pub fn edge_ids(definition: &CrewDefinition) -> Vec<String> {
    definition
        .edges
        .iter()
        .map(|edge: &CrewEdge| edge.id.clone())
        .collect()
}
