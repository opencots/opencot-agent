// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Intent registry bootstrap and hot-reload.
//!
//! [`IntentBootstrap`] turns a set of filesystem roots + plugin
//! descriptors into a populated [`IntentRegistry`]. It also handles
//! incremental [`IntentChange`] events for the watcher.
//!
//! ## Precedence
//!
//! When two contributions target the same intent id, the higher
//! precedence wins:
//!
//! 1. **builtin** (registered directly via `IntentRegistry::register`,
//!    typically by Task 6's built-ins) — wins.
//! 2. **workspace** (`IntentScope::Workspace`).
//! 3. **user** (`IntentScope::User`).
//! 4. **skill / expert** (`IntentScope::Skill | Expert | Configured`).
//! 5. **plugin** (descriptors contributed via `plugin_descriptors`).
//!
//! Lower-precedence duplicates are recorded in [`BootstrapReport::skipped`]
//! with a reason; they never overwrite a higher-precedence record.
//!
//! ## Failure isolation
//!
//! A bad directory (missing meta, parse error, symlink escape) is
//! surfaced as a warning — the bootstrap continues. A failed
//! [`IntentChange::Upsert`] with a bad directory likewise records the
//! failure in [`BootstrapReport::warnings`] **without rolling back** the
//! previous contribution. This matches the spec's "failed reload does
//! not roll back" invariant.

use crate::intent::expert::{IntentError, IntentExpert, IntentResult, LoopKind};
use crate::intent::filesystem::FileSystemIntent;
use crate::intent::registry::{IntentContributionRecord, IntentRegistry};
use crate::intent::scanner::{IntentRoots, IntentScanner, IntentScope};
use crate::intent::unresolved::UnresolvedPluginIntent;
use opencot_protocol::intents::IntentSource;
use opencot_protocol::permissions::TrustLevel;
use opencot_protocol::{IntentDescriptor, PluginGeneration, PluginId};
use std::path::PathBuf;
use std::sync::Arc;

/// Outcome of a single bootstrap pass (initial `load_all` or
/// incremental `reload`). Surfaced to callers / `IntentWatcher` so the
/// host can re-project changed descriptors onto L1.
#[derive(Debug, Default, Clone)]
pub struct BootstrapReport {
    /// Ids that were registered (or replaced).
    pub registered: Vec<String>,
    /// `(id, reason)` tuples — duplicates suppressed by precedence.
    pub skipped: Vec<(String, String)>,
    /// Soft failures (bad directories, parse errors, failed reloads).
    pub warnings: Vec<String>,
}

/// One mutation event the watcher reports.
///
/// `Upsert` re-scans a single scope's subdirectory and updates (or
/// adds) the contribution for whatever id it normalises to. `Remove`
/// deletes the contribution for the named id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentChange {
    Upsert { scope: IntentScope, dir: PathBuf },
    Remove {
        id: String,
        scope: IntentScope,
        source: IntentSource,
        origin: PathBuf,
        generation: u64,
    },
}

/// Stateless bootstrapper. Construct via `IntentBootstrap::new` (or
/// just call the inherent methods — `Self` is a zero-sized marker).
#[derive(Debug, Default, Clone, Copy)]
pub struct IntentBootstrap;

impl IntentBootstrap {
    pub fn new() -> Self {
        Self
    }

