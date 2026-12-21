// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Hooks: the host reads the three local `hooks.json` layers, gates them, and
//! runs the ones that pass.
//!
//! Reading and gating came first, on purpose: an executor behind a file that
//! `git clone` can supply is an arbitrary code door. The gate had to exist
//! before anything could run, and it does — [`list`] reports per-layer trust and
//! per-entry executability. [`exec`] is the other half: it spawns exactly what
//! `list` marks executable, and nothing else.
//!
//! The write half is deliberately one operation: [`trust_write::confirm`] binds
//! a target to the hash of the bytes the host reads itself, and
//! [`trust_write::revoke`] removes that binding. There is no RPC that writes
//! `hooks.json` or that accepts a caller-supplied hash — see the module docs of
//! [`trust`] and [`trust_write`] for why those omissions are the design.
//!
//! ## The three layers
//!
//! ```text
//! user       <OPENCOT_HOME>/hooks.json
//! workspace  <workspaceRoot>/.opencot/hooks.json
//! agent      <workspaceRoot>/.opencot/agents/<id>/hooks.json   (one per agent)
//! ```
//!
//! ## The fourth layer: plugins
//!
//! A plugin's hooks do not come from a file in either place — they arrive from
//! the desktop over [`plugins::HOOKS_PLUGINS_REGISTER_METHOD`], because the
//! desktop is what holds the plugin store and the capability gate that decided
//! the plugin may run processes at all. They are therefore reported with
//! `scope: "plugin"`, `trust: "always"`, and a reason that says the trust is the
//! registration rather than a file. See [`plugins`] for why that is memory
//! rather than a sidecar.
//!
//! Execution order is `user → workspace → agent → plugin`; `deny` precedence is
//! unaffected (it is decided by the executor, where a refusal short-circuits).
//!
//! `user` is written by the person at this machine and is always allowed.
//! `workspace` and `agent` arrive with the repository and are gated on a local
//! confirmation bound to `(workspace root, target, content hash)` — see
//! [`trust`]. Without a confirmation they are reported as `untrusted` and are
//! **not executed**; headless never prompts, so "skip and say why" is the only
//! predictable behaviour.
//!
//! A missing `OPENCOT_HOME` means there is nowhere to keep a trust record, so
//! those two layers are untrusted by construction. Note what this module does
//! **not** do: default the home to `"."`. The host's stdio entry point does that
//! for its database paths, and reusing it here would make `./hooks.json` —
//! which is inside the repository — read as the always-allowed user layer. The
//! repository would vouch for itself.
//!
//! ## One broken layer costs one layer
//!
//! Each file is read independently. A malformed `hooks.json` produces an
//! `invalid` diagnostic for that layer and leaves the others intact, the same
//! way the desktop's `resolveHookSources` does. Nothing here panics on bad
//! input; the file is content from a repository and must be treated as such.
//!
//! ## What the report says
//!
//! Per source: scope, id, absolute path, whether it exists, the content hash,
//! the trust verdict with its reason, and the entries. Per entry: `event`,
//! `command`, `timeoutMs`, `matcher`, `problem` (why *this entry* will not run —
//! an unwired event, a matcher on a non-tool event, an unknown event name),
//! `trusted`, and `executable` (`trusted && problem.is_none()`). `executable`
//! is advisory for this step: nothing executes yet, but the management page can
//! show exactly what a later executor would pick up.

pub mod exec;
pub mod file;
pub mod plugins;
pub mod trust;
pub mod trust_write;

use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use crate::HostState;

/// The read RPC: what the three layers are, and how each one is gated.
pub const HOOKS_LIST_METHOD: &str = "hooks.list";

/// Record a confirmation for `(workspace root, target)`, bound to the hash the
/// host computes from the layer's current bytes.
///
/// The only writer of the trust record, and the only one that can turn a
/// repository layer from `untrusted` into `confirmed`. It takes a *target*, not
/// a hash: see [`trust_write`] on why a caller-supplied hash would be worthless.
pub const HOOKS_TRUST_CONFIRM_METHOD: &str = "hooks.trust.confirm";

/// Drop the confirmation for `(workspace root, target)`. Idempotent: a target
/// that was never confirmed is a success, not an error.
pub const HOOKS_TRUST_REVOKE_METHOD: &str = "hooks.trust.revoke";

/// The host's only **event-injection** method, for things the host cannot see.
///
/// The desktop's process registry owns MCP children, terminals, extension hosts
/// and `host-core` itself (`apps/desktop/src/main/background-processes.ts`), so
/// no code path inside the host can observe them starting or exiting — and
/// moving those spawners into the host is a much larger change than B4.
///
/// This is deliberately **not** a general "fire any hook" switch:
/// [`exec::EMITTABLE_EVENTS`] is the whole allowlist (two notification events),
/// the layers that run are still selected from the already-trusted
/// `hooks.json` files, and the caller's data reaches the hook as stdin JSON —
/// never as part of the command line.
pub const HOOKS_EMIT_METHOD: &str = "hooks.emit";

/// Largest `payload` `hooks.emit` accepts. It is written to a hook's stdin, so
/// leaving it unbounded would make the RPC a memory amplifier for any caller.
pub const EMIT_PAYLOAD_LIMIT_BYTES: usize = 16 * 1024;

/// Where the layers live for one query.
///
/// `home` is `None` when `OPENCOT_HOME` is unset — see the module docs on why it
/// is not defaulted.
///
/// `plugin_layers` is a **snapshot** of the host's registry (see [`plugins`]),
/// copied in so [`list`] stays a pure function of its argument: the RPC, the
/// executor and the tests all see the same layer set without a second lookup
/// path that could disagree.
#[derive(Debug, Clone, Default)]
pub struct HookPaths {
    pub home: Option<PathBuf>,
    pub workspace_root: PathBuf,
    pub plugin_layers: Vec<plugins::PluginHookLayer>,
}

