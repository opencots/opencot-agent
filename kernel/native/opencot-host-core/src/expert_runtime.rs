// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! What a run needs from an expert, built from the layer itself.
//!
//! The registry used to answer this: a row per installed package, plus a snapshot
//! saved beside it. That is two places for one fact, and the second one could be
//! stale in ways nobody could see. Everything a run needs is already in
//! `<layer>/EXPERT.md` and, for the hash the import recorded, in
//! `<layer>/IMPORT.json`:
//!
//! ```text
//!   EXPERT.md     front matter (tools / skills) + persona body
//!   IMPORT.json   the hash of the file that was imported (optional)
//!   skills/       skill trees, one directory each, entry `SKILL.md`
//!   skillsets/    SkillHub's flat skill set documents
//! ```
//!
//! ## The digest prefers the ledger
//!
//! `digest()` answers "which bytes is this run pinned to". When the layer was
//! imported, the ledger recorded the hash of the document **as written then**, and
//! that is the honest answer even if somebody has since edited the file — the
//! edit shows up as drift when the pin is compared, which is exactly what a pin
//! is for. A hand-written layer has no ledger, so the live hash is the only
//! answer there is.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};

use crate::expert_layer;
use crate::tool_policy::AgentToolPolicy;

/// The record this layer *is*, built in memory.
///
/// The execution path (`expert.prepare`) consumes a catalog record, and the
/// record's job is to describe one installed package: its identity, its version
/// pin, its skills, its tool surface. Every one of those facts is now in the
/// layer, so the record is derived rather than stored — a value object, not a
/// second source.
///
/// The version is the content hash. A layer has no version number to bump, and
/// "these exact bytes" is the strongest pin there is; `validate` only rejects a
/// floating `latest`, which a hash is not.
pub fn record_from_layer(
    workspace_root: &Path,
    builtin_root: Option<&Path>,
    id: &str,
) -> Result<opencot_protocol::experts::ExpertPackageRecord> {
    use opencot_protocol::experts::{
        ExpertCapabilityRef, ExpertHealth, ExpertHealthStatus, ExpertIntegrity,
        ExpertIntegrityState, ExpertOrigin, ExpertPackageRecord, ExpertSkillRef,
        ExpertSourceFormat, ExpertToolPermission,
    };
    use opencot_protocol::ids::{ExpertId, ExpertVersionId};

    let layer = match expert_layer::read_layer(workspace_root, builtin_root, id) {
        Some(Ok(layer)) => layer,
        Some(Err(error)) => return Err(anyhow!("expert {id} cannot be read: {error}")),
        None => return Err(anyhow!("expert {id} is not installed")),
    };
    let directory = layer_dir(workspace_root, builtin_root, id);
    let digest = ledger_hash(&directory).unwrap_or_else(|| layer.hash.clone());
    let version = digest
        .strip_prefix("sha256:")
        .unwrap_or(&digest)
        .to_string();
    let allow = layer.parsed.front.tools.allow.clone();
    Ok(ExpertPackageRecord {
        id: ExpertId::new(&layer.id),
        display_name: layer.parsed.front.name.clone(),
        source_format: ExpertSourceFormat::OpenCot,
        version: ExpertVersionId::new(&version),
        install_state: opencot_protocol::experts::ExpertInstallState::Installed,
        integrity: ExpertIntegrity {
            digest: digest
                .strip_prefix("sha256:")
                .unwrap_or(&digest)
                .to_string(),
            // `Unverified`, not `Verified`: nothing counted the bytes against a
            // declared manifest. The digest is the hash of the document we have,
            // which is enough to pin a run and not enough to claim an archive
            // matched what its author published.
            state: ExpertIntegrityState::Unverified,
            checked_at: None,
            reason: None,
        },
        health: ExpertHealth {
            status: ExpertHealthStatus::Ok,
            detail: None,
            checked_at: None,
        },
        capability_ref: ExpertCapabilityRef {
            capability_id: layer.id.clone(),
            version: version.clone(),
        },
        persona_summary: Some(layer.parsed.front.description.clone())
            .filter(|summary| !summary.trim().is_empty()),
        skill_refs: skill_ids(&directory)
            .into_iter()
            .map(|skill_id| ExpertSkillRef {
                skill_id,
                relative_path: None,
            })
            .collect(),
        // The layer's list is the whole surface: a name on it is allowed, and
        // `tools: none` allows nothing. An absent list means no opinion, which
        // is what an empty permission list says too — the difference lives in
        // `tool_policy`, not here.
        tool_permissions: allow
            .unwrap_or_default()
            .into_iter()
            .map(|tool_name| ExpertToolPermission {
                tool_name,
                effect: opencot_protocol::experts::ExpertToolPermissionEffect::Allow,
                reason: None,
            })
            .collect(),
        installed_at: None,
        source_dir: Some(directory.to_string_lossy().to_string()),
        origin: match layer.source {
            expert_layer::ExpertSource::Builtin => ExpertOrigin::Builtin,
            expert_layer::ExpertSource::Workspace => ExpertOrigin::User,
        },
        license: None,
    })
}

