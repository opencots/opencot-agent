// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors to anonymize test fixtures.

use opencot_protocol::{
    errors::ProtocolErrorCode,
    transport::{decode_json_line, encode_json_line, TransportError, MAX_JSON_LINE_BYTES},
    IntentDescriptor, IntentInstallRequest, IntentInstallResponse, IntentInvocation,
    IntentResolveSlashRequest, IntentResolveSlashResponse, IntentResult, IntentShowRequest,
    IntentShowResponse, IntentUninstallRequest, IntentUninstallResponse, OperationId,
    PermissionDecideRequest, PermissionDecideResult, PermissionDecision, ProgressPage,
    ProgressReplayRequest, RegistrySnapshot, RpcError, RpcFrame, RpcId, RpcNotification,
    RpcRequest, RunId, INTENT_INSTALL_METHOD, INTENT_INVOKE_METHOD, INTENT_LIST_METHOD,
    INTENT_RESOLVE_SLASH_METHOD, INTENT_SHOW_METHOD, INTENT_UNINSTALL_METHOD,
    PERMISSION_DECIDE_METHOD, PROGRESS_REPLAY_METHOD, PROGRESS_SUBSCRIBE_METHOD,
    REGISTRY_SNAPSHOT_METHOD,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    env, fmt,
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use thiserror::Error;

#[derive(Error)]
pub enum ClientError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    #[error("typed payload serialization or decoding failed")]
    Serialization(#[from] serde_json::Error),
    #[error("RPC error {}", .0.code)]
    Rpc(RpcError),
    #[error("host-core exited before sending a frame")]
    Eof,
    #[error("unexpected RPC frame")]
    UnexpectedFrame,
    /// A crew argument problem. It has no RPC behind it, so it carries no
    /// protocol code and always exits 1 — the same as a transport failure,
    /// because from the shell's point of view neither reached a host.
    #[error("{0}")]
    Command(String),
}

impl ClientError {
    /// Stable exit code mapping. CLI commands return this to the shell
    /// so a wrapper script can branch on the typed protocol error
    /// rather than parsing the human-readable message. Mappings:
    ///
    /// * `INTENT_NOT_FOUND` → 4
    /// * `INTENT_SCHEMA_VIOLATION` → 5
    /// * `GENERATION_STALE` / `PLUGIN_GENERATION_STALE` → 6
    /// * `INVALID_REQUEST` → 2
    /// * everything else (including raw transport / IO errors) → 1
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Rpc(rpc) => exit_code_for_protocol(rpc),
            _ => 1,
        }
    }

    /// Pull the typed protocol error code string (e.g. `"INTENT_NOT_FOUND"`)
    /// from an `Rpc` variant. Returns `None` for non-typed transport /
    /// IO errors.
    pub fn protocol_error_code(&self) -> Option<ProtocolErrorCode> {
        let ClientError::Rpc(rpc) = self else {
            return None;
        };
        let raw = rpc.message.as_str();
        // The wire envelope can place the typed code either in the
        // human message (legacy path) or in the `errorCode` field of
        // `data`. Try both, then fall back to parsing the JSONRPC
        // error code against the protocol's numeric table.
        if let Some(code) = parse_leading_error_code(raw) {
            return Some(code);
        }
        rpc_protocol_error_code(rpc)
    }
}

impl fmt::Debug for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(error) => formatter
                .debug_struct("Rpc")
                .field("code", &error.code)
                .finish(),
            _ => formatter.write_str(&self.to_string()),
        }
    }
}

