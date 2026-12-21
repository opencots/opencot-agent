// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! host-core owns crews and crew runs.
//!
//! Four things are true by construction here, not by convention:
//!
//! 1. **The event log is the only authority for run state.** A run's status, its
//!    steps, its handoffs and its resume point are all *folded* from
//!    `agent_events` by [`model::project_crew_events`]. There is no status column
//!    to fall out of sync, and recovery is the same read path as a normal read.
//! 2. **A run's configuration is pinned at creation.** [`runner::CrewRunner`]
//!    resolves the crew, the sessions, the expert versions, the model ids and the
//!    input once, stores them, and never reads the ambient catalog again. An
//!    expert upgrade cannot rewrite a historical run.
//! 3. **Only acyclic `sequential` runs.** `parallel` and `hierarchical` remain in
//!    the DTO and are refused by name — see [`model::ensure_supported_orchestration`].
//! 4. **A remote member is refused, never emulated.** [`runner::A2AExecutor`]
//!    reports an `a2a-execution` capability until the real bridge lands.

pub mod model;
pub mod policy;
pub mod repository;
pub mod runner;
pub mod transitions;

use anyhow::Result;
use opencot_protocol::commands::{
    CrewDeleteRequest, CrewDeleteResponse, CrewGetRequest, CrewGetResponse, CrewListResponse,
    CrewRunCancelRequest, CrewRunEventsRequest, CrewRunEventsResponse, CrewRunGetRequest,
    CrewRunGetResponse, CrewRunPauseRequest, CrewRunResumeRequest, CrewRunStartRequest,
    CrewRunStartResponse, CrewRunTransitionResponse, CrewSaveRequest, CrewSaveResponse,
    CrewValidateRequest, CrewValidateResponse, CREW_DELETE_METHOD, CREW_GET_METHOD,
    CREW_LIST_METHOD, CREW_RUN_CANCEL_METHOD, CREW_RUN_EVENTS_METHOD, CREW_RUN_GET_METHOD,
    CREW_RUN_PAUSE_METHOD, CREW_RUN_RESUME_METHOD, CREW_RUN_START_METHOD, CREW_SAVE_METHOD,
    CREW_VALIDATE_METHOD,
};
use opencot_protocol::ids::CrewRunId;
use serde_json::{json, Value};

use crate::HostState;

/// `crew.*` and `crewRun.*` RPC surface.
///
/// Follows the file conventions of the sibling routers: the method constants come
/// from `opencot_protocol::commands`, the request/response DTOs are the protocol
/// types verbatim, and an error is a JSON object with a numeric `code` plus an
/// `errorCode` the desktop layer can branch on.
pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        CREW_LIST_METHOD => rpc_list(state),
        CREW_GET_METHOD => rpc_get(state, params),
        CREW_SAVE_METHOD => rpc_save(state, params),
        CREW_DELETE_METHOD => rpc_delete(state, params),
        CREW_VALIDATE_METHOD => rpc_validate(params),
        CREW_RUN_START_METHOD => rpc_run_start(state, params),
        CREW_RUN_GET_METHOD => rpc_run_get(state, params),
        CREW_RUN_EVENTS_METHOD => rpc_run_events(state, params),
        CREW_RUN_PAUSE_METHOD => rpc_run_pause(state, params),
        CREW_RUN_RESUME_METHOD => rpc_run_resume(state, params),
        CREW_RUN_CANCEL_METHOD => rpc_run_cancel(state, params),
        _ => return None,
    };
    Some(result)
}

fn rpc_list(state: &mut HostState) -> Result<Value, Value> {
    let crews = repository::list_definitions(&state.runtime).map_err(storage_error)?;
    serde_json::to_value(CrewListResponse { crews }).map_err(storage_error)
}

fn rpc_get(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewGetRequest>(params)?;
    let definition = repository::get_definition(&state.runtime, request.crew_id.as_str())
        .map_err(storage_error)?
        .ok_or_else(|| not_found(&request.crew_id))?;
    serde_json::to_value(CrewGetResponse { definition }).map_err(storage_error)
}

fn rpc_save(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewSaveRequest>(params)?;
    request.validate().map_err(invalid_params)?;
    let definition = repository::save_definition(
        &mut state.runtime,
        &request.definition,
        crate::now_ms_public(),
    )
    .map_err(invalid_params)?;
    serde_json::to_value(CrewSaveResponse { definition }).map_err(storage_error)
}

fn rpc_delete(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewDeleteRequest>(params)?;
    let deleted = repository::delete_definition(&state.runtime, request.crew_id.as_str())
        .map_err(storage_error)?;
    serde_json::to_value(CrewDeleteResponse { deleted }).map_err(storage_error)
}

