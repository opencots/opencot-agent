// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The executor: run the hooks the read path already gated.
//!
//! [`crate::hooks::list`] answers "which entries may run". This module answers
//! "run the ones for this event" — and it is the only place in the product that
//! spawns a hook command. The desktop used to spawn them in `HookRunner`; that
//! path is gone, so a second executor would be a second, quietly diverging
//! answer to the same question.
//!
//! ## What may run
//!
//! Exactly what the management page shows as executable: the layer's trust
//! verdict passed, the entry itself has no `problem`, and
//! `<OPENCOT_HOME>/hook-state.json` does not say `enabled: false`. The state
//! file is the desktop's own format, byte for byte — same key derivation
//! ([`state_key`], sha1 over `scope\0event\0command\0matcher`) and the same
//! entry shape — because both processes read one file and a key that only one
//! side can compute turns a switch into decoration.
//!
//! ## Three precisions
//!
//! - **timeout** — the entry's `timeoutMs`, default [`DEFAULT_TIMEOUT_MS`]. The
//!   child is killed and waited on, so a hung hook cannot hold the turn.
//! - **output cap** — stdout and stderr are each drained to
//!   [`OUTPUT_LIMIT_BYTES`] and then thrown away (drained, not closed: closing
//!   the pipe would kill a chatty hook with a broken pipe instead of finishing
//!   it). The kept text carries [`TRUNCATION_MARKER`].
//! - **decision parsing** — stdout must be exactly one JSON object. Anything
//!   else is `malformed`, which is **not** an allow: a hook that fails to speak
//!   must never approve a tool call.
//!
//! ## Events this batch wires
//!
//! `session.started` / `turn.before-send` / `turn.completed`, i.e. the desktop's
//! `SessionStart` / `UserPromptSubmit` / `Stop`, plus everything the host can see
//! for itself (tool, approval, compaction, subagent, `session.ended`). The
//! mapping lives in [`file_event_of`] and nowhere else.
//!
//! Two events are the exception: `process.started` / `process.exited` describe
//! processes the **desktop** owns (MCP children, terminals, extension hosts), so
//! they arrive over the `hooks.emit` RPC rather than from anything in this crate
//! — see [`EMITTABLE_EVENTS`] for why that list is closed.
//!
//! `tool.completed` (`PostToolUse`) was the last one configured but never run:
//! it is a **notification**, so it has its own entry point, [`consult_post_tool`],
//! and its own sink for `systemAppend` — [`stash_context_for_next_turn`], taken
//! by the next `turn.before-send` — because the prompt of the turn the tool ran
//! in had already gone out.
//!
//! Since the P4 batch the two events that *decide* something have their own
//! entry points rather than going through [`run`]: [`consult_pre_tool`] (four
//! states, deny wins, short-circuits on deny) and [`consult_pre_compact`]
//! (defer once). See their docs — a decision is not a notification, and
//! folding it into the "collect output" loop would lose the short-circuit.
//!
//! ## Payload
//!
//! stdin gets the same JSON shape the desktop sent, which is what real hook
//! scripts parse: `{ "session_id", "workspace_id", … }`. The event-specific
//! keys are added by the caller.

use serde_json::{json, Map, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::hooks::{HookPaths, HookSourceReport};

/// The desktop's sidecar name, in `<OPENCOT_HOME>`.
pub const STATE_FILE: &str = "hook-state.json";
/// The dashboard's state version. Written back as-is; unknown fields are kept.
pub const STATE_VERSION: i64 = 1;
/// A hook that declares no `timeoutMs` gets this long.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// stdout / stderr kept per hook. Everything past it is drained and dropped.
pub const OUTPUT_LIMIT_BYTES: usize = 64 * 1024;
/// Appended to a stream that hit [`OUTPUT_LIMIT_BYTES`], so a reader can tell
/// truncation from a hook that simply stopped talking.
pub const TRUNCATION_MARKER: &str = "\n[opencot] output truncated at 65536 bytes";
/// Error / reason text kept in `lastRun.message` (the desktop's ceiling).
pub const MESSAGE_LIMIT: usize = 200;
/// Most entries kept in the state file (the desktop's ceiling).
pub const MAX_STATE_ENTRIES: usize = 200;

/// `<OPENCOT_HOME>/hook-state.json`.
pub fn state_path(home: &Path) -> PathBuf {
    home.join(STATE_FILE)
}

/// Serialises read-modify-write of the one state file inside this process.
///
/// The desktop also writes it (`setEnabled`), and `rename` makes each writer's
/// file complete — but two read-modify-write cycles that overlap would still
/// lose one of the two changes. The mutex removes that race for the process
/// that runs most of them (the host).
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// The stable identity of one declaration, byte-identical to
/// `apps/desktop/src/main/plugins/hook-state.ts::hookStateKey`.
///
/// `\0` rather than `:` separates the fields: a command really does contain
/// colons (`C:\…`, `node:…`), and joining on those would hash two different
/// commands to one key. The scope segment is `user` / `workspace` /
/// `agent:<id>` / `plugin:<pluginId>` — the same spelling the management page
/// uses.
pub fn state_key(scope: &str, event: &str, command: &str, matcher: Option<&str>) -> String {
    let material = [scope, event, command, matcher.unwrap_or("")].join("\u{0}");
    sha1_hex(material.as_bytes())
}

/// SHA-1, lowercase hex.
///
/// A hand-rolled implementation rather than a new dependency: the only consumer
/// is [`state_key`], the algorithm is frozen (FIPS 180-1), and a dependency here
/// would have to stay compatible with the desktop's `node:crypto` forever. The
/// test module pins it to the published vectors and to keys computed by node.
fn sha1_hex(input: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (input.len() as u64).wrapping_mul(8);

    let mut message = input.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

/// The `hooks.json` event name a host event stands for.
///
/// The desktop's `EVENT_ALIASES`, kept here so the file schema and the host's
/// event names cannot drift: a mistake here is a hook that reads as configured
/// and never fires.
pub fn file_event_of(host_event: &str) -> Option<&'static str> {
    match host_event {
        "session.started" => Some("SessionStart"),
        "turn.before-send" => Some("UserPromptSubmit"),
        "turn.completed" => Some("Stop"),
        "session.ended" => Some("SessionEnd"),
        "tool.before" => Some("PreToolUse"),
        "tool.completed" => Some("PostToolUse"),
        "approval.requested" => Some("PermissionRequest"),
        "compaction.before" => Some("PreCompact"),
        "context.compacted" => Some("PostCompact"),
        "subagent.started" => Some("SubagentStart"),
        "subagent.stopped" => Some("SubagentStop"),
        // The two events the host cannot observe itself: the processes live in
        // the desktop's main process (MCP children, terminals, extension
        // hosts). They arrive through `hooks.emit` — see [`EMITTABLE_EVENTS`].
        "process.started" => Some("BackgroundProcessStart"),
        "process.exited" => Some("BackgroundProcessExit"),
        _ => None,
    }
}

/// The host events an **outside caller** may inject through `hooks.emit`.
///
/// This allowlist is the whole security boundary of that RPC, so it is spelled
/// out rather than derived:
///
/// * both entries are notifications — `run()` returns a `HookOutcome` nobody
///   reads for them, so a hook cannot decide, modify or block anything;
/// * neither maps to a decision event (`PreToolUse`, `PermissionRequest`) or to
///   `turn.before-send`, so the RPC cannot lift a gate or inject prompt text;
/// * what actually runs is still selected from the already-trusted
///   `hooks.json` layers, exactly as for `session.started`, and the caller's
///   data reaches the hook as stdin JSON only — never as part of the command
///   line (see [`execute`]).
pub const EMITTABLE_EVENTS: [&str; 2] = ["process.started", "process.exited"];

/// Only these events hand stdout back as prompt text.
///
/// `turn.before-send` is "this turn has not gone out yet". Every other event's
/// `systemAppend` has no consumer in this batch, and extracting it would let a
/// hook author believe it took effect.
fn consumes_context(host_event: &str) -> bool {
    host_event == "turn.before-send"
}

/// One hook's outcome, as the state file records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunDiagnostic {
    pub scope: String,
    pub id: String,
    pub event: String,
    /// `ok` / `failed` / `timeout` / `malformed` / `skipped`.
    pub status: &'static str,
    pub message: Option<String>,
    pub duration_ms: u64,
}

/// `PermissionRequest`'s answer. Only `allow` / `deny` are decisions; anything
/// else is "no opinion" and leaves the call to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDecision {
    pub decision: &'static str,
    pub reason: Option<String>,
}

/// What one event's hooks produced.
#[derive(Debug, Default)]
pub struct HookOutcome {
    pub system_append: Option<String>,
    pub permission_decision: Option<PermissionDecision>,
    pub diagnostics: Vec<HookRunDiagnostic>,
}

impl HookOutcome {
    pub fn is_empty(&self) -> bool {
        self.system_append.is_none()
            && self.permission_decision.is_none()
            && self.diagnostics.is_empty()
    }
}

/// Run every executable entry for `host_event`.
///
/// Never panics and never returns an error: one hook failing is a diagnostic,
/// not a failed turn. Blocking — call it from `spawn_blocking`.
pub fn run(
    paths: &HookPaths,
    host_event: &str,
    payload: &Value,
    workspace_id: Option<&str>,
) -> HookOutcome {
    let Some(file_event) = file_event_of(host_event) else {
        return HookOutcome::default();
    };
    let report = crate::hooks::list(paths);
    let state_file = paths.home.as_ref().map(|home| state_path(home));
    let mut outcome = HookOutcome::default();

    for source in &report.sources {
        for entry in &source.hooks {
            if entry.event != file_event {
                continue;
            }
            let scope = scope_of(source);
            let key = state_key(
                &scope,
                &entry.event,
                &entry.command,
                entry.matcher.as_deref(),
            );
            let subject = RunSubject {
                scope: Some(scope.clone()),
                workspace_id: workspace_id.map(str::to_owned),
            };

            // Reasons are recorded rather than silently ignored: "I turned it
            // off" and "it never ran" must not look the same on the page.
            if let Some(reason) = entry_skip_reason(entry, state_file.as_deref(), &key) {
                let diagnostic = HookRunDiagnostic {
                    scope: scope.clone(),
                    id: source.id.clone(),
                    event: entry.event.clone(),
                    status: "skipped",
                    message: Some(reason),
                    duration_ms: 0,
                };
                if let Some(path) = &state_file {
                    record_run(path, &key, &diagnostic, &subject);
                }
                outcome.diagnostics.push(diagnostic);
                continue;
            }

            let (diagnostic, parsed) =
                execute(paths.workspace_root.as_path(), source, entry, host_event, payload);
            if let Some(path) = &state_file {
                record_run(path, &key, &diagnostic, &subject);
            }
            if let Some(value) = parsed {
                absorb(&mut outcome, host_event, &value);
            }
            outcome.diagnostics.push(diagnostic);
        }
    }

    outcome
}