/// Try to lift the typed protocol error code out of a `Rpc`'s
/// `data.errorCode` field (newer wire shape) or numeric `code`
/// (legacy path).
fn rpc_protocol_error_code(rpc: &RpcError) -> Option<ProtocolErrorCode> {
    // Two distinct wire shapes reach this parser:
    //
    // 1. Modern envelope: `data.errorCode` carries the typed SCREAMING_SNAKE_CASE
    //    string. This is the only source that disambiguates the
    //    intent-specific codes (`INTENT_NOT_FOUND` vs `NOT_FOUND`,
    //    `INTENT_SCHEMA_VIOLATION` vs `INVALID_REQUEST`, `GENERATION_STALE`
    //    vs `PLUGIN_GENERATION_STALE`).
    // 2. Legacy envelope: `data` is `None`; the typed code is embedded
    //    in the human `message` head (`"INTENT_NOT_FOUND: …"`).
    //
    // The numeric `code` field is the JSON-RPC convention and overlaps
    // between unrelated typed codes (`-32602` covers both
    // `INVALID_REQUEST` and `INTENT_SCHEMA_VIOLATION`), so it must
    // only be consulted when neither typed source is available.
    if let Some(data) = &rpc.data {
        if let Some(code) = data.get("errorCode").and_then(Value::as_str) {
            if let Some(parsed) = parse_protocol_code_string(code) {
                return Some(parsed);
            }
            // `data.errorCode` was present but unrecognisable — don't
            // mask it with the coarser numeric lookup below.
            return None;
        }
    }
    if rpc.data.is_none() {
        // Legacy envelope: lift the typed code out of the message
        // head before falling through to the numeric table.
        if let Some(parsed) = parse_leading_error_code(&rpc.message) {
            return Some(parsed);
        }
    }
    // Numeric → protocol table. The host uses the same numeric range
    // as JSON-RPC conventions (-32602 / -32004 / -32008 / -32013 / …).
    // Last-resort fallback for envelopes that carry neither
    // `data.errorCode` nor a legacy message head.
    match rpc.code {
        -32602 => Some(ProtocolErrorCode::InvalidRequest),
        -32004 => Some(ProtocolErrorCode::NotFound),
        -32008 => Some(ProtocolErrorCode::InvalidState),
        -32013 => Some(ProtocolErrorCode::GenerationStale),
        _ => None,
    }
}

fn parse_protocol_code_string(raw: &str) -> Option<ProtocolErrorCode> {
    // The protocol's `as_str` returns the SCREAMING_SNAKE_CASE string
    // for each variant. We match on those. New codes that haven't
    // been added here fall through to `None` and the CLI falls back
    // to exit-code 1.
    match raw {
        "INVALID_REQUEST" => Some(ProtocolErrorCode::InvalidRequest),
        "SESSION_NOT_FOUND" => Some(ProtocolErrorCode::SessionNotFound),
        "RUN_NOT_FOUND" => Some(ProtocolErrorCode::RunNotFound),
        "INVALID_RUN_TRANSITION" => Some(ProtocolErrorCode::InvalidRunTransition),
        "ABORTED" => Some(ProtocolErrorCode::Aborted),
        "TIMEOUT" => Some(ProtocolErrorCode::Timeout),
        "TOOL_DENIED" => Some(ProtocolErrorCode::ToolDenied),
        "PLUGIN_GENERATION_STALE" => Some(ProtocolErrorCode::PluginGenerationStale),
        "CONFLICT" => Some(ProtocolErrorCode::Conflict),
        "NOT_FOUND" => Some(ProtocolErrorCode::NotFound),
        "PERMISSION_DENIED" => Some(ProtocolErrorCode::PermissionDenied),
        "PROTOCOL_VERSION_UNSUPPORTED" => Some(ProtocolErrorCode::ProtocolVersionUnsupported),
        "DUPLICATE_OPERATION" => Some(ProtocolErrorCode::DuplicateOperation),
        "OPERATION_NOT_PENDING" => Some(ProtocolErrorCode::OperationNotPending),
        "CAPABILITY_NOT_SUPPORTED" => Some(ProtocolErrorCode::CapabilityNotSupported),
        "GENERATION_STALE" => Some(ProtocolErrorCode::GenerationStale),
        "MOUNT_STALE" => Some(ProtocolErrorCode::MountStale),
        "INVALID_STATE" => Some(ProtocolErrorCode::InvalidState),
        "INTERNAL" => Some(ProtocolErrorCode::Internal),
        "EDIT_CONFLICT" => Some(ProtocolErrorCode::EditConflict),
        "HOOK_REJECTED" => Some(ProtocolErrorCode::HookRejected),
        "INTENT_NOT_FOUND" => Some(ProtocolErrorCode::IntentNotFound),
        "INTENT_DISABLED" => Some(ProtocolErrorCode::IntentDisabled),
        "TOOL_RATE_LIMITED" => Some(ProtocolErrorCode::ToolRateLimited),
        "SUMMARY_IN_PROGRESS" => Some(ProtocolErrorCode::SummaryInProgress),
        "EDIT_REJECTED" => Some(ProtocolErrorCode::EditRejected),
        "INTENT_SCHEMA_VIOLATION" => Some(ProtocolErrorCode::IntentSchemaViolation),
        _ => None,
    }
}

