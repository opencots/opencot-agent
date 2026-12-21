// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Installed expert packages — the wire twin of
//! `apps/desktop/src/shared/expert-package-contract.ts`.
//!
//! An expert package is a versioned, installable, uninstallable *capability
//! bundle*. That is the whole of its identity and it is deliberately narrow:
//!
//!   - Installing an expert package does NOT create a long-lived session.
//!   - Installing an expert package does NOT create an agent.
//!
//! The two rules above are enforced by [`ExpertImportResult::validate`], not by
//! a comment: an import result that claims otherwise is rejected before it can
//! reach persistence.
//!
//! Casing follows the TypeScript contract exactly (it is the source of truth):
//! structs are `camelCase`; enum variants use per-variant `rename` whenever the
//! wire string is not plain `snake_case` (`douchat-agent`). The pattern is
//! copied from `permissions.rs` (structs `camelCase`, enums `snake_case`) and
//! `events.rs` (explicit per-variant rename for non-snake wire strings).

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{ExpertId, ExpertVersionId},
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Which import format a package was parsed from.
///
/// Mirrors `ExpertPackageSourceFormat`. `douchat-agent` keeps its dash because
/// the TS union spells it that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExpertSourceFormat {
    #[serde(rename = "opencot")]
    OpenCot,
    #[serde(rename = "skillhub")]
    SkillHub,
    #[serde(rename = "douchat-agent")]
    DouchatAgent,
}

impl ExpertSourceFormat {
    /// Every supported import format, in detection order.
    pub const ALL: [Self; 3] = [Self::OpenCot, Self::SkillHub, Self::DouchatAgent];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenCot => "opencot",
            Self::SkillHub => "skillhub",
            Self::DouchatAgent => "douchat-agent",
        }
    }
}

/// Lifecycle of the install itself.
///
/// `NotInstalled` is a real, renderable state: the catalog may describe a
/// package the user has not installed yet, and that state must never collapse
/// into "unavailable" — a missing dependency is a different problem from a
/// broken one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpertInstallState {
    Installed,
    Installing,
    Disabled,
    Broken,
    NotInstalled,
}

/// Verification outcome for the package bytes on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpertIntegrityState {
    Verified,
    Unverified,
    Mismatch,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertIntegrity {
    /// Digest of the package payload as installed; empty when not yet computed.
    pub digest: String,
    pub state: ExpertIntegrityState,
    /// Epoch millis of the last verification pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Health of an installed package.
///
/// Every value stays a distinct, user-visible state: a broken manifest is not
/// the same problem as a missing dependency, and the UI must not merge them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpertHealthStatus {
    Ok,
    MissingDependency,
    UnreadableManifest,
    Disabled,
    Corrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertHealth {
    pub status: ExpertHealthStatus,
    /// Free-form detail, e.g. the missing dependency name. Never required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
}

/// Reference to the loaded capability produced by this package. A reference,
/// not an embedded copy: the capability body is owned by the expert runtime,
/// and the version here is the version resolved at install time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertCapabilityRef {
    pub capability_id: String,
    pub version: String,
}

impl ExpertCapabilityRef {
    pub fn validate(&self) -> ProtocolResult<()> {
        crate::experts::require_text("capabilityRef.capabilityId", &self.capability_id)?;
        crate::experts::require_text("capabilityRef.version", &self.version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertSkillRef {
    pub skill_id: String,
    /// Path of the skill root relative to the package directory, when not default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
}

impl ExpertSkillRef {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("skillRefs[].skillId", &self.skill_id)
    }
}

/// One entry of the package's declared tool surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpertToolPermissionEffect {
    Allow,
    Deny,
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertToolPermission {
    pub tool_name: String,
    pub effect: ExpertToolPermissionEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ExpertToolPermission {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("toolPermissions[].toolName", &self.tool_name)
    }
}

/// License families an imported package can declare.
///
/// Mirrors `ExpertLicenseFamily` in `@opencot/experts`. This project ships
/// `LGPL-3.0-or-later` (see `AGENTS.md` §4); an imported package is not
/// vendored, so the finding is *recorded* rather than gated — but an
/// incompatible license stays visible instead of being swallowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpertLicenseFamily {
    #[serde(rename = "gpl-3.0")]
    Gpl30,
    #[serde(rename = "lgpl-3.0")]
    Lgpl30,
    #[serde(rename = "agpl-3.0")]
    Agpl30,
    Mit,
    #[serde(rename = "apache-2.0")]
    Apache20,
    Bsd,
    Isc,
    Unknown,
}

/// Whether a package row describes a bundled (app-shipped) package or a
/// user-installed one. Serialized as `"builtin"` / `"user"`.
///
/// Desktop 决定 origin（按扫描根目录区分），Rust 只存储与守卫：
/// user 包可覆盖同 id 的 builtin 行（投影），反向拒绝；builtin 行
/// 在运行时不允许 unregister（只有启动对账允许清理）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExpertOrigin {
    Builtin,
    User,
}

