// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::args::RegistryCollection;
use opencot_protocol::{
    IntentDescriptor, IntentInstallResponse, IntentResolveResolution, IntentResolveSlashResponse,
    IntentShowResponse, IntentUninstallResponse, PermissionDecideResult, ProgressPage,
    RegistrySnapshot,
};
use serde_json::Value;
use std::io::{self, Write};

fn json_line(value: &(impl serde::Serialize + ?Sized)) -> String {
    format!(
        "{}\n",
        serde_json::to_string(value).expect("protocol DTO serializes")
    )
}

fn trust_level_as_str(level: opencot_protocol::permissions::TrustLevel) -> &'static str {
    use opencot_protocol::permissions::TrustLevel;
    match level {
        TrustLevel::Development => "development",
        TrustLevel::Workspace => "workspace",
        TrustLevel::Trusted => "trusted",
        TrustLevel::Untrusted => "untrusted",
    }
}

fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

pub fn render_registry_snapshot(snapshot: &RegistrySnapshot, json: bool) -> String {
    if json {
        return json_line(snapshot);
    }
    format!(
        "{}\tintents={}\ttools={}\tendpoints={}\thooks={}\n",
        single_line(&snapshot.hash),
        snapshot.intents.len(),
        snapshot.tools.len(),
        snapshot.endpoints.len(),
        snapshot.hooks.len()
    )
}

pub fn render_registry_list(
    snapshot: &RegistrySnapshot,
    collection: RegistryCollection,
    json: bool,
) -> String {
    match collection {
        RegistryCollection::Intents if json => json_line(&snapshot.intents),
        RegistryCollection::Tools if json => json_line(&snapshot.tools),
        RegistryCollection::Endpoints if json => json_line(&snapshot.endpoints),
        RegistryCollection::Hooks if json => json_line(&snapshot.hooks),
        RegistryCollection::Intents => snapshot
            .intents
            .iter()
            .map(|item| {
                format!(
                    "{}\t{}\n",
                    single_line(item.intent_id.as_str()),
                    single_line(&item.display_name)
                )
            })
            .collect(),
        RegistryCollection::Tools => snapshot
            .tools
            .iter()
            .map(|item| {
                format!(
                    "{}\t{}\n",
                    single_line(&item.name),
                    single_line(&item.display_name)
                )
            })
            .collect(),
        RegistryCollection::Endpoints => snapshot
            .endpoints
            .iter()
            .map(|item| {
                format!(
                    "{}\t{}\n",
                    single_line(item.endpoint_id.as_str()),
                    single_line(&item.display_name)
                )
            })
            .collect(),
        RegistryCollection::Hooks => snapshot
            .hooks
            .iter()
            .map(|item| {
                format!(
                    "{}\t{}\n",
                    single_line(item.hook_id.as_str()),
                    single_line(&item.display_name)
                )
            })
            .collect(),
    }
}

pub fn render_permission_decision(result: &PermissionDecideResult, json: bool) -> String {
    if json {
        return json_line(result);
    }
    let status = match result.status {
        opencot_protocol::PermissionDecisionStatus::Granted => "granted",
        opencot_protocol::PermissionDecisionStatus::Denied => "denied",
        opencot_protocol::PermissionDecisionStatus::Deferred => "deferred",
    };
    format!("{}\t{status}\n", single_line(result.operation_id.as_str()))
}

pub fn render_progress_page(page: &ProgressPage, json: bool) -> String {
    if json {
        return json_line(page);
    }
    page.parts
        .iter()
        .map(|part| {
            let kind = serde_json::to_value(&part.part).expect("progress part serializes");
            format!(
                "{}\t{}\n",
                part.sequence,
                kind["kind"].as_str().unwrap_or("unknown")
            )
        })
        .collect()
}

/// Render an `intent.list` payload (a `Vec<IntentDescriptor>`) as a
/// stable `id\tsource\tloop\ttrust` table. Source, loop_kind and trust
/// fall back to `"-"` when absent so missing fields don't shift the
/// columns.
pub fn render_intent_list(intents: &[IntentDescriptor], json: bool) -> String {
    if json {
        return json_line(intents);
    }
    let mut out = String::from("intentId\tsource\tloopKind\ttrust\tgeneration\n");
    for item in intents {
        let source = item.source.as_str();
        let loop_kind = item.loop_kind.as_deref().unwrap_or("-");
        let trust = item
            .trust
            .as_ref()
            .map(|level| trust_level_as_str(*level))
            .unwrap_or("-");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            single_line(item.intent_id.as_str()),
            source,
            single_line(loop_kind),
            trust,
            item.generation.value(),
        ));
    }
    out
}