/// When the host encodes the typed code into the human message (the
/// historical `intent_error_to_wire` style: `"INTENT_NOT_FOUND: …"`),
/// we can recover it by stripping everything past the first colon.
fn parse_leading_error_code(raw: &str) -> Option<ProtocolErrorCode> {
    let head = raw.split(':').next().unwrap_or(raw).trim();
    parse_protocol_code_string(head)
}

fn exit_code_for_protocol(rpc: &RpcError) -> u8 {
    // `rpc_protocol_error_code` already walks the priority chain:
    // `data.errorCode` → legacy message head → numeric table. We
    // only need to translate the resolved typed code into the brief
    // 9.7 exit codes here.
    match rpc_protocol_error_code(rpc) {
        Some(ProtocolErrorCode::IntentNotFound) => 4,
        Some(ProtocolErrorCode::IntentSchemaViolation) => 5,
        Some(ProtocolErrorCode::GenerationStale)
        | Some(ProtocolErrorCode::PluginGenerationStale) => 6,
        Some(ProtocolErrorCode::InvalidRequest) => 2,
        // Any other typed code (NOT_FOUND, TOOL_DENIED, INTERNAL, …)
        // and the unrecognised-envelope fallback both surface as 1.
        Some(_) | None => 1,
    }
}

pub struct RpcConnection<R: BufRead, W: Write> {
    reader: R,
    writer: W,
    next_id: i64,
    pending_notifications: VecDeque<RpcNotification>,
}

impl<R: BufRead, W: Write> RpcConnection<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            next_id: 1,
            pending_notifications: VecDeque::new(),
        }
    }

    pub fn writer(&self) -> &W {
        &self.writer
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.call_typed(method, &params)
    }

    pub fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &Req,
    ) -> Result<Resp, ClientError> {
        let params = serde_json::to_value(params)?;
        let id = RpcId::Number(self.next_id);
        self.next_id += 1;
        let request = RpcRequest::new(id.clone(), method, params);
        self.writer
            .write_all(encode_json_line(&request)?.as_bytes())?;
        self.writer.flush()?;

        loop {
            let (frame, has_result) = self.read_frame()?;
            match frame {
                RpcFrame::Response(response) if response.id == Some(id.clone()) => {
                    if let Some(error) = response.error {
                        return Err(ClientError::Rpc(error));
                    }
                    if !has_result {
                        return Err(ClientError::UnexpectedFrame);
                    }
                    let result = response.result.unwrap_or(Value::Null);
                    return Ok(serde_json::from_value(result)?);
                }
                RpcFrame::Response(_) => continue,
                RpcFrame::Notification(notification) => {
                    self.pending_notifications.push_back(notification);
                }
                // RpcFrame is untagged and its Request variant precedes Notification.
                RpcFrame::Request(request) if request.id.is_none() => {
                    self.pending_notifications
                        .push_back(RpcNotification::new(request.method, request.params));
                }
                RpcFrame::Request(_) => return Err(ClientError::UnexpectedFrame),
            }
        }
    }

    pub fn invoke_intent(
        &mut self,
        invocation: &IntentInvocation,
    ) -> Result<IntentResult, ClientError> {
        self.call_typed(INTENT_INVOKE_METHOD, invocation)
    }

    pub fn list_intents(&mut self) -> Result<Vec<IntentDescriptor>, ClientError> {
        self.call_typed(INTENT_LIST_METHOD, &json!({}))
    }

    pub fn show_intent(
        &mut self,
        request: &IntentShowRequest,
    ) -> Result<IntentShowResponse, ClientError> {
        self.call_typed(INTENT_SHOW_METHOD, request)
    }

    pub fn resolve_slash(
        &mut self,
        request: &IntentResolveSlashRequest,
    ) -> Result<IntentResolveSlashResponse, ClientError> {
        self.call_typed(INTENT_RESOLVE_SLASH_METHOD, request)
    }

    pub fn install_intent(
        &mut self,
        request: &IntentInstallRequest,
    ) -> Result<IntentInstallResponse, ClientError> {
        self.call_typed(INTENT_INSTALL_METHOD, request)
    }

    pub fn uninstall_intent(
        &mut self,
        request: &IntentUninstallRequest,
    ) -> Result<IntentUninstallResponse, ClientError> {
        self.call_typed(INTENT_UNINSTALL_METHOD, request)
    }

    pub fn subscribe_progress(&mut self, run_id: &RunId) -> Result<Value, ClientError> {
        self.call_typed(PROGRESS_SUBSCRIBE_METHOD, &json!({ "runId": run_id }))
    }

    pub fn registry_snapshot(&mut self) -> Result<RegistrySnapshot, ClientError> {
        self.call_typed(REGISTRY_SNAPSHOT_METHOD, &json!({}))
    }

    pub fn replay_progress(
        &mut self,
        request: &ProgressReplayRequest,
    ) -> Result<ProgressPage, ClientError> {
        self.call_typed(PROGRESS_REPLAY_METHOD, request)
    }

    pub fn decide_permission_request(
        &mut self,
        request: &PermissionDecideRequest,
    ) -> Result<PermissionDecideResult, ClientError> {
        self.call_typed(PERMISSION_DECIDE_METHOD, request)
    }

    pub fn decide_permission(
        &mut self,
        operation_id: &OperationId,
        decision: &PermissionDecision,
    ) -> Result<Value, ClientError> {
        self.call_typed(
            PERMISSION_DECIDE_METHOD,
            &json!({ "operationId": operation_id, "decision": decision }),
        )
    }

    pub fn next_notification(&mut self) -> Result<RpcNotification, ClientError> {
        if let Some(notification) = self.pending_notifications.pop_front() {
            return Ok(notification);
        }
        match self.read_frame()?.0 {
            RpcFrame::Notification(notification) => Ok(notification),
            RpcFrame::Request(request) if request.id.is_none() => {
                Ok(RpcNotification::new(request.method, request.params))
            }
            _ => Err(ClientError::UnexpectedFrame),
        }
    }

    fn read_frame(&mut self) -> Result<(RpcFrame, bool), ClientError> {
        let mut line = String::new();
        let bytes = (&mut self.reader)
            .take((MAX_JSON_LINE_BYTES + 1) as u64)
            .read_line(&mut line)?;
        if bytes == 0 {
            return Err(ClientError::Eof);
        }
        if bytes > MAX_JSON_LINE_BYTES {
            return Err(ClientError::Transport(TransportError::FrameTooLarge));
        }
        let value: Value = decode_json_line(&line)?;
        let has_result = value.get("result").is_some();
        let frame = serde_json::from_value(value).map_err(TransportError::Deserialize)?;
        Ok((frame, has_result))
    }
}

