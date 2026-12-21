// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_cli::args::{self, Command};
use opencot_cli::client::{ClientError, HostClient};
use opencot_cli::output::{self, print_event, print_value};
use opencot_protocol::{
    errors::ProtocolErrorCode, ChatMessage, ChatRole, ConversationId, IntentId, IntentInvocation,
    IntentResult, RunId,
};
use serde_json::{json, Value};
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            // Exit code is sourced from the typed error where possible;
            // a bare parse / dispatch error (no RPC envelope) becomes 1.
            let code = match error.downcast_ref::<ClientError>() {
                Some(client_error) => client_error.exit_code(),
                None => 1,
            };
            // Print the typed protocol code if the error carries one;
            // this keeps stderr stable for wrapper scripts.
            if let Some(client_error) = error.downcast_ref::<ClientError>() {
                if let Some(protocol_code) = client_error.protocol_error_code() {
                    eprintln!("opencot: {protocol_code}: {error}");
                    return ExitCode::from(code);
                }
            }
            eprintln!("opencot: {error}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<u8, Box<dyn std::error::Error>> {
    let command = args::parse(std::env::args().skip(1).collect())?;
    if matches!(command, Command::Help) {
        args::print_help();
        return Ok(0);
    }

    let mut client = HostClient::spawn()?;
    match command {
        Command::Help => Ok(0),
        Command::HostStatus { json } => {
            print_value(&client.call("app.health", json!({}))?, json);
            Ok(0)
        }
        Command::SessionList { json } => {
            print_value(&client.call("session.list", json!({"limit": 100}))?, json);
            Ok(0)
        }
        Command::Run {
            session,
            project,
            json,
            intent,
            slash_token,
            prompt,
        } => run_dispatch(
            &mut client,
            session,
            project,
            json,
            intent,
            slash_token,
            prompt,
        ),
        Command::Cancel { run_id } => {
            let result = client.call("run.cancel", json!({"runId": run_id}))?;
            print_value(&result, false);
            Ok(0)
        }
        Command::Resume { run_id } => {
            let result = client.call("run.resume", json!({"runId": run_id}))?;
            print_value(&result, false);
            Ok(0)
        }
        Command::Doctor => {
            let result = client.call("app.health", json!({}))?;
            print_value(
                &json!({
                    "ok": result.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false),
                    "host": result.get("host"),
                    "runtime": result.get("runtime"),
                    "checks": {
                        "hostCore": true,
                        "protocol": result.get("protocolVersion").is_some() || result.get("version").is_some(),
                    }
                }),
                true,
            );
            Ok(0)
        }
        Command::RegistrySnapshot { json } => {
            print!(
                "{}",
                output::render_registry_snapshot(&client.registry_snapshot()?, json)
            );
            Ok(0)
        }
        Command::RegistryList { collection, json } => {
            print!(
                "{}",
                output::render_registry_list(&client.registry_snapshot()?, collection, json)
            );
            Ok(0)
        }
        Command::IntentList { json } => {
            let intents = client.list_intents()?;
            print!("{}", output::render_intent_list(&intents, json));
            Ok(0)
        }
        Command::IntentShow { request, json } => {
            let response = client.show_intent(&request)?;
            print!("{}", output::render_intent_show(&response, json));
            Ok(0)
        }
        Command::IntentRun {
            intent_id,
            input,
            prompt,
            json,
        } => {
            // `--input <value>` populates the wire `arguments` field.
            // Parse it as a JSON value; reject non-object payloads
            // locally so the caller sees the same typed schema error
            // they would have received from the host. No `--input`
            // (or an empty value) defaults to an empty object, which
            // matches the prior behaviour.
            let arguments = match input.as_deref() {
                None | Some("") => json!({}),
                Some(raw) => {
                    let parsed: Value = serde_json::from_str(raw)
                        .map_err(|error| format!("--input is not valid JSON: {error}"))?;
                    if !parsed.is_object() {
                        return Err(format!("--input must be a JSON object, got {parsed}").into());
                    }
                    parsed
                }
            };
            let invocation = IntentInvocation {
                invocation_id: format!("cli-{}", std::process::id()).into(),
                intent_id: IntentId::new(intent_id.clone()),
                run_id: RunId::from(generate_run_id(&intent_id)),
                conversation_id: ConversationId::from(generate_run_id(&intent_id)),
                user_message: ChatMessage {
                    message_id: None,
                    role: ChatRole::User,
                    content: prompt.clone(),
                    tool_call: None,
                    reasoning: None,
                },
                arguments,
                contribution: None,
            };
            let result: IntentResult = client.invoke_intent(&invocation)?;
            let wrapped = serde_json::to_value(&result)?;
            print!(
                "{}",
                output::render_intent_run_result(
                    &json!({"result": wrapped, "intentId": intent_id, "prompt": prompt}),
                    json
                )
            );
            Ok(0)
        }
        Command::IntentInstall { request, json } => {
            let response = client.install_intent(&request)?;
            print!("{}", output::render_intent_install(&response, json));
            Ok(0)
        }
        Command::IntentUninstall { request, json } => {
            let response = client.uninstall_intent(&request)?;
            print!("{}", output::render_intent_uninstall(&response, json));
            Ok(0)
        }
        Command::IntentResolveSlash { request, json } => {
            let response = client.resolve_slash(&request)?;
            print!("{}", output::render_intent_resolve_slash(&response, json));
            Ok(0)
        }
        Command::PermissionDecide { request, json } => {
            print!(
                "{}",
                output::render_permission_decision(
                    &client.decide_permission_request(&request)?,
                    json
                )
            );
            Ok(0)
        }
        Command::ProgressReplay { request, json } => {
            print!(
                "{}",
                output::render_progress_page(&client.replay_progress(&request)?, json)
            );
            Ok(0)
        }
        Command::Crew(command) => {
            // `--file` is read here rather than in the parser so parsing stays a
            // pure argv → command mapping, and a missing file is a plain CLI
            // error instead of a panic.
            let definition = read_crew_definition(&command)?;
            let json = matches!(
                command,
                opencot_cli::client::CrewCommand::List { json }
                    | opencot_cli::client::CrewCommand::Validate { json, .. }
                    | opencot_cli::client::CrewCommand::Run { json, .. }
                    | opencot_cli::client::CrewCommand::Cancel { json, .. }
            );
            let result = opencot_cli::client::run_crew_command(&mut client, &command, definition)?;
            print_value(&result, json);
            Ok(0)
        }
    }
}