fn rpc_validate(params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewValidateRequest>(params)?;
    request.validate().map_err(invalid_params)?;
    let report = repository::validate_for_execution(&request.definition);
    serde_json::to_value(CrewValidateResponse {
        valid: report.valid,
        duplicate_member_ids: report.duplicate_member_ids,
        dangling_edge_ids: report.dangling_edge_ids,
        // Reported, never silently downgraded to `sequential`.
        unsupported_orchestrations: report.unsupported_orchestrations,
    })
    .map_err(storage_error)
}

fn rpc_run_start(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunStartRequest>(params)?;
    request.validate().map_err(invalid_params)?;
    let definition = repository::get_definition(&state.runtime, request.crew_id.as_str())
        .map_err(storage_error)?
        .ok_or_else(|| not_found(&request.crew_id))?;
    // The host wires no member executor for this build: every member kind would
    // report an honest unsupported outcome. Creating the run is still the useful,
    // honest half — a `queued` run plus a durable snapshot the caller can inspect
    // — and refusing the whole call would hide that the crew itself is valid.
    let crew_runner = runner::CrewRunner::new();
    let run = crew_runner
        .create_run(
            &mut state.runtime,
            &definition,
            &request.input,
            request.session_id.as_ref().map(|id| id.as_str()),
            request.model_id.as_deref(),
            crate::now_ms_public(),
        )
        .map_err(invalid_params)?;
    serde_json::to_value(CrewRunStartResponse { run }).map_err(storage_error)
}

fn rpc_run_get(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunGetRequest>(params)?;
    let run = repository::load_run(&state.runtime, &request.run_id)
        .map_err(storage_error)?
        .ok_or_else(|| run_not_found(&request.run_id))?;
    serde_json::to_value(CrewRunGetResponse { run }).map_err(storage_error)
}

fn rpc_run_events(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunEventsRequest>(params)?;
    let events = repository::load_events(
        &state.runtime,
        &request.run_id,
        request.after_sequence.unwrap_or(0),
    )
    .map_err(storage_error)?;
    serde_json::to_value(CrewRunEventsResponse { events }).map_err(storage_error)
}

fn rpc_run_pause(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunPauseRequest>(params)?;
    let crew_runner = runner::CrewRunner::new();
    let run = crew_runner
        .pause_run(&mut state.runtime, &request.run_id)
        .map_err(invalid_params)?;
    serde_json::to_value(CrewRunTransitionResponse { run }).map_err(storage_error)
}

fn rpc_run_resume(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunResumeRequest>(params)?;
    let crew_runner = runner::CrewRunner::new();
    let run = crew_runner
        .resume_run(&mut state.runtime, &request.run_id)
        .map_err(invalid_params)?;
    serde_json::to_value(CrewRunTransitionResponse { run }).map_err(storage_error)
}

fn rpc_run_cancel(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let request = parse::<CrewRunCancelRequest>(params)?;
    let crew_runner = runner::CrewRunner::new();
    let run = crew_runner
        .cancel_run(
            &mut state.runtime,
            &request.run_id,
            request.reason.as_deref().unwrap_or("cancelled by user"),
        )
        .map_err(invalid_params)?;
    serde_json::to_value(CrewRunTransitionResponse { run }).map_err(storage_error)
}

fn parse<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, Value> {
    serde_json::from_value(params.clone()).map_err(invalid_params)
}

fn invalid_params(error: impl std::fmt::Display) -> Value {
    let message = error.to_string();
    let code = if message.starts_with(transitions::ILLEGAL_TRANSITION) {
        "ILLEGAL_CREW_RUN_TRANSITION"
    } else if message.starts_with("UNSUPPORTED_ORCHESTRATION") {
        "UNSUPPORTED_ORCHESTRATION"
    } else if message.contains("UNSUPPORTED") {
        "UNSUPPORTED_CAPABILITY"
    } else {
        "INVALID_ARGUMENT"
    };
    json!({ "code": -32602, "errorCode": code, "message": message })
}

fn storage_error(error: impl std::fmt::Display) -> Value {
    json!({ "code": -32001, "errorCode": "STORAGE_ERROR", "message": error.to_string() })
}

fn not_found(crew_id: &opencot_protocol::ids::CrewId) -> Value {
    json!({ "code": -32004, "errorCode": "NOT_FOUND", "message": format!("crew not found: {crew_id}") })
}

fn run_not_found(run_id: &CrewRunId) -> Value {
    json!({ "code": -32004, "errorCode": "NOT_FOUND", "message": format!("crew run not found: {run_id}") })
}