impl HookPaths {
    /// The three file layers for one workspace, with no plugin layer registered
    /// — what a caller that has no host state (a test, a tool) means.
    pub fn new(home: Option<PathBuf>, workspace_root: PathBuf) -> Self {
        Self {
            home,
            workspace_root,
            plugin_layers: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookReport {
    pub workspace_root: String,
    pub opencot_home: Option<String>,
    pub trust: TrustReport,
    pub sources: Vec<HookSourceReport>,
    pub diagnostics: Vec<HookDiagnostic>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustReport {
    /// `<OPENCOT_HOME>/trust/workspaces.json`, or `None` with no home.
    pub path: Option<String>,
    pub exists: bool,
    /// Usable confirmations read from the store (not just this workspace).
    pub confirmations: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSourceReport {
    /// `"user"`, `"workspace"`, `"agent"` or `"plugin"`.
    pub scope: &'static str,
    /// `"user"`, `"workspace"`, the agent's directory name, or the `pluginId`.
    pub id: String,
    /// Absolute path: the layer's `hooks.json`, or — for `plugin` — the package
    /// directory (`installPath`), which is what the command runs in.
    /// `None` only for `user` when `OPENCOT_HOME` is unset.
    pub path: Option<String>,
    /// Only for `plugin`: which plugin this layer belongs to. The management
    /// page keys its scope tree by this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// Only for `plugin`: the writable data directory (`${PLUGIN_DATA}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_path: Option<String>,
    pub exists: bool,
    /// SHA-256 of the file's bytes, when a file was read — including a file
    /// that failed to parse, so the caller can say what content was rejected.
    /// Always `None` for `plugin`, which has no file to hash.
    pub content_hash: Option<String>,
    /// `"always"` (user and plugin layers), `"confirmed"`, or `"unconfirmed"`.
    pub trust: &'static str,
    /// Why that verdict. Always populated; "confirmed" carries the target key
    /// so a reader can tell *what* was confirmed.
    pub trust_reason: String,
    pub hooks: Vec<HookEntryReport>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEntryReport {
    pub event: String,
    pub command: String,
    pub timeout_ms: Option<u64>,
    pub matcher: Option<String>,
    /// The desktop's entry-level "this one will not run" note. `None` means the
    /// entry itself is well-formed and wired.
    pub problem: Option<String>,
    pub trusted: bool,
    /// `trusted && problem.is_none()`. Advisory: this module does not execute.
    pub executable: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDiagnostic {
    /// `"user"`, `"workspace"`, `"agent"`, or `"trust"` for the trust store.
    pub scope: &'static str,
    pub id: String,
    /// Stable machine-readable code: `no_home`, `home_not_directory`,
    /// `missing_file`, `unreadable`, `invalid`, `entry_invalid`, `no_hooks`,
    /// `untrusted`, `no_agent_hooks`, `agents_dir_unreadable`,
    /// `trust_unreadable`, `trust_invalid`.
    pub code: &'static str,
    pub message: String,
}

impl HookDiagnostic {
    pub(crate) fn new(
        scope: &'static str,
        id: &str,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            scope,
            id: id.to_owned(),
            code,
            message: message.into(),
        }
    }
}

struct LayerSpec<'a> {
    scope: &'static str,
    id: &'a str,
    path: Option<&'a Path>,
    /// Trust-record target key: `"workspace"` or `"agent:<id>"`.
    target: &'a str,
    /// `false` only for the user layer.
    gated: bool,
}

/// Build the report for one workspace. Reads files and nothing else.
pub fn list(paths: &HookPaths) -> HookReport {
    let mut diagnostics = Vec::new();
    let root_key = trust::normalize_workspace_root(&paths.workspace_root);

    let trust_path = paths.home.as_ref().map(|home| trust::trust_path(home));
    let trust_exists = trust_path.as_deref().is_some_and(Path::exists);
    let store = match trust_path.as_deref() {
        Some(path) => {
            let (store, problem) = trust::TrustStore::load(path);
            if let Some(problem) = problem {
                diagnostics.push(HookDiagnostic::new("trust", "trust", problem.code, problem.message));
            }
            store
        }
        None => trust::TrustStore::default(),
    };
    let home_present = paths.home.is_some();
    if let Some(home) = &paths.home {
        if home.exists() && !home.is_dir() {
            diagnostics.push(HookDiagnostic::new(
                "user",
                "user",
                "home_not_directory",
                format!("OPENCOT_HOME resolves to {} which is not a directory", home.display()),
            ));
        }
    } else {
        diagnostics.push(HookDiagnostic::new(
            "user",
            "user",
            "no_home",
            "OPENCOT_HOME is not set: there is no host-level hooks.json and no trust store, so \
             workspace and agent hooks cannot be confirmed and are not executed",
        ));
    }

    let mut sources = Vec::new();

    // 1) user — always allowed.
    let user_path = paths.home.as_ref().map(|home| file::hooks_path(home));
    let (source, mut layer_diagnostics) = read_layer(
        LayerSpec {
            scope: "user",
            id: "user",
            path: user_path.as_deref(),
            target: "user",
            gated: false,
        },
        &store,
        &root_key,
        home_present,
    );
    sources.push(source);
    diagnostics.append(&mut layer_diagnostics);

    // 2) workspace — this repository, gated.
    let workspace_path = paths
        .workspace_root
        .join(file::WORKSPACE_HOOKS_DIR)
        .join(file::HOOKS_FILE);
    let (source, mut layer_diagnostics) = read_layer(
        LayerSpec {
            scope: "workspace",
            id: "workspace",
            path: Some(workspace_path.as_path()),
            target: "workspace",
            gated: true,
        },
        &store,
        &root_key,
        home_present,
    );
    sources.push(source);
    diagnostics.append(&mut layer_diagnostics);

    // 3) agent — one layer per agent directory that declares hooks.
    let mut agent_layers: Vec<(String, PathBuf)> = Vec::new();
    match fs::read_dir(paths.workspace_root.join(file::AGENTS_DIR)) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if !file_type.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let path = entry.path().join(file::HOOKS_FILE);
                if path.is_file() {
                    agent_layers.push((name, path));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => diagnostics.push(HookDiagnostic::new(
            "agent",
            "*",
            "agents_dir_unreadable",
            error.to_string(),
        )),
    }
    agent_layers.sort_by(|left, right| left.0.cmp(&right.0));
    if agent_layers.is_empty() {
        diagnostics.push(HookDiagnostic::new(
            "agent",
            "*",
            "no_agent_hooks",
            "no agent directory in this workspace declares a hooks.json",
        ));
    }
    for (id, path) in agent_layers {
        let target = format!("agent:{id}");
        let (source, mut layer_diagnostics) = read_layer(
            LayerSpec {
                scope: "agent",
                id: id.as_str(),
                path: Some(path.as_path()),
                target: target.as_str(),
                gated: true,
            },
            &store,
            &root_key,
            home_present,
        );
        sources.push(source);
        diagnostics.append(&mut layer_diagnostics);
    }

    // 4) plugin — last, and trusted by registration rather than by content.
    let (plugin_sources, mut plugin_diagnostics) = plugins::sources(&paths.plugin_layers);
    sources.extend(plugin_sources);
    diagnostics.append(&mut plugin_diagnostics);

    HookReport {
        workspace_root: paths.workspace_root.display().to_string(),
        opencot_home: paths
            .home
            .as_ref()
            .map(|home| home.display().to_string()),
        trust: TrustReport {
            path: trust_path.map(|path| path.display().to_string()),
            exists: trust_exists,
            confirmations: store.len(),
        },
        sources,
        diagnostics,
    }
}

/// Read one layer and decide its trust verdict.
///
/// The verdict and the diagnostics are produced here rather than at each call
/// site so the three layers cannot drift into "one of them forgets to say it
/// was skipped".
fn read_layer(
    spec: LayerSpec<'_>,
    store: &trust::TrustStore,
    root_key: &str,
    home_present: bool,
) -> (HookSourceReport, Vec<HookDiagnostic>) {
    let mut diagnostics = Vec::new();
    let display = spec
        .path
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "(no path)".to_owned());

    let (exists, hash, entries, entry_problems, read_problem) = match spec.path {
        None => (false, None, Vec::new(), Vec::new(), None),
        Some(path) => match file::read(path) {
            file::HookFile::Missing => (false, None, Vec::new(), Vec::new(), None),
            file::HookFile::Unreadable { message } => {
                (true, None, Vec::new(), Vec::new(), Some(("unreadable", message)))
            }
            file::HookFile::Invalid { message, hash } => (
                true,
                Some(hash),
                Vec::new(),
                Vec::new(),
                Some(("invalid", message)),
            ),
            file::HookFile::Read {
                hash,
                entries,
                entry_problems,
            } => (true, Some(hash), entries, entry_problems, None),
        },
    };
    let read_failed = read_problem.is_some();

    for problem in entry_problems {
        diagnostics.push(HookDiagnostic::new(
            spec.scope,
            spec.id,
            "entry_invalid",
            problem,
        ));
    }
    if let Some((code, message)) = read_problem {
        diagnostics.push(HookDiagnostic::new(spec.scope, spec.id, code, message));
    }
    if !exists && spec.path.is_some() {
        diagnostics.push(HookDiagnostic::new(
            spec.scope,
            spec.id,
            "missing_file",
            format!("no hooks.json at {display}"),
        ));
    }
    if exists && entries.is_empty() && !read_failed {
        diagnostics.push(HookDiagnostic::new(
            spec.scope,
            spec.id,
            "no_hooks",
            format!("{display} declares no usable hook"),
        ));
    }

    let (trust_state, trusted, trust_reason) = if !spec.gated {
        (
            "always",
            true,
            "user-layer hooks are written on this machine; no confirmation is needed".to_owned(),
        )
    } else if !exists {
        (
            "unconfirmed",
            false,
            format!("no hooks.json at {display}, so there is nothing to confirm"),
        )
    } else if !home_present {
        (
            "unconfirmed",
            false,
            "OPENCOT_HOME is not set, so no trust record can exist on this machine".to_owned(),
        )
    } else {
        let confirmed = hash
            .as_deref()
            .is_some_and(|hash| store.confirms_key(root_key, spec.target, hash));
        if confirmed {
            (
                "confirmed",
                true,
                format!("confirmed for this workspace root and content hash (target `{}`)", spec.target),
            )
        } else {
            (
                "unconfirmed",
                false,
                format!(
                    "no confirmation for this workspace root and content hash (target `{}`); \
                     the content changed or this machine never confirmed it",
                    spec.target
                ),
            )
        }
    };

    let hook_count = entries.len();
    if spec.gated && !trusted && hook_count > 0 {
        diagnostics.push(HookDiagnostic::new(
            spec.scope,
            spec.id,
            "untrusted",
            format!(
                "{display} is not confirmed on this machine; {hook_count} hook(s) are reported but not executed"
            ),
        ));
    }

    let hooks = entries
        .into_iter()
        .map(|entry| {
            let executable = trusted && entry.problem.is_none();
            HookEntryReport {
                event: entry.event,
                command: entry.command,
                timeout_ms: entry.timeout_ms,
                matcher: entry.matcher,
                problem: entry.problem,
                trusted,
                executable,
            }
        })
        .collect();

    (
        HookSourceReport {
            scope: spec.scope,
            id: spec.id.to_owned(),
            path: spec.path.map(|path| path.display().to_string()),
            plugin_id: None,
            data_path: None,
            exists,
            content_hash: hash,
            trust: trust_state,
            trust_reason,
            hooks,
        },
        diagnostics,
    )
}

/// `hooks.list`, `hooks.trust.confirm`, `hooks.trust.revoke`,
/// `hooks.plugins.register`.
pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    match method {
        HOOKS_LIST_METHOD => Some(list_rpc(state, params, opencot_home_from_env())),
        HOOKS_TRUST_CONFIRM_METHOD => Some(trust_rpc(
            state,
            params,
            opencot_home_from_env(),
            TrustOp::Confirm,
        )),
        HOOKS_TRUST_REVOKE_METHOD => Some(trust_rpc(
            state,
            params,
            opencot_home_from_env(),
            TrustOp::Revoke,
        )),
        plugins::HOOKS_PLUGINS_REGISTER_METHOD => Some(plugins_rpc(state, params)),
        HOOKS_EMIT_METHOD => Some(emit_rpc(state, params, opencot_home_from_env())),
        _ => None,
    }
}

/// Report one externally observed event (`process.started` / `process.exited`).
///
/// Returns an ack, not a hook's outcome: the run is detached (`fire_and_forget`)
/// because it is a notification, and a 30 s hook must not hold the caller.
///
/// `workspaceId` is required and must resolve. The layers to run come from that
/// workspace's `hooks.json`; a process that belongs to no workspace has nothing
/// to consult, and inventing a workspace would run some other repository's
/// commands against this event.
fn emit_rpc(state: &mut HostState, params: &Value, home: Option<PathBuf>) -> Result<Value, Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("workspaceId is required"))?;
    let event = params
        .get("event")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            invalid_params(format!(
                "event is required and must be one of {:?}",
                exec::EMITTABLE_EVENTS
            ))
        })?;
    if !exec::EMITTABLE_EVENTS.contains(&event) {
        // Refusing by name, not by falling through to a no-op: "this event is
        // not injectable" and "your hook did not match" must not look alike.
        return Err(invalid_params(format!(
            "event `{event}` cannot be emitted from outside; only {:?} are injectable, every \
             other event is fired by the host itself",
            exec::EMITTABLE_EVENTS
        )));
    }
    let payload = params
        .get("payload")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !payload.is_object() {
        return Err(invalid_params("payload must be an object"));
    }
    let size = serde_json::to_vec(&payload).map_or(usize::MAX, |bytes| bytes.len());
    if size > EMIT_PAYLOAD_LIMIT_BYTES {
        return Err(invalid_params(format!(
            "payload is {size} bytes; the limit is {EMIT_PAYLOAD_LIMIT_BYTES}"
        )));
    }

    let workspace_root = workspace_root(state, workspace_id)?;
    let paths = HookPaths {
        home,
        workspace_root,
        plugin_layers: plugin_snapshot(state),
    };
    exec::fire_and_forget(paths, event, payload, Some(workspace_id.to_owned()));
    Ok(json!({
        "accepted": true,
        "event": event,
        "workspaceId": workspace_id,
        "detached": true,
    }))
}