impl ExpertOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            ExpertOrigin::Builtin => "builtin",
            ExpertOrigin::User => "user",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "builtin" => Some(ExpertOrigin::Builtin),
            "user" => Some(ExpertOrigin::User),
            _ => None,
        }
    }
}

impl Default for ExpertOrigin {
    fn default() -> Self {
        ExpertOrigin::User
    }
}

impl fmt::Display for ExpertOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Relationship of an imported package's license to this project's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpertLicenseCompatibility {
    Compatible,
    Incompatible,
    Undetermined,
}

/// License identity of an installed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertLicense {
    pub family: ExpertLicenseFamily,
    /// Canonical SPDX id; unset when the shipped text cannot determine one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spdx_id: Option<String>,
    /// True when the shipped text cannot pin the `-only` / `-or-later` variant.
    pub variant_undetermined: bool,
    /// License file location relative to the package root.
    pub file_relative_path: String,
    pub size_bytes: u64,
    pub compatibility_with_project: ExpertLicenseCompatibility,
    pub note: String,
}

impl ExpertLicense {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_text("license.fileRelativePath", &self.file_relative_path)
    }
}

/// An installed expert package.
///
/// Deliberately has no session id and no agent id: those are separate
/// entities with separate lifecycles (see `crate::agents`). If a future
/// change wants to put either on this record, the design has drifted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertPackageRecord {
    pub id: ExpertId,
    pub display_name: String,
    /// Which import format this package was parsed from.
    pub source_format: ExpertSourceFormat,
    /// Version of the installed package. Pin this in session/crew snapshots.
    pub version: ExpertVersionId,
    pub install_state: ExpertInstallState,
    pub integrity: ExpertIntegrity,
    pub health: ExpertHealth,
    pub capability_ref: ExpertCapabilityRef,
    /// Short human-readable persona blurb; the prompt body is not inlined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_summary: Option<String>,
    pub skill_refs: Vec<ExpertSkillRef>,
    pub tool_permissions: Vec<ExpertToolPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<i64>,
    /// Local directory the package was unpacked into. Never a remote URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    /// Whether this package ships with the app or was user-installed.
    #[serde(default)]
    pub origin: ExpertOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<ExpertLicense>,
}

impl ExpertPackageRecord {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("id", &self.id)?;
        require_text("displayName", &self.display_name)?;
        if !self.version.is_valid_pin() {
            return Err(ProtocolError::invalid_request(
                "version must be a concrete pin, never \"latest\"",
            ));
        }
        self.capability_ref.validate()?;
        for skill in &self.skill_refs {
            skill.validate()?;
        }
        for permission in &self.tool_permissions {
            permission.validate()?;
        }
        if let Some(license) = &self.license {
            license.validate()?;
        }
        Ok(())
    }
}

/// The **cold read** shape: catalog metadata, no capability body.
///
/// This is a separate type from [`ExpertPackageRecord`] on purpose. A cold
/// catalog read lists what is installed *without* paying for (or leaking) the
/// system prompt or skill bodies — those are loaded on first execution, by
/// [`crate::crews`]'s run snapshot, never by a listing call.
///
/// The rule is structural: this struct has no field that can hold a prompt or a
/// skill body. Adding one would be a design regression, not a new field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertCatalogEntry {
    pub id: ExpertId,
    pub display_name: String,
    pub source_format: ExpertSourceFormat,
    pub version: ExpertVersionId,
    pub install_state: ExpertInstallState,
    pub health: ExpertHealth,
    pub capability_ref: ExpertCapabilityRef,
    /// Skill *ids* only. The bodies stay on disk until the package executes.
    pub skill_refs: Vec<ExpertSkillRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_summary: Option<String>,
    #[serde(default)]
    pub origin: ExpertOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<ExpertLicense>,
}

