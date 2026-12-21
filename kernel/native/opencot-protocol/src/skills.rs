// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Installed skill packages — the wire twin of the skill record the desktop
//! registers with host-core.
//!
//! A skill is a *slash-command snippet*: a directory with a `meta.json`, an
//! optional `body.md`, and inert `references/`, `scripts/` and `assets/`. When
//! triggered it writes text directly into the **user** draft, which is the whole
//! difference from an expert package (whose influence lands in the **system**
//! message). The two are otherwise parallel, so this module deliberately
//! mirrors `experts.rs` field for field — the pair is easier to keep honest as a
//! matched set than as two independent designs.
//!
//! Casing follows the TypeScript contract exactly (it is the source of truth):
//! structs are `camelCase`.
//!
//! ## The three roots
//!
//! Skills are scanned from three roots and a skill id can exist in more than one
//! of them at once. [`SkillOrigin`] records which one a row came from, and
//! [`SkillPackageRecord::scope_key`] records *which workspace* — empty for the
//! two machine-wide roots, the workspace root for a workspace-local one.
//!
//! That second field is load-bearing. A workspace-local skill does not decide
//! what runs: the loader merges the three roots at read time and the highest
//! priority wins. A workspace row is therefore an **observation** — "this
//! project overrides this id" — and not an authoritative catalog entry. Keeping
//! the two distinguishable in the row itself, rather than only in a comment, is
//! what stops a consumer from reading a workspace row as the machine-wide truth.

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{SkillId, SkillVersionId},
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Which root a skill package was loaded from.
///
/// The desktop decides this by scanning a root; the host stores and guards it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillOrigin {
    /// Ships inside the application bundle; replaced wholesale on upgrade.
    Builtin,
    /// Installed by the user into the user-data skills root.
    User,
    /// Found under `<workspace>/.opencot/skills/`.
    ///
    /// This row is observational. It records that a project overrides an id; it
    /// does not decide which copy runs — that is resolved by the loader's
    /// workspace > user > app precedence at read time, and a
    /// [`SkillPackageRecord::scope_key`] is always non-empty for one of these.
    Workspace,
    /// Contributed by an installed plugin package (`<installPath>/skills/`).
    ///
    /// The bytes are owned by the plugin: they live under its install directory
    /// and disappear with it, so this row is authoritative like `User` but
    /// ranked below it — a user-installed copy of the same id wins.
    Plugin,
}

impl SkillOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillOrigin::Builtin => "builtin",
            SkillOrigin::User => "user",
            SkillOrigin::Workspace => "workspace",
            SkillOrigin::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "builtin" => Some(SkillOrigin::Builtin),
            "user" => Some(SkillOrigin::User),
            "workspace" => Some(SkillOrigin::Workspace),
            "plugin" => Some(SkillOrigin::Plugin),
            _ => None,
        }
    }

    /// True when a row with this origin determines what actually runs.
    ///
    /// A workspace row is an observation, so it never does. This is the single
    /// place that answers it — a consumer asking "can I execute this from the
    /// table?" wants this, not a re-derived rule.
    pub fn is_authoritative(self) -> bool {
        !matches!(self, SkillOrigin::Workspace)
    }

    /// Precedence among authoritative rows: `user` > `plugin` > `builtin`.
    ///
    /// One place answers "who wins this id", mirroring the loader's read-time
    /// order (`workspace > user > plugin > app`). A workspace row ranks lowest
    /// on purpose: it is an observation, never an authority.
    pub fn authority_rank(self) -> u8 {
        match self {
            SkillOrigin::Workspace => 0,
            SkillOrigin::Builtin => 1,
            SkillOrigin::Plugin => 2,
            SkillOrigin::User => 3,
        }
    }
}

impl Default for SkillOrigin {
    /// Rows written before the origin column existed predate the registry, and
    /// every package then came from a machine-wide root, so `user` is the truth
    /// rather than a guess.
    fn default() -> Self {
        SkillOrigin::User
    }
}