/// Render `intent.show` as JSON or as a single multi-line block.
pub fn render_intent_show(response: &IntentShowResponse, json: bool) -> String {
    if json {
        return json_line(response);
    }
    let mut out = format!(
        "intentId: {}\n\
         displayName: {}\n\
         description: {}\n\
         source: {}\n\
         loopKind: {}\n\
         generation: {}\n",
        single_line(response.descriptor.intent_id.as_str()),
        single_line(&response.descriptor.display_name),
        single_line(&response.descriptor.description),
        response.descriptor.source.as_str(),
        response.descriptor.loop_kind.as_deref().unwrap_or("-"),
        response.descriptor.generation.value(),
    );
    if let Some(contribution) = &response.contribution {
        out.push_str(&format!(
            "contribution: {} (generation {})\n",
            single_line(contribution.plugin_id.as_str()),
            contribution.generation.value(),
        ));
    }
    if !response.descriptor.aliases.is_empty() {
        out.push_str(&format!(
            "aliases: {}\n",
            response
                .descriptor
                .aliases
                .iter()
                .map(|alias| single_line(alias))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out
}

/// Render an `intent.install` outcome.
pub fn render_intent_install(response: &IntentInstallResponse, json: bool) -> String {
    if json {
        return json_line(response);
    }
    format!(
        "installed\t{}\tgeneration={}\n",
        single_line(response.descriptor.intent_id.as_str()),
        response.generation.value(),
    )
}

/// Render an `intent.uninstall` outcome.
pub fn render_intent_uninstall(response: &IntentUninstallResponse, json: bool) -> String {
    if json {
        return json_line(response);
    }
    format!(
        "{}\n",
        if response.removed {
            "removed"
        } else {
            "not-removed"
        }
    )
}

/// Render an `intent.resolveSlash` outcome.
pub fn render_intent_resolve_slash(response: &IntentResolveSlashResponse, json: bool) -> String {
    if json {
        return json_line(response);
    }
    render_resolution(&response.resolution)
}

fn render_resolution(resolution: &IntentResolveResolution) -> String {
    match resolution.body.as_deref() {
        Some(body) => format!(
            "{}\t{}\t{}\n",
            single_line(&resolution.kind),
            single_line(resolution.intent_id.as_str()),
            single_line(body),
        ),
        None => format!(
            "{}\t{}\n",
            single_line(&resolution.kind),
            single_line(resolution.intent_id.as_str()),
        ),
    }
}

/// Render the bare value of an `intent.run` invocation result. The
/// caller (main.rs) owns the streaming event log; this helper is the
/// terminal-shape renderer for the result JSON.
pub fn render_intent_run_result(value: &Value, json_mode: bool) -> String {
    if json_mode {
        return json_line(value);
    }
    let Some(result) = value.get("result") else {
        return format!("{}\n", value);
    };
    let intent_id = result
        .get("intentId")
        .and_then(Value::as_str)
        .unwrap_or("<unknown>");
    let output = result.get("output").cloned().unwrap_or(Value::Null);
    format!(
        "{} => {}\n",
        single_line(intent_id),
        serde_json::to_string(&output).unwrap_or_else(|_| "<unserializable>".into()),
    )
}

pub fn print_value(value: &Value, json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(value).unwrap_or_else(|_| "{}".into())
        );
    } else if let Some(result) = value.get("result") {
        println!(
            "{}",
            serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
        );
    }
}

pub fn print_event(notification: &Value) {
    let Some(event) = notification
        .get("params")
        .and_then(|params| params.get("event"))
    else {
        return;
    };
    match event.get("type").and_then(Value::as_str) {
        Some("assistant.delta") => {
            if let Some(text) = event
                .get("payload")
                .and_then(|payload| payload.get("text"))
                .and_then(Value::as_str)
            {
                print!("{text}");
                let _ = io::stdout().flush();
            }
        }
        Some("run.completed") => println!(),
        Some("run.failed") | Some("run.cancelled") => eprintln!(),
        _ => {}
    }
}