/// The skill document every skill directory must ship to count as one.
const SKILL_ENTRY: &str = "SKILL.md";
/// The audit record the import writes beside the layer.
const LEDGER: &str = "IMPORT.json";

/// The body of an installed layer, for the executor.
///
/// `NativeExpertExecutor::prepare` reads a body once per execution and puts its
/// persona into the bridge's `style` channel. That read is the last thing the
/// execution path needs, and the layer answers it directly: the persona is the
/// `EXPERT.md` body, and the directory it lives in travels on the snapshot the
/// record produced (`source_dir`). There is nothing left to look up in a table,
/// which is why this source holds no state.
///
/// `records` is refused rather than answered with an empty list: this source is
/// not a catalog, and a caller asking it to enumerate experts would otherwise
/// read "there are none" instead of "ask the directory".
#[derive(Debug, Default)]
pub struct LayerExpertSource;

impl opencot_agent_core::expert_catalog::ExpertPackageSource for LayerExpertSource {
    fn records(
        &self,
    ) -> std::result::Result<
        Vec<opencot_protocol::experts::ExpertPackageRecord>,
        opencot_agent_core::expert_catalog::ExpertCatalogError,
    > {
        Err(opencot_agent_core::expert_catalog::ExpertCatalogError::Source(
            "an expert layer has no catalog listing; read the directory (`expert.layer.resolve`)"
                .to_string(),
        ))
    }

    fn load_body(
        &self,
        snapshot: &opencot_agent_core::expert_catalog::ExpertRuntimeSnapshot,
    ) -> std::result::Result<
        opencot_agent_core::expert_catalog::ExpertPackageBody,
        opencot_agent_core::expert_catalog::ExpertCatalogError,
    > {
        use opencot_agent_core::expert_catalog::{ExpertCatalogError, ExpertPackageBody};
        let pin = snapshot.pin();
        let corrupt = |detail: String| ExpertCatalogError::CorruptBody {
            pin: pin.to_string(),
            detail,
        };
        let directory = snapshot
            .source_dir()
            .ok_or_else(|| corrupt("the snapshot names no directory to read".to_string()))?;
        let document = directory.join(expert_layer::DOCUMENT);
        let text = std::fs::read_to_string(&document)
            .map_err(|error| corrupt(format!("read {}: {error}", document.display())))?;
        let parsed = expert_layer::parse_document(&text, pin.id.as_str())
            .map_err(|error| corrupt(error.to_string()))?;
        Ok(ExpertPackageBody {
            persona: parsed.body,
            skills: skill_bodies(directory),
            // A layer ships a persona and skills; it has no inert resource
            // inventory for a prompt to leave out.
            resources: Vec::new(),
        })
    }
}

/// Every skill document the layer ships, as bodies the executor may hand on.
fn skill_bodies(directory: &Path) -> Vec<opencot_agent_core::expert_catalog::ExpertSkillBody> {
    use opencot_agent_core::expert_catalog::ExpertSkillBody;
    let mut bodies: Vec<ExpertSkillBody> = Vec::new();
    for skill_id in skill_ids(directory) {
        let tree = directory.join("skills").join(&skill_id).join(SKILL_ENTRY);
        let flat = directory.join("skillsets").join(format!("{skill_id}.md"));
        let path = if tree.is_file() { tree } else { flat };
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        bodies.push(ExpertSkillBody { skill_id, body });
    }
    bodies
}

/// One expert, as an execution needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertSnapshot {
    pub id: String,
    /// `sha256:<hex>` — the ledger's, or the live file's when there is none.
    pub content_hash: String,
    pub system_prompt: String,
    pub tool_policy: AgentToolPolicy,
    pub skill_ids: Vec<String>,
}

impl ExpertSnapshot {
    pub fn digest(&self) -> &str {
        &self.content_hash
    }