/// Replace the plugin layer with exactly what the desktop sent.
///
/// No `workspaceId`: the plugin set is the machine's, not a repository's. The
/// whole registration is validated before the registry is touched, so a refusal
/// (`kind`) leaves the previous set running — see [`plugins::register_into`].
fn plugins_rpc(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    plugins::register_into(&state.hook_plugins, params)
        .map(|(plugins, hooks)| {
            json!({
                "accepted": { "plugins": plugins, "hooks": hooks },
                "replaced": true,
            })
        })
        .map_err(|error| {
            json!({
                "code": -32602,
                // `kind` is the stable code for the caller; `errorCode` is where
                // `error::response_error` reads it from, so both carry it and a
                // desktop branch never has to match on message text.
                "kind": error.code,
                "errorCode": error.code,
                "message": error.message,
            })
        })
}

#[derive(Clone, Copy)]
enum TrustOp {
    Confirm,
    Revoke,
}

/// The two trust-write RPCs share everything except the operation itself.
///
/// `target` crosses the wire as the store key (`"workspace"` / `"agent:<dir>"`)
/// and is validated in [`trust_write::resolve_target`]: the host never accepts a
/// path, and never accepts a hash.
fn trust_rpc(
    state: &mut HostState,
    params: &Value,
    home: Option<PathBuf>,
    op: TrustOp,
) -> Result<Value, Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("workspaceId is required"))?;
    let workspace_root = workspace_root(state, workspace_id)?;
    let target = params
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("target is required: `workspace` or `agent:<dir>`"))?;
    // No home means no trust file. Reporting that is the only honest answer: a
    // confirmation with nowhere to live would silently stop applying.
    let Some(home) = home else {
        return Err(json!({
            "code": -32005,
            "message": "OPENCOT_HOME is not set, so there is nowhere to record a confirmation",
        }));
    };
    let store_path = trust::trust_path(&home);

    match op {
        TrustOp::Confirm => {
            let confirmation =
                trust_write::confirm(&home, &workspace_root, target).map_err(trust_write_error)?;
            Ok(json!({
                "workspaceId": workspace_id,
                "workspaceRoot": confirmation.workspace_root,
                "target": confirmation.target,
                "contentHash": confirmation.content_hash,
                "confirmedAtMs": confirmation.confirmed_at_ms,
                "hookCount": confirmation.hook_count,
                "trust": store_state(&store_path, confirmation.confirmations),
            }))
        }
        TrustOp::Revoke => {
            let revocation =
                trust_write::revoke(&home, &workspace_root, target).map_err(trust_write_error)?;
            Ok(json!({
                "workspaceId": workspace_id,
                "workspaceRoot": revocation.workspace_root,
                "target": revocation.target,
                "removed": revocation.removed,
                "trust": store_state(&store_path, revocation.confirmations),
            }))
        }
    }
}