pub struct HostClient {
    child: Child,
    connection: RpcConnection<BufReader<ChildStdout>, ChildStdin>,
}

impl HostClient {
    pub fn spawn() -> Result<Self, Box<dyn std::error::Error>> {
        let binary = host_binary()?;
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().ok_or("host stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("host stdout unavailable")?;
        Ok(Self {
            child,
            connection: RpcConnection::new(BufReader::new(stdout), stdin),
        })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.connection.call(method, params)
    }

    pub fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &Req,
    ) -> Result<Resp, ClientError> {
        self.connection.call_typed(method, params)
    }

    pub fn next_notification(&mut self) -> Result<RpcNotification, ClientError> {
        self.connection.next_notification()
    }

    pub fn invoke_intent(
        &mut self,
        invocation: &IntentInvocation,
    ) -> Result<IntentResult, ClientError> {
        self.connection.invoke_intent(invocation)
    }

    pub fn list_intents(&mut self) -> Result<Vec<IntentDescriptor>, ClientError> {
        self.connection.list_intents()
    }

    pub fn show_intent(
        &mut self,
        request: &IntentShowRequest,
    ) -> Result<IntentShowResponse, ClientError> {
        self.connection.show_intent(request)
    }

    pub fn resolve_slash(
        &mut self,
        request: &IntentResolveSlashRequest,
    ) -> Result<IntentResolveSlashResponse, ClientError> {
        self.connection.resolve_slash(request)
    }

    pub fn install_intent(
        &mut self,
        request: &IntentInstallRequest,
    ) -> Result<IntentInstallResponse, ClientError> {
        self.connection.install_intent(request)
    }

    pub fn uninstall_intent(
        &mut self,
        request: &IntentUninstallRequest,
    ) -> Result<IntentUninstallResponse, ClientError> {
        self.connection.uninstall_intent(request)
    }

    pub fn subscribe_progress(&mut self, run_id: &RunId) -> Result<Value, ClientError> {
        self.connection.subscribe_progress(run_id)
    }

    pub fn registry_snapshot(&mut self) -> Result<RegistrySnapshot, ClientError> {
        self.connection.registry_snapshot()
    }

    pub fn replay_progress(
        &mut self,
        request: &ProgressReplayRequest,
    ) -> Result<ProgressPage, ClientError> {
        self.connection.replay_progress(request)
    }