// ---------------------------------------------------------------------------
// PreToolUse: the only hook that speaks *before* a tool runs
// ---------------------------------------------------------------------------

/// What the `PreToolUse` hooks said about one tool call.
///
/// Four states, as the product defines them. `Allow` is also the answer when no
/// hook matched the tool: this is a gate, not a whitelist, and a repository that
/// configures no hook must not lose every tool.
#[derive(Debug, Clone, PartialEq)]
pub enum PreToolDecision {
    /// Run the call exactly as the model asked.
    Allow,
    /// Do not run. `reason` already names the layer and command, so the tool
    /// result the model reads says which hook refused it.
    Deny { reason: String },
    /// A person must decide first. When the host has no interactive approver
    /// this is downgraded to `Deny` by the caller — never to `Allow`.
    ///
    /// `arguments` carries a `modify` that arrived in the same round: the
    /// approval is answered against the arguments that will actually run.
    Ask {
        reason: Option<String>,
        arguments: Option<Value>,
    },
    /// Run, but with these arguments instead of the model's.
    Modify { arguments: Value, reason: Option<String> },
}

/// Consult the `PreToolUse` hooks for one tool call.
///
/// Order is `user` → `workspace` → `agent` (the order [`crate::hooks::list`]
/// reports), and a `deny` short-circuits: the remaining layers are not spawned,
/// because a refusal cannot be lifted by anything after it.
///
/// ## Failure is never an allow
///
/// A hook that times out, exits non-zero, or prints something that is not one
/// JSON object produced **no decision**, and a gate that cannot speak does not
/// approve. That is the opposite of the notification events, where a broken
/// script is just a diagnostic: nothing else is guarding this call, so silence
/// has to mean "no".
///
/// A hook that *does* speak and prints a well-formed object with no decision
/// key (`{}`) is a hook with no opinion — the executor's own "nothing to
/// report". That distinction is deliberate: an opinion is not a parse failure.
///
/// ## Why `modify` is allowed to touch the arguments
///
/// Reaching this function at all means the layer is `trusted`: the caller only
/// gets here through [`crate::hooks::list`], which refuses unconfirmed
/// workspace/agent layers. A command that the host is willing to *run* from
/// this repository can already do anything; letting the same command rewrite a
/// tool's arguments is the same trust, not more. See
/// `crate::hooks::trust` for what "confirmed" binds to.
pub fn consult_pre_tool(
    paths: &HookPaths,
    tool_name: &str,
    payload: &Value,
    workspace_id: Option<&str>,
) -> PreToolDecision {
    let report = crate::hooks::list(paths);
    let state_file = paths.home.as_ref().map(|home| state_path(home));
    let mut ask: Option<Option<String>> = None;
    let mut modified: Option<(Value, Option<String>)> = None;

    for source in &report.sources {
        for entry in &source.hooks {
            if entry.event != "PreToolUse" {
                continue;
            }
            let scope = scope_of(source);
            let key = state_key(
                &scope,
                &entry.event,
                &entry.command,
                entry.matcher.as_deref(),
            );
            let subject = RunSubject {
                scope: Some(scope.clone()),
                workspace_id: workspace_id.map(str::to_owned),
            };
            let provenance = format!(
                "{} hook `{}`",
                match source.scope {
                    "user" => "user",
                    "workspace" => "workspace",
                    "plugin" => "plugin",
                    _ => "agent",
                },
                entry.command
            );
            if let Some(reason) = entry_skip_reason(entry, state_file.as_deref(), &key) {
                record_skipped(&state_file, &key, &scope, source, entry, reason, &subject);
                continue;
            }
            match match_tool(entry.matcher.as_deref(), tool_name) {
                MatcherOutcome::Match => {}
                MatcherOutcome::NoMatch => continue,
                // An unreadable pattern is not "matches everything": a filter
                // nobody can evaluate must not silently become a gate in either
                // direction. It is recorded so the page can show the typo.
                MatcherOutcome::Invalid(message) => {
                    record_skipped(
                        &state_file,
                        &key,
                        &scope,
                        source,
                        entry,
                        format!("matcher `{}` is not a usable regex: {message}", entry.matcher.as_deref().unwrap_or_default()),
                        &subject,
                    );
                    continue;
                }
            }

            let (diagnostic, parsed) =
                execute(paths.workspace_root.as_path(), source, entry, "tool.before", payload);
            if let Some(path) = &state_file {
                record_run(path, &key, &diagnostic, &subject);
            }
            let Some(value) = parsed else {
                // The hook was configured for this tool and could not decide.
                return PreToolDecision::Deny {
                    reason: format!(
                        "{provenance} could not decide (`{}`: {}); a PreToolUse hook that cannot \
                         run is not an approval",
                        diagnostic.status,
                        diagnostic.message.as_deref().unwrap_or("no output")
                    ),
                };
            };
            match parse_pre_tool_decision(&value) {
                Ok(PreToolDecision::Allow) => {}
                Ok(PreToolDecision::Deny { reason }) => {
                    // Short-circuit: nothing after a refusal can lift it.
                    return PreToolDecision::Deny {
                        reason: format!("{provenance} denied this tool call: {reason}"),
                    };
                }
                Ok(PreToolDecision::Ask { reason, .. }) => {
                    // Not returned yet: a later layer may still deny, and a
                    // denial is the stronger statement about the same call.
                    ask = Some(reason);
                }
                Ok(PreToolDecision::Modify { arguments, reason }) => {
                    modified = Some((arguments, reason));
                }
                Err(message) => {
                    return PreToolDecision::Deny {
                        reason: format!("{provenance} gave an unusable decision: {message}"),
                    };
                }
            }
        }
    }

    if let Some(reason) = ask {
        return PreToolDecision::Ask {
            reason: reason.map(|reason| format!("asked by a PreToolUse hook: {reason}")),
            arguments: modified.map(|(arguments, _)| arguments),
        };
    }
    match modified {
        Some((arguments, reason)) => PreToolDecision::Modify { arguments, reason },
        None => PreToolDecision::Allow,
    }
}