    /// Walk `roots`, register every filesystem contribution, then
    /// register every plugin descriptor (as an
    /// [`UnresolvedPluginIntent`] stub). Returns the combined report.
    pub async fn load_all(
        roots: &IntentRoots,
        registry: &IntentRegistry,
        plugin_descriptors: Vec<IntentDescriptor>,
    ) -> IntentResult<BootstrapReport> {
        let mut report = BootstrapReport::default();

        // Step 1: filesystem contributions, in scope order.
        let scanned = IntentScanner::scan_all(roots, |path, err| {
            report.warnings.push(format!("{}: {}", path.display(), err));
        })?;
        for contribution in scanned {
            match Self::register_scanned(registry, contribution) {
                Ok(id) => report.registered.push(id),
                Err(SkipOutcome::Skipped { id, reason }) => {
                    report.skipped.push((id, reason));
                }
                Err(SkipOutcome::Warned(message)) => report.warnings.push(message),
            }
        }

        // Step 2: plugin descriptors. Each becomes an unresolved stub.
        for descriptor in plugin_descriptors {
            let id = descriptor.intent_id.as_str().to_owned();
            // Plugin contributions always carry the lowest precedence —
            // duplicate suppression is a no-op for the bootstrap path
            // (the watcher doesn't refire load_all), but we keep the
            // hook in place so future code can intercept it.
            if registry.resolve(&id).is_some() {
                report
                    .skipped
                    .push((id, "plugin suppressed by higher-precedence source".into()));
                continue;
            }
            let expert: Arc<dyn IntentExpert> = Arc::new(UnresolvedPluginIntent::new(id.clone()));
            let record = IntentContributionRecord {
                descriptor: descriptor.clone(),
                expert,
                generation: descriptor.generation.value(),
                trust: descriptor.trust.unwrap_or(TrustLevel::Untrusted),
            };
            registry
                .register_contribution(record)
                .map_err(|error| IntentError::Invalid(format!("plugin `{id}`: {error}")))?;
            report.registered.push(id);
        }

        Ok(report)
    }

    /// Apply a single [`IntentChange`] to the registry.
    ///
    /// `Upsert` re-normalises `dir`; on success it replaces the
    /// existing contribution (if any). On failure the existing record
    /// is preserved — the failure becomes a warning instead of an
    /// error so the watcher keeps ticking.
    ///
    /// `Remove` deletes the contribution for the named id. A no-op
    /// missing id is not an error.
    pub async fn reload(
        registry: &IntentRegistry,
        change: IntentChange,
    ) -> IntentResult<BootstrapReport> {
        let mut report = BootstrapReport::default();
        match change {
            IntentChange::Upsert { scope, dir } => {
                match crate::intent::schema::normalize_intent_dir(&dir) {
                    Ok(package) => {
                        let contribution = crate::intent::scanner::ScannedContribution {
                            scope: scope.clone(),
                            package,
                        };
                        match Self::register_scanned(registry, contribution) {
                            Ok(id) => report.registered.push(id),
                            Err(SkipOutcome::Skipped { id, reason }) => {
                                report.skipped.push((id, reason));
                            }
                            Err(SkipOutcome::Warned(message)) => report.warnings.push(message),
                        }
                    }
                    Err(error) => {
                        // Failed reload must NOT roll back. Record and move on.
                        report.warnings.push(format!(
                            "reload(Upsert) failed for `{}`: {}",
                            dir.display(),
                            error
                        ));
                    }
                }
            }
            IntentChange::Remove { id, source, origin, generation, .. } => {
                if registry.remove_scoped_contribution(&id, &origin.display().to_string(), source, generation) {
                    report.registered.push(id);
                }
            }
        }
        Ok(report)
    }

