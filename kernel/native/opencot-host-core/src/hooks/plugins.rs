// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The fourth hook layer: plugin-declared hooks, handed over by the desktop.
//!
//! ## Why this layer exists at all
//!
//! The three file layers cover everything a *repository* or a *person* writes.
//! A plugin's hooks are neither: they arrive in the plugin package, and the
//! thing that decides they may run is the plugin's own enable-time gate
//! (`PluginManager.enable` requires the `process` capability when the manifest
//! declares hooks). After the desktop stopped spawning hooks it kept resolving
//! plugin declarations and then dropped them on the floor — a memory plugin's
//! `UserPromptSubmit` injection was configured, visible on the page, and never
//! ran. Silent, and therefore the worst shape of broken.
//!
//! So the desktop, which owns the plugin store and the trust/capability gate,
//! *tells* the host what to run:
//!
//! ```text
//! hooks.plugins.register
//!   { "plugins": [ { "pluginId", "installPath", "dataPath",
//!                    "hooks": [ { "event", "command", "timeoutMs", "matcher" } ] } ] }
//! ```
//!
//! ## The trust decision is the registration
//!
//! Nothing here re-asks "may this run". **The host trusts the desktop's
//! registration act**: a plugin only appears in this list because the desktop
//! looked at its store, found it enabled *and* trusted, and took the `process`
//! grant at enable time. Adding a second confirmation in the host would mean a
//! plugin that the user already approved at enable time shows up as
//! `unconfirmed` on the page and silently stops running — the failure this
//! module exists to end.
//!
//! That is also why the registry is **memory, not a file**: the fact being
//! recorded is "the desktop said so, this run", not "somebody once wrote this
//! bytes". A file would let a stale registration outlive the desktop's own
//! state (a plugin disabled while the host was down would keep running), which
//! is exactly the "switch that does nothing" shape.
//!
//! ## Full replacement, all-or-nothing
//!
//! Every call replaces the whole registry. Partial updates would need identity
//! rules (which plugin is "the same plugin" after a reinstall?) and a caller
//! that forgets one entry would leave a zombie hook behind. The caller always
//! knows the full set, so it always sends the full set.
//!
//! A refused call changes **nothing**: validation and the limits run to
//! completion before the registry is touched, so "too many hooks" cannot leave
//! half of them registered.
//!
//! ## What is rejected vs. what is a per-entry problem
//!
//! - **rejected (the whole call)** — an unknown event name. It means caller and
//!   host disagree about the event table, and every entry after it is suspect.
//!   Also: a malformed payload, a missing `pluginId`/`installPath`/`command`,
//!   and the three limits ([`MAX_PLUGINS`], [`MAX_HOOKS_PER_PLUGIN`],
//!   [`MAX_HOOKS_TOTAL`]). Limits truncate nothing: a hook silently dropped at
//!   the ceiling is a rule the user believes is active.
//! - **per-entry `problem`** — an unwired event, or a `matcher` on a non-tool
//!   event. The declaration is kept so the management page can show it and say
//!   why it will not run; the executor skips it. Same rule as `hooks.json`.

use serde_json::Value;
use std::path::Path;
use std::sync::RwLock;

use super::file::{self, HookEntry};
use super::{HookDiagnostic, HookEntryReport, HookSourceReport};

/// The write RPC: replace the plugin layer with exactly these declarations.
pub const HOOKS_PLUGINS_REGISTER_METHOD: &str = "hooks.plugins.register";

/// Most plugins one registration may name.
pub const MAX_PLUGINS: usize = 200;
/// Most hooks one plugin may declare.
pub const MAX_HOOKS_PER_PLUGIN: usize = 50;
/// Most hooks across the whole registration.
pub const MAX_HOOKS_TOTAL: usize = 1000;

/// Diagnostic code when nothing has been registered yet — the honest answer to
/// "why is the plugin layer empty" instead of an empty tree.
pub const NOT_REGISTERED_CODE: &str = "plugins_not_registered";

/// One plugin's declarations, as registered.
#[derive(Debug, Clone)]
pub struct PluginHookLayer {
    pub plugin_id: String,
    /// The package directory: the hook command's cwd, and `${PLUGIN_ROOT}`.
    pub install_path: String,
    /// The plugin's writable data directory, and `${PLUGIN_DATA}`.
    pub data_path: String,
    pub hooks: Vec<HookEntry>,
}

/// A refused registration. `code` is stable; `message` is for a human.
#[derive(Debug)]
pub struct RegisterError {
    pub code: &'static str,
    pub message: String,
}