/// The same shape `hooks.list` reports under `trust`.
fn store_state(path: &Path, confirmations: usize) -> Value {
    json!({
        "path": path.display().to_string(),
        "exists": path.exists(),
        "confirmations": confirmations,
    })
}

/// A refused write, as a JSON-RPC error. `kind` carries the stable code so the
/// desktop can tell "nothing to confirm" from "fix your trust file" without
/// matching on message text.
fn trust_write_error(error: trust_write::TrustWriteError) -> Value {
    let code = match error.code {
        "unsupported_target" => -32602,
        "trust_write_failed" => -32001,
        _ => -32006,
    };
    json!({"code": code, "kind": error.code, "message": error.message})
}

fn list_rpc(state: &mut HostState, params: &Value, home: Option<PathBuf>) -> Result<Value, Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("workspaceId is required"))?;
    let workspace_root = workspace_root(state, workspace_id)?;

    let report = list(&HookPaths {
        home,
        workspace_root,
        plugin_layers: plugin_snapshot(state),
    });
    let mut value = serde_json::to_value(report)
        .map_err(|error| json!({"code": -32001, "message": error.to_string()}))?;
    value["workspaceId"] = json!(workspace_id);
    Ok(value)
}

fn workspace_root(state: &HostState, workspace_id: &str) -> Result<PathBuf, Value> {    state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id = ?1",
            rusqlite::params![workspace_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| json!({"code": -32001, "message": error.to_string()}))?
        .map(PathBuf::from)
        .ok_or_else(|| {
            json!({
                "code": -32004,
                "message": format!("workspace not found: {workspace_id}")
            })
        })
}