impl fmt::Display for SkillOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Package format a skill was loaded from.
///
/// Spelled in one case on the wire — `opencot` / `openclaw` — because the
/// desktop's own contract (`skill-registry-contract.ts`) and the packages that
/// produce these records (`@opencot/skills`) spell them that way. They used to
/// agree on nothing: this enum serialised `openCot` while every producer sent
/// `opencot`, so `skill.register` refused every record with
/// `unknown variant \`opencot\`` and the registry stayed empty — which made an
/// agent on `skills: auto` receive no skills at all. The camel-case spellings
/// are kept as aliases so a record written by an older build still parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillFormat {
    #[serde(alias = "openCot")]
    OpenCot,
    #[serde(alias = "openClaw")]
    OpenClaw,
}

/// How a skill's rendered body lands in the inner intent's prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillMode {
    /// The body is its own prompt; no inner intent is wrapped. Canonical default.
    Direct,
    /// Spawn a new agent loop; the body becomes the first user turn.
    Fork,
    /// Append the body to the current user turn.
    Inline,
    /// Accepted on the wire as a legacy alias for `Inline`; normalised on store.
    Embed,
}

impl SkillMode {
    pub fn canonical(self) -> Self {
        match self {
            SkillMode::Embed => SkillMode::Inline,
            other => other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SkillMode::Direct => "direct",
            SkillMode::Fork => "fork",
            SkillMode::Inline => "inline",
            SkillMode::Embed => "embed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "direct" => Some(SkillMode::Direct),
            "fork" => Some(SkillMode::Fork),
            "inline" => Some(SkillMode::Inline),
            "embed" => Some(SkillMode::Embed),
            _ => None,
        }
    }
}

/// Lifecycle of the install itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillInstallState {
    Installed,
    Installing,
    Disabled,
    Broken,
    NotInstalled,
}

impl SkillInstallState {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillInstallState::Installed => "installed",
            SkillInstallState::Installing => "installing",
            SkillInstallState::Disabled => "disabled",
            SkillInstallState::Broken => "broken",
            SkillInstallState::NotInstalled => "not_installed",
        }
    }
}

/// Verification outcome for the package bytes on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillIntegrity {
    /// Digest of the package payload as installed; empty when not computed.
    pub digest: String,
    pub state: SkillIntegrityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillIntegrityState {
    Verified,
    Unverified,
    Mismatch,
    Unreadable,
}

/// Health of an installed skill. Every value is a distinct, user-visible state;
/// a missing `meta.json` is not the same problem as an unreadable body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillHealth {
    pub status: SkillHealthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillHealthStatus {
    Ok,
    MissingMeta,
    UnreadableBody,
    Disabled,
    Corrupted,
}

/// Counts of the inert files a package ships, per kind. Sizes, never contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillResourceCounts {
    pub references: u32,
    pub scripts: u32,
    pub assets: u32,
}

/// Reference to the capability a skill bridges into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCapabilityRef {
    pub capability_id: String,
    pub version: String,
}

/// An installed skill package — metadata only.
///
/// There is no field here that can hold the body or a reference file's
/// contents: those load on trigger, exactly as an expert package's prompt does.
/// Adding one would be a design regression, not a new field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillPackageRecord {
    pub id: SkillId,
    pub display_name: String,
    /// One-line description, when the package shipped one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Short hint printed after the slash token, e.g. `" <diff or file>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// Alternate slash tokens resolving to this skill.
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source_format: SkillFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<SkillVersionId>,
    pub install_state: SkillInstallState,
    pub integrity: SkillIntegrity,
    pub health: SkillHealth,
    pub capability_ref: SkillCapabilityRef,
    /// Inner intent this skill bridges into; defaults to `agent` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// How the rendered body is spliced into the intent's prompt.
    pub mode: SkillMode,
    /// Tool names or patterns the author declared. Inert metadata — effective
    /// permissions are computed at run time, never taken from here.
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub denylist: Vec<String>,
    /// Inert file inventory, sizes only.
    #[serde(default)]
    pub resources: SkillResourceCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    /// Epoch millis of the install, when it came from an import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<i64>,
    /// Absolute directory the package lives in. Never a remote URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    /// Which root produced this package.
    #[serde(default)]
    pub origin: SkillOrigin,
    /// Which workspace, for a workspace-local row. Empty for the two
    /// machine-wide roots. See the module docs on why this is not optional.
    #[serde(default)]
    pub scope_key: String,
}

