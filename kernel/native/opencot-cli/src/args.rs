// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{
    IntentInstallRequest, IntentResolveSlashRequest, IntentShowRequest, IntentUninstallRequest,
    OperationId, PermissionDecideRequest, PermissionDecision, ProgressReplayRequest, RunId,
};
use std::{error::Error, fmt};

#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    HostStatus {
        json: bool,
    },
    SessionList {
        json: bool,
    },
    Run {
        session: String,
        project: Option<String>,
        json: bool,
        /// Optional explicit intent id. When set, the host runs the
        /// named intent directly; when absent the host treats the
        /// prompt as the user message for the default intent.
        intent: Option<String>,
        /// Optional slash-prefix (e.g. `"/commit"`) detected before the
        /// host invocation. The host resolves the slash through the
        /// `intent.resolveSlash` route and dispatches the inner intent
        /// with the spec body as the first user turn.
        slash_token: Option<String>,
        /// Raw user prompt — for `/`-prefix runs the original prompt
        /// text after the slash token is preserved verbatim and sent
        /// as the user message.
        prompt: String,
    },
    Cancel {
        run_id: String,
    },
    Resume {
        run_id: String,
    },
    Doctor,
    RegistrySnapshot {
        json: bool,
    },
    /// Legacy registry-list path. Preserved for `registry list <kind>`;
    /// the typed `intent list` route moves to its own command.
    RegistryList {
        collection: RegistryCollection,
        json: bool,
    },
    IntentList {
        json: bool,
    },
    IntentShow {
        request: IntentShowRequest,
        json: bool,
    },
    IntentRun {
        intent_id: String,
        /// Raw JSON blob supplied via `--input <value>`. Populates the
        /// wire `IntentInvocation.arguments` field; validated against
        /// the intent's `inputSchema` server-side. `None` means the
        /// caller passed no `--input` (the CLI sends `{}` over the
        /// wire as a default).
        input: Option<String>,
        /// Positional args after the intent id + `--input` / `--json`
        /// flags. Concatenated with single-space joins; empty when
        /// the caller passed only `--input` (or nothing after the id).
        prompt: String,
        json: bool,
    },
    IntentInstall {
        request: IntentInstallRequest,
        json: bool,
    },
    IntentUninstall {
        request: IntentUninstallRequest,
        json: bool,
    },
    IntentResolveSlash {
        request: IntentResolveSlashRequest,
        json: bool,
    },
    PermissionDecide {
        request: PermissionDecideRequest,
        json: bool,
    },
    ProgressReplay {
        request: ProgressReplayRequest,
        json: bool,
    },
    /// `crew list|validate|run|cancel`. The parsed form lives in
    /// `client::parse_crew_command` so the mapping from verb to host method has
    /// one implementation, testable without a host process.
    Crew(crate::client::CrewCommand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryCollection {
    Intents,
    Tools,
    Endpoints,
    Hooks,
}

#[derive(Debug)]
struct ParseError(String);

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ParseError {}

pub fn parse(args: Vec<String>) -> Result<Command, Box<dyn Error>> {
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(Command::Help);
    };
    if command == "--help" || command == "-h" {
        return Ok(Command::Help);
    }
    match command {
        "registry" if args.get(1).map(String::as_str) == Some("snapshot") => {
            Ok(Command::RegistrySnapshot {
                json: parse_json_only(&args[2..])?,
            })
        }
        "registry" if args.get(1).map(String::as_str) == Some("list") => {
            // registry list <kind> keeps the legacy RegistryList path.
            let kind = args.get(2).map(String::as_str);
            let collection = match kind {
                Some("intents") => RegistryCollection::Intents,
                Some("tools") => RegistryCollection::Tools,
                Some("endpoints") => RegistryCollection::Endpoints,
                Some("hooks") => RegistryCollection::Hooks,
                _ => {
                    return Err(ParseError(
                        "registry list requires intents | tools | endpoints | hooks".into(),
                    )
                    .into())
                }
            };
            Ok(Command::RegistryList {
                collection,
                json: parse_json_only(&args[3..])?,
            })
        }
        "intent" => parse_intent(&args[1..]),
        "crew" => {
            let command = crate::client::parse_crew_command(&args[1..])?;
            Ok(Command::Crew(command))
        }
        "tool" | "endpoint" | "hook" if args.get(1).map(String::as_str) == Some("list") => {
            let collection = match command {
                "tool" => RegistryCollection::Tools,
                "endpoint" => RegistryCollection::Endpoints,
                _ => RegistryCollection::Hooks,
            };
            Ok(Command::RegistryList {
                collection,
                json: parse_json_only(&args[2..])?,
            })
        }
        "permission" if args.get(1).map(String::as_str) == Some("decide") => {
            parse_permission(&args[2..])
        }
        "progress" if args.get(1).map(String::as_str) == Some("replay") => {
            parse_progress(&args[2..])
        }
        "host" if args.get(1).map(String::as_str) == Some("status") => Ok(Command::HostStatus {
            json: args.iter().any(|arg| arg == "--json"),
        }),
        "session" if args.get(1).map(String::as_str) == Some("list") => Ok(Command::SessionList {
            json: args.iter().any(|arg| arg == "--json"),
        }),
        "run" => parse_run(&args[1..]),
        "cancel" => parse_single_id("cancel", args.get(1), |run_id| Command::Cancel { run_id }),
        "resume" => parse_single_id("resume", args.get(1), |run_id| Command::Resume { run_id }),
        "doctor" => Ok(Command::Doctor),
        "help" => Ok(Command::Help),
        _ => Err(ParseError(format!("unknown command: {command}")).into()),
    }
}