    pub fn decide_permission_request(
        &mut self,
        request: &PermissionDecideRequest,
    ) -> Result<PermissionDecideResult, ClientError> {
        self.connection.decide_permission_request(request)
    }

    pub fn decide_permission(
        &mut self,
        operation_id: &OperationId,
        decision: &PermissionDecision,
    ) -> Result<Value, ClientError> {
        self.connection.decide_permission(operation_id, decision)
    }
}

impl Drop for HostClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn host_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(path) = env::var_os("OPENCOT_HOST_CORE_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!("OPENCOT_HOST_CORE_BIN does not exist: {}", path.display()).into());
    }
    let mut candidates = Vec::new();
    let root = env::current_dir()?;
    let executable_parent = env::current_exe()?.parent().map(PathBuf::from);
    candidates.extend(host_binary_candidates(&root, executable_parent.as_deref()));
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| "host-core binary not found; build native/opencot-host-core first".into())
}

fn host_binary_candidates(
    root: &std::path::Path,
    executable_parent: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut candidates = vec![
        root.join("target/debug/opencot-host-core.exe"),
        root.join("target/debug/opencot-host-core"),
    ];
    if let Some(parent) = root.parent() {
        candidates.push(parent.join("target/debug/opencot-host-core.exe"));
        candidates.push(parent.join("target/debug/opencot-host-core"));
    }
    candidates.extend([
        root.join("native/target/debug/opencot-host-core.exe"),
        root.join("native/target/debug/opencot-host-core"),
    ]);
    if let Some(parent) = executable_parent {
        candidates.push(parent.join("opencot-host-core.exe"));
        candidates.push(parent.join("opencot-host-core"));
    }
    candidates
}

// ---------------------------------------------------------------------------
// `crew` — the minimum surface that makes a crew run debuggable without
// Electron.
//
// ---------------------------------------------------------------------------
//
// Four verbs, no state of their own. Each one is a *pure* mapping from parsed
// argv to one host method, which is what makes `tests/crew_commands.rs`
// possible without a host process: the connection is a parameter, so a test
// hands it two in-memory halves and asserts on the frames.
//
//   crew list                          → crew.list
//   crew validate <crewId|--json FILE> → crew.validate
//   crew run <crewId> [input]          → crewRun.start  (the host creates the
//                                       run, queues it, and starts it — there is
//                                       no separate `crewRun.create` in the
//                                       protocol)
//   crew cancel <runId>                → crewRun.cancel
//
// Two rules the surface keeps:
//
//  1. **No local validation of host state.** A crew id the host does not know is
//     the host's `NOT_FOUND`, surfaced with its own message and exit code — not
//     an invented "no such crew" from the CLI.
//  2. **A host refusal is a CLI error, never a panic.** Everything below returns
//     `Result<_, ClientError>`, so an `UNSUPPORTED_ORCHESTRATION` reaches the
//     shell through the same path as any other RPC error.

/// A parsed `crew …` invocation.
#[derive(Debug, Clone, PartialEq)]
pub enum CrewCommand {
    /// `crew list`
    List { json: bool },
    /// `crew validate <crewId>` — or, with `--file`, validate a definition the
    /// caller has not saved yet.
    Validate {
        crew_id: Option<String>,
        file: Option<String>,
        json: bool,
    },
    /// `crew run <crewId> [input…]`
    Run {
        crew_id: String,
        input: String,
        session_id: Option<String>,
        model_id: Option<String>,
        json: bool,
    },
    /// `crew cancel <runId> [--reason TEXT]`
    Cancel {
        run_id: String,
        reason: Option<String>,
        json: bool,
    },
}

/// Parse the argv *after* the literal `crew` token.
pub fn parse_crew_command(args: &[String]) -> Result<CrewCommand, CrewCommandError> {
    let sub = args
        .first()
        .map(String::as_str)
        .ok_or(CrewCommandError::from("crew requires a subcommand: list | validate | run | cancel"))?;
    let rest = &args[1..];
    match sub {
        "list" => Ok(CrewCommand::List {
            json: flag(rest, "--json"),
        }),
        "validate" => parse_crew_validate(rest),
        "run" => parse_crew_run(rest),
        "cancel" => parse_crew_cancel(rest),
        other => Err(CrewCommandError(format!("unknown crew subcommand: {other}"))),
    }
}