impl SkillPackageRecord {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("id", &self.id)?;
        require_text("displayName", &self.display_name)?;
        // Only a pinned version is pinnable. A skill with no version is normal
        // (the author never declared one) and is stored as `None`; a skill
        // carrying a *floating* one would make a snapshot that says "1.x"
        // resolve to whatever is newest.
        if let Some(version) = &self.version {
            if !version.as_str().trim().is_empty() && is_floating_version(version) {
                return Err(ProtocolError::invalid_request(
                    "version must be a concrete pin, never \"latest\"",
                ));
            }
        }
        if self.origin == SkillOrigin::Workspace && self.scope_key.trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "a workspace skill must name its workspace in scopeKey",
            ));
        }
        if self.origin != SkillOrigin::Workspace && !self.scope_key.trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "scopeKey is only meaningful for a workspace skill",
            ));
        }
        require_text("capabilityRef.capabilityId", &self.capability_ref.capability_id)?;
        require_text("capabilityRef.version", &self.capability_ref.version)?;
        Ok(())
    }
}

/// The **cold read** shape: catalog metadata, no body, no resource contents.
///
/// A separate type from [`SkillPackageRecord`] on purpose, and for the same
/// reason `ExpertCatalogEntry` is one: a listing must not pay for — or leak — a
/// skill body. The rule is structural. This type has no field that could hold
/// one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCatalogEntry {
    pub id: SkillId,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source_format: SkillFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<SkillVersionId>,
    pub install_state: SkillInstallState,
    pub health: SkillHealth,
    pub capability_ref: SkillCapabilityRef,
    pub mode: SkillMode,
    #[serde(default)]
    pub origin: SkillOrigin,
    #[serde(default)]
    pub scope_key: String,
}

impl SkillCatalogEntry {
    /// The one sanctioned projection from a full record to a cold read.
    pub fn from_record(record: &SkillPackageRecord) -> Self {
        Self {
            id: record.id.clone(),
            display_name: record.display_name.clone(),
            description: record.description.clone(),
            source_format: record.source_format,
            version: record.version.clone(),
            install_state: record.install_state,
            health: record.health.clone(),
            capability_ref: record.capability_ref.clone(),
            mode: record.mode.canonical(),
            origin: record.origin,
            scope_key: record.scope_key.clone(),
        }
    }

    /// True when this row decides what runs, as opposed to recording that a
    /// project overrides something. See [`SkillOrigin::is_authoritative`].
    pub fn is_authoritative(&self) -> bool {
        self.origin.is_authoritative()
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("id", &self.id)?;
        require_text("displayName", &self.display_name)?;
        require_text("capabilityRef.capabilityId", &self.capability_ref.capability_id)?;
        require_text("capabilityRef.version", &self.capability_ref.version)?;
        Ok(())
    }
}

fn is_floating_version(version: &SkillVersionId) -> bool {
    matches!(
        version.as_str().trim().to_ascii_lowercase().as_str(),
        "latest" | "newest" | "head" | "*"
    )
}

fn require_id(field: &str, value: &SkillId) -> ProtocolResult<()> {
    if value.as_str().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!("{field} must not be blank")));
    }
    Ok(())
}