impl RegisterError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Parse and validate one registration payload into registry shape.
///
/// Pure: it reads `params` and touches nothing. Everything that can refuse the
/// call happens here, which is what makes [`register_into`]'s write atomic.
pub fn parse(params: &Value) -> Result<Vec<PluginHookLayer>, RegisterError> {
    let raw_plugins = match params.get("plugins") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(RegisterError::new(
                "invalid_request",
                "`plugins` must be an array of plugin hook declarations",
            ))
        }
    };
    if raw_plugins.len() > MAX_PLUGINS {
        return Err(RegisterError::new(
            "too_many_plugins",
            format!(
                "{count} plugins registered at once; the host accepts at most {MAX_PLUGINS} (nothing was changed)",
                count = raw_plugins.len()
            ),
        ));
    }

    let mut layers = Vec::with_capacity(raw_plugins.len());
    let mut total_hooks = 0usize;
    for (index, raw) in raw_plugins.iter().enumerate() {
        let position = index + 1;
        let Some(record) = raw.as_object() else {
            return Err(RegisterError::new(
                "invalid_request",
                format!("plugin {position} is not an object"),
            ));
        };
        let plugin_id = non_empty_str(record.get("pluginId")).ok_or_else(|| {
            RegisterError::new(
                "invalid_request",
                format!("plugin {position} has no `pluginId`"),
            )
        })?;
        let install_path = non_empty_str(record.get("installPath")).ok_or_else(|| {
            RegisterError::new(
                "invalid_request",
                format!("plugin `{plugin_id}` has no `installPath`"),
            )
        })?;
        // A plugin with no data directory of its own still needs `${PLUGIN_DATA}`
        // to point somewhere real: the install directory is the only honest
        // fallback, and the desktop always sends both.
        let data_path =
            non_empty_str(record.get("dataPath")).unwrap_or_else(|| install_path.clone());

        let raw_hooks = match record.get("hooks") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(items)) => items.as_slice(),
            Some(_) => {
                return Err(RegisterError::new(
                    "invalid_request",
                    format!("plugin `{plugin_id}` `hooks` must be an array"),
                ))
            }
        };
        if raw_hooks.len() > MAX_HOOKS_PER_PLUGIN {
            return Err(RegisterError::new(
                "too_many_hooks",
                format!(
                    "plugin `{plugin_id}` declares {count} hooks; the host accepts at most \
                     {MAX_HOOKS_PER_PLUGIN} per plugin (nothing was changed)",
                    count = raw_hooks.len()
                ),
            ));
        }
        total_hooks += raw_hooks.len();
        if total_hooks > MAX_HOOKS_TOTAL {
            return Err(RegisterError::new(
                "too_many_hooks_total",
                format!(
                    "the registration carries more than {MAX_HOOKS_TOTAL} hooks in total \
                     (nothing was changed)"
                ),
            ));
        }

        let mut hooks = Vec::with_capacity(raw_hooks.len());
        for (hook_index, raw_hook) in raw_hooks.iter().enumerate() {
            hooks.push(parse_hook(&plugin_id, hook_index + 1, raw_hook)?);
        }
        // A plugin that declares nothing is the same fact as one that is not
        // registered; keeping it would only add an empty node to the page.
        if hooks.is_empty() {
            continue;
        }
        layers.push(PluginHookLayer {
            plugin_id,
            install_path,
            data_path,
            hooks,
        });
    }
    Ok(layers)
}

/// One entry. Unknown event names refuse the call; everything else that makes
/// an entry unrunnable is recorded on the entry itself.
fn parse_hook(plugin_id: &str, position: usize, raw: &Value) -> Result<HookEntry, RegisterError> {
    let Some(record) = raw.as_object() else {
        return Err(RegisterError::new(
            "invalid_request",
            format!("plugin `{plugin_id}` hook {position} is not an object"),
        ));
    };
    let event = non_empty_str(record.get("event")).ok_or_else(|| {
        RegisterError::new(
            "invalid_request",
            format!("plugin `{plugin_id}` hook {position} has no `event`"),
        )
    })?;
    if file::hook_event(&event).is_none() {
        return Err(RegisterError::new(
            "unknown_event",
            format!(
                "plugin `{plugin_id}` hook {position} names event `{event}`, which is not one of \
                 the hook events the host knows (nothing was changed)"
            ),
        ));
    }
    let command = non_empty_str(record.get("command")).ok_or_else(|| {
        RegisterError::new(
            "invalid_request",
            format!("plugin `{plugin_id}` hook {position} has no `command`"),
        )
    })?;
    // Same ceiling semantics as `hooks.json`: a bad timeout falls back to the
    // host default rather than making the declaration disappear. The desktop
    // normalises before sending, so this path is a defence, not a feature.
    let timeout_ms = record
        .get("timeoutMs")
        .and_then(Value::as_f64)
        .and_then(|value| {
            if value.is_finite() && value > 0.0 {
                Some(value.trunc().max(1.0) as u64)
            } else {
                None
            }
        });
    let matcher = match record.get("matcher") {
        Some(Value::String(value)) if !value.trim().is_empty() => Some(value.trim().to_owned()),
        _ => None,
    };
    let problem = file::entry_problem(&event, matcher.as_deref());
    Ok(HookEntry {
        event,
        command,
        timeout_ms,
        matcher,
        problem,
    })
}