fn parse_crew_validate(args: &[String]) -> Result<CrewCommand, CrewCommandError> {
    let mut crew_id = None;
    let mut file = None;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--file" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(CrewCommandError::from("--file requires a path"));
                };
                file = Some(value.clone());
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(CrewCommandError(format!(
                    "unknown option for crew validate: {other}"
                )))
            }
            other if crew_id.is_none() && file.is_none() => crew_id = Some(other.to_owned()),
            other => {
                return Err(CrewCommandError(format!(
                    "crew validate takes one crew id, got an extra argument: {other}"
                )))
            }
        }
        index += 1;
    }
    if crew_id.is_none() && file.is_none() {
        return Err(CrewCommandError(
            "crew validate requires a crew id or --file <path>".into(),
        ));
    }
    Ok(CrewCommand::Validate { crew_id, file, json })
}

fn parse_crew_run(args: &[String]) -> Result<CrewCommand, CrewCommandError> {
    let mut crew_id = None;
    let mut session_id = None;
    let mut model_id = None;
    let mut input: Vec<String> = Vec::new();
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--session" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(CrewCommandError::from("--session requires an id"));
                };
                session_id = Some(value.clone());
                index += 1;
            }
            "--model" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(CrewCommandError::from("--model requires an id"));
                };
                model_id = Some(value.clone());
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(CrewCommandError(format!("unknown option for crew run: {other}")))
            }
            other if crew_id.is_none() => crew_id = Some(other.to_owned()),
            other => input.push(other.to_owned()),
        }
        index += 1;
    }
    let Some(crew_id) = crew_id else {
        return Err(CrewCommandError::from("crew run requires a crew id"));
    };
    Ok(CrewCommand::Run {
        crew_id,
        input: input.join(" "),
        session_id,
        model_id,
        json,
    })
}

fn parse_crew_cancel(args: &[String]) -> Result<CrewCommand, CrewCommandError> {
    let mut run_id = None;
    let mut reason = None;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--reason" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(CrewCommandError::from("--reason requires text"));
                };
                reason = Some(value.clone());
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(CrewCommandError(format!(
                    "unknown option for crew cancel: {other}"
                )))
            }
            other if run_id.is_none() => run_id = Some(other.to_owned()),
            other => {
                return Err(CrewCommandError(format!(
                    "crew cancel takes one run id, got an extra argument: {other}"
                )))
            }
        }
        index += 1;
    }
    let Some(run_id) = run_id else {
        return Err(CrewCommandError::from("crew cancel requires a run id"));
    };
    Ok(CrewCommand::Cancel { run_id, reason, json })
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

/// A crew argument problem. Not a `ClientError`: there is no RPC behind it, so
/// it is a plain message and the shell's exit code 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewCommandError(pub String);

impl From<&str> for CrewCommandError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

impl From<String> for CrewCommandError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl std::fmt::Display for CrewCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CrewCommandError {}

/// The one host method a crew verb maps to. Exposed so the tests can assert the
/// mapping without parsing a frame.
pub fn crew_command_method(command: &CrewCommand) -> &'static str {
    match command {
        CrewCommand::List { .. } => opencot_protocol::commands::CREW_LIST_METHOD,
        CrewCommand::Validate { .. } => opencot_protocol::commands::CREW_VALIDATE_METHOD,
        CrewCommand::Run { .. } => opencot_protocol::commands::CREW_RUN_START_METHOD,
        CrewCommand::Cancel { .. } => opencot_protocol::commands::CREW_RUN_CANCEL_METHOD,
    }
}

/// The params a crew verb sends.
pub fn crew_command_params(
    command: &CrewCommand,
    definition: Option<Value>,
) -> Result<Value, CrewCommandError> {
    match command {
        CrewCommand::List { .. } => Ok(json!({})),
        CrewCommand::Validate { crew_id, file, .. } => {
            // `--file` validates a definition that is not saved yet, so it
            // carries the definition itself. The id is still required by the
            // protocol DTO, and it is read out of the file rather than guessed.
            match (crew_id, file, definition) {
                (_, _, Some(definition)) => Ok(json!({ "definition": definition })),
                (Some(crew_id), None, None) => Ok(json!({ "definition": { "id": crew_id } })),
                (None, Some(_), None) => Err(CrewCommandError(
                    "crew validate --file needs the definition's contents".into(),
                )),
                _ => Ok(json!({})),
            }
        }
        CrewCommand::Run {
            crew_id,
            input,
            session_id,
            model_id,
            ..
        } => {
            let mut params = json!({ "crewId": crew_id, "input": input });
            if let Some(session_id) = session_id {
                params["sessionId"] = json!(session_id);
            }
            if let Some(model_id) = model_id {
                params["modelId"] = json!(model_id);
            }
            Ok(params)
        }
        CrewCommand::Cancel { run_id, reason, .. } => {
            let mut params = json!({ "runId": run_id });
            if let Some(reason) = reason {
                params["reason"] = json!(reason);
            }
            Ok(params)
        }
    }
}