    pub fn tool_policy(&self) -> &AgentToolPolicy {
        &self.tool_policy
    }

    pub fn skill_refs(&self) -> Vec<opencot_protocol::ids::SkillId> {
        self.skill_ids
            .iter()
            .map(|id| opencot_protocol::ids::SkillId::new(id))
            .collect()
    }
}

/// Build the snapshot for one expert.
///
/// `Err` when nothing declares that id: an execution asked for an expert that is
/// not installed, and answering with an empty snapshot would run the persona of
/// nobody.
pub fn load_snapshot(
    workspace_root: &Path,
    builtin_root: Option<&Path>,
    id: &str,
) -> Result<ExpertSnapshot> {
    let layer = match expert_layer::read_layer(workspace_root, builtin_root, id) {
        Some(Ok(layer)) => layer,
        Some(Err(error)) => return Err(anyhow!("expert {id} cannot be read: {error}")),
        // `enabled: false` and "not installed" are the same refusal here: the
        // caller asked to run something that is not on offer.
        None => return Err(anyhow!("expert {id} is not installed")),
    };
    let directory = layer_dir(workspace_root, builtin_root, id);
    Ok(ExpertSnapshot {
        id: layer.id.clone(),
        content_hash: ledger_hash(&directory).unwrap_or_else(|| layer.hash.clone()),
        system_prompt: layer.parsed.body.clone(),
        tool_policy: layer.parsed.front.tools.clone(),
        skill_ids: skill_ids(&directory),
    })
}

/// The directory the layer was read from.
///
/// Derived the same way `read_layer` derived it: the workspace root keeps layers
/// under `.opencot/experts`, a bundled root holds them directly.
fn layer_dir(workspace_root: &Path, builtin_root: Option<&Path>, id: &str) -> PathBuf {
    let workspace_layer = expert_layer::document_path(workspace_root, id);
    if workspace_layer.is_file() {
        return workspace_layer
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace_root.to_path_buf());
    }
    let bundled = builtin_root
        .map(|root| root.join(id))
        .unwrap_or_else(|| workspace_root.to_path_buf());
    bundled
}

/// `contentHash` from the import ledger, when one is there and says something.
///
/// A ledger that cannot be parsed is not an error: the import record is an audit
/// trail, and a run must not fail because an audit file was hand-edited. The live
/// hash answers instead, and the drift shows up where it belongs.
fn ledger_hash(directory: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(directory.join(LEDGER)).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    parsed
        .get("contentHash")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .map(str::to_string)
}

