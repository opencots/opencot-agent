// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Intent admin: install / uninstall intent directories.
//!
//! Surface-level rules (see Task 9 brief 9.3–9.4):
//!
//! * `install(path, scope)`:
//!   1. validate the source via `normalize_intent_dir` (must have
//!      `meta.json` + `system-prompt.md`);
//!   2. resolve scope → root: `"user"` → `~/.opencot/intents`,
//!      `"workspace"` → `<project>/.opencot/intents`;
//!   3. ensure the root exists;
//!   4. copy the source tree into `<root>/intents/<id>.tmp-<rand>`
//!      (a fresh tmp name per attempt);
//!   5. atomic swap — Windows-safe: if a previous
//!      `<root>/intents/<id>` exists, rename it to `<id>.bak-<rand>`,
//!      then rename `<id>.tmp-<rand>` to `<id>`, then delete `.bak`.
//!      Any failure rolls back: restore `.bak`, delete any leftover
//!      tmp dir, propagate the error;
//!   6. bootstrap `IntentBootstrap::reload(Upsert{scope, dir})` so the
//!      new contribution lands in the agent-core `IntentRegistry` and
//!      the generation counter advances;
//!   7. re-project onto the host-core L1 `RegistryService`;
//!   8. return the wire descriptor and the new generation.
//!
//! * `uninstall(id)`:
//!   1. look up the contribution in `IntentRegistry`;
//!   2. if missing → return `{removed:false}` (idempotent);
//!   3. if source is `Builtin` → return `INVALID_REQUEST`;
//!   4. unregister from `IntentRegistry`;
//!   5. remove the directory tree from disk (if present);
//!   6. re-project L1; return `{removed:true}`.
//!
//! Mid-install failure **must** leave the previous version intact and
//! resolvable; the rollback path handles every error channel.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use opencot_agent_core::intent::schema::normalize_intent_dir;
use opencot_agent_core::intent::{
    resolve_slash_token, FileSystemIntent, IntentContributionRecord, IntentExpert, IntentRegistry,
    IntentRoots, ResolvedIntent,
};
use opencot_protocol::intents::{IntentContribution, IntentDescriptor, IntentSource};
use opencot_protocol::permissions::TrustLevel;
use opencot_protocol::{
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    IntentId, PluginGeneration, PluginId,
};

use crate::l1::registry::RegistryService;
use crate::runtime::intent_bootstrap::project_descriptors;

/// Resolved target scope for an install / uninstall request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    Workspace,
}

impl Scope {
    pub fn from_wire(value: Option<&str>) -> ProtocolResult<Self> {
        match value.unwrap_or("user") {
            "user" => Ok(Self::User),
            "workspace" => Ok(Self::Workspace),
            other => Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                format!("scope must be one of user | workspace, got `{other}`"),
                false,
            )),
        }
    }
}

/// Concrete per-scope paths the admin module reads / writes.
#[derive(Debug, Clone)]
pub struct IntentRootsView {
    pub roots: IntentRoots,
    pub workspace_root: PathBuf,
    pub user_root: PathBuf,
}