/// Run one crew verb against a live connection.
pub fn run_crew_command<C>(
    connection: &mut C,
    command: &CrewCommand,
    definition: Option<Value>,
) -> Result<Value, ClientError>
where
    C: CrewTransport,
{
    let method = crew_command_method(command);
    let params = crew_command_params(command, definition)
        .map_err(|error| ClientError::Command(error.to_string()))?;
    connection.crew_call(method, params)
}

/// The narrow transport a crew verb needs.
///
/// Two implementations exist — the live [`RpcConnection`] and the in-memory
/// double in `tests/crew_commands.rs` — and both are one call wide, so a crew
/// verb can never grow a dependency the test double has to fake.
pub trait CrewTransport {
    fn crew_call(&mut self, method: &str, params: Value) -> Result<Value, ClientError>;
}

impl<R: BufRead, W: Write> CrewTransport for RpcConnection<R, W> {
    fn crew_call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.call(method, params)
    }
}

impl CrewTransport for HostClient {
    fn crew_call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.call(method, params)
    }
}

#[cfg(test)]
mod tests {
    use super::{exit_code_for_protocol, host_binary_candidates, HostClient, RpcConnection};
    use opencot_protocol::errors::ProtocolErrorCode;
    use opencot_protocol::RpcError;
    use serde_json::json;
    use std::path::Path;

    /// Construct an `RpcError` carrying a typed `errorCode` in
    /// `data.errorCode` (the current wire shape) and a numeric code
    /// for the legacy path's reference table.
    fn rpc_error_with_error_code(code: i64, error_code: &str, message: &str) -> RpcError {
        RpcError {
            code,
            message: message.to_string(),
            data: Some(json!({ "errorCode": error_code })),
        }
    }

    /// Construct an `RpcError` whose typed code lives only in the
    /// legacy `CODE: ...` message head — used to verify the
    /// `parse_leading_error_code` fallback path.
    fn rpc_error_with_legacy_message_head(code: i64, error_code: &str, message: &str) -> RpcError {
        RpcError {
            code,
            message: format!("{error_code}: {message}"),
            data: None,
        }
    }