/// Replace the registry with `params`, or leave it untouched.
///
/// Returns `(plugins, hooks)` for the accepted set. The write is one assignment
/// after `parse` has finished, so a refusal cannot leave a partial registry —
/// that is the whole "超限整次拒绝" requirement, expressed as structure rather
/// than as a promise.
pub fn register_into(
    slot: &RwLock<Vec<PluginHookLayer>>,
    params: &Value,
) -> Result<(usize, usize), RegisterError> {
    let layers = parse(params)?;
    let plugins = layers.len();
    let hooks = layers.iter().map(|layer| layer.hooks.len()).sum();
    let mut registry = slot.write().map_err(|_| {
        RegisterError::new(
            "registry_unavailable",
            "the plugin hook registry lock is poisoned",
        )
    })?;
    *registry = layers;
    Ok((plugins, hooks))
}

/// Turn the registry into report sources, in registration order.
///
/// Plugin layers are appended after `agent` — the order the executor walks, so
/// a workspace `deny` is seen before a plugin has a chance to say anything.
pub fn sources(layers: &[PluginHookLayer]) -> (Vec<HookSourceReport>, Vec<HookDiagnostic>) {
    let mut diagnostics = Vec::new();
    if layers.is_empty() {
        diagnostics.push(not_registered_diagnostic());
        return (Vec::new(), diagnostics);
    }
    let mut sources = Vec::with_capacity(layers.len());
    for layer in layers {
        let mut hooks = Vec::with_capacity(layer.hooks.len());
        for entry in &layer.hooks {
            if let Some(problem) = &entry.problem {
                diagnostics.push(HookDiagnostic::new(
                    "plugin",
                    &layer.plugin_id,
                    "entry_invalid",
                    format!("{}: {problem}", entry.command),
                ));
            }
            hooks.push(HookEntryReport {
                event: entry.event.clone(),
                command: entry.command.clone(),
                timeout_ms: entry.timeout_ms,
                matcher: entry.matcher.clone(),
                problem: entry.problem.clone(),
                // Registered means trusted: see the module docs. Nothing is
                // confirmed per file here because there is no file.
                trusted: true,
                executable: entry.problem.is_none(),
            });
        }
        sources.push(HookSourceReport {
            scope: "plugin",
            id: layer.plugin_id.clone(),
            // For this layer `path` is the package directory, not a hooks.json:
            // it is what the page shows and what the command runs in.
            path: Some(layer.install_path.clone()),
            plugin_id: Some(layer.plugin_id.clone()),
            data_path: Some(layer.data_path.clone()),
            exists: Path::new(&layer.install_path).is_dir(),
            content_hash: None,
            trust: "always",
            trust_reason: "registered by the desktop after the plugin's own enable-time \
                           `process` gate; the host trusts the registration act, not a file"
                .to_owned(),
            hooks,
        });
    }
    (sources, diagnostics)
}