impl ExpertCatalogEntry {
    /// The one sanctioned projection from a full record to a cold read.
    pub fn from_record(record: &ExpertPackageRecord) -> Self {
        Self {
            id: record.id.clone(),
            display_name: record.display_name.clone(),
            source_format: record.source_format,
            version: record.version.clone(),
            install_state: record.install_state,
            health: record.health.clone(),
            capability_ref: record.capability_ref.clone(),
            skill_refs: record.skill_refs.clone(),
            persona_summary: record.persona_summary.clone(),
            origin: record.origin,
            license: record.license.clone(),
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("id", &self.id)?;
        require_text("displayName", &self.display_name)?;
        if !self.version.is_valid_pin() {
            return Err(ProtocolError::invalid_request(
                "version must be a concrete pin, never \"latest\"",
            ));
        }
        self.capability_ref.validate()?;
        for skill in &self.skill_refs {
            skill.validate()?;
        }
        if let Some(license) = &self.license {
            license.validate()?;
        }
        Ok(())
    }
}

pub(crate) fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

pub(crate) fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    require_id(name, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> ExpertPackageRecord {
        ExpertPackageRecord {
            id: ExpertId::new("pkg.ppt-master"),
            display_name: "PPT 大师".into(),
            source_format: ExpertSourceFormat::DouchatAgent,
            version: ExpertVersionId::new("1.2.0"),
            install_state: ExpertInstallState::Installed,
            integrity: ExpertIntegrity {
                digest: "sha256:abc".into(),
                state: ExpertIntegrityState::Verified,
                checked_at: Some(1_700_000_000_000),
                reason: None,
            },
            health: ExpertHealth {
                status: ExpertHealthStatus::Ok,
                detail: None,
                checked_at: Some(1_700_000_000_000),
            },
            capability_ref: ExpertCapabilityRef {
                capability_id: "cap.ppt-master".into(),
                version: "1.2.0".into(),
            },
            persona_summary: Some("Deck authoring expert".into()),
            skill_refs: vec![ExpertSkillRef {
                skill_id: "ppt-deck".into(),
                relative_path: Some("skills/ppt-deck".into()),
            }],
            tool_permissions: vec![ExpertToolPermission {
                tool_name: "fs.write".into(),
                effect: ExpertToolPermissionEffect::Ask,
                reason: Some("writes into the run workspace".into()),
            }],
            installed_at: Some(1_700_000_000_000),
            source_dir: Some("C:/opencot/experts/ppt-master".into()),
            origin: ExpertOrigin::User,
            license: None,
        }
    }

    #[test]
    fn source_format_keeps_the_douchat_dash() {
        assert_eq!(
            serde_json::to_string(&ExpertSourceFormat::DouchatAgent).unwrap(),
            "\"douchat-agent\""
        );
        assert_eq!(
            serde_json::to_string(&ExpertSourceFormat::SkillHub).unwrap(),
            "\"skillhub\""
        );
    }

    #[test]
    fn health_states_stay_distinct() {
        let states = [
            ExpertHealthStatus::Ok,
            ExpertHealthStatus::MissingDependency,
            ExpertHealthStatus::UnreadableManifest,
            ExpertHealthStatus::Disabled,
            ExpertHealthStatus::Corrupted,
        ];
        for state in states {
            let wire = serde_json::to_string(&state).unwrap();
            let back: ExpertHealthStatus = serde_json::from_str(&wire).unwrap();
            assert_eq!(state, back);
        }
        assert_eq!(
            serde_json::to_string(&ExpertHealthStatus::MissingDependency).unwrap(),
            "\"missing_dependency\""
        );
    }

    #[test]
    fn catalog_entry_carries_no_capability_body() {
        let entry = ExpertCatalogEntry::from_record(&record());
        let json = serde_json::to_string(&entry).unwrap();
        for forbidden in [
            "systemPrompt",
            "instructions",
            "skillBody",
            "prompt",
            "body",
            "sourceDir",
        ] {
            assert!(
                !json.contains(forbidden),
                "cold catalog read must not carry {forbidden}: {json}"
            );
        }
        assert!(json.contains("capabilityRef"));
        assert!(json.contains("skillRefs"));
    }

    #[test]
    fn floating_versions_are_not_pins() {
        for floating in ["latest", "LATEST", "newest", "head", "*"] {
            let version = ExpertVersionId::new(floating);
            assert!(version.is_floating(), "{floating} must not be a pin");
            assert!(!version.is_valid_pin());
        }
        assert!(ExpertVersionId::new("1.2.0").is_valid_pin());
    }
}