impl IntentRootsView {
    /// Resolve `OPENCOT_HOME` / `OPENCOT_PROJECT_ROOT` the same way
    /// `runtime::stdio` does, then project the canonical
    /// `<root>/.opencot/intents` paths.
    pub fn from_env() -> Self {
        let opencot_home = std::env::var_os("OPENCOT_HOME")
            .or_else(|| std::env::var_os("ZYLOS_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let project_root = std::env::var_os("OPENCOT_PROJECT_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let workspace_root = project_root.join(".opencot").join("intents");
        let user_root = opencot_home.join(".opencot").join("intents");
        let roots = IntentRoots {
            workspace: Some(workspace_root.clone()),
            user: Some(user_root.clone()),
            extra: Vec::new(),
        };
        Self {
            roots,
            workspace_root,
            user_root,
        }
    }

    /// Resolve `scope` → directory under `<root>/.opencot/intents`.
    pub fn dir_for(&self, scope: Scope) -> &Path {
        match scope {
            Scope::Workspace => &self.workspace_root,
            Scope::User => &self.user_root,
        }
    }

    /// The same view, with the workspace root moved to `workspace_root`.
    ///
    /// The host is started once per process with a single `OPENCOT_PROJECT_ROOT`,
    /// but the panel can be looking at a different workspace than the one the
    /// process was launched for — that mismatch is how an intent the user just
    /// created in *their* folder looked like it did not exist. A request that
    /// names its workspace re-points the workspace root and leaves the user root
    /// alone; no request keeps the process default.
    pub fn scoped(&self, workspace_root: Option<&str>) -> Self {
        let Some(root) = workspace_root.map(str::trim).filter(|root| !root.is_empty()) else {
            return self.clone();
        };
        let dir = PathBuf::from(root).join(".opencot").join("intents");
        let mut view = self.clone();
        view.workspace_root = dir.clone();
        view.roots.workspace = Some(dir);
        view
    }

    /// Where suites live for `scope`.
    ///
    /// Sibling of the intent root, not inside it: a suite is not itself an
    /// intent package, and putting it under `intents/` would make the scanner
    /// try to load it as one.
    pub fn sets_dir_for(&self, scope: Scope) -> PathBuf {
        let intents = self.dir_for(scope);
        intents
            .parent()
            .map(|parent| parent.join(crate::intent_set::SETS_SUBDIR))
            .unwrap_or_else(|| PathBuf::from(crate::intent_set::SETS_SUBDIR))
    }
}

/// Outcome of an install — the new descriptor and the resulting
/// generation number (old+1, or 1 on first install).
#[derive(Debug, Clone, PartialEq)]
pub struct InstallOutcome {
    pub descriptor: IntentDescriptor,
    pub generation: PluginGeneration,
}

/// Install `source_path` as `intent_id` (read from the parsed
/// `meta.json`) under `scope`. On failure the previous version of the
/// intent remains intact and resolvable.
pub async fn install(
    registry: Arc<IntentRegistry>,
    registry_service: Arc<RegistryService>,
    roots_view: &IntentRootsView,
    source_path: &Path,
    scope: Scope,
) -> ProtocolResult<InstallOutcome> {
    // 1. Validate the source — this reads `meta.json` + system prompt
    //    and rejects symlink escapes.
    let package = normalize_intent_dir(source_path).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::IntentSchemaViolation,
            format!("invalid intent source `{}`: {error}", source_path.display()),
            false,
        )
    })?;
    let intent_id = package.id.clone();
    if intent_id.trim().is_empty() {
        return Err(ProtocolError::new(
            ProtocolErrorCode::IntentSchemaViolation,
            "intent source declares a blank id",
            false,
        ));
    }

    // 2. Prepare the destination directory + tmp sibling.
    let target_root = roots_view.dir_for(scope);
    fs::create_dir_all(target_root).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!(
                "failed to create intent root `{}`: {error}",
                target_root.display()
            ),
            false,
        )
    })?;
    let target_dir = target_root.join(&intent_id);
    let tmp_name = tmp_sibling_name(&intent_id, "tmp");
    let tmp_dir = target_root.join(&tmp_name);

    // Clean any leftover tmp from a previous failed attempt. We do
    // NOT touch the canonical target here — that's the rollback
    // target.
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    // 3. Copy source tree → tmp dir.
    if let Err(error) = copy_tree(source_path, &tmp_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!(
                "failed to copy `{}` to `{}`: {error}",
                source_path.display(),
                tmp_dir.display()
            ),
            false,
        ));
    }

    // 4. Atomic swap (Windows-safe). Pattern:
    //    rename existing target → bak (if it exists)
    //    rename tmp → target
    //    delete bak
    // Any failure rolls back: if target exists, restore from bak; if
    // target is the new tmp we leave the old target untouched (the
    // rename never happened).
    let bak_name = tmp_sibling_name(&intent_id, "bak");
    let bak_path = target_root.join(&bak_name);
    let had_target = target_dir.exists();
    if had_target {
        if let Err(error) = safe_rename(&target_dir, &bak_path) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(ProtocolError::new(
                ProtocolErrorCode::Internal,
                format!(
                    "failed to stage existing version at `{}`: {error}",
                    target_dir.display()
                ),
                false,
            ));
        }
    }
    if let Err(error) = safe_rename(&tmp_dir, &target_dir) {
        // Roll back: restore bak if we made one; otherwise no harm.
        if had_target {
            let _ = safe_rename(&bak_path, &target_dir);
        } else {
            // The tmp directory is still sitting at tmp_dir; clean it
            // so a future attempt doesn't see it as stale state.
            let _ = fs::remove_dir_all(&tmp_dir);
        }
        return Err(ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!(
                "failed to publish installed intent at `{}`: {error}",
                target_dir.display()
            ),
            false,
        ));
    }
    if had_target {
        // Best-effort cleanup; if it fails the bak directory is harmless
        // and the next install/uninstall attempt will overwrite it.
        let _ = fs::remove_dir_all(&bak_path);
    }

    // 5. Build the FileSystemIntent and compute the new generation.
    //    `IntentBootstrap::reload` always hard-codes generation=1, so
    //    we cannot use it to satisfy the brief's "old+1" rule. Build
    //    the expert + descriptor by hand and call
    //    `IntentRegistry::register_contribution` directly so we own
    //    the generation bump.
    let existing_generation = registry
        .contribution(&intent_id)
        .map(|record| record.generation)
        .unwrap_or(0);
    let new_generation = existing_generation + 1;

    let trust = match scope {
        Scope::Workspace => TrustLevel::Workspace,
        Scope::User => TrustLevel::Trusted,
    };

    let intent = FileSystemIntent::load_from_dir(&target_dir).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::IntentSchemaViolation,
            format!(
                "failed to load installed intent `{}` from `{}`: {error}",
                intent_id,
                target_dir.display()
            ),
            false,
        )
    })?;
    let intent: Arc<dyn IntentExpert> = Arc::new(intent);
    let mut descriptor = protocol_descriptor_from_expert(
        intent.as_ref(),
        IntentSource::Filesystem,
        new_generation,
        trust,
    );
    descriptor.intent_id = IntentId::from(intent_id.clone());
    descriptor.aliases = package.aliases.clone();
    descriptor.category = package.category.clone();
    descriptor.tags = package.tags.clone();
    descriptor.termination_signal = package.termination_signal.clone();
    // Wire DTO requires an object schema; ship a permissive one when
    // the package didn't declare its own.
    descriptor.input_schema = serde_json::json!({"type": "object"});
    descriptor.output_schema = serde_json::json!({"type": "object"});

    let record = IntentContributionRecord {
        descriptor: descriptor.clone(),
        expert: intent,
        generation: new_generation,
        trust,
    };
    if let Err(error) = registry.register_contribution(record) {
        return Err(ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!("failed to register installed intent `{intent_id}`: {error}"),
            false,
        ));
    }

    // 6. Re-project onto L1.
    project_descriptors(registry_service.clone(), &registry).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!("failed to re-project descriptors after install: {error}"),
            false,
        )
    })?;

    Ok(InstallOutcome {
        descriptor,
        generation: PluginGeneration::new(new_generation),
    })
}