/// "Nothing is registered" — said once, for the whole layer.
pub fn not_registered_diagnostic() -> HookDiagnostic {
    HookDiagnostic::new(
        "plugin",
        "*",
        NOT_REGISTERED_CODE,
        "no plugin hooks are registered; the desktop registers the hooks of enabled, trusted \
         plugins over hooks.plugins.register",
    )
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(hooks: Value) -> Value {
        json!({
            "plugins": [{
                "pluginId": "acme.memory",
                "installPath": "D:/plugins/acme.memory/1.0.0",
                "dataPath": "D:/plugin-data/acme.memory",
                "hooks": hooks
            }]
        })
    }

    #[test]
    fn a_well_formed_registration_is_kept_verbatim() {
        let layers = parse(&payload(json!([
            {"event": "UserPromptSubmit", "command": "node recall.mjs", "timeoutMs": 8000}
        ])))
        .unwrap();
        assert_eq!(layers.len(), 1);
        let layer = &layers[0];
        assert_eq!(layer.plugin_id, "acme.memory");
        assert_eq!(layer.install_path, "D:/plugins/acme.memory/1.0.0");
        assert_eq!(layer.data_path, "D:/plugin-data/acme.memory");
        assert_eq!(layer.hooks[0].event, "UserPromptSubmit");
        assert_eq!(layer.hooks[0].timeout_ms, Some(8000));
        assert_eq!(layer.hooks[0].problem, None);
    }

    #[test]
    fn an_unknown_event_refuses_the_whole_call() {
        let error = parse(&payload(json!([
            {"event": "UserPromptSubmit", "command": "node ok.mjs"},
            {"event": "AfterEverything", "command": "node x.mjs"}
        ])))
        .unwrap_err();
        assert_eq!(error.code, "unknown_event");
        assert!(error.message.contains("AfterEverything"));
    }

    #[test]
    fn an_unwired_event_or_a_matcher_on_a_prompt_event_is_a_problem_not_a_refusal() {
        let layers = parse(&payload(json!([
            {"event": "Stop", "command": "node done.mjs", "matcher": "read_file"}
        ])))
        .unwrap();
        let problem = layers[0].hooks[0].problem.as_deref().unwrap_or_default();
        assert!(
            problem.contains("matcher only applies to tool events"),
            "{problem}"
        );
    }

    #[test]
    fn the_limits_refuse_rather_than_truncate() {
        let too_many_plugins: Vec<Value> = (0..(MAX_PLUGINS + 1))
            .map(|index| {
                json!({
                    "pluginId": format!("p{index}"),
                    "installPath": "D:/p",
                    "hooks": [{"event": "Stop", "command": "node x.mjs"}]
                })
            })
            .collect();
        assert_eq!(
            parse(&json!({"plugins": too_many_plugins}))
                .unwrap_err()
                .code,
            "too_many_plugins"
        );

        let per_plugin: Vec<Value> = (0..(MAX_HOOKS_PER_PLUGIN + 1))
            .map(|_| json!({"event": "Stop", "command": "node x.mjs"}))
            .collect();
        assert_eq!(
            parse(&payload(json!(per_plugin))).unwrap_err().code,
            "too_many_hooks"
        );

        // 1001 across 21 plugins of 50: under the per-plugin ceiling, over the total.
        let plugins: Vec<Value> = (0..21)
            .map(|index| {
                json!({
                    "pluginId": format!("p{index}"),
                    "installPath": "D:/p",
                    "hooks": (0..50).map(|_| json!({"event": "Stop", "command": "node x.mjs"})).collect::<Vec<Value>>()
                })
            })
            .collect();
        assert_eq!(
            parse(&json!({"plugins": plugins})).unwrap_err().code,
            "too_many_hooks_total"
        );
    }

    #[test]
    fn a_refused_call_leaves_the_registry_exactly_as_it_was() {
        let slot = RwLock::new(Vec::new());
        let (plugins, hooks) = register_into(
            &slot,
            &payload(json!([{"event": "Stop", "command": "node done.mjs"}])),
        )
        .unwrap();
        assert_eq!((plugins, hooks), (1, 1));

        let refused = register_into(
            &slot,
            &payload(json!([
                {"event": "Stop", "command": "node done.mjs"},
                {"event": "Nope", "command": "node x.mjs"}
            ])),
        );
        assert!(refused.is_err());
        let kept = slot.read().unwrap().clone();
        assert_eq!(kept.len(), 1, "a refused call must not touch the registry");
        assert_eq!(kept[0].hooks.len(), 1);

        // Full replacement, always: the next good call drops what it omits.
        register_into(&slot, &json!({"plugins": []})).unwrap();
        assert!(slot.read().unwrap().is_empty());
    }

    #[test]
    fn a_plugin_without_hooks_registers_nothing() {
        let layers = parse(&json!({
            "plugins": [{"pluginId": "p", "installPath": "D:/p", "hooks": []}]
        }))
        .unwrap();
        assert!(layers.is_empty());
    }

    #[test]
    fn the_layer_is_reported_as_trusted_plugin_scope() {
        let layers = parse(&payload(json!([
            {"event": "PreToolUse", "command": "node guard.mjs", "matcher": "write"}
        ])))
        .unwrap();
        let (sources, diagnostics) = sources(&layers);
        assert!(diagnostics.is_empty());
        assert_eq!(sources.len(), 1);
        let source = &sources[0];
        assert_eq!(source.scope, "plugin");
        assert_eq!(source.id, "acme.memory");
        assert_eq!(source.plugin_id.as_deref(), Some("acme.memory"));
        assert_eq!(source.path.as_deref(), Some("D:/plugins/acme.memory/1.0.0"));
        assert_eq!(
            source.data_path.as_deref(),
            Some("D:/plugin-data/acme.memory")
        );
        assert_eq!(source.trust, "always");
        assert!(source.hooks[0].trusted);
        assert!(source.hooks[0].executable);
    }

    #[test]
    fn an_empty_registry_says_so_instead_of_looking_empty() {
        let (sources, diagnostics) = sources(&[]);
        assert!(sources.is_empty());
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, NOT_REGISTERED_CODE);
        assert_eq!(diagnostics[0].scope, "plugin");
    }
}