fn require_text(field: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{field} must not be blank"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> SkillPackageRecord {
        SkillPackageRecord {
            id: SkillId::new("code-review"),
            display_name: "Code Review".into(),
            description: Some("Review a diff".into()),
            argument_hint: Some(" <diff>".into()),
            aliases: vec!["cr".into()],
            tags: vec!["review".into()],
            source_format: SkillFormat::OpenCot,
            version: Some(SkillVersionId::new("1.0.0")),
            install_state: SkillInstallState::Installed,
            integrity: SkillIntegrity {
                digest: "sha256:abc".into(),
                state: SkillIntegrityState::Verified,
                checked_at: Some(1_700_000_000_000),
                reason: None,
            },
            health: SkillHealth {
                status: SkillHealthStatus::Ok,
                detail: None,
                checked_at: None,
            },
            capability_ref: SkillCapabilityRef {
                capability_id: "code-review".into(),
                version: "1.0.0".into(),
            },
            intent: None,
            mode: SkillMode::Direct,
            allowed_tools: vec![],
            allowlist: vec![],
            denylist: vec![],
            resources: SkillResourceCounts::default(),
            author: None,
            homepage: None,
            compatibility: None,
            installed_at: Some(1_700_000_000_000),
            source_dir: Some("C:/skills/code-review".into()),
            origin: SkillOrigin::User,
            scope_key: String::new(),
        }
    }

    #[test]
    fn a_record_round_trips_and_defaults_its_origin() {
        let wire = serde_json::to_string(&record()).unwrap();
        assert!(wire.contains("\"origin\":\"user\""));
        assert_eq!(
            serde_json::from_str::<SkillPackageRecord>(&wire).unwrap(),
            record()
        );

        // A row written before the origin / scopeKey columns existed still
        // deserialises, and reads as machine-wide user-installed.
        let legacy = serde_json::json!({
            "id": "legacy",
            "displayName": "Legacy",
            "sourceFormat": "opencot",
            "installState": "installed",
            "integrity": { "digest": "", "state": "unverified" },
            "health": { "status": "ok" },
            "capabilityRef": { "capabilityId": "legacy", "version": "0" },
            "mode": "direct",
        });
        let parsed: SkillPackageRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.origin, SkillOrigin::User);
        assert!(parsed.scope_key.is_empty());
        parsed.validate().unwrap();
    }

    #[test]
    fn the_format_is_lowercase_on_the_wire_and_still_reads_the_old_spelling() {
        // The desktop has always sent `opencot`; this enum used to demand
        // `openCot`, which is why no skill ever reached the registry.
        assert_eq!(
            serde_json::to_string(&SkillFormat::OpenCot).unwrap(),
            "\"opencot\""
        );
        assert_eq!(
            serde_json::to_string(&SkillFormat::OpenClaw).unwrap(),
            "\"openclaw\""
        );
        // A row written by a build that spelled it the other way still parses.
        let legacy: SkillFormat = serde_json::from_str("\"openCot\"").unwrap();
        assert_eq!(legacy, SkillFormat::OpenCot);
        let legacy: SkillFormat = serde_json::from_str("\"openClaw\"").unwrap();
        assert_eq!(legacy, SkillFormat::OpenClaw);
    }

    #[test]
    fn a_workspace_row_must_name_its_workspace() {
        let mut workspace = record();
        workspace.origin = SkillOrigin::Workspace;
        // No scope key: the row would claim to be a workspace override without
        // saying which project, and nothing could ever tell two of them apart.
        let error = workspace
            .validate()
            .expect_err("a workspace row needs a scope key");
        assert!(error.to_string().contains("scopeKey"), "{error}");

        workspace.scope_key = "C:/work/repo".into();
        workspace.validate().unwrap();
    }

    #[test]
    fn a_scope_key_on_a_machine_wide_row_is_rejected() {
        let mut machine = record();
        machine.scope_key = "C:/work/repo".into();
        // The inverse: a `user` row carrying a workspace key would be a
        // workspace override hiding in the global table.
        let error = machine
            .validate()
            .expect_err("scopeKey must not appear on a machine-wide row");
        assert!(error.to_string().contains("only meaningful"), "{error}");
    }

    #[test]
    fn a_floating_version_is_refused_but_a_missing_one_is_fine() {
        let mut floating = record();
        floating.version = Some(SkillVersionId::new("latest"));
        assert!(floating.validate().is_err());

        // Skills frequently ship without a version; that is not drift.
        let mut unversioned = record();
        unversioned.version = None;
        unversioned.validate().unwrap();
    }

    #[test]
    fn the_cold_read_drops_the_body_facing_fields() {
        let entry = SkillCatalogEntry::from_record(&record());
        let wire = serde_json::to_string(&entry).unwrap();
        for leaked in ["integrity", "allowedTools", "sourceDir", "body", "allowlist"] {
            assert!(
                !wire.contains(leaked),
                "the cold read leaked `{leaked}`: {wire}"
            );
        }
        assert!(entry.is_authoritative());
    }

    #[test]
    fn a_workspace_cold_read_is_not_authoritative() {
        let mut workspace = record();
        workspace.origin = SkillOrigin::Workspace;
        workspace.scope_key = "C:/work/repo".into();
        let entry = SkillCatalogEntry::from_record(&workspace);
        // The point of carrying origin on the entry: a consumer can tell, from
        // the row alone, that this does not decide what runs.
        assert!(!entry.is_authoritative());
        assert_eq!(entry.scope_key, "C:/work/repo");
    }

    #[test]
    fn embed_normalises_to_inline() {
        assert_eq!(SkillMode::Embed.canonical(), SkillMode::Inline);
        assert_eq!(SkillMode::Fork.canonical(), SkillMode::Fork);
    }
}