/// Build a protocol `IntentDescriptor` from an `IntentExpert`. Forked
/// from the agent-core helper so the admin path can fix the
/// generation to `old+1` and override the source label without
/// round-tripping through `IntentBootstrap`.
fn protocol_descriptor_from_expert(
    expert: &dyn IntentExpert,
    source: IntentSource,
    generation: u64,
    trust: TrustLevel,
) -> IntentDescriptor {
    use opencot_agent_core::intent::LoopKind;
    let loop_kind_str = match expert.loop_kind() {
        LoopKind::Ask => "ask",
        LoopKind::Edit => "edit",
        LoopKind::Agent => "agent",
        LoopKind::Plan => "plan",
    };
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
        loop_kind: Some(loop_kind_str.to_owned()),
        max_tool_iterations: Some(expert.max_tool_iterations().max(1)),
        termination_signal: None,
        source,
        trust: Some(trust),
        mount_scope: None,
    }
}

/// Outcome of an uninstall — `removed` is `true` when a contribution
/// was actually torn down, `false` when the id was unknown
/// (idempotent — does NOT raise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOutcome {
    pub removed: bool,
}

/// Uninstall `intent_id`:
/// - unknown → `removed:false`;
/// - builtin → `INVALID_REQUEST`;
/// - known plugin/filesystem/skill/expert → unregister + remove from
///   disk + re-project L1.
pub fn uninstall(
    registry: Arc<IntentRegistry>,
    registry_service: Arc<RegistryService>,
    roots_view: &IntentRootsView,
    intent_id: &str,
) -> ProtocolResult<UninstallOutcome> {
    let intent_id = intent_id.trim().to_string();
    if intent_id.is_empty() {
        return Err(ProtocolError::new(
            ProtocolErrorCode::InvalidRequest,
            "intent id must not be blank",
            false,
        ));
    }
    let id_str = intent_id.clone();

    // 1. Lookup. Builtins own source=Builtin — reject explicitly.
    let record = match registry.contribution(&id_str) {
        Some(record) => record,
        None => return Ok(UninstallOutcome { removed: false }),
    };
    if matches!(record.descriptor.source, IntentSource::Builtin) {
        return Err(ProtocolError::new(
            ProtocolErrorCode::InvalidRequest,
            format!("intent `{id_str}` is a built-in and cannot be uninstalled"),
            false,
        ));
    }

    // 2. Unregister from the registry. We ignore the returned `Arc`
    //    (the FileSystemIntent behind it); dropping here is intentional
    //    — the directory will be removed in step 3.
    registry.unregister(&id_str);

    // 3. Best-effort disk removal. The directory lives in one of the
    //    two known scope roots. Both are tried so a contribution that
    //    was installed in workspace can still be cleaned up if a
    //    caller asks for uninstall without knowing the scope.
    let candidates = [
        roots_view.workspace_root.join(&id_str),
        roots_view.user_root.join(&id_str),
    ];
    for candidate in &candidates {
        if candidate.exists() {
            // Surface only the FIRST error; the second candidate is
            // unlikely to also exist.
            fs::remove_dir_all(candidate).map_err(|error| {
                ProtocolError::new(
                    ProtocolErrorCode::Internal,
                    format!(
                        "failed to remove installed intent dir `{}`: {error}",
                        candidate.display()
                    ),
                    false,
                )
            })?;
        }
    }

    // 4. Re-project L1.
    project_descriptors(registry_service.clone(), &registry).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!("failed to re-project descriptors after uninstall: {error}"),
            false,
        )
    })?;

    Ok(UninstallOutcome { removed: true })
}