fn parse_json_only(args: &[String]) -> Result<bool, Box<dyn Error>> {
    match args {
        [] => Ok(false),
        [flag] if flag == "--json" => Ok(true),
        _ => Err(ParseError("unexpected option or argument".into()).into()),
    }
}

fn parse_intent(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let sub = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| ParseError("intent requires a subcommand".into()))?;
    let rest = &args[1..];
    match sub {
        "list" => Ok(Command::IntentList {
            json: parse_json_only(rest)?,
        }),
        "show" => parse_intent_show(rest),
        "run" => parse_intent_run(rest),
        "install" => parse_intent_install(rest),
        "uninstall" => parse_intent_uninstall(rest),
        "resolve-slash" => parse_intent_resolve_slash(rest),
        other => Err(ParseError(format!("unknown intent subcommand: {other}")).into()),
    }
}

fn parse_intent_show(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let id = args
        .first()
        .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
        .ok_or_else(|| ParseError("intent show requires an intent id".into()))?;
    let json = args.iter().skip(1).any(|arg| arg == "--json");
    let request = IntentShowRequest {
        intent_id: opencot_protocol::IntentId::new(id.clone()),
    };
    request.validate()?;
    Ok(Command::IntentShow { request, json })
}

fn parse_intent_run(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let intent_id = args
        .first()
        .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
        .ok_or_else(|| ParseError("intent run requires an intent id".into()))?;
    let mut json = false;
    let mut input: Option<String> = None;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => json = true,
            "--input" => {
                if input.is_some() {
                    return Err(ParseError("intent run accepts only one --input".into()).into());
                }
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| ParseError("--input requires a value".into()))?;
                input = Some(value.clone());
            }
            value => prompt_parts.push(value.to_string()),
        }
        index += 1;
    }
    if prompt_parts.is_empty() && input.is_none() {
        return Err(ParseError("intent run requires a prompt or --input".into()).into());
    }
    Ok(Command::IntentRun {
        intent_id: intent_id.clone(),
        input,
        prompt: prompt_parts.join(" "),
        json,
    })
}