    /// Register a scanned contribution, honouring the precedence order.
    ///
    /// Returns:
    /// - `Ok(id)` when the contribution was registered (or replaced
    ///   a same-precedence duplicate),
    /// - `Err(SkipOutcome::Skipped)` when a higher-precedence
    ///   contribution already owns the id,
    /// - `Err(SkipOutcome::Warned)` when the package couldn't be turned
    ///   into a working expert.
    fn register_scanned(
        registry: &IntentRegistry,
        contribution: crate::intent::scanner::ScannedContribution,
    ) -> Result<String, SkipOutcome> {
        let package = contribution.package;
        let id = package.id.clone();
        let incoming_priority = scope_priority(&contribution.scope);

        let expert = match FileSystemIntent::load_from_dir(&package.source_dir) {
            Ok(intent) => Arc::new(intent) as Arc<dyn IntentExpert>,
            Err(error) => {
                return Err(SkipOutcome::Warned(format!(
                    "intent `{}` ({}) could not be loaded: {}",
                    id,
                    package.source_dir.display(),
                    error
                )));
            }
        };

        let source = scope_to_source(&contribution.scope);
        let trust = match contribution.scope {
            IntentScope::Workspace => TrustLevel::Workspace,
            IntentScope::User => TrustLevel::Trusted,
            IntentScope::Skill(_) | IntentScope::Expert(_) | IntentScope::Configured(_) => {
                TrustLevel::Workspace
            }
        };

        let mut descriptor = protocol_descriptor_from_expert(expert.as_ref(), source, 1, trust);
        // Carry over the filesystem-level metadata the protocol cares about.
        descriptor.aliases = package.aliases.clone();
        descriptor.category = package.category.clone();
        descriptor.tags = package.tags.clone();
        descriptor.termination_signal = package.termination_signal.clone();

        let record = IntentContributionRecord {
            descriptor,
            expert,
            generation: 1,
            trust,
        };

        let became_active = registry
            .register_scoped_contribution(
                package.source_dir.display().to_string(),
                incoming_priority,
                record,
            )
            .map_err(|error| SkipOutcome::Warned(format!("intent `{id}`: {error}")))?;
        if !became_active {
            return Err(SkipOutcome::Skipped {
                id,
                reason: format!("existing contribution at precedence beats incoming {incoming_priority}"),
            });
        }
        Ok(id)
    }
}

/// Internal outcome of [`register_scanned`].
enum SkipOutcome {
    Skipped { id: String, reason: String },
    Warned(String),
}

/// Precedence (lower number = higher precedence).
fn scope_priority(scope: &IntentScope) -> u32 {
    match scope {
        IntentScope::Workspace => 2,
        IntentScope::User => 3,
        IntentScope::Skill(_) | IntentScope::Expert(_) | IntentScope::Configured(_) => 4,
    }
}

fn scope_to_source(scope: &IntentScope) -> IntentSource {
    match scope {
        IntentScope::Workspace | IntentScope::User => IntentSource::Filesystem,
        IntentScope::Skill(_) => IntentSource::Skill,
        IntentScope::Expert(_) => IntentSource::Expert,
        IntentScope::Configured(_) => IntentSource::Filesystem,
    }
}

/// Build a protocol `IntentDescriptor` from an expert — small fork of
/// the helper in `registry.rs` that lets us overlay filesystem metadata
/// (aliases/category/tags/termination_signal) without round-tripping
/// through the trait.
fn protocol_descriptor_from_expert(
    expert: &dyn IntentExpert,
    source: IntentSource,
    generation: u64,
    trust: TrustLevel,
) -> IntentDescriptor {
    use opencot_protocol::IntentId;
    IntentDescriptor {
        intent_id: IntentId::from(expert.id()),
        owner_plugin: PluginId::from("agent-core"),
        generation: PluginGeneration::new(generation),
        display_name: expert.name().to_owned(),
        description: expert.description().to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        output_schema: serde_json::json!({"type": "object"}),
        tags: Vec::new(),
        capabilities: Vec::new(),
        aliases: Vec::new(),
        category: None,
        loop_kind: Some(loop_kind_as_str(expert.loop_kind()).to_owned()),
        max_tool_iterations: Some(expert.max_tool_iterations().max(1)),
        termination_signal: None,
        source,
        trust: Some(trust),
        mount_scope: None,
    }
}