/// Read the `--file` payload of `crew validate`, if the command has one.
fn read_crew_definition(
    command: &opencot_cli::client::CrewCommand,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let opencot_cli::client::CrewCommand::Validate { file, .. } = command else {
        return Ok(None);
    };
    let Some(path) = file else {
        return Ok(None);
    };
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("crew validate --file {path}: {error}"))?;
    let definition: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("crew validate --file {path} is not valid JSON: {error}"))?;
    if !definition.is_object() {
        return Err(format!("crew validate --file {path} must hold a JSON object").into());
    }
    Ok(Some(definition))
}

fn run_dispatch(
    client: &mut HostClient,
    session: String,
    project: Option<String>,
    json: bool,
    intent: Option<String>,
    slash_token: Option<String>,
    prompt: String,
) -> Result<u8, Box<dyn std::error::Error>> {
    // Resolve slash token → effective intent id + first user turn body.
    // When a slash token is present, we ask the host to dispatch the
    // resolved inner intent with the spec body as the user message.
    // The bare `prompt` is appended as the second turn so callers
    // see `/commit do something` execute exactly the same way they
    // would if they typed the body verbatim.
    let (intent_id, prompt_body) = if let Some(token) = slash_token {
        let resolution = client.resolve_slash(&opencot_protocol::IntentResolveSlashRequest {
            token: token.clone(),
        })?;
        let intent_id = resolution.resolution.intent_id.as_str().to_string();
        let body = resolution.resolution.body.clone().unwrap_or_default();
        let combined = if prompt.is_empty() {
            body
        } else if body.is_empty() {
            prompt
        } else {
            format!("{body} {prompt}")
        };
        (intent_id, combined)
    } else {
        let id = intent.ok_or_else(|| {
            Box::<dyn std::error::Error>::from("run requires an --intent or a /-prefixed prompt")
                as Box<dyn std::error::Error>
        })?;
        (id, prompt)
    };

    client.call(
        "event.subscribe",
        json!({"sessionId": session, "afterSeq": 0}),
    )?;
    let mut metadata = serde_json::Map::new();
    if let Some(project) = project {
        metadata.insert("projectPath".into(), json!(project));
    }
    metadata.insert("intentId".into(), json!(intent_id.clone()));
    metadata.insert("promptBody".into(), json!(prompt_body.clone()));
    let started = client.call(
        "run.start",
        json!({
            "sessionId": session,
            "prompt": prompt_body,
            "metadata": metadata,
        }),
    )?;
    if json {
        print_value(&started, true);
    }
    let mut exit = 0u8;
    loop {
        let event = serde_json::to_value(client.next_notification()?)?;
        if json {
            print_value(&event, true);
        } else {
            print_event(&event);
        }
        match event
            .get("params")
            .and_then(|params| params.get("event"))
            .and_then(|event| event.get("type"))
            .and_then(serde_json::Value::as_str)
        {
            Some("run.completed") => return Ok(exit),
            Some("run.failed") => {
                exit = 1;
                return Ok(exit);
            }
            Some("run.cancelled") => {
                exit = 2;
                return Ok(exit);
            }
            _ => {}
        }
    }
}

/// Cheap monotonic run id — sufficient for correlating an `IntentRun`
/// or `IntentInvocation` over a single CLI invocation.
fn generate_run_id(seed: &str) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let digest = seed.len() as u64 ^ (nanos as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("run-{digest:016x}")
}

// Allow the typed code to be referenced in stable exit-code paths
// without an explicit match arm when no special handling is needed.
const _INTENT_NOT_FOUND: ProtocolErrorCode = ProtocolErrorCode::IntentNotFound;