fn parse_intent_install(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let path = args
        .first()
        .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
        .ok_or_else(|| ParseError("intent install requires a path".into()))?;
    let mut scope: Option<String> = None;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--scope" if scope.is_none() => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| ParseError("--scope requires a value".into()))?;
                scope = Some(value.clone());
            }
            "--scope-user" if scope.is_none() => scope = Some("user".into()),
            "--scope-workspace" if scope.is_none() => scope = Some("workspace".into()),
            "--json" if !json => json = true,
            other => {
                return Err(ParseError(format!("unexpected intent install option: {other}")).into())
            }
        }
        index += 1;
    }
    let request = IntentInstallRequest {
        path: path.clone(),
        scope,
    };
    request.validate()?;
    Ok(Command::IntentInstall { request, json })
}

fn parse_intent_uninstall(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let id = args
        .first()
        .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
        .ok_or_else(|| ParseError("intent uninstall requires an intent id".into()))?;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => json = true,
            other => {
                return Err(
                    ParseError(format!("unexpected intent uninstall option: {other}")).into(),
                )
            }
        }
        index += 1;
    }
    let request = IntentUninstallRequest {
        intent_id: opencot_protocol::IntentId::new(id.clone()),
    };
    request.validate()?;
    Ok(Command::IntentUninstall { request, json })
}

fn parse_intent_resolve_slash(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let token = args
        .first()
        .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
        .ok_or_else(|| ParseError("intent resolve-slash requires a token".into()))?;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => json = true,
            other => {
                return Err(
                    ParseError(format!("unexpected intent resolve-slash option: {other}")).into(),
                )
            }
        }
        index += 1;
    }
    let request = IntentResolveSlashRequest {
        token: token.clone(),
    };
    request.validate()?;
    Ok(Command::IntentResolveSlash { request, json })
}

fn parse_permission(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let operation_id = args
        .first()
        .filter(|id| !id.trim().is_empty() && !id.starts_with('-'))
        .ok_or_else(|| ParseError("permission decide requires an operation id".into()))?;
    let decision_name = args
        .get(1)
        .ok_or_else(|| ParseError("permission decide requires grant, deny, or defer".into()))?;
    let mut json = false;
    let mut ttl_ms = None;
    let mut reason = None;
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => json = true,
            "--ttl-ms" if decision_name == "grant" && ttl_ms.is_none() => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| ParseError("--ttl-ms requires a value".into()))?;
                ttl_ms =
                    Some(value.parse::<u64>().map_err(|_| {
                        ParseError("--ttl-ms requires a nonnegative integer".into())
                    })?);
            }
            "--reason" if decision_name == "deny" && reason.is_none() => {
                index += 1;
                let value = args
                    .get(index)
                    .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
                    .ok_or_else(|| ParseError("--reason requires text".into()))?;
                reason = Some(value.clone());
            }
            _ => {
                return Err(
                    ParseError(format!("unexpected permission option: {}", args[index])).into(),
                )
            }
        }
        index += 1;
    }
    let decision = match decision_name.as_str() {
        "grant" => PermissionDecision::Grant { ttl_ms },
        "deny" => PermissionDecision::Deny { reason },
        "defer" => PermissionDecision::Defer,
        _ => {
            return Err(ParseError(format!("unknown permission decision: {decision_name}")).into())
        }
    };
    let request = PermissionDecideRequest {
        operation_id: OperationId::new(operation_id.clone()),
        decision,
    };
    request.validate()?;
    Ok(Command::PermissionDecide { request, json })
}

fn parse_progress(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let run_id = args
        .first()
        .filter(|id| !id.trim().is_empty() && !id.starts_with('-'))
        .ok_or_else(|| ParseError("progress replay requires a run id".into()))?;
    let mut request = ProgressReplayRequest {
        run_id: RunId::new(run_id.clone()),
        after_sequence: None,
        limit: 100,
    };
    let mut json = false;
    let mut seen_limit = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--json" if !json => json = true,
            "--after" if request.after_sequence.is_none() => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| ParseError("--after requires a value".into()))?;
                request.after_sequence =
                    Some(value.parse::<u64>().map_err(|_| {
                        ParseError("--after requires a nonnegative integer".into())
                    })?);
            }
            "--limit" if !seen_limit => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| ParseError("--limit requires a value".into()))?;
                request.limit = value
                    .parse::<u32>()
                    .map_err(|_| ParseError("--limit requires an integer in 1..=1000".into()))?;
                seen_limit = true;
            }
            _ => {
                return Err(
                    ParseError(format!("unexpected progress option: {}", args[index])).into(),
                )
            }
        }
        index += 1;
    }
    request.validate()?;
    Ok(Command::ProgressReplay { request, json })
}