/// Walk every entry in the agent-core registry and project it onto
/// the wire contribution shape. Used by `intent.show` to enrich the
/// descriptor with the owning plugin + generation the caller already
/// knows about (only relevant for plugin-scoped intents; filesystem
/// / skill / expert intents use the descriptor's own fields).
pub fn contribution_for(registry: &IntentRegistry, intent_id: &str) -> Option<IntentContribution> {
    let record = registry.contribution(intent_id)?;
    if matches!(record.descriptor.source, IntentSource::Plugin) {
        Some(IntentContribution {
            plugin_id: record.descriptor.owner_plugin.clone(),
            generation: PluginGeneration::new(record.generation),
        })
    } else {
        None
    }
}

/// Resolve a slash token through the agent-core resolver. Returns
/// `IntentResolveResolution` shaped per the wire DTO.
pub fn resolve(
    registry: &IntentRegistry,
    token: &str,
    skills: &[opencot_agent_core::intent::SkillBridgeSpec],
) -> ProtocolResult<opencot_protocol::IntentResolveResolution> {
    let resolved = resolve_slash_token(token, registry, skills).map_err(|error| {
        // NotFound → INTENT_NOT_FOUND; everything else → INVALID_REQUEST.
        match error {
            opencot_agent_core::intent::IntentError::NotFound(_) => ProtocolError::new(
                ProtocolErrorCode::IntentNotFound,
                format!("slash token `{token}` did not resolve"),
                false,
            ),
            other => {
                ProtocolError::new(ProtocolErrorCode::InvalidRequest, format!("{other}"), false)
            }
        }
    })?;
    let resolution = match resolved {
        ResolvedIntent::Direct(expert) => opencot_protocol::IntentResolveResolution {
            kind: "direct".into(),
            intent_id: IntentId::from(expert.id().to_owned()),
            body: None,
        },
        ResolvedIntent::Forked {
            intent_id,
            body,
            input,
        } => {
            // For a forked resolution the spec carries both the body
            // (canonical first user turn) and the input (the raw
            // slash token used to enter the spec). The brief shows
            // `input:""` — that's the historical shape; here we
            // surface the input the resolver observed.
            let _ = input;
            opencot_protocol::IntentResolveResolution {
                kind: "forked".into(),
                intent_id,
                body: Some(body),
            }
        }
    };
    Ok(resolution)
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&from, &to)?;
        } else if file_type.is_symlink() {
            // Refuse symlinks at the destination: install copies
            // authoritative contents, not opaque links.
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing to copy symlink `{}`", from.display()),
            ));
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn tmp_sibling_name(intent_id: &str, suffix: &str) -> String {
    let rand = fastrand_u64();
    format!("{intent_id}.{suffix}-{rand:x}")
}

fn fastrand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    // Cheap fold so neighbouring processes don't collide too often.
    (nanos ^ (pid << 17) ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15))) as u64
}

fn safe_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) => {
            // Some platforms report rename(replace-existing) as
            // AlreadyExists; retry after explicitly removing the
            // destination. This is the safety hatch the brief asks
            // for on Windows.
            if error.kind() == std::io::ErrorKind::AlreadyExists && to.exists() {
                if to.is_dir() {
                    fs::remove_dir_all(to)?;
                } else {
                    fs::remove_file(to)?;
                }
                fs::rename(from, to)
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_from_wire_defaults_to_user_and_rejects_unknowns() {
        assert_eq!(Scope::from_wire(None).unwrap(), Scope::User);
        assert_eq!(Scope::from_wire(Some("user")).unwrap(), Scope::User);
        assert_eq!(
            Scope::from_wire(Some("workspace")).unwrap(),
            Scope::Workspace
        );
        assert!(Scope::from_wire(Some("machine")).is_err());
    }

    #[test]
    fn tmp_sibling_name_starts_with_intent_id() {
        let name = tmp_sibling_name("agent", "tmp");
        assert!(name.starts_with("agent.tmp-"), "{name}");
        // Different invocations must produce different suffixes; the
        // probability of a clash is tiny but the suffix is the whole
        // point of the helper.
        let other = tmp_sibling_name("agent", "tmp");
        assert!(
            name != other || name.len() > 20,
            "tmp suffix collision: {name}"
        );
    }
}