fn loop_kind_as_str(kind: LoopKind) -> &'static str {
    match kind {
        LoopKind::Ask => "ask",
        LoopKind::Edit => "edit",
        LoopKind::Agent => "agent",
        LoopKind::Plan => "plan",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::expert::{IntentContext, IntentRequest};
    use async_trait::async_trait;
    use opencot_protocol::{IntentId, PluginId};
    use serde_json::json;
    use std::path::Path;
    use tempfile::tempdir;

    fn write_meta(dir: &Path, body: serde_json::Value) {
        std::fs::write(dir.join("meta.json"), serde_json::to_string(&body).unwrap()).unwrap();
        std::fs::write(dir.join("system-prompt.md"), "prompt\n").unwrap();
    }

    fn stub_expert(id: &str) -> Arc<dyn IntentExpert> {
        #[derive(Debug)]
        struct Stub(String);
        #[async_trait]
        impl IntentExpert for Stub {
            fn id(&self) -> &str {
                &self.0
            }
            fn name(&self) -> &str {
                &self.0
            }
            fn description(&self) -> &str {
                "stub"
            }
            fn system_prompt(&self) -> &str {
                ""
            }
            fn allowed_tools(&self) -> &[String] {
                &[]
            }
            async fn build_prompt(
                &self,
                base: crate::agent::types::LlmRequest,
                _req: &IntentRequest,
                _ctx: &IntentContext,
            ) -> IntentResult<crate::agent::types::LlmRequest> {
                Ok(base)
            }
        }
        Arc::new(Stub(id.into()))
    }

    fn plugin_descriptor(id: &str) -> IntentDescriptor {
        IntentDescriptor {
            intent_id: IntentId::from(id.to_owned()),
            owner_plugin: PluginId::from("plugin-x"),
            generation: PluginGeneration::new(1),
            display_name: id.into(),
            description: "plugin intent".into(),
            source: IntentSource::Plugin,
            trust: Some(TrustLevel::Untrusted),
            ..Default::default()
        }
    }

    fn make_intent_dir(parent: &Path, name: &str, id: &str) -> PathBuf {
        let dir = parent.join(name);
        std::fs::create_dir(&dir).unwrap();
        write_meta(&dir, json!({"id": id}));
        dir
    }

    #[tokio::test]
    async fn load_all_precedence_builtin_beats_workspace_beats_user_beats_skill_beats_plugin() {
        let tmp = tempdir().unwrap();
        let builtin = IntentRegistry::new();
        // Builtin for `dup`.
        builtin.register(stub_expert("dup")).unwrap();
        // Workspace also has `dup`.
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let ws_dup = make_intent_dir(&ws, "dup", "dup");
        // User also has `dup`.
        let user = tmp.path().join("user");
        std::fs::create_dir(&user).unwrap();
        make_intent_dir(&user, "dup", "dup");
        // Skill root has `dup`.
        let skill_root = tmp.path().join("skill");
        std::fs::create_dir(&skill_root).unwrap();
        make_intent_dir(&skill_root, "dup", "dup");
        // Plugin descriptor for `dup`.
        let plugin_descriptors = vec![plugin_descriptor("dup")];

        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: Some(user.clone()),
            extra: vec![("skill:s1".to_string(), skill_root.clone())],
        };

        let report = IntentBootstrap::load_all(&roots, &builtin, plugin_descriptors)
            .await
            .unwrap();

        // The builtin already owns `dup` before load_all runs; every
        // later contribution at a lower precedence must skip.
        let dup_skips: Vec<&str> = report
            .skipped
            .iter()
            .filter(|(id, _)| id == "dup")
            .map(|(_, reason)| reason.as_str())
            .collect();
        // We expect at least one skip for `dup` (workspace/user/skill/
        // plugin). Builtin itself is never in `skipped` because it
        // pre-existed.
        assert!(
            !dup_skips.is_empty(),
            "expected duplicate `dup` to be skipped, report was {report:?}"
        );
        // `ws_dup` is the canonical source we can re-read; sanity-check
        // it exists (no panic from the loader walking a missing dir).
        assert!(ws_dup.exists());

        // Single `dup` lives in the registry (the builtin), not four.
        let contributions = builtin.contributions();
        let dup_count = contributions.iter().filter(|(id, _)| id == "dup").count();
        assert_eq!(dup_count, 1, "duplicate `dup` must collapse to one entry");
    }

    #[tokio::test]
    async fn load_all_with_no_pre_existing_builtin_workspace_beats_user_beats_skill_beats_plugin() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent_dir(&ws, "dup", "dup");
        let user = tmp.path().join("user");
        std::fs::create_dir(&user).unwrap();
        make_intent_dir(&user, "dup", "dup");
        let skill_root = tmp.path().join("skill");
        std::fs::create_dir(&skill_root).unwrap();
        make_intent_dir(&skill_root, "dup", "dup");
        let plugin_descriptors = vec![plugin_descriptor("dup")];

        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: Some(user),
            extra: vec![("skill:s1".to_string(), skill_root)],
        };
        let report = IntentBootstrap::load_all(&roots, &registry, plugin_descriptors.clone())
            .await
            .unwrap();
        // Only one `dup` survived (workspace) — user/skill/plugin all skipped.
        let surviving: Vec<_> = registry
            .contributions()
            .into_iter()
            .filter(|(id, _)| id == "dup")
            .collect();
        assert_eq!(surviving.len(), 1, "expected exactly one `dup`");
        assert_eq!(surviving[0].1.descriptor.source, IntentSource::Filesystem);
        assert_eq!(
            surviving[0].1.trust,
            TrustLevel::Workspace,
            "workspace-scope contributions default to Workspace trust"
        );
        // Skipped entries must mention `dup` and a precedence reason.
        let dup_skips: Vec<_> = report
            .skipped
            .into_iter()
            .filter(|(id, _)| id == "dup")
            .collect();
        assert_eq!(dup_skips.len(), 3, "expected 3 skipped duplicates");
    }

    #[tokio::test]
    async fn load_all_bad_directory_lands_in_warnings_without_aborting() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        // Good package.
        make_intent_dir(&ws, "good", "good");
        // Broken package: missing meta.json.
        let broken = ws.join("broken");
        std::fs::create_dir(&broken).unwrap();
        std::fs::write(broken.join("system-prompt.md"), "x").unwrap();

        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };
        let report = IntentBootstrap::load_all(&roots, &registry, Vec::new())
            .await
            .unwrap();
        assert_eq!(report.registered, vec!["good".to_string()]);
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("broken"));
    }

    #[tokio::test]
    async fn reload_upsert_replaces_existing_contribution() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let good = make_intent_dir(&ws, "good", "good");
        // Initial load.
        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };
        IntentBootstrap::load_all(&roots, &registry, Vec::new())
            .await
            .unwrap();
        assert!(registry.resolve("good").is_some());

        // Now overwrite the meta to a different loop_kind and reload
        // via Upsert.
        write_meta(&good, json!({"id": "good", "loopKind": "agent"}));
        let report = IntentBootstrap::reload(
            &registry,
            IntentChange::Upsert {
                scope: IntentScope::Workspace,
                dir: good.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(report.registered, vec!["good".to_string()]);
        let record = registry.contribution("good").unwrap();
        assert_eq!(record.descriptor.loop_kind.as_deref(), Some("agent"));
    }

    #[tokio::test]
    async fn reload_upsert_with_bad_directory_preserves_existing_contribution() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent_dir(&ws, "good", "good");

        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };
        IntentBootstrap::load_all(&roots, &registry, Vec::new())
            .await
            .unwrap();
        let before = registry.contribution("good").unwrap();

        // Reload pointing at a non-existent dir — must warn, not roll
        // back the previous contribution.
        let report = IntentBootstrap::reload(
            &registry,
            IntentChange::Upsert {
                scope: IntentScope::Workspace,
                dir: ws.join("does-not-exist"),
            },
        )
        .await
        .unwrap();
        assert_eq!(report.registered, Vec::<String>::new());
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("reload(Upsert) failed"));

        let after = registry.contribution("good").unwrap();
        assert_eq!(after.descriptor.intent_id, before.descriptor.intent_id);
        // Drop counters: assert by descriptor generation is monotonic
        // and the same expert arc survives (compare descriptor).
        assert_eq!(after.generation, before.generation);
    }

    #[tokio::test]
    async fn reload_remove_unregisters_intent() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent_dir(&ws, "good", "good");
        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };
        IntentBootstrap::load_all(&roots, &registry, Vec::new())
            .await
            .unwrap();
        assert!(registry.resolve("good").is_some());

        let report = IntentBootstrap::reload(
            &registry,
            IntentChange::Remove {
                id: "good".to_string(),
                scope: IntentScope::Workspace,
                source: IntentSource::Filesystem,
                origin: ws.join("good"),
                generation: 1,
            },
        )
        .await
        .unwrap();
        assert_eq!(report.registered, vec!["good".to_string()]);
        assert!(registry.resolve("good").is_none());
    }

    #[tokio::test]
    async fn reload_remove_workspace_restores_shadowed_user_contribution() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        let user = tmp.path().join("user");
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&user).unwrap();
        let ws_intent = make_intent_dir(&ws, "same", "same");
        make_intent_dir(&user, "same", "same");

        IntentBootstrap::load_all(
            &IntentRoots {
                workspace: Some(ws.clone()),
                user: Some(user),
                extra: Vec::new(),
            },
            &registry,
            Vec::new(),
        )
        .await
        .unwrap();
        assert_eq!(registry.contribution("same").unwrap().trust, TrustLevel::Workspace);

        IntentBootstrap::reload(
            &registry,
            IntentChange::Remove {
                id: "same".to_string(),
                scope: IntentScope::Workspace,
                source: IntentSource::Filesystem,
                origin: ws_intent,
                generation: 1,
            },
        )
        .await
        .unwrap();

        let restored = registry.contribution("same").expect("user fallback must be restored");
        assert_eq!(restored.trust, TrustLevel::Trusted);
    }

    #[tokio::test]
    async fn load_all_plugin_descriptor_loses_to_workspace() {
        let tmp = tempdir().unwrap();
        let registry = IntentRegistry::new();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent_dir(&ws, "p", "p");
        let roots = IntentRoots {
            workspace: Some(ws),
            user: None,
            extra: Vec::new(),
        };
        let report = IntentBootstrap::load_all(&roots, &registry, vec![plugin_descriptor("p")])
            .await
            .unwrap();
        let p_record = registry.contribution("p").unwrap();
        assert_eq!(p_record.descriptor.source, IntentSource::Filesystem);
        // Plugin descriptor recorded in skipped.
        assert!(report.skipped.iter().any(|(id, _)| id == "p"));
    }

    #[tokio::test]
    async fn load_all_plugin_descriptor_when_no_higher_source_becomes_unresolved_stub() {
        let registry = IntentRegistry::new();
        let report = IntentBootstrap::load_all(
            &IntentRoots::default(),
            &registry,
            vec![plugin_descriptor("solo")],
        )
        .await
        .unwrap();
        assert_eq!(report.registered, vec!["solo".to_string()]);
        let record = registry.contribution("solo").unwrap();
        assert_eq!(record.descriptor.source, IntentSource::Plugin);
        assert_eq!(record.trust, TrustLevel::Untrusted);
        // The stub expert must surface the dispatcher-required error.
        let expert = registry.resolve("solo").unwrap();
        let err = expert
            .build_prompt(
                crate::agent::types::LlmRequest {
                    session_id: opencot_protocol::SessionId::new("s"),
                    lane_id: opencot_protocol::LaneId::new("l"),
                    run_id: opencot_protocol::RunId::new("r"),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    model: None,
                    settings: crate::agent::types::AgentRunSettings::default(),
                },
                &IntentRequest {
                    inputs: json!({}),
                    current_turn: None,
                },
                &IntentContext {
                    cancel: tokio_util::sync::CancellationToken::new(),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, IntentError::Invalid(ref m) if m.contains("plugin intent requires host dispatcher"))
        );
    }
}