/// Every skill the layer ships, in stable order.
///
/// Two shapes, because two dialects: `skills/<name>/SKILL.md` (a tree) and
/// `skillsets/<name>.md` (SkillHub's flat document). Both are skills the package
/// brought; reporting only the first would make an imported SkillHub expert look
/// like it had none.
fn skill_ids(directory: &Path) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(directory.join("skills")) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            if entry.path().join(SKILL_ENTRY).is_file() {
                ids.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(directory.join("skillsets")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(stem) = path.file_stem().map(|stem| stem.to_string_lossy().to_string()) {
                ids.push(stem);
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/* -------------------------------------------------------------------------- */
/* Tests                                                                       */
/* -------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn write_layer(root: &Path, id: &str, document: &str) {
        let dir = expert_layer::experts_dir(root).join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(expert_layer::DOCUMENT), document).unwrap();
    }

    #[test]
    fn the_snapshot_comes_from_the_file_and_the_ledger() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = expert_layer::experts_dir(workspace.path()).join("dev");
        std::fs::create_dir_all(dir.join("skills").join("deck")).unwrap();
        std::fs::write(dir.join("skills").join("deck").join("SKILL.md"), "# Deck\n").unwrap();
        std::fs::write(
            dir.join(expert_layer::DOCUMENT),
            "---\nname: Dev\ntools: read\n---\n# Role\nCareful.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(LEDGER),
            r#"{"schemaVersion":1,"sourceFormat":"opencot","contentHash":"sha256:ledger","importedAt":1}"#,
        )
        .unwrap();

        let snapshot = load_snapshot(workspace.path(), None, "dev").unwrap();
        assert_eq!(snapshot.id, "dev");
        assert_eq!(snapshot.system_prompt, "# Role\nCareful.\n");
        assert_eq!(snapshot.tool_policy.allow, Some(vec!["read".to_string()]));
        assert_eq!(snapshot.skill_ids, vec!["deck".to_string()]);
        // The ledger wins over the live hash: it is the record of what was imported.
        assert_eq!(snapshot.digest(), "sha256:ledger");
    }

    #[test]
    fn without_a_ledger_the_live_hash_is_the_digest() {
        let workspace = tempfile::tempdir().unwrap();
        write_layer(
            workspace.path(),
            "hand",
            "---\nname: Hand\n---\nbody\n",
        );
        let snapshot = load_snapshot(workspace.path(), None, "hand").unwrap();
        assert!(
            snapshot.digest().starts_with("sha256:"),
            "{}",
            snapshot.digest()
        );
    }

    #[test]
    fn an_unknown_expert_is_an_error_not_an_empty_snapshot() {
        let workspace = tempfile::tempdir().unwrap();
        let error = load_snapshot(workspace.path(), None, "ghost").expect_err("no such expert");
        assert!(error.to_string().contains("ghost"), "{error}");
    }

    #[test]
    fn skillsets_documents_count_as_skills_too() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = expert_layer::experts_dir(workspace.path()).join("yyds");
        std::fs::create_dir_all(dir.join("skillsets")).unwrap();
        std::fs::write(dir.join("skillsets").join("body-scan.md"), "# Body scan\n").unwrap();
        std::fs::write(dir.join(expert_layer::DOCUMENT), "---\nname: Y\n---\nx\n").unwrap();

        let snapshot = load_snapshot(workspace.path(), None, "yyds").unwrap();
        assert_eq!(snapshot.skill_ids, vec!["body-scan".to_string()]);
    }

    #[test]
    fn a_directory_without_an_entry_document_is_not_a_skill() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = expert_layer::experts_dir(workspace.path()).join("dev");
        std::fs::create_dir_all(dir.join("skills").join("empty")).unwrap();
        std::fs::write(dir.join(expert_layer::DOCUMENT), "---\nname: D\n---\nx\n").unwrap();

        let snapshot = load_snapshot(workspace.path(), None, "dev").unwrap();
        assert!(snapshot.skill_ids.is_empty(), "{:?}", snapshot.skill_ids);
    }

    #[test]
    fn a_bundled_layer_is_read_from_the_root_it_was_given() {
        let workspace = tempfile::tempdir().unwrap();
        let builtin = tempfile::tempdir().unwrap();
        let dir = builtin.path().join("architect");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(expert_layer::DOCUMENT),
            "---\nname: Architect\ntools: none\n---\n# Role\ndesign\n",
        )
        .unwrap();

        let snapshot = load_snapshot(workspace.path(), Some(builtin.path()), "architect").unwrap();
        assert_eq!(snapshot.tool_policy.allow, Some(Vec::new()));
        assert!(snapshot.system_prompt.contains("design"));
    }

    #[test]
    fn a_disabled_expert_does_not_run() {
        let workspace = tempfile::tempdir().unwrap();
        write_layer(workspace.path(), "off", "---\nenabled: false\n---\n");
        assert!(load_snapshot(workspace.path(), None, "off").is_err());
    }

    /// The execution path consumes a catalog record, so the layer has to be able
    /// to produce one — that is what makes the registry unnecessary rather than
    /// merely unused.
    #[test]
    fn the_layer_can_produce_the_record_the_execution_path_consumes() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = expert_layer::experts_dir(workspace.path()).join("dev");
        std::fs::create_dir_all(dir.join("skills").join("deck")).unwrap();
        std::fs::write(dir.join("skills").join("deck").join("SKILL.md"), "# Deck\n").unwrap();
        std::fs::write(
            dir.join(expert_layer::DOCUMENT),
            "---\nname: Developer\ndescription: writes code\ntools: read, write_file\n---\n# Role\nCareful.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(LEDGER),
            r#"{"schemaVersion":1,"sourceFormat":"opencot","contentHash":"sha256:abc123","importedAt":1}"#,
        )
        .unwrap();

        let record = record_from_layer(workspace.path(), None, "dev").unwrap();
        assert_eq!(record.id.as_str(), "dev");
        assert_eq!(record.display_name, "Developer");
        assert_eq!(record.persona_summary.as_deref(), Some("writes code"));
        // The pin is the content, not a number somebody has to remember to bump.
        assert_eq!(record.version.as_str(), "abc123");
        record.validate().expect("a derived record has to pass the wire rules");
        assert_eq!(record.skill_refs.len(), 1);
        assert_eq!(record.skill_refs[0].skill_id, "deck");
        assert_eq!(record.tool_permissions.len(), 2);
    }
}