/// Where the layers live for one workspace, resolved from the database.
///
/// `None` when the workspace row is gone: a workspace that no longer exists has
/// no root to run anything in, and guessing one would execute a repository's
/// hooks against some other directory.
///
/// Public because it is the one honest way to get "the layers this host would
/// run right now" — including the plugin registry snapshot — and an integration
/// test that built a `HookPaths` by hand would be testing a different set.
pub fn paths_for(state: &HostState, workspace_id: &str) -> Option<HookPaths> {
    let root = workspace_root(state, workspace_id).ok()?;
    Some(HookPaths {
        home: opencot_home_from_env(),
        workspace_root: root,
        plugin_layers: plugin_snapshot(state),
    })
}

/// The registered plugin layers, copied out of the host's registry.
///
/// Copied rather than borrowed because [`list`] is called from detached threads
/// (`exec::fire_and_forget`) that outlive the lock on `HostState`. A poisoned
/// lock yields an empty set, which reads as "nothing registered" — the failing
/// direction, since it runs nothing rather than the wrong thing.
fn plugin_snapshot(state: &HostState) -> Vec<plugins::PluginHookLayer> {
    state
        .hook_plugins
        .read()
        .map(|layers| layers.clone())
        .unwrap_or_default()
}

fn invalid_params(message: impl Into<String>) -> Value {
    json!({"code": -32602, "message": message.into()})
}