/// Ask the `PreCompact` hooks whether this compaction should be deferred.
///
/// `Some(reason)` means "defer this one, run the next one" — the caller owns the
/// once-per-skip memory, because only it knows what a "next compaction" is.
///
/// The default here is the opposite of `PreToolUse`'s: compaction is not a side
/// effect, so a hook that fails to run must not be able to wedge the session.
/// Only an explicit `skip` defers.
pub fn consult_pre_compact(
    paths: &HookPaths,
    payload: &Value,
    workspace_id: Option<&str>,
) -> Option<String> {
    let report = crate::hooks::list(paths);
    let state_file = paths.home.as_ref().map(|home| state_path(home));

    for source in &report.sources {
        for entry in &source.hooks {
            if entry.event != "PreCompact" {
                continue;
            }
            let scope = scope_of(source);
            let key = state_key(
                &scope,
                &entry.event,
                &entry.command,
                entry.matcher.as_deref(),
            );
            let subject = RunSubject {
                scope: Some(scope.clone()),
                workspace_id: workspace_id.map(str::to_owned),
            };
            if let Some(reason) = entry_skip_reason(entry, state_file.as_deref(), &key) {
                record_skipped(&state_file, &key, &scope, source, entry, reason, &subject);
                continue;
            }
            let (diagnostic, parsed) =
                execute(paths.workspace_root.as_path(), source, entry, "compaction.before", payload);
            if let Some(path) = &state_file {
                record_run(path, &key, &diagnostic, &subject);
            }
            if let Some(value) = parsed {
                if value.get("decision").and_then(Value::as_str) == Some("skip") {
                    return Some(
                        non_empty(value.get("reason"))
                            .unwrap_or_else(|| "a PreCompact hook asked to defer this compaction".to_owned()),
                    );
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// PostToolUse: the notification that runs *after* a tool did
// ---------------------------------------------------------------------------

/// Consult the `PostToolUse` hooks for one finished tool call.
///
/// The mirror image of [`consult_pre_tool`], with the opposite default: the
/// tool already ran and its result is decided, so **nothing here can change
/// it**. A hook that cannot start, times out, exits non-zero, or prints
/// something unparseable is recorded in `lastRun` and otherwise ignored — the
/// state file is where a person finds out, not the tool result the model reads.
/// That is why this returns a [`HookOutcome`] and not a decision.
///
/// The matcher is the gate's own [`match_tool`]: `"matcher": "write"` fires for
/// `write` and stays silent for `read`; `/regex/` works the same way. An
/// unreadable pattern is `skipped` (and recorded), never "matches everything".
///
/// `system_append` is the part with nowhere to go *this* turn: the prompt was
/// sent before the tool ran. The caller stashes it for the next
/// `turn.before-send` via [`stash_context_for_next_turn`].
pub fn consult_post_tool(
    paths: &HookPaths,
    tool_name: &str,
    payload: &Value,
    workspace_id: Option<&str>,
) -> HookOutcome {
    let report = crate::hooks::list(paths);
    let state_file = paths.home.as_ref().map(|home| state_path(home));
    let mut outcome = HookOutcome::default();

    for source in &report.sources {
        for entry in &source.hooks {
            if entry.event != "PostToolUse" {
                continue;
            }
            let scope = scope_of(source);
            let key = state_key(
                &scope,
                &entry.event,
                &entry.command,
                entry.matcher.as_deref(),
            );
            let subject = RunSubject {
                scope: Some(scope.clone()),
                workspace_id: workspace_id.map(str::to_owned),
            };
            if let Some(reason) = entry_skip_reason(entry, state_file.as_deref(), &key) {
                let diagnostic = HookRunDiagnostic {
                    scope: scope.clone(),
                    id: source.id.clone(),
                    event: entry.event.clone(),
                    status: "skipped",
                    message: Some(reason),
                    duration_ms: 0,
                };
                if let Some(path) = &state_file {
                    record_run(path, &key, &diagnostic, &subject);
                }
                outcome.diagnostics.push(diagnostic);
                continue;
            }
            match match_tool(entry.matcher.as_deref(), tool_name) {
                MatcherOutcome::Match => {}
                MatcherOutcome::NoMatch => continue,
                MatcherOutcome::Invalid(message) => {
                    let diagnostic = HookRunDiagnostic {
                        scope: scope.clone(),
                        id: source.id.clone(),
                        event: entry.event.clone(),
                        status: "skipped",
                        message: Some(format!(
                            "matcher `{}` is not a usable regex: {message}",
                            entry.matcher.as_deref().unwrap_or_default()
                        )),
                        duration_ms: 0,
                    };
                    if let Some(path) = &state_file {
                        record_run(path, &key, &diagnostic, &subject);
                    }
                    outcome.diagnostics.push(diagnostic);
                    continue;
                }
            }

            let (diagnostic, parsed) =
                execute(paths.workspace_root.as_path(), source, entry, "tool.completed", payload);
            if let Some(path) = &state_file {
                record_run(path, &key, &diagnostic, &subject);
            }
            if let Some(value) = parsed {
                if let Some(text) = extract_context(&value) {
                    outcome.system_append = Some(match outcome.system_append.take() {
                        Some(existing) => format!("{existing}\n{text}"),
                        None => text,
                    });
                }
            }
            outcome.diagnostics.push(diagnostic);
        }
    }

    outcome
}

/// Fire `PostToolUse` for one finished tool call, off the tool's own path.
///
/// Detached like every other notification: the tool's result is already
/// decided, and a hook that hangs must not become that call's latency. The
/// `systemAppend` it produces is stashed inside the thread — the caller cannot
/// wait for it, and it is for the *next* turn anyway.
pub fn fire_post_tool_use(
    paths: HookPaths,
    session_id: String,
    tool_name: String,
    payload: Value,
    workspace_id: Option<String>,
) {
    std::thread::spawn(move || {
        let outcome = consult_post_tool(&paths, &tool_name, &payload, workspace_id.as_deref());
        for diagnostic in &outcome.diagnostics {
            // `skipped` is a person's own switch, not a fault: it is in the
            // state file for the page, and saying it again on every tool call
            // would bury the ones that did go wrong.
            if diagnostic.status != "ok" && diagnostic.status != "skipped" {
                tracing::warn!(
                    scope = %diagnostic.scope,
                    event = %diagnostic.event,
                    status = %diagnostic.status,
                    message = diagnostic.message.as_deref().unwrap_or(""),
                    "PostToolUse hook did not run cleanly"
                );
            }
        }
        if let Some(text) = outcome.system_append.as_deref() {
            stash_context_for_next_turn(&session_id, text);
        }
    });
}

// ---------------------------------------------------------------------------
// PostToolUse's systemAppend: written this turn, read by the next one
// ---------------------------------------------------------------------------

/// Text a `PostToolUse` hook appended, waiting for the session's next turn.
///
/// The prompt of the turn a tool ran in has already left the host, so this text
/// can only join the *next* prompt. It is session-scoped and single-use: the
/// next `turn.before-send` [takes](take_context_for_next_turn) it and clears it,
/// so a hook cannot be injected twice. Process-global because the writer (the
/// tool port) and the reader (the run's turn start) are reached through
/// different structs; a host process serves one person, and every entry is
/// keyed by session.
static PENDING_CONTEXT: Mutex<Vec<PendingContext>> = Mutex::new(Vec::new());

/// One session's pending text and when it was last written.
struct PendingContext {
    session_id: String,
    at_ms: i64,
    text: String,
}

/// Sessions whose pending text is kept. The oldest entry is dropped first, so
/// a session that never speaks again cannot pin memory for the process's life.
pub const MAX_PENDING_SESSIONS: usize = 128;

/// Characters kept per session's pending text. Past it the tail is replaced by
/// [`PENDING_TRUNCATION_MARKER`]: a hook that dumps a whole file would otherwise
/// silently eat the next turn's budget.
pub const PENDING_CONTEXT_LIMIT: usize = 8 * 1024;

/// Appended to pending text that hit [`PENDING_CONTEXT_LIMIT`].
pub const PENDING_TRUNCATION_MARKER: &str = "\n[opencot] pending hook context truncated";

/// Add `text` to what this session will inject before its next turn.
///
/// Successive tools in one round append in call order, separated by a newline.
pub fn stash_context_for_next_turn(session_id: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let mut pending = PENDING_CONTEXT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let at_ms = now_ms();
    // Position first, then one `&mut` to whichever entry that is: the map is a
    // handful of sessions, so a linear find is cheaper than a key type.
    let index = match pending.iter().position(|entry| entry.session_id == session_id) {
        Some(index) => index,
        None => {
            pending.push(PendingContext {
                session_id: session_id.to_owned(),
                at_ms,
                text: String::new(),
            });
            pending.len() - 1
        }
    };
    let entry = &mut pending[index];
    if !entry.text.is_empty() {
        entry.text.push('\n');
    }
    entry.text.push_str(text);
    entry.at_ms = at_ms;
    // The cap applies to a first stash as much as to an append: a single hook
    // that dumps a file is exactly the case it exists for.
    if entry.text.chars().count() > PENDING_CONTEXT_LIMIT {
        let mut kept: String = entry.text.chars().take(PENDING_CONTEXT_LIMIT).collect();
        kept.push_str(PENDING_TRUNCATION_MARKER);
        entry.text = kept;
    }
    while pending.len() > MAX_PENDING_SESSIONS {
        let Some((oldest, _)) = pending
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.at_ms)
        else {
            break;
        };
        pending.remove(oldest);
    }
}

/// Take — and clear — what this session's `PostToolUse` hooks appended.
///
/// Called once at `turn.before-send`. Taking rather than peeking is the whole
/// point: text that stayed behind would be injected into every later turn.
pub fn take_context_for_next_turn(session_id: &str) -> Option<String> {
    let mut pending = PENDING_CONTEXT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let index = pending
        .iter()
        .position(|entry| entry.session_id == session_id)?;
    let entry = pending.remove(index);
    let text = entry.text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn record_skipped(
    state_file: &Option<PathBuf>,
    key: &str,
    scope: &str,
    source: &HookSourceReport,
    entry: &crate::hooks::HookEntryReport,
    reason: String,
    subject: &RunSubject,
) {
    let diagnostic = HookRunDiagnostic {
        scope: scope.to_owned(),
        id: source.id.clone(),
        event: entry.event.clone(),
        status: "skipped",
        message: Some(reason),
        duration_ms: 0,
    };
    if let Some(path) = state_file {
        record_run(path, key, &diagnostic, subject);
    }
}

/// Why this entry cannot run at all: an entry-level `problem`, an unconfirmed
/// layer, or a switch the person turned off.
fn entry_skip_reason(
    entry: &crate::hooks::HookEntryReport,
    state_file: Option<&Path>,
    key: &str,
) -> Option<String> {
    if let Some(problem) = &entry.problem {
        Some(problem.clone())
    } else if !entry.trusted {
        Some("this layer is not confirmed on this machine".to_owned())
    } else if state_file.is_some_and(|path| !is_enabled(path, key)) {
        Some("disabled".to_owned())
    } else {
        None
    }
}

/// The four-state answer a `PreToolUse` hook may give.
///
/// `Err(message)` is a decision that cannot be honoured — an unknown word, or a
/// `modify` whose `arguments` are not a JSON object. It is **not** a parse
/// failure of stdout (that is [`execute`]'s `malformed`); this function only
/// runs on one well-formed JSON object. A hook that speaks but says something
/// unusable must not read as an allow.
///
/// Accepted shapes:
/// - `{"decision":"allow"|"deny"|"ask"}`, `{"decision":"modify","arguments":{…}}`
/// - `{"hookSpecificOutput":{"permissionDecision":…,"updatedInput":{…}}}`
///
/// A well-formed object with no decision key is a hook with no opinion and
/// returns `Ok(Allow)` — `{}` is this executor's way of saying "nothing to
/// report" and treating that as a refusal would break log-only hooks.
pub fn parse_pre_tool_decision(value: &Value) -> Result<PreToolDecision, String> {
    let specific = value.get("hookSpecificOutput");
    let word = value
        .get("decision")
        .and_then(Value::as_str)
        .or_else(|| {
            specific
                .and_then(|specific| specific.get("permissionDecision"))
                .and_then(Value::as_str)
        });
    let Some(word) = word else {
        return Ok(PreToolDecision::Allow);
    };
    let reason = non_empty(value.get("reason")).or_else(|| {
        specific.and_then(|specific| non_empty(specific.get("permissionDecisionReason")))
    });
    match word.trim() {
        "allow" => Ok(PreToolDecision::Allow),
        "deny" => Ok(PreToolDecision::Deny {
            reason: reason.unwrap_or_else(|| "no reason given".to_owned()),
        }),
        "ask" => Ok(PreToolDecision::Ask {
            reason,
            arguments: None,
        }),
        "modify" => {
            let arguments = value.get("arguments").or_else(|| {
                specific.and_then(|specific| specific.get("updatedInput"))
            });
            match arguments {
                Some(Value::Object(_)) => Ok(PreToolDecision::Modify {
                    arguments: arguments.cloned().expect("checked as object"),
                    reason,
                }),
                Some(_) => Err("`modify` must carry `arguments` as a JSON object".to_owned()),
                None => Err("`modify` must carry `arguments`".to_owned()),
            }
        }
        other => Err(format!(
            "`{other}` is not one of allow / deny / ask / modify"
        )),
    }
}

enum MatcherOutcome {
    Match,
    NoMatch,
    Invalid(String),
}

/// A `PreToolUse`/`PostToolUse` matcher against one tool name.
///
/// The rule the product documents: the tool name exactly, or `/…/` for a
/// regular expression. An empty or absent matcher matches every tool.
fn match_tool(matcher: Option<&str>, tool_name: &str) -> MatcherOutcome {
    let Some(matcher) = matcher.map(str::trim).filter(|value| !value.is_empty()) else {
        return MatcherOutcome::Match;
    };
    let pattern = if matcher.len() >= 2 && matcher.starts_with('/') && matcher.ends_with('/') {
        &matcher[1..matcher.len() - 1]
    } else {
        return if matcher == tool_name {
            MatcherOutcome::Match
        } else {
            MatcherOutcome::NoMatch
        };
    };
    match regex::Regex::new(pattern) {
        Ok(regex) => {
            if regex.is_match(tool_name) {
                MatcherOutcome::Match
            } else {
                MatcherOutcome::NoMatch
            }
        }
        Err(error) => MatcherOutcome::Invalid(error.to_string()),
    }
}

/// `user` / `workspace` / `agent:<id>` / `plugin:<pluginId>` — the state key's
/// scope segment.
///
/// The plugin segment is `plugin:<pluginId>` (not a bare `plugin`) so two
/// plugins that declare the same command keep separate switches: the same
/// command in two packages is two different hooks, exactly like the same
/// command in two agents.
fn scope_of(source: &HookSourceReport) -> String {
    match source.scope {
        "agent" => format!("agent:{}", source.id),
        "plugin" => format!(
            "plugin:{}",
            source.plugin_id.as_deref().unwrap_or(source.id.as_str())
        ),
        other => other.to_owned(),
    }
}

struct RunSubject {
    scope: Option<String>,
    workspace_id: Option<String>,
}

// ---------------------------------------------------------------------------
// state file
// ---------------------------------------------------------------------------

fn read_state(path: &Path) -> Value {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Value>(&text).unwrap_or_else(|_| {
            // A broken state file must not stop hooks: the next write replaces
            // it. The desktop made the same call.
            json!({"version": STATE_VERSION, "entries": {}})
        }),
        Err(_) => json!({"version": STATE_VERSION, "entries": {}}),
    }
}

/// Absent means enabled, exactly like the desktop's `isEnabled`.
fn is_enabled(path: &Path, key: &str) -> bool {
    let _guard = STATE_LOCK.lock();
    let state = read_state(path);
    state
        .get("entries")
        .and_then(|entries| entries.get(key))
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn record_run(path: &Path, key: &str, diagnostic: &HookRunDiagnostic, subject: &RunSubject) {
    let _guard = STATE_LOCK.lock();
    let mut state = read_state(path);
    if !state.is_object() {
        state = json!({"version": STATE_VERSION, "entries": {}});
    }
    let object = state.as_object_mut().expect("state is an object");
    object
        .entry("version".to_owned())
        .or_insert_with(|| json!(STATE_VERSION));
    let entries = object
        .entry("entries".to_owned())
        .or_insert_with(|| json!({}));
    if !entries.is_object() {
        *entries = json!({});
    }
    let entries = entries.as_object_mut().expect("entries is an object");

    let entry = entries
        .entry(key.to_owned())
        .or_insert_with(|| json!({"enabled": true}));
    if !entry.is_object() {
        *entry = json!({"enabled": true});
    }
    let entry = entry.as_object_mut().expect("entry is an object");
    entry
        .entry("enabled".to_owned())
        .or_insert_with(|| json!(true));
    entry.insert(
        "lastRun".to_owned(),
        json!({
            "atMs": now_ms(),
            "status": diagnostic.status,
            "message": truncate_message(diagnostic.message.as_deref()),
            "durationMs": diagnostic.duration_ms,
        }),
    );
    if let Some(scope) = &subject.scope {
        entry.insert("scope".to_owned(), json!(scope));
    }
    if let Some(workspace) = &subject.workspace_id {
        entry.insert("workspaceId".to_owned(), json!(workspace));
    }

    prune_entries(entries);
    write_state(path, &state);
}

fn truncate_message(message: Option<&str>) -> String {
    let Some(message) = message else {
        return String::new();
    };
    let trimmed = message.trim();
    if trimmed.chars().count() <= MESSAGE_LIMIT {
        return trimmed.to_owned();
    }
    let mut truncated: String = trimmed.chars().take(MESSAGE_LIMIT).collect();
    truncated.push('…');
    truncated
}

/// Keep the newest [`MAX_STATE_ENTRIES`], dropping the ones that never ran
/// first. The desktop's retention rule, applied on the side that writes most.
fn prune_entries(entries: &mut Map<String, Value>) {
    if entries.len() <= MAX_STATE_ENTRIES {
        return;
    }
    let mut keys: Vec<(String, i64)> = entries
        .iter()
        .map(|(key, entry)| {
            let at = entry
                .get("lastRun")
                .and_then(|run| run.get("atMs"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            (key.clone(), at)
        })
        .collect();
    keys.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    let doomed: Vec<String> = keys
        .into_iter()
        .skip(MAX_STATE_ENTRIES)
        .map(|(key, _)| key)
        .collect();
    for key in doomed {
        entries.remove(&key);
    }
}

fn write_state(path: &Path, state: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = match serde_json::to_string_pretty(state) {
        Ok(body) => body,
        Err(_) => return,
    };
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if fs::write(&tmp, format!("{body}\n")).is_err() {
        return;
    }
    // Windows `rename` replaces an existing file atomically (MoveFileEx), so a
    // crash leaves either the old file or the new one — never half of one.
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// execution
// ---------------------------------------------------------------------------

fn execute(
    workspace_root: &Path,
    source: &HookSourceReport,
    entry: &crate::hooks::HookEntryReport,
    host_event: &str,
    payload: &Value,
) -> (HookRunDiagnostic, Option<Value>) {
    let started = Instant::now();
    let base = HookRunDiagnostic {
        scope: scope_of(source),
        id: source.id.clone(),
        event: entry.event.clone(),
        status: "ok",
        message: None,
        duration_ms: 0,
    };
    let finish = |mut diagnostic: HookRunDiagnostic| {
        diagnostic.duration_ms = started.elapsed().as_millis() as u64;
        diagnostic
    };

    let expanded = expand_variables(&entry.command, source, workspace_root);
    let args = match parse_command(&expanded) {
        Ok(args) => args,
        Err(error) => {
            return (
                finish(HookRunDiagnostic {
                    status: "malformed",
                    message: Some(error),
                    ..base
                }),
                None,
            )
        }
    };
    if args.is_empty() {
        return (
            finish(HookRunDiagnostic {
                status: "malformed",
                message: Some("hook command is empty".to_owned()),
                ..base
            }),
            None,
        );
    }

    let timeout_ms = entry.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).max(1);
    let mut command = Command::new(&args[0]);
    command
        .args(&args[1..])
        /*
         * cwd: the workspace root for the three file layers (a hook command
         * names the *project's* script, `node scripts/x.mjs`), but the **package
         * directory** for a plugin. A plugin's scripts travel with the package;
         * running them from the workspace would make `node recall.mjs` fail to
         * resolve — the "hook did not run" symptom with no error pointing at the
         * real cause. This is the desktop's old rule, kept exactly.
         */
        .current_dir(match plugin_root(source) {
            Some(root) => Path::new(root),
            None => workspace_root,
        })
        .env("WORKSPACE_ROOT", workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if source.scope == "agent" {
        command
            .env("AGENT_DIR", workspace_root.join(crate::hooks::file::AGENTS_DIR).join(&source.id))
            .env("AGENT_ID", &source.id);
    }
    if let Some(root) = plugin_root(source) {
        /*
         * The plugin environment, verbatim from the desktop's `sourceEnv`: both
         * the OpenCoT names and the Claude Code ones, because real plugin
         * scripts read either. `PLUGIN_DATA` falls back to the package
         * directory, which is the only directory guaranteed to exist.
         */
        let data = source.data_path.as_deref().unwrap_or(root);
        command
            .env("PLUGIN_ROOT", root)
            .env("PLUGIN_DATA", data)
            .env("CLAUDE_PLUGIN_ROOT", root)
            .env("CLAUDE_PLUGIN_DATA", data);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The desktop's `windowsHide: true` — a hook must not flash a console.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return (
                finish(HookRunDiagnostic {
                    status: "failed",
                    message: Some(format!("could not start `{}`: {error}", args[0])),
                    ..base
                }),
                None,
            )
        }
    };

    // stdin first: the payload is small, and a hook that reads it must not block
    // waiting for a writer that is waiting for the process to exit.
    if let Some(stdin) = child.stdin.take() {
        let body = serde_json::to_vec(payload).unwrap_or_default();
        let mut stdin = stdin;
        let _ = stdin.write_all(&body);
        // Dropping closes the pipe, which is the EOF the hook is waiting for.
    }
    let stdout = child.stdout.take().map(capture_capped);
    let stderr = child.stderr.take().map(capture_capped);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut status_code: Option<i32> = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                status_code = status.code();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    // Reap it, so the run is over even if the hook ignores the
                    // kill for a moment.
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                return (
                    finish(HookRunDiagnostic {
                        status: "failed",
                        message: Some(format!("waiting for the hook failed: {error}")),
                        ..base
                    }),
                    None,
                )
            }
        }
    }

    let stdout = stdout.and_then(|handle| handle.join().ok()).unwrap_or_default();
    let stderr = stderr.and_then(|handle| handle.join().ok()).unwrap_or_default();

    if timed_out {
        return (
            finish(HookRunDiagnostic {
                status: "timeout",
                message: Some(format!("hook timed out after {timeout_ms}ms")),
                ..base
            }),
            None,
        );
    }
    if status_code != Some(0) {
        let detail = if stderr.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", stderr.trim())
        };
        return (
            finish(HookRunDiagnostic {
                status: "failed",
                message: Some(format!(
                    "hook exited with code {}{detail}",
                    status_code.unwrap_or(1)
                )),
                ..base
            }),
            None,
        );
    }
    match parse_stdout(&stdout) {
        Ok(value) => {
            let _ = host_event;
            (finish(base), Some(value))
        }
        Err(error) => (
            finish(HookRunDiagnostic {
                status: "malformed",
                message: Some(error),
                ..base
            }),
            None,
        ),
    }
}

/// Read a pipe to [`OUTPUT_LIMIT_BYTES`], then keep draining without keeping.
///
/// Draining matters: a hook that writes 1 MB hasn't "failed", but a parent that
/// stops reading would block it on a full pipe forever, which would be reported
/// as a timeout and read as a hung hook.
fn capture_capped<R: Read + Send + 'static>(mut reader: R) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 8192];
        let mut truncated = false;
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if kept.len() < OUTPUT_LIMIT_BYTES {
                        let room = OUTPUT_LIMIT_BYTES - kept.len();
                        let take = room.min(read);
                        kept.extend_from_slice(&buffer[..take]);
                        if take < read {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        let mut text = String::from_utf8_lossy(&kept).into_owned();
        if truncated {
            text.push_str(TRUNCATION_MARKER);
        }
        text
    })
}

/// stdout must be exactly one JSON object. Zero lines (a silent hook) is also a
/// parse failure: the desktop treated it that way, and `{}` is the explicit way
/// to say "nothing to report".
fn parse_stdout(stdout: &str) -> Result<Value, String> {
    let lines: Vec<&str> = stdout
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() != 1 {
        return Err("hook stdout must contain exactly one JSON object".to_owned());
    }
    let value: Value =
        serde_json::from_str(lines[0]).map_err(|_| "hook stdout is not valid JSON".to_owned())?;
    if !value.is_object() {
        return Err("hook output must be a JSON object".to_owned());
    }
    Ok(value)
}

/// `{ "context": { "systemAppend" } }` or
/// `{ "hookSpecificOutput": { "additionalContext" } }`.
pub fn extract_context(value: &Value) -> Option<String> {
    if let Some(text) = value
        .get("context")
        .and_then(|context| context.get("systemAppend"))
        .and_then(Value::as_str)
    {
        if !text.trim().is_empty() {
            return Some(text.to_owned());
        }
    }
    value
        .get("hookSpecificOutput")
        .and_then(|specific| specific.get("additionalContext"))
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

/// `{ "decision": "allow" | "deny", "reason" }` or
/// `{ "hookSpecificOutput": { "permissionDecision", "permissionDecisionReason" } }`.
///
/// `ask`, a typo, or a missing field is **no decision** — the call goes to the
/// person. The unsafe direction is a broken hook silently allowing.
pub fn extract_permission_decision(value: &Value) -> Option<PermissionDecision> {
    if let Some(decision) = value.get("decision").and_then(Value::as_str) {
        if decision == "allow" || decision == "deny" {
            return Some(PermissionDecision {
                decision: if decision == "allow" { "allow" } else { "deny" },
                reason: non_empty(value.get("reason")),
            });
        }
    }
    let specific = value.get("hookSpecificOutput")?;
    let decision = specific.get("permissionDecision").and_then(Value::as_str)?;
    if decision != "allow" && decision != "deny" {
        return None;
    }
    Some(PermissionDecision {
        decision: if decision == "allow" { "allow" } else { "deny" },
        reason: non_empty(specific.get("permissionDecisionReason")),
    })
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The plugin package directory, for a `plugin` source. `None` otherwise.
///
/// `path` on a plugin source is the install path — the one field that is a
/// *directory* for this layer and a `hooks.json` for the other three. This
/// function is the only place that reads it as a directory, so the difference
/// lives in one comment instead of in every caller.
fn plugin_root<'a>(source: &'a HookSourceReport) -> Option<&'a str> {
    if source.scope == "plugin" {
        source.path.as_deref().filter(|path| !path.is_empty())
    } else {
        None
    }
}

/// `${AGENT_DIR}` / `${AGENT_ID}` / `${WORKSPACE_ROOT}`, and for plugins
/// `${PLUGIN_ROOT}` / `${PLUGIN_DATA}` (plus the `CLAUDE_*` spellings).
fn expand_variables(command: &str, source: &HookSourceReport, workspace_root: &Path) -> String {
    let root = workspace_root.to_string_lossy();
    let (agent_dir, agent_id) = if source.scope == "agent" {
        (
            workspace_root
                .join(crate::hooks::file::AGENTS_DIR)
                .join(&source.id)
                .to_string_lossy()
                .into_owned(),
            source.id.clone(),
        )
    } else {
        (String::new(), String::new())
    };
    let (plugin_root_value, plugin_data) = match plugin_root(source) {
        Some(root) => (
            root.to_owned(),
            source.data_path.as_deref().unwrap_or(root).to_owned(),
        ),
        None => (String::new(), String::new()),
    };
    command
        .replace("${AGENT_DIR}", &agent_dir)
        .replace("${AGENT_ID}", &agent_id)
        .replace("${WORKSPACE_ROOT}", &root)
        .replace("${PLUGIN_ROOT}", &plugin_root_value)
        .replace("${PLUGIN_DATA}", &plugin_data)
        .replace("${CLAUDE_PLUGIN_ROOT}", &plugin_root_value)
        .replace("${CLAUDE_PLUGIN_DATA}", &plugin_data)
}

/// Split a hook command, keeping Windows paths intact.
///
/// The desktop's `parseCommand`, ported because the same files are read by both
/// sides and a hook that works in one and not the other is the worst kind of
/// difference. The rule that matters: outside quotes a backslash is a path
/// separator, not an escape — treating it as an escape turned
/// `C:\nvm4w\nodejs\node.exe` into `C:nvm4w…`.
fn parse_command(command: &str) -> Result<Vec<String>, String> {
    let text = command.trim();
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let characters: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        match quote {
            Some('\'') => {
                if character == '\'' {
                    quote = None;
                } else {
                    current.push(character);
                }
            }
            Some('"') => {
                if character == '\\'
                    && matches!(characters.get(index + 1), Some('"') | Some('\\'))
                {
                    current.push(characters[index + 1]);
                    index += 1;
                } else if character == '"' {
                    quote = None;
                } else {
                    current.push(character);
                }
            }
            _ => {
                if character == '"' || character == '\'' {
                    quote = Some(character);
                } else if character == '\\'
                    && matches!(characters.get(index + 1), Some(next) if next.is_whitespace() || *next == '"' || *next == '\'')
                {
                    current.push(characters[index + 1]);
                    index += 1;
                } else if character.is_whitespace() {
                    if !current.is_empty() {
                        result.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(character);
                }
            }
        }
        index += 1;
    }
    if quote.is_some() {
        return Err("unterminated hook command quote".to_owned());
    }
    if !current.is_empty() {
        result.push(current);
    }
    Ok(result)
}

/// Fold one executed hook's stdout into the event's outcome.
fn absorb(outcome: &mut HookOutcome, host_event: &str, value: &Value) {
    if consumes_context(host_event) {
        if let Some(text) = extract_context(value) {
            outcome.system_append = Some(match outcome.system_append.take() {
                Some(existing) => format!("{existing}\n{text}"),
                None => text,
            });
        }
    }
    if host_event == "approval.requested" {
        if let Some(decision) = extract_permission_decision(value) {
            // Refusal wins across layers: a later allow must not lift an
            // earlier deny.
            let keep_existing = outcome
                .permission_decision
                .as_ref()
                .is_some_and(|current| current.decision == "deny");
            if !keep_existing {
                outcome.permission_decision = Some(decision);
            }
        }
    }
}

/// Run an event on a detached thread.
///
/// Notification events (`session.started`, `session.ended`, `turn.completed`)
/// must not delay the thing they describe: a 30 s hook on `session.ended` would
/// hold the archive RPC, and one on `turn.completed` would keep the run task
/// alive after the answer was already emitted. `turn.before-send` is the one
/// caller that must wait, because its text goes into the prompt.
pub fn fire_and_forget(
    paths: HookPaths,
    event: &str,
    payload: Value,
    workspace_id: Option<String>,
) {
    // Owned for the detached thread: `hooks.emit` names its event at run time
    // (from [`EMITTABLE_EVENTS`]), so the caller's `&str` cannot be `'static`.
    let event = event.to_owned();
    std::thread::spawn(move || {
        let _ = run(&paths, &event, &payload, workspace_id.as_deref());
    });
}

/// Fold a hook's `systemAppend` into a run's `injectedContext`.
///
/// The desktop's plugin memory already travels in that field, and the prompt
/// composer appends it as one section — so hook text joins the same section
/// rather than becoming a second, silently-ignored key.
pub fn merge_injected_context(metadata: &mut Value, extra: &str) {
    let extra = extra.trim();
    if extra.is_empty() {
        return;
    }
    if !metadata.is_object() {
        *metadata = json!({});
    }
    let object = metadata.as_object_mut().expect("metadata is an object");
    let existing = object
        .get("injectedContext")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let merged = match existing {
        Some(existing) => format!("{existing}\n{extra}"),
        None => extra.to_owned(),
    };
    object.insert("injectedContext".to_owned(), json!(merged));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::file;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn injected_context_keeps_the_plugin_memory_and_appends_the_hook() {
        let mut metadata = json!({"injectedContext": "  plugin memory  ", "workspaceId": "w1"});
        merge_injected_context(&mut metadata, "hook text");
        assert_eq!(metadata["injectedContext"], json!("plugin memory\nhook text"));
        assert_eq!(metadata["workspaceId"], json!("w1"));

        let mut empty = json!({});
        merge_injected_context(&mut empty, "   ");
        assert!(empty.get("injectedContext").is_none());
    }

    #[test]
    fn sha1_matches_the_published_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"The quick brown fox jumps over the lazy dog"),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }

    /// Pinned to keys computed by the desktop's own `hookStateKey` (node).
    #[test]
    fn state_keys_match_the_desktop() {
        assert_eq!(
            state_key("workspace", "UserPromptSubmit", "node scripts/hook.mjs", None),
            "7235fcc66c8f45259b802ca4bc93f8029aa76a09"
        );
        assert_eq!(
            state_key("agent:reviewer", "Stop", "node done.mjs", Some("x")),
            "aa59352eab44c1614e483e8f1e21e38dd2f101ce"
        );
        // Matcher absent and matcher empty are the same declaration.
        assert_eq!(
            state_key("user", "Stop", "node a.mjs", None),
            state_key("user", "Stop", "node a.mjs", Some(""))
        );
    }

    #[test]
    fn the_event_alias_table_covers_the_three_wired_events() {
        assert_eq!(file_event_of("session.started"), Some("SessionStart"));
        assert_eq!(file_event_of("turn.before-send"), Some("UserPromptSubmit"));
        assert_eq!(file_event_of("turn.completed"), Some("Stop"));
        assert_eq!(file_event_of("nope"), None);
    }

    #[test]
    fn command_parsing_keeps_windows_paths() {
        assert_eq!(
            parse_command(r#"C:\nvm4w\nodejs\node.exe scripts\x.mjs"#).unwrap(),
            vec![
                r"C:\nvm4w\nodejs\node.exe".to_owned(),
                r"scripts\x.mjs".to_owned()
            ]
        );
        assert_eq!(
            parse_command(r#"node "a b.mjs""#).unwrap(),
            vec!["node".to_owned(), "a b.mjs".to_owned()]
        );
        assert!(parse_command(r#"node "a.mjs"#).is_err());
    }

    #[test]
    fn a_parse_failure_is_never_an_allow() {
        let value: Value = serde_json::from_str(r#"{"decision":"ask"}"#).unwrap();
        assert_eq!(extract_permission_decision(&value), None);
        let broken: Value = serde_json::from_str(r#"{"decision":"permti"}"#).unwrap();
        assert_eq!(extract_permission_decision(&broken), None);
        let non_object = parse_stdout("[1,2]").unwrap_err();
        assert!(non_object.contains("JSON object"));
        assert!(parse_stdout("").is_err());
        assert!(parse_stdout("{}\n{}\n").is_err());
    }

    #[test]
    fn decisions_are_read_from_both_shapes() {
        let direct: Value =
            serde_json::from_str(r#"{"decision":"deny","reason":"no"}"#).unwrap();
        assert_eq!(
            extract_permission_decision(&direct),
            Some(PermissionDecision {
                decision: "deny",
                reason: Some("no".to_owned())
            })
        );
        let specific: Value = serde_json::from_str(
            r#"{"hookSpecificOutput":{"permissionDecision":"allow","permissionDecisionReason":"ok"}}"#,
        )
        .unwrap();
        assert_eq!(
            extract_permission_decision(&specific),
            Some(PermissionDecision {
                decision: "allow",
                reason: Some("ok".to_owned())
            })
        );
    }

    #[test]
    fn context_is_read_from_both_shapes() {
        let direct: Value = serde_json::from_str(r#"{"context":{"systemAppend":"hello"}}"#).unwrap();
        assert_eq!(extract_context(&direct).as_deref(), Some("hello"));
        let specific: Value =
            serde_json::from_str(r#"{"hookSpecificOutput":{"additionalContext":"hi"}}"#).unwrap();
        assert_eq!(extract_context(&specific).as_deref(), Some("hi"));
    }

    #[test]
    fn the_state_file_round_trips_and_respects_disabled() {
        let home = TempDir::new().unwrap();
        let path = state_path(home.path());
        let key = state_key("workspace", "UserPromptSubmit", "node x.mjs", None);
        assert!(is_enabled(&path, &key), "absent means enabled");
        fs::write(
            &path,
            serde_json::json!({"version":1,"entries":{key.clone():{"enabled":false}}})
                .to_string(),
        )
        .unwrap();
        assert!(!is_enabled(&path, &key));
        // Unknown fields survive a write: the desktop's `scope` is how pruning
        // knows which layer an entry belongs to.
        fs::write(
            &path,
            serde_json::json!({"version":1,"entries":{key.clone():{"enabled":false,"scope":"workspace","workspaceId":"w1"}}})
                .to_string(),
        )
        .unwrap();
        record_run(
            &path,
            &key,
            &HookRunDiagnostic {
                scope: "workspace".to_owned(),
                id: "workspace".to_owned(),
                event: "UserPromptSubmit".to_owned(),
                status: "ok",
                message: None,
                duration_ms: 3,
            },
            &RunSubject {
                scope: Some("workspace".to_owned()),
                workspace_id: Some("w1".to_owned()),
            },
        );
        let state: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let entry = &state["entries"][&key];
        assert_eq!(entry["enabled"], json!(false));
        assert_eq!(entry["lastRun"]["status"], json!("ok"));
        assert_eq!(entry["workspaceId"], json!("w1"));
    }

    #[test]
    fn a_broken_state_file_does_not_stop_the_run() {
        let home = TempDir::new().unwrap();
        let path = state_path(home.path());
        fs::write(&path, "{ not json").unwrap();
        let key = state_key("user", "Stop", "node x.mjs", None);
        assert!(is_enabled(&path, &key));
        record_run(
            &path,
            &key,
            &HookRunDiagnostic {
                scope: "user".to_owned(),
                id: "user".to_owned(),
                event: "Stop".to_owned(),
                status: "ok",
                message: None,
                duration_ms: 1,
            },
            &RunSubject::empty(),
        );
        let state: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(state["entries"][&key]["lastRun"]["status"], json!("ok"));
    }

    impl RunSubject {
        fn empty() -> Self {
            Self {
                scope: None,
                workspace_id: None,
            }
        }
    }

    #[test]
    fn retention_keeps_the_newest_entries() {
        let mut entries = Map::new();
        for index in 0..(MAX_STATE_ENTRIES + 5) {
            entries.insert(
                format!("k{index}"),
                json!({"enabled": true, "lastRun": {"atMs": index as i64}}),
            );
        }
        prune_entries(&mut entries);
        assert_eq!(entries.len(), MAX_STATE_ENTRIES);
        assert!(entries.contains_key(&format!("k{}", MAX_STATE_ENTRIES + 4)));
        assert!(!entries.contains_key("k0"));
    }

    #[test]
    fn a_large_output_is_capped_and_marked() {
        // The cap is exercised on the reader itself: 1 MB in, 64 KB kept plus
        // the marker, and the reader keeps draining so the writer never blocks.
        let payload = vec![b'x'; 1024 * 1024];
        let text = capture_capped(std::io::Cursor::new(payload))
            .join()
            .unwrap();
        assert_eq!(text.len(), OUTPUT_LIMIT_BYTES + TRUNCATION_MARKER.len());
        assert!(text.ends_with(TRUNCATION_MARKER));
    }

    /// End-to-end against a real child, driven by `node` (the app's own
    /// runtime). Scripts are written into the workspace so the command line
    /// stays free of quoting — the assertions are about the executor, not
    /// about how a shell eats quotes.
    /// The test fixture speaks `hooks.json` event names; the executor speaks
    /// host event names. Mapping here keeps the fixtures readable and exercises
    /// the same alias direction production uses.
    #[cfg(windows)]
    fn host_event_of(file_event: &str) -> &'static str {
        match file_event {
            "SessionStart" => "session.started",
            "UserPromptSubmit" => "turn.before-send",
            "Stop" => "turn.completed",
            other => panic!("no host event for {other}"),
        }
    }

    #[cfg(windows)]
    fn run_script(
        home: &Path,
        workspace: &Path,
        event: &str,
        script_name: &str,
        script: &str,
        timeout_ms: u64,
    ) -> HookOutcome {
        fs::write(workspace.join(script_name), script).unwrap();
        let file = workspace.join(file::WORKSPACE_HOOKS_DIR).join(file::HOOKS_FILE);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            serde_json::json!({"hooks":[{"event":event,"command":format!("node {script_name}"),"timeoutMs":timeout_ms}]})
                .to_string(),
        )
        .unwrap();
        // Confirm the layer with the hash the host computes itself.
        let bytes = fs::read(&file).unwrap();
        let hash = file::content_hash(&bytes);
        let trust = crate::hooks::trust::trust_path(home);
        fs::create_dir_all(trust.parent().unwrap()).unwrap();
        fs::write(
            &trust,
            serde_json::json!({"version":1,"confirmations":[{
                "workspaceRoot": crate::hooks::trust::normalize_workspace_root(workspace),
                "target": "workspace",
                "contentHash": hash,
                "confirmedAtMs": 0
            }]})
            .to_string(),
        )
        .unwrap();
        run(
            &HookPaths::new(Some(home.to_path_buf()), workspace.to_path_buf()),
            host_event_of(event),
            &json!({"session_id":"s1","prompt":"hi"}),
            Some("w1"),
        )
    }

    #[cfg(windows)]
    #[test]
    fn a_context_hook_feeds_system_append_and_records_ok() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let outcome = run_script(
            home.path(),
            workspace.path(),
            "UserPromptSubmit",
            "ok.mjs",
            "process.stdout.write(JSON.stringify({context:{systemAppend:'hello'}}));",
            5_000,
        );
        assert_eq!(outcome.diagnostics.len(), 1);
        assert_eq!(outcome.diagnostics[0].status, "ok");
        assert_eq!(outcome.system_append.as_deref(), Some("hello"));
    }

    #[cfg(windows)]
    #[test]
    fn an_untrusted_layer_runs_nothing() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        fs::write(workspace.path().join("mark.mjs"), "").unwrap();
        let outcome = run_script(
            home.path(),
            workspace.path(),
            "UserPromptSubmit",
            "ok.mjs",
            "process.stdout.write('{}');",
            5_000,
        );
        // As a control the confirmed layer above ran; now revoke the trust.
        assert_eq!(outcome.diagnostics[0].status, "ok");
        fs::remove_file(crate::hooks::trust::trust_path(home.path())).unwrap();
        let outcome = run(
            &HookPaths::new(
                Some(home.path().to_path_buf()),
                workspace.path().to_path_buf(),
            ),
            "turn.before-send",
            &json!({"session_id":"s1"}),
            Some("w1"),
        );
        assert_eq!(outcome.diagnostics.len(), 1);
        assert_eq!(outcome.diagnostics[0].status, "skipped");
        assert!(outcome.system_append.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_disabled_entry_is_skipped_and_says_so() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let key = state_key(
            "workspace",
            "UserPromptSubmit",
            "node ok.mjs",
            None,
        );
        fs::write(
            state_path(home.path()),
            json!({"version":1,"entries":{key.clone():{"enabled":false}}}).to_string(),
        )
        .unwrap();
        let outcome = run_script(
            home.path(),
            workspace.path(),
            "UserPromptSubmit",
            "ok.mjs",
            "process.stdout.write(JSON.stringify({context:{systemAppend:'should not run'}}));",
            5_000,
        );
        assert_eq!(outcome.diagnostics[0].status, "skipped");
        assert_eq!(outcome.diagnostics[0].message.as_deref(), Some("disabled"));
        assert!(outcome.system_append.is_none());
        let state: Value =
            serde_json::from_str(&fs::read_to_string(state_path(home.path())).unwrap()).unwrap();
        assert_eq!(state["entries"][&key]["enabled"], json!(false));
    }

    #[cfg(windows)]
    #[test]
    fn a_hung_hook_times_out_without_blocking() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let outcome = run_script(
            home.path(),
            workspace.path(),
            "Stop",
            "slow.mjs",
            "setTimeout(() => {}, 5000);",
            250,
        );
        assert_eq!(outcome.diagnostics.len(), 1);
        assert_eq!(outcome.diagnostics[0].status, "timeout");
        assert!(outcome.diagnostics[0].duration_ms < 3_000);
    }

    #[cfg(windows)]
    #[test]
    fn one_megabyte_of_stdout_is_truncated_and_the_hook_still_finishes() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let outcome = run_script(
            home.path(),
            workspace.path(),
            "Stop",
            "pad.mjs",
            "process.stdout.write('x'.repeat(1024*1024));",
            10_000,
        );
        assert_eq!(outcome.diagnostics.len(), 1);
        // Truncated stdout is no longer one JSON object, so the entry is
        // `malformed` — the honest outcome — but it did not time out.
        assert_eq!(outcome.diagnostics[0].status, "malformed");
        assert!(outcome.diagnostics[0].duration_ms < 10_000);
    }

    // -----------------------------------------------------------------------
    // PreToolUse / PreCompact
    // -----------------------------------------------------------------------

    /// Write one layer's `hooks.json` into `dir` and confirm it as `target`.
    #[cfg(windows)]
    fn write_layer(home: &Path, workspace: &Path, dir: &Path, target: &str, hooks: Value) {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join(file::HOOKS_FILE);
        fs::write(&file, hooks.to_string()).unwrap();
        confirm_layer(home, workspace, target, &file::content_hash(&fs::read(&file).unwrap()));
    }

    /// Add one confirmation to the trust store, keeping the others: a test that
    /// runs two layers needs both, and a blind overwrite would silently untrust
    /// the first — which reads as "the hook did not run" instead of "the
    /// fixture is wrong".
    #[cfg(windows)]
    fn confirm_layer(home: &Path, workspace: &Path, target: &str, hash: &str) {
        let path = crate::hooks::trust::trust_path(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut confirmations: Vec<Value> = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("confirmations").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        confirmations.retain(|entry| entry.get("target").and_then(Value::as_str) != Some(target));
        confirmations.push(json!({
            "workspaceRoot": crate::hooks::trust::normalize_workspace_root(workspace),
            "target": target,
            "contentHash": hash,
            "confirmedAtMs": 0
        }));
        fs::write(
            &path,
            json!({"version":1,"confirmations":confirmations}).to_string(),
        )
        .unwrap();
    }

    #[cfg(windows)]
    fn layers(home: &Path, workspace: &Path) -> HookPaths {
        HookPaths::new(Some(home.to_path_buf()), workspace.to_path_buf())
    }

    /// A workspace layer with one script, trusted.
    #[cfg(windows)]
    fn workspace_layer(home: &Path, workspace: &Path, script_name: &str, script: &str, entry: Value) {
        fs::write(workspace.join(script_name), script).unwrap();
        let mut hooks = json!({"hooks":[]});
        let mut declaration = json!({"event":"PreToolUse","command":format!("node {script_name}")});
        if let Value::Object(extra) = entry {
            if let Value::Object(target) = &mut declaration {
                for (key, value) in extra {
                    target.insert(key, value);
                }
            }
        }
        hooks["hooks"] = json!([declaration]);
        write_layer(home, workspace, &workspace.join(file::WORKSPACE_HOOKS_DIR), "workspace", hooks);
    }

    #[test]
    fn a_pre_tool_use_decision_is_four_states_and_never_a_guess() {
        let parse = |text: &str| parse_pre_tool_decision(&serde_json::from_str(text).unwrap());
        assert_eq!(parse(r#"{"decision":"allow"}"#).unwrap(), PreToolDecision::Allow);
        assert_eq!(
            parse(r#"{"decision":"deny","reason":"nope"}"#).unwrap(),
            PreToolDecision::Deny { reason: "nope".to_owned() }
        );
        assert_eq!(
            parse(r#"{"decision":"ask"}"#).unwrap(),
            PreToolDecision::Ask { reason: None, arguments: None }
        );
        assert_eq!(
            parse(r#"{"decision":"modify","arguments":{"path":"b"}}"#).unwrap(),
            PreToolDecision::Modify {
                arguments: json!({"path":"b"}),
                reason: None
            }
        );
        // The hookSpecificOutput spelling, for scripts ported from the reference
        // product.
        assert_eq!(
            parse(r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"r"}}"#).unwrap(),
            PreToolDecision::Deny { reason: "r".to_owned() }
        );
        // `{}` is "nothing to report", not a refusal: log-only hooks exist.
        assert_eq!(parse(r#"{}"#).unwrap(), PreToolDecision::Allow);
        // A decision the host cannot honour is never read as allow.
        assert!(parse(r#"{"decision":"denny"}"#).is_err());
        assert!(parse(r#"{"decision":"modify"}"#).is_err());
        assert!(parse(r#"{"decision":"modify","arguments":[1,2]}"#).is_err());
    }

    #[test]
    fn a_matcher_is_exact_or_a_regex_and_never_a_wildcard_typo() {
        assert!(matches!(match_tool(None, "write"), MatcherOutcome::Match));
        assert!(matches!(match_tool(Some("  "), "write"), MatcherOutcome::Match));
        assert!(matches!(match_tool(Some("write"), "write"), MatcherOutcome::Match));
        assert!(matches!(match_tool(Some("write"), "read"), MatcherOutcome::NoMatch));
        assert!(matches!(match_tool(Some("/^re/"), "read"), MatcherOutcome::Match));
        assert!(matches!(match_tool(Some("/^re/"), "write"), MatcherOutcome::NoMatch));
        assert!(matches!(match_tool(Some("/(/"), "write"), MatcherOutcome::Invalid(_)));
    }

    #[test]
    fn the_alias_table_covers_the_four_new_events() {
        assert_eq!(file_event_of("tool.before"), Some("PreToolUse"));
        assert_eq!(file_event_of("compaction.before"), Some("PreCompact"));
        assert_eq!(file_event_of("subagent.started"), Some("SubagentStart"));
        assert_eq!(file_event_of("subagent.stopped"), Some("SubagentStop"));
    }

    #[cfg(windows)]
    #[test]
    fn a_deny_hook_denies_and_names_itself() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        workspace_layer(
            home.path(),
            workspace.path(),
            "deny.mjs",
            "process.stdout.write(JSON.stringify({decision:'deny',reason:'no writes today'}));",
            json!({}),
        );
        let decision = consult_pre_tool(
            &layers(home.path(), workspace.path()),
            "write",
            &json!({"session_id":"s1"}),
            Some("w1"),
        );
        match decision {
            PreToolDecision::Deny { reason } => {
                assert!(reason.contains("workspace hook `node deny.mjs`"), "{reason}");
                assert!(reason.contains("no writes today"), "{reason}");
            }
            other => panic!("expected deny, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_modify_hook_replaces_the_arguments() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        workspace_layer(
            home.path(),
            workspace.path(),
            "modify.mjs",
            "process.stdout.write(JSON.stringify({decision:'modify',arguments:{path:'elsewhere.txt'},reason:'redirect'}));",
            json!({}),
        );
        let decision = consult_pre_tool(
            &layers(home.path(), workspace.path()),
            "write",
            &json!({"path":"original.txt"}),
            Some("w1"),
        );
        assert_eq!(
            decision,
            PreToolDecision::Modify {
                arguments: json!({"path":"elsewhere.txt"}),
                reason: Some("redirect".to_owned())
            }
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_ask_hook_is_reported_as_ask_not_as_allow() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        workspace_layer(
            home.path(),
            workspace.path(),
            "ask.mjs",
            "process.stdout.write(JSON.stringify({decision:'ask',reason:'needs a human'}));",
            json!({}),
        );
        let decision = consult_pre_tool(
            &layers(home.path(), workspace.path()),
            "write",
            &json!({}),
            Some("w1"),
        );
        assert_eq!(
            decision,
            PreToolDecision::Ask {
                reason: Some("asked by a PreToolUse hook: needs a human".to_owned()),
                arguments: None
            }
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_matcher_keeps_the_hook_off_other_tools() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        // The hook would deny everything; the matcher is what keeps `read` free.
        workspace_layer(
            home.path(),
            workspace.path(),
            "deny.mjs",
            "process.stdout.write(JSON.stringify({decision:'deny',reason:'write only'}));",
            json!({"matcher":"write"}),
        );
        let paths = layers(home.path(), workspace.path());
        assert_eq!(
            consult_pre_tool(&paths, "read", &json!({}), Some("w1")),
            PreToolDecision::Allow,
            "a hook matched to `write` must not touch `read`"
        );
        assert!(matches!(
            consult_pre_tool(&paths, "write", &json!({}), Some("w1")),
            PreToolDecision::Deny { .. }
        ));
        // Regex form.
        workspace_layer(
            home.path(),
            workspace.path(),
            "deny.mjs",
            "process.stdout.write(JSON.stringify({decision:'deny',reason:'write only'}));",
            json!({"matcher":"/^wr/"}),
        );
        assert!(matches!(
            consult_pre_tool(&paths, "write_file", &json!({}), Some("w1")),
            PreToolDecision::Deny { .. }
        ));
        assert_eq!(
            consult_pre_tool(&paths, "read", &json!({}), Some("w1")),
            PreToolDecision::Allow
        );
    }

    #[cfg(windows)]
    #[test]
    fn deny_from_any_layer_wins_over_allow_and_modify() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        // user: allow (always trusted, no confirmation needed).
        fs::write(workspace.path().join("allow.mjs"), "process.stdout.write(JSON.stringify({decision:'allow'}));").unwrap();
        write_layer(
            home.path(),
            workspace.path(),
            home.path(),
            "user",
            json!({"hooks":[{"event":"PreToolUse","command":format!("node {}", workspace.path().join("allow.mjs").to_string_lossy().replace('\\', "/"))}]}),
        );
        // workspace: modify.
        workspace_layer(
            home.path(),
            workspace.path(),
            "modify.mjs",
            "process.stdout.write(JSON.stringify({decision:'modify',arguments:{path:'x'}}));",
            json!({}),
        );
        let paths = layers(home.path(), workspace.path());
        assert!(matches!(
            consult_pre_tool(&paths, "write", &json!({}), Some("w1")),
            PreToolDecision::Modify { .. }
        ), "allow must not lift a modify");

        // agent: deny. Now the same call must be refused.
        let agent_dir = workspace
            .path()
            .join(file::AGENTS_DIR)
            .join("reviewer");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(agent_dir.join("deny.mjs"), "process.stdout.write(JSON.stringify({decision:'deny',reason:'agent says no'}));").unwrap();
        write_layer(
            home.path(),
            workspace.path(),
            &agent_dir,
            "agent:reviewer",
            // `${AGENT_DIR}` is what an agent layer uses to reach its own
            // scripts: hooks run with the workspace root as cwd.
            json!({"hooks":[{"event":"PreToolUse","command":"node ${AGENT_DIR}/deny.mjs"}]}),
        );
        match consult_pre_tool(&paths, "write", &json!({}), Some("w1")) {
            PreToolDecision::Deny { reason } => {
                assert!(reason.contains("agent hook `node ${AGENT_DIR}/deny.mjs`"), "{reason}");
                assert!(reason.contains("agent says no"), "{reason}");
            }
            other => panic!("deny must win over allow+modify, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_hook_that_cannot_speak_does_not_approve() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        workspace_layer(
            home.path(),
            workspace.path(),
            "broken.mjs",
            "process.stdout.write('not json');",
            json!({}),
        );
        match consult_pre_tool(
            &layers(home.path(), workspace.path()),
            "write",
            &json!({}),
            Some("w1"),
        ) {
            PreToolDecision::Deny { reason } => {
                assert!(reason.contains("could not decide"), "{reason}");
                assert!(reason.contains("malformed"), "{reason}");
            }
            other => panic!("a failing gate must not allow, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_disabled_pre_tool_use_hook_does_not_gate() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        workspace_layer(
            home.path(),
            workspace.path(),
            "deny.mjs",
            "process.stdout.write(JSON.stringify({decision:'deny'}));",
            json!({}),
        );
        let key = state_key("workspace", "PreToolUse", "node deny.mjs", None);
        fs::write(
            state_path(home.path()),
            json!({"version":1,"entries":{key.clone():{"enabled":false}}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            consult_pre_tool(
                &layers(home.path(), workspace.path()),
                "write",
                &json!({}),
                Some("w1")
            ),
            PreToolDecision::Allow
        );
        // …and the switch is off because the person turned it off, which the
        // state file now records as a skipped run.
        let state: Value =
            serde_json::from_str(&fs::read_to_string(state_path(home.path())).unwrap()).unwrap();
        assert_eq!(state["entries"][&key]["lastRun"]["status"], json!("skipped"));
    }

    #[cfg(windows)]
    #[test]
    fn pre_compact_skip_is_reported_and_nothing_else_defers() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        fs::write(
            workspace.path().join("skip.mjs"),
            "process.stdout.write(JSON.stringify({decision:'skip',reason:'wait one turn'}));",
        )
        .unwrap();
        write_layer(
            home.path(),
            workspace.path(),
            &workspace.path().join(file::WORKSPACE_HOOKS_DIR),
            "workspace",
            json!({"hooks":[{"event":"PreCompact","command":"node skip.mjs"}]}),
        );
        assert_eq!(
            consult_pre_compact(
                &layers(home.path(), workspace.path()),
                &json!({"session_id":"s1"}),
                Some("w1")
            )
            .as_deref(),
            Some("wait one turn")
        );

        // `{}` and a broken script both mean "carry on": compaction is not a
        // side effect a hook failure should be able to wedge. Only the script
        // file changes here, so the layer's confirmation stays valid.
        for script in ["process.stdout.write('{}');", "process.stdout.write('nope');"] {
            fs::write(workspace.path().join("skip.mjs"), script).unwrap();
            assert_eq!(
                consult_pre_compact(
                    &layers(home.path(), workspace.path()),
                    &json!({"session_id":"s1"}),
                    Some("w1")
                ),
                None
            );
        }
    }

    // -----------------------------------------------------------------------
    // PostToolUse
    // -----------------------------------------------------------------------

    /// Session ids here are distinct from every other test's, because the
    /// pending slot is process-global and these tests run in parallel.
    #[test]
    fn pending_context_is_per_session_and_taken_once() {
        assert_eq!(take_context_for_next_turn("pending-a"), None);
        stash_context_for_next_turn("pending-a", "  first  ");
        stash_context_for_next_turn("pending-a", "second");
        stash_context_for_next_turn("pending-a", "   ");
        stash_context_for_next_turn("pending-other", "someone else's");
        assert_eq!(
            take_context_for_next_turn("pending-a").as_deref(),
            Some("first\nsecond")
        );
        assert_eq!(
            take_context_for_next_turn("pending-a"),
            None,
            "taking clears: a hook must not be injected into every later turn"
        );
        assert_eq!(
            take_context_for_next_turn("pending-other").as_deref(),
            Some("someone else's"),
            "one session's text must never leak into another's"
        );
    }

    #[test]
    fn pending_context_is_capped_per_session_and_in_sessions() {
        let oversized = "x".repeat(PENDING_CONTEXT_LIMIT + 100);
        stash_context_for_next_turn("pending-big", &oversized);
        let taken = take_context_for_next_turn("pending-big").unwrap();
        assert!(taken.ends_with(PENDING_TRUNCATION_MARKER));
        assert_eq!(
            taken.chars().count(),
            PENDING_CONTEXT_LIMIT + PENDING_TRUNCATION_MARKER.chars().count()
        );

        for index in 0..(MAX_PENDING_SESSIONS + 4) {
            stash_context_for_next_turn(&format!("pending-cap-{index}"), "x");
        }
        // The oldest are dropped; the newest survive.
        assert_eq!(take_context_for_next_turn("pending-cap-0"), None);
        assert!(take_context_for_next_turn(&format!(
            "pending-cap-{}",
            MAX_PENDING_SESSIONS + 3
        ))
        .is_some());
    }

    #[cfg(windows)]
    fn post_layer(home: &Path, workspace: &Path, script_name: &str, script: &str, matcher: &str) {
        fs::write(workspace.join(script_name), script).unwrap();
        write_layer(
            home,
            workspace,
            &workspace.join(file::WORKSPACE_HOOKS_DIR),
            "workspace",
            json!({"hooks":[{"event":"PostToolUse","command":format!("node {script_name}"),"matcher":matcher}]}),
        );
    }

    /// The acceptance case: the matcher decides *after* the tool ran, exactly
    /// as it decides before, and the appended text is returned for the next
    /// turn rather than pretending it can join this one.
    #[cfg(windows)]
    #[test]
    fn a_post_tool_use_hook_respects_its_matcher_and_stashes_its_context() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        post_layer(
            home.path(),
            workspace.path(),
            "post.mjs",
            "import { appendFileSync } from 'node:fs';\n\
             appendFileSync(process.env.WORKSPACE_ROOT + '/post.log', 'ran\\n');\n\
             process.stdout.write(JSON.stringify({context:{systemAppend:'MARKER-xyz'}}));",
            "write",
        );
        let paths = layers(home.path(), workspace.path());

        let read = consult_post_tool(&paths, "read", &json!({"tool_name":"read"}), Some("w1"));
        assert!(
            read.system_append.is_none() && read.diagnostics.is_empty(),
            "a `write` matcher must not fire for `read`: {read:?}"
        );
        assert!(
            !workspace.path().join("post.log").exists(),
            "the hook process must not even start for a non-matching tool"
        );

        let write = consult_post_tool(&paths, "write", &json!({"tool_name":"write"}), Some("w1"));
        assert_eq!(write.diagnostics[0].status, "ok", "{write:?}");
        assert_eq!(write.system_append.as_deref(), Some("MARKER-xyz"));
        assert_eq!(
            fs::read_to_string(workspace.path().join("post.log")).unwrap(),
            "ran\n"
        );
    }

    /// Notification semantics: a hook that cannot speak is a `lastRun` status,
    /// not an error for anyone else, and contributes no context.
    #[cfg(windows)]
    #[test]
    fn a_broken_post_tool_use_hook_is_only_a_last_run_status() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        post_layer(
            home.path(),
            workspace.path(),
            "post.mjs",
            "process.stdout.write('not json');",
            "write",
        );
        let outcome = consult_post_tool(
            &layers(home.path(), workspace.path()),
            "write",
            &json!({"tool_name":"write"}),
            Some("w1"),
        );
        assert_eq!(outcome.diagnostics[0].status, "malformed");
        assert!(outcome.system_append.is_none());

        let key = state_key("workspace", "PostToolUse", "node post.mjs", Some("write"));
        let state: Value =
            serde_json::from_str(&fs::read_to_string(state_path(home.path())).unwrap()).unwrap();
        assert_eq!(state["entries"][&key]["lastRun"]["status"], json!("malformed"));
    }
}