fn parse_run(args: &[String]) -> Result<Command, Box<dyn Error>> {
    let mut session = "default".to_string();
    let mut project = None;
    let mut json = false;
    let mut intent: Option<String> = None;
    let mut prompt: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--session" => {
                index += 1;
                session = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| ParseError("--session requires a value".into()))?;
            }
            "--project" => {
                index += 1;
                project = Some(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| ParseError("--project requires a value".into()))?,
                );
            }
            "--intent" if intent.is_none() => {
                index += 1;
                intent = Some(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| ParseError("--intent requires a value".into()))?,
                );
            }
            "--json" => json = true,
            "-h" | "--help" => return Ok(Command::Help),
            value => prompt.push(value.to_string()),
        }
        index += 1;
    }
    if prompt.is_empty() {
        return Err(ParseError("run requires a prompt".into()).into());
    }
    // Detect `/<token>` prefix → emit the slash token, keep the rest
    // of the prompt intact (no leading slash). The host runs
    // `intent.resolveSlash` and dispatches the inner intent.
    let (slash_token, cleaned_prompt) = match prompt.first().map(String::as_str) {
        Some(first) if first.starts_with('/') => {
            let token = first.trim_start_matches('/').to_string();
            let remaining = prompt[1..].join(" ");
            if remaining.is_empty() {
                (Some(token), String::new())
            } else {
                (Some(token), remaining)
            }
        }
        _ => (None, prompt.join(" ")),
    };
    Ok(Command::Run {
        session,
        project,
        json,
        intent,
        slash_token,
        prompt: cleaned_prompt,
    })
}

fn parse_single_id(
    command: &str,
    value: Option<&String>,
    make: impl FnOnce(String) -> Command,
) -> Result<Command, Box<dyn Error>> {
    value
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .map(make)
        .ok_or_else(|| ParseError(format!("{command} requires a run id")).into())
}

pub fn print_help() {
    println!(
        "OpenCoT command-line client\n\n\
Usage:\n\
  opencot host status\n\
  opencot session list [--json]\n\
  opencot run [--session ID] [--project PATH] [--intent ID] [--json] [--] PROMPT\n\
  opencot cancel RUN_ID\n\
  opencot resume RUN_ID\n\
  opencot doctor\n\
  opencot registry snapshot [--json]\n\
  opencot registry list intents|tools|endpoints|hooks [--json]\n\
  opencot intent list [--json]\n\
  opencot intent show INTENT_ID [--json]\n\
  opencot intent run INTENT_ID [--input JSON] [--json] [PROMPT]\n\
  opencot intent install PATH [--scope user|workspace] [--scope-user|--scope-workspace] [--json]\n\
  opencot intent uninstall INTENT_ID [--json]\n\
  opencot intent resolve-slash TOKEN [--json]\n\
  opencot tool|endpoint|hook list [--json]\n\
  opencot permission decide OPERATION_ID grant [--ttl-ms N] [--json]\n\
  opencot permission decide OPERATION_ID deny [--reason TEXT] [--json]\n\
  opencot permission decide OPERATION_ID defer [--json]\n\
  opencot progress replay RUN_ID [--after N] [--limit N] [--json]\n\
  opencot crew list [--json]\n\
  opencot crew validate CREW_ID [--json]\n\
  opencot crew validate --file DEFINITION.json [--json]\n\
  opencot crew run CREW_ID [--session ID] [--model ID] [--json] [INPUT]\n\
  opencot crew cancel RUN_ID [--reason TEXT] [--json]\n\n\
Slash prefix:\n\
  A `run` whose prompt starts with `/` resolves the slash token via\n\
  `intent.resolveSlash` and dispatches the inner intent. Use `--intent`\n\
  to bypass resolution and call a known intent directly.\n"
    );
}