/// `OPENCOT_HOME`, then the legacy `ZYLOS_DIR`.
///
/// Deliberately **not** defaulted to `"."`: a relative default would let the
/// current directory — which for a session is the repository — supply
/// `./hooks.json` as the always-allowed user layer. No home means no user layer
/// and no trust store, which is the safe reading.
fn opencot_home_from_env() -> Option<PathBuf> {
    for key in ["OPENCOT_HOME", "ZYLOS_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn hash_of(path: &Path) -> String {
        file::content_hash(&fs::read(path).unwrap())
    }

    fn confirm(home: &Path, workspace_root: &Path, target: &str, hash: &str) {
        let path = trust::trust_path(home);
        // One row per call, appended by rewriting the store; the tests only ever
        // write the whole file.
        let mut rows: Vec<Value> = if let Ok(text) = fs::read_to_string(&path) {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value.get("confirmations").and_then(Value::as_array).cloned())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        rows.push(json!({
            "workspaceRoot": workspace_root.display().to_string(),
            "target": target,
            "contentHash": hash,
            "confirmedAtMs": 0,
        }));
        write(&path, &json!({"version": 1, "confirmations": rows}).to_string());
    }

    struct Fixture {
        home: TempDir,
        workspace: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
                workspace: tempfile::tempdir().unwrap(),
            }
        }

        fn paths(&self) -> HookPaths {
            HookPaths::new(
                Some(self.home.path().to_path_buf()),
                self.workspace.path().to_path_buf(),
            )
        }

        fn user_file(&self) -> PathBuf {
            file::hooks_path(self.home.path())
        }

        fn workspace_file(&self) -> PathBuf {
            self.workspace
                .path()
                .join(file::WORKSPACE_HOOKS_DIR)
                .join(file::HOOKS_FILE)
        }

        fn agent_file(&self, id: &str) -> PathBuf {
            self.workspace
                .path()
                .join(file::AGENTS_DIR)
                .join(id)
                .join(file::HOOKS_FILE)
        }

        fn confirm_all(&self) {
            let workspace = self.workspace_file();
            confirm(self.home.path(), self.workspace.path(), "workspace", &hash_of(&workspace));
            confirm_agent(self, "reviewer");
        }

        fn source<'a>(&self, report: &'a HookReport, scope: &str, id: &str) -> &'a HookSourceReport {
            report
                .sources
                .iter()
                .find(|source| source.scope == scope && source.id == id)
                .unwrap_or_else(|| panic!("no {scope} source with id {id}"))
        }
    }

    fn has_diagnostic(report: &HookReport, code: &str) -> bool {
        report.diagnostics.iter().any(|entry| entry.code == code)
    }

    /// Second half of [`Fixture::confirm_all`], kept separate so the helper
    /// reads as "confirm what exists".
    fn confirm_agent(fixture: &Fixture, agent: &str) {
        let path = fixture.agent_file(agent);
        if path.is_file() {
            confirm(
                fixture.home.path(),
                fixture.workspace.path(),
                &format!("agent:{agent}"),
                &hash_of(&path),
            );
        }
    }

    fn fill_three_layers(fixture: &Fixture) {
        write(
            &fixture.user_file(),
            r#"{"hooks":[{"event":"SessionStart","command":"echo user"}]}"#,
        );
        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"Stop","command":"echo workspace"}]}"#,
        );
        write(
            &fixture.agent_file("reviewer"),
            r#"{"hooks":[{"event":"PostToolUse","command":"echo agent","matcher":"read_file"}]}"#,
        );
    }

    #[test]
    fn reads_all_three_layers() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        fixture.confirm_all();

        let report = list(&fixture.paths());
        assert_eq!(report.sources.len(), 3, "user + workspace + one agent");

        let user = fixture.source(&report, "user", "user");
        assert!(user.exists);
        assert_eq!(user.trust, "always");
        assert_eq!(user.hooks.len(), 1);
        assert!(user.hooks[0].trusted);
        assert!(user.hooks[0].executable);

        let workspace = fixture.source(&report, "workspace", "workspace");
        assert!(workspace.exists);
        assert_eq!(workspace.trust, "confirmed");
        assert_eq!(workspace.hooks[0].event, "Stop");
        assert!(workspace.hooks[0].executable);

        let agent = fixture.source(&report, "agent", "reviewer");
        assert_eq!(agent.trust, "confirmed");
        assert_eq!(agent.hooks[0].matcher.as_deref(), Some("read_file"));
        assert!(agent.hooks[0].executable);
        assert_eq!(agent.content_hash.as_deref(), Some(hash_of(&fixture.agent_file("reviewer")).as_str()));

        assert!(!has_diagnostic(&report, "untrusted"));
        assert!(!has_diagnostic(&report, "invalid"));
    }

    #[test]
    fn a_broken_layer_costs_only_that_layer() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        write(&fixture.workspace_file(), "{ definitely not json");
        fixture.confirm_all();

        let report = list(&fixture.paths());
        let workspace = fixture.source(&report, "workspace", "workspace");
        assert!(workspace.exists);
        assert!(workspace.hooks.is_empty());
        assert!(has_diagnostic(&report, "invalid"));

        // The other two layers are untouched.
        assert_eq!(fixture.source(&report, "user", "user").hooks.len(), 1);
        assert_eq!(fixture.source(&report, "agent", "reviewer").hooks.len(), 1);
    }

    #[test]
    fn without_a_trust_record_repository_layers_are_untrusted() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        // No trust file at all.

        let report = list(&fixture.paths());
        assert!(!report.trust.exists);
        assert_eq!(report.trust.confirmations, 0);

        let user = fixture.source(&report, "user", "user");
        assert_eq!(user.trust, "always");
        assert!(user.hooks[0].trusted);

        for (scope, id) in [("workspace", "workspace"), ("agent", "reviewer")] {
            let source = fixture.source(&report, scope, id);
            assert_eq!(source.trust, "unconfirmed", "{scope}");
            assert!(!source.hooks[0].trusted, "{scope}");
            assert!(!source.hooks[0].executable, "{scope}");
            assert!(source.trust_reason.contains("no confirmation"), "{scope}");
        }
        let untrusted = report
            .diagnostics
            .iter()
            .filter(|entry| entry.code == "untrusted")
            .count();
        assert_eq!(untrusted, 2);
        assert!(report
            .diagnostics
            .iter()
            .filter(|entry| entry.code == "untrusted")
            .all(|entry| entry.message.contains("not executed")));
    }

    #[test]
    fn a_stale_hash_is_untrusted() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        fixture.confirm_all();
        // Change the file after confirming: the old record must stop applying.
        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"Stop","command":"echo changed"}]}"#,
        );

        let report = list(&fixture.paths());
        let workspace = fixture.source(&report, "workspace", "workspace");
        assert_eq!(workspace.trust, "unconfirmed");
        assert!(!workspace.hooks[0].trusted);
        // The agent layer was not touched, so it stays confirmed.
        assert_eq!(fixture.source(&report, "agent", "reviewer").trust, "confirmed");
    }

    #[test]
    fn a_trust_record_for_another_root_does_not_apply() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        confirm(
            fixture.home.path(),
            Path::new("D:/some/other/workspace"),
            "workspace",
            &hash_of(&fixture.workspace_file()),
        );

        let report = list(&fixture.paths());
        assert_eq!(
            fixture.source(&report, "workspace", "workspace").trust,
            "unconfirmed"
        );
    }

    #[test]
    fn no_home_leaves_the_user_layer_allowed_but_empty() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        let report = list(&HookPaths::new(
            None,
            fixture.workspace.path().to_path_buf(),
        ));

        let user = fixture.source(&report, "user", "user");
        assert!(!user.exists);
        assert!(user.path.is_none());
        assert_eq!(user.trust, "always");
        assert!(user.hooks.is_empty());
        assert!(has_diagnostic(&report, "no_home"));

        // Nothing to hold a record means nothing repository-provided may run.
        assert_eq!(
            fixture.source(&report, "workspace", "workspace").trust,
            "unconfirmed"
        );
        assert_eq!(fixture.source(&report, "agent", "reviewer").trust, "unconfirmed");
        assert!(has_diagnostic(&report, "untrusted"));
    }

    #[test]
    fn missing_files_are_diagnostics_not_errors() {
        let fixture = Fixture::new();
        let report = list(&fixture.paths());
        assert!(has_diagnostic(&report, "missing_file"));
        assert!(has_diagnostic(&report, "no_agent_hooks"));
        assert!(report
            .sources
            .iter()
            .all(|source| source.hooks.is_empty()));
    }

    #[test]
    fn a_confirmed_tool_event_is_listed_as_executable() {
        let fixture = Fixture::new();
        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"PreToolUse","command":"guard.mjs","matcher":"write_file"}]}"#,
        );
        fixture.confirm_all();

        let report = list(&fixture.paths());
        let workspace = fixture.source(&report, "workspace", "workspace");
        assert_eq!(workspace.trust, "confirmed");
        assert_eq!(workspace.hooks.len(), 1);
        // `PreToolUse` is wired since the P4 batch: confirmed + no problem means
        // the gate will actually consult it.
        assert_eq!(workspace.hooks[0].problem, None);
        assert!(workspace.hooks[0].executable);
    }

    #[test]
    fn a_matcher_on_a_non_tool_event_is_the_problem_that_skips_it() {
        let fixture = Fixture::new();
        // The one entry-level problem that survives this batch: `matcher` on an
        // event that has no tool to match, so the filter can never apply.
        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"PreCompact","command":"fold.mjs","matcher":"write_file"}]}"#,
        );
        fixture.confirm_all();

        let report = list(&fixture.paths());
        let workspace = fixture.source(&report, "workspace", "workspace");
        assert_eq!(workspace.trust, "confirmed");
        assert!(workspace.hooks[0]
            .problem
            .as_deref()
            .unwrap_or_default()
            .contains("matcher only applies to tool events"));
        assert!(!workspace.hooks[0].executable);
    }

    fn state_with_workspace(root: &Path) -> (TempDir, HostState) {
        let directory = tempfile::tempdir().unwrap();
        let state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at) VALUES (?1, ?2, ?3, 0, 0)",
                rusqlite::params!["ws-1", "demo", root.display().to_string()],
            )
            .unwrap();
        (directory, state)
    }

    #[test]
    fn hooks_list_returns_the_report_for_a_workspace() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        fixture.confirm_all();
        let (_directory, mut state) = state_with_workspace(fixture.workspace.path());

        let value = list_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1"}),
            Some(fixture.home.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(value["workspaceId"], "ws-1");
        assert_eq!(
            value["workspaceRoot"].as_str().unwrap(),
            fixture.workspace.path().display().to_string()
        );
        let sources = value["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 3);
        for scope in ["user", "workspace", "agent"] {
            assert!(
                sources.iter().any(|source| source["scope"] == scope),
                "missing {scope} source"
            );
        }
        assert!(value["diagnostics"].is_array());
        assert!(value["trust"]["path"].as_str().unwrap().contains("workspaces.json"));
    }

    #[test]
    fn hooks_list_rejects_a_missing_or_unknown_workspace() {
        let (_directory, mut state) = state_with_workspace(Path::new("D:/demo"));
        let missing = list_rpc(&mut state, &json!({}), None).unwrap_err();
        assert_eq!(missing["code"], -32602);
        let unknown = list_rpc(&mut state, &json!({"workspaceId": "nope"}), None).unwrap_err();
        assert_eq!(unknown["code"], -32004);
    }

    #[test]
    fn the_rpc_is_registered_rather_than_unknown() {
        let (_directory, mut state) = state_with_workspace(Path::new("D:/demo"));
        assert!(route(&mut state, "hooks.list", &json!({})).is_some());
        assert!(route(&mut state, "hooks.trust.confirm", &json!({})).is_some());
        assert!(route(&mut state, "hooks.trust.revoke", &json!({})).is_some());
        assert!(route(&mut state, "hooks.other", &json!({})).is_none());
    }

    /// `hooks.trust.confirm` → `hooks.list` flips the layer to `confirmed`, and
    /// the hash in the response is the host's own hash of the file's bytes —
    /// **not** the `contentHash` the caller tried to supply.
    #[test]
    fn hooks_trust_confirm_records_the_hosts_own_hash() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        let (_directory, mut state) = state_with_workspace(fixture.workspace.path());
        let home = Some(fixture.home.path().to_path_buf());

        let value = trust_rpc(
            &mut state,
            &json!({
                "workspaceId": "ws-1",
                "target": "workspace",
                // A caller-supplied hash must be ignored. If it were stored,
                // whichever content it names would be approved sight unseen.
                "contentHash": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            }),
            home.clone(),
            TrustOp::Confirm,
        )
        .unwrap();

        let expected = hash_of(&fixture.workspace_file());
        assert_eq!(value["contentHash"], expected.as_str());
        assert_ne!(
            value["contentHash"],
            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
        );
        assert_eq!(value["target"], "workspace");
        assert_eq!(value["hookCount"], 1);
        assert_eq!(value["trust"]["exists"], true);
        assert_eq!(value["trust"]["confirmations"], 1);

        let report = list_rpc(&mut state, &json!({"workspaceId": "ws-1"}), home.clone()).unwrap();
        let workspace = report["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["scope"] == "workspace")
            .unwrap();
        assert_eq!(workspace["trust"], "confirmed");
        assert_eq!(workspace["contentHash"], expected.as_str());
    }

    /// `hooks.trust.revoke` removes the record and the layer reads `unconfirmed`
    /// again; revoking twice is still a success.
    #[test]
    fn hooks_trust_revoke_removes_the_record_and_is_idempotent() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        let (_directory, mut state) = state_with_workspace(fixture.workspace.path());
        let home = Some(fixture.home.path().to_path_buf());

        trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "agent:reviewer"}),
            home.clone(),
            TrustOp::Confirm,
        )
        .unwrap();

        let revoked = trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "agent:reviewer"}),
            home.clone(),
            TrustOp::Revoke,
        )
        .unwrap();
        assert_eq!(revoked["removed"], true);
        assert_eq!(revoked["trust"]["confirmations"], 0);

        let again = trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "agent:reviewer"}),
            home,
            TrustOp::Revoke,
        )
        .unwrap();
        assert_eq!(again["removed"], false);

        let report = list_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1"}),
            Some(fixture.home.path().to_path_buf()),
        )
        .unwrap();
        let agent = report["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["scope"] == "agent")
            .unwrap();
        assert_eq!(agent["trust"], "unconfirmed");
    }

    /// Refusals carry a stable `kind`, so the desktop can name the failure.
    #[test]
    fn hooks_trust_confirm_refuses_with_a_named_error() {
        let fixture = Fixture::new();
        let (_directory, mut state) = state_with_workspace(fixture.workspace.path());
        let home = Some(fixture.home.path().to_path_buf());

        // Nothing to confirm.
        let missing = trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "workspace"}),
            home.clone(),
            TrustOp::Confirm,
        )
        .unwrap_err();
        assert_eq!(missing["code"], -32006);
        assert_eq!(missing["kind"], "hooks_not_found");
        assert!(!trust::trust_path(fixture.home.path()).exists());

        // A target that is not one of the two gated layers.
        let unsupported = trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "user"}),
            home,
            TrustOp::Confirm,
        )
        .unwrap_err();
        assert_eq!(unsupported["code"], -32602);
        assert_eq!(unsupported["kind"], "unsupported_target");
    }

    /// With no `OPENCOT_HOME` there is nowhere to keep the record, so the write
    /// is refused rather than silently dropped.
    #[test]
    fn hooks_trust_rpc_refuses_without_a_home() {
        let fixture = Fixture::new();
        fill_three_layers(&fixture);
        let (_directory, mut state) = state_with_workspace(fixture.workspace.path());

        let error = trust_rpc(
            &mut state,
            &json!({"workspaceId": "ws-1", "target": "workspace"}),
            None,
            TrustOp::Confirm,
        )
        .unwrap_err();
        assert_eq!(error["code"], -32005);
    }

    /// `hooks.emit` is the only way an outside caller gets a hook to run, so the
    /// test has to prove two things that a bare `accepted: true` cannot: an
    /// event outside the allowlist is **refused by name**, and an allowed one
    /// really reaches a hook process.
    ///
    /// The user layer is used on purpose — it is always trusted, so this test
    /// is about delivery, not about the trust gate (`exec.rs` covers that).
    #[cfg(windows)]
    #[test]
    fn hooks_emit_refuses_other_events_and_really_runs_an_allowed_one() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        // Speak the payload back to disk: "the hook ran" and "the hook got the
        // caller's data" are two different claims.
        fs::write(
            workspace.path().join("emit.mjs"),
            "import {appendFileSync} from 'node:fs';\
             let body='';process.stdin.on('data',c=>body+=c);\
             process.stdin.on('end',()=>{const payload=JSON.parse(body||'{}');\
             appendFileSync(process.env.WORKSPACE_ROOT+'/emit.log',\
             String(payload.process?.id||'none')+'|'+String(payload.process?.kind||'none')+'\\n');\
             process.stdout.write('{}');});",
        )
        .unwrap();
        fs::write(
            file::hooks_path(home.path()),
            json!({"hooks":[{"event":"BackgroundProcessExit","command":"node emit.mjs","timeoutMs":5000}]})
                .to_string(),
        )
        .unwrap();
        let (_directory, mut state) = state_with_workspace(workspace.path());
        let home_param = Some(home.path().to_path_buf());

        // A host-owned event is not injectable, and the refusal names the list.
        let refused = emit_rpc(
            &mut state,
            &json!({"workspaceId":"ws-1","event":"session.ended"}),
            home_param.clone(),
        )
        .unwrap_err();
        assert_eq!(refused["code"], -32602);
        assert!(
            refused["message"]
                .as_str()
                .unwrap_or_default()
                .contains("process.started"),
            "the refusal must say what IS injectable: {refused}"
        );
        assert!(
            !workspace.path().join("emit.log").exists(),
            "a refused event must not start a hook process"
        );

        let accepted = emit_rpc(
            &mut state,
            &json!({
                "workspaceId":"ws-1",
                "event":"process.exited",
                "payload":{"process":{"id":"mcp:a/b","kind":"mcp","exitCode":1}},
            }),
            home_param,
        )
        .unwrap();
        assert_eq!(accepted["accepted"], true);
        assert_eq!(accepted["detached"], true);

        // Detached by design, so wait for the child rather than assert on the ack.
        let log = workspace.path().join("emit.log");
        for _ in 0..100 {
            if log.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            fs::read_to_string(&log).unwrap_or_default().trim(),
            "mcp:a/b|mcp"
        );
    }

    /// A payload that is not an object, or one past the limit, is refused
    /// before a hook thread is even spawned.
    #[test]
    fn hooks_emit_refuses_a_payload_it_cannot_deliver() {
        let (_directory, mut state) = state_with_workspace(Path::new("D:/demo"));
        let home = Some(TempDir::new().unwrap().path().to_path_buf());

        let not_an_object = emit_rpc(
            &mut state,
            &json!({"workspaceId":"ws-1","event":"process.started","payload":"hi"}),
            home.clone(),
        )
        .unwrap_err();
        assert_eq!(not_an_object["code"], -32602);

        let oversized = emit_rpc(
            &mut state,
            &json!({
                "workspaceId":"ws-1",
                "event":"process.started",
                "payload":{"blob":"x".repeat(EMIT_PAYLOAD_LIMIT_BYTES)},
            }),
            home,
        )
        .unwrap_err();
        assert_eq!(oversized["code"], -32602);
        assert!(
            oversized["message"]
                .as_str()
                .unwrap_or_default()
                .contains(&EMIT_PAYLOAD_LIMIT_BYTES.to_string())
        );
    }

    /// A process-event entry must read as executable in the management page —
    /// it is wired now, so a green "matcher" style problem would be a lie.
    #[test]
    fn a_process_event_entry_is_listed_as_executable() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        write(
            &file::hooks_path(home.path()),
            &json!({"hooks":[{"event":"BackgroundProcessStart","command":"node up.mjs"}]})
                .to_string(),
        );
        let report = list(&HookPaths::new(
            Some(home.path().to_path_buf()),
            workspace.path().to_path_buf(),
        ));
        let user = report
            .sources
            .iter()
            .find(|source| source.scope == "user")
            .unwrap();
        assert_eq!(user.hooks.len(), 1);
        assert_eq!(user.hooks[0].problem, None);
        assert!(user.hooks[0].executable);
    }

    /// "Hot reload" for **execution** is a property of this design, not a
    /// feature to add: [`exec::run`] calls [`list`] on every event and nothing
    /// caches the result. Pinning it here keeps a future `OnceLock`-style cache
    /// from turning "editing hooks.json works immediately" into "restart the app
    /// and hope" — the failure that would look like a broken event.
    #[test]
    fn a_hooks_file_edit_applies_to_the_next_event_with_no_restart() {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let paths = HookPaths::new(
            Some(home.path().to_path_buf()),
            workspace.path().to_path_buf(),
        );
        let command_now = |paths: &HookPaths| -> String {
            let report = list(paths);
            report
                .sources
                .iter()
                .find(|source| source.scope == "user")
                .and_then(|source| source.hooks.first())
                .map(|entry| entry.command.clone())
                .unwrap_or_default()
        };

        write(
            &file::hooks_path(home.path()),
            &json!({"hooks":[{"event":"Stop","command":"node first.mjs"}]}).to_string(),
        );
        assert_eq!(command_now(&paths), "node first.mjs");

        // Same `HookPaths`, same process: the second read must see the edit.
        write(
            &file::hooks_path(home.path()),
            &json!({"hooks":[{"event":"Stop","command":"node second.mjs"}]}).to_string(),
        );
        assert_eq!(
            command_now(&paths),
            "node second.mjs",
            "the host must re-read hooks.json per event; a cached layer would make an \
             edited hook look broken until restart"
        );
    }
}