    #[test]
    fn exit_code_is_four_for_intent_not_found_via_error_code_field() {
        let rpc = rpc_error_with_error_code(-32004, "INTENT_NOT_FOUND", "no such intent");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 4);
        assert_eq!(exit_code_for_protocol(&rpc), 4);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::IntentNotFound)
        );
    }

    #[test]
    fn exit_code_is_five_for_intent_schema_violation_via_error_code_field() {
        let rpc = rpc_error_with_error_code(-32602, "INTENT_SCHEMA_VIOLATION", "bad input");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 5);
        assert_eq!(exit_code_for_protocol(&rpc), 5);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::IntentSchemaViolation)
        );
    }

    #[test]
    fn exit_code_is_six_for_generation_stale_via_error_code_field() {
        let rpc = rpc_error_with_error_code(-32013, "GENERATION_STALE", "stale generation");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 6);
        assert_eq!(exit_code_for_protocol(&rpc), 6);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::GenerationStale)
        );
    }

    #[test]
    fn exit_code_is_six_for_plugin_generation_stale_via_error_code_field() {
        let rpc = rpc_error_with_error_code(-32013, "PLUGIN_GENERATION_STALE", "stale plugin");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 6);
        assert_eq!(exit_code_for_protocol(&rpc), 6);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::PluginGenerationStale)
        );
    }

    #[test]
    fn exit_code_is_two_for_invalid_request_via_error_code_field() {
        let rpc = rpc_error_with_error_code(-32602, "INVALID_REQUEST", "bad request");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 2);
        assert_eq!(exit_code_for_protocol(&rpc), 2);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::InvalidRequest)
        );
    }

    #[test]
    fn exit_code_is_one_for_unknown_protocol_code() {
        let rpc = rpc_error_with_error_code(-32602, "TOOL_DENIED", "denied");
        let error = super::ClientError::Rpc(rpc.clone());
        // `TOOL_DENIED` is recognized as a ProtocolErrorCode but maps
        // to the fallback (1) — it isn't one of the four brief 9.7
        // codes.
        assert_eq!(error.exit_code(), 1);
        assert_eq!(exit_code_for_protocol(&rpc), 1);
    }

    #[test]
    fn exit_code_is_one_when_error_code_is_unrecognizable_string() {
        let rpc = rpc_error_with_error_code(-32602, "SOMETHING_NEW_AND_UNMAPPED", "n/a");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 1);
        assert_eq!(exit_code_for_protocol(&rpc), 1);
        assert_eq!(error.protocol_error_code(), None);
    }

    #[test]
    fn exit_code_is_one_for_non_rpc_client_error_variants() {
        // Non-Rpc variants (IO / transport / serialization) must
        // never report a typed exit code; the caller still gets a
        // stable 1 fallback.
        let io_error = super::ClientError::Eof;
        assert_eq!(io_error.exit_code(), 1);
        assert_eq!(io_error.protocol_error_code(), None);
    }

    #[test]
    fn exit_code_recovers_intent_not_found_from_legacy_message_head() {
        let rpc = rpc_error_with_legacy_message_head(-32602, "INTENT_NOT_FOUND", "no such intent");
        let error = super::ClientError::Rpc(rpc.clone());
        // No `data.errorCode` is set; the parser must fall back to the
        // legacy `"CODE: ..."` message head and still surface 4.
        assert_eq!(error.exit_code(), 4);
        assert_eq!(exit_code_for_protocol(&rpc), 4);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::IntentNotFound)
        );
    }

    #[test]
    fn exit_code_recovers_generation_stale_from_legacy_message_head() {
        let rpc = rpc_error_with_legacy_message_head(-32602, "GENERATION_STALE", "stale");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 6);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::GenerationStale)
        );
    }

    #[test]
    fn exit_code_recovers_intent_schema_violation_from_legacy_message_head() {
        let rpc = rpc_error_with_legacy_message_head(-32602, "INTENT_SCHEMA_VIOLATION", "bad");
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 5);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::IntentSchemaViolation)
        );
    }

    #[test]
    fn exit_code_recovers_invalid_request_from_numeric_code_when_data_missing() {
        // No `data`, no message head — but the numeric code is in the
        // legacy reference table. Should still resolve.
        let rpc = RpcError {
            code: -32602,
            message: "bad request".to_string(),
            data: None,
        };
        let error = super::ClientError::Rpc(rpc.clone());
        assert_eq!(error.exit_code(), 2);
        assert_eq!(
            error.protocol_error_code(),
            Some(ProtocolErrorCode::InvalidRequest)
        );
    }

    #[test]
    fn host_client_transmits_arbitrary_typed_payload_to_child() {
        #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
        struct Payload {
            count: u32,
            label: String,
        }
        #[derive(serde::Deserialize)]
        struct Echo {
            method: String,
            params: Payload,
        }

        // A real child echoes the request envelope as its typed result.
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("powershell");
            command.args(["-NoProfile", "-NonInteractive", "-Command", r#"$request = [Console]::ReadLine(); [Console]::WriteLine('{"jsonrpc":"2.0","id":1,"result":' + $request + '}')"#]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", r#"IFS= read -r request; printf '{"jsonrpc":"2.0","id":1,"result":%s}\n' "$request""#]);
            command
        };
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut client = HostClient {
            child,
            connection: RpcConnection::new(std::io::BufReader::new(stdout), stdin),
        };
        let payload = Payload {
            count: 7,
            label: "arbitrary DTO".into(),
        };
        let response: Echo = client.call_typed("test.echo", &payload).unwrap();
        assert_eq!(response.method, "test.echo");
        assert_eq!(response.params, payload);
    }

    #[test]
    fn searches_workspace_target_before_legacy_native_target() {
        let candidates = host_binary_candidates(
            Path::new(r"D:\example\opencot"),
            Some(Path::new(r"D:\example\opencot\target\debug")),
        );

        assert_eq!(
            candidates[0],
            Path::new(r"D:\example\opencot\target\debug\opencot-host-core.exe")
        );
        assert_eq!(
            candidates[1],
            Path::new(r"D:\example\opencot\target\debug\opencot-host-core")
        );
        assert!(candidates.iter().any(|candidate| {
            candidate == Path::new(r"D:\example\opencot\native\target\debug\opencot-host-core.exe")
        }));
        assert!(candidates.iter().any(|candidate| {
            candidate == Path::new(r"D:\example\target\debug\opencot-host-core.exe")
        }));
    }
}
