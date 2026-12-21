// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Installed plugin packages — the wire twin of the record the desktop
//! registers with host-core.
//!
//! Like `skills.rs` and `experts.rs`, this module is the *shape* half of a
//! matched set: the desktop fills it, host-core stores and guards it, the CLI
//! and the library UI read it back. Keeping all three in the protocol crate is
//! what makes "the registry is the catalog" checkable instead of aspirational.
//!
//! ## Where plugins differ from skills, and why that is not a shortcut
//!
//! Skills needed a three-value [`crate::skills::SkillOrigin`] plus a
//! `scopeKey`, because a workspace directory can shadow a machine-wide install
//! and both exist on disk at once. Plugins have no workspace root and no
//! shadowing, so copying that machinery here would be inventing a problem.
//!
//! What plugins *do* have is a real and currently-unrecorded distinction: some
//! installs are ours to manage and some are merely **observed**. An adapter
//! that owns a plugin's lifecycle elsewhere — the DSH/Cordis and VS Code
//! compatibility surfaces, and whatever a native adapter claims later — has its
//! own install path, its own upgrade cadence and its own trust story. The
//! desktop already half-modelled this as an in-memory
//! `externalLifecycleOwners: Set<string>` that nothing ever populated, so
//! `isExternallyManaged` silently answered `false` for every plugin. That set
//! is what [`PluginOrigin::External`] makes durable.
//!
//! ## The guard is structural from day one
//!
//! [`PluginOrigin::is_authoritative`] and [`PluginOrigin::is_removable`] are the
//! only places that answer "may the app change this row's lifecycle". A
//! `bundled` origin is accepted today even though no bundled plugin ships yet:
//! `.cot` install packages are on the roadmap, and a remove guard added after
//! the first bundled plugin exists is a guard that has already shipped broken
//! once. A row can carry the origin before anything produces it.
//!
//! ## Deliberately absent: `.cot` as a *format*
//!
//! [`PluginFormat`] lists only the dialects the host can actually read. Adding
//! a `Cot` variant ahead of the loader would make `plugin.package.register`
//! *accept* a package that no code path can materialise on disk — a row that
//! claims an install nobody performed. The format lands here, in the same
//! commit as the loader that reads it.

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::PluginId,
    permissions::TrustLevel,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Who owns a plugin's lifecycle.
///
/// The value decides three separate things, and keeping them separate is the
/// point: a row can be installed, not ours to remove, and not ours to report
/// as the machine's catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginOrigin {
    /// Installed under this app's user data by our own installer.
    User,
    /// Ships with the application (reserved for `.cot` bundles). Protected:
    /// an upgrade replaces these, the user does not uninstall them.
    Bundled,
    /// Discovered, but installed and versioned by something else — a
    /// compatibility adapter such as the DSH/Cordis or VS Code surfaces. We
    /// record that it exists; we do not manage it.
    External,
}

impl PluginOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bundled => "bundled",
            Self::External => "external",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "bundled" => Some(Self::Bundled),
            "external" => Some(Self::External),
            _ => None,
        }
    }

    /// Does this row state a fact about *this machine's* plugin catalog?
    ///
    /// `false` for [`Self::External`]: asking "what plugins are installed here"
    /// must not be answered with a package another adapter owns, because
    /// uninstalling or upgrading it is not an operation this app performs. The
    /// catalog listing filters on this.
    pub fn is_authoritative(self) -> bool {
        matches!(self, Self::User | Self::Bundled)
    }

    /// May the app delete this row and its files?
    ///
    /// Narrower than [`Self::is_authoritative`]: a bundled plugin is real and
    /// belongs in the catalog, but removing it is the updater's job, not the
    /// user's. Only a user install is removable.
    pub fn is_removable(self) -> bool {
        matches!(self, Self::User)
    }
}

impl Default for PluginOrigin {
    fn default() -> Self {
        // A pre-existing row predates the origin column. It was certainly
        // written by our own installer, so `User` is the honest default and
        // keeps every old row removable.
        Self::User
    }
}

impl fmt::Display for PluginOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A package layout the host can read off disk.
///
/// Adding a variant is a promise that a loader exists for it. `.cot` is
/// deliberately absent; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginFormat {
    /// `plugin.json` at the package root, MCP servers referenced by path.
    AgentPlugins,
    /// `.claude-plugin/plugin.json`, the Claude Code dialect, including its
    /// `hooks.json` and `${CLAUDE_PLUGIN_ROOT}` variable spellings.
    ClaudeCode,
    /// `.codex-plugin/plugin.json`, the Codex dialect. Skills live under
    /// `skills/<id>/SKILL.md`; hooks and MCP servers are inline in the manifest.
    Codex,
}

impl PluginFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentPlugins => "agent-plugins",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "agent-plugins" => Some(Self::AgentPlugins),
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

impl fmt::Display for PluginFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How far along an install is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginStatus {
    Installed,
    Enabled,
    Disabled,
    /// Installed and readable, but something about it does not work — a
    /// missing MCP server file, a hook that will not spawn. Distinct from
    /// [`Self::Failed`] on purpose: degraded is still usable, failed is not.
    Degraded,
    /// Could not be read at all.
    Failed,
}

impl PluginStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "installed" => Some(Self::Installed),
            "enabled" => Some(Self::Enabled),
            "disabled" => Some(Self::Disabled),
            "degraded" => Some(Self::Degraded),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// The app's verdict on a plugin's provenance.
///
/// This is *exactly* [`TrustLevel`] plus one value, and the type says so
/// rather than a comment: the four graded levels are a `TrustLevel` and cannot
/// be spelled any other way, so adding a level upstream cannot leave this
/// enum quietly behind.
///
/// `Unknown` is deliberately not a `TrustLevel` — it is the absence of one,
/// which is a different statement. A plugin nobody has judged is not the same
/// as a plugin judged `Untrusted`, and `PluginManager.enable` treats both the
/// same way (refuse), but the UI must be able to tell them apart: the first
/// needs a decision from the user, the second needs a retraction.
///
/// `unknown` is also a wall, not a formality — a hook does not fire and a tool
/// contribution is not authorized.
///
/// ## Wire shape
///
/// A bare string — `"unknown" | "development" | "workspace" | "trusted" |
/// "untrusted"` — not serde's default externally-tagged `{"level": …}`. The
/// registry's other columns are plain strings and this one is read and written
/// by the desktop store, which stores a string; an object would make the
/// column's type depend on which producer wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginTrust {
    /// Never judged. The absence of a [`TrustLevel`], not a low one.
    Unknown,
    /// One of the four graded levels, verbatim.
    Level(TrustLevel),
}

impl Serialize for PluginTrust {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PluginTrust {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "unknown plugin trust level {raw:?}; expected one of unknown, development, workspace, trusted, untrusted"
            ))
        })
    }
}

impl PluginTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Level(level) => level.as_str(),
        }
    }

    /// Strict parse: accepts only the five values this type can represent.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "unknown" => Some(Self::Unknown),
            other => TrustLevel::parse(other).map(Self::Level),
        }
    }

    /// Parse a value written by the pre-registry JSON store.
    ///
    /// The desktop store spells its trust as `unknown | trusted | rejected`
    /// (`plugins/types.ts`), which is a *different* vocabulary from
    /// [`TrustLevel`]. This is the one place the two are reconciled, and the
    /// reconciliation is lossy in one direction: `rejected` becomes
    /// [`TrustLevel::Untrusted`], so "the user actively refused this" and "we
    /// never established trust" land on the same level once they are in the
    /// registry.
    ///
    /// That loss is a real cost and it is not a reason to keep two
    /// vocabularies in one column. P7 migrates the JSON store's remaining
    /// fields and can then drop this function; until it does, refusing the
    /// value outright would break the mirror sync for every rejected plugin.
    pub fn from_legacy(raw: &str) -> Option<Self> {
        match raw {
            "unknown" => Some(Self::Unknown),
            "rejected" => Some(Self::Level(TrustLevel::Untrusted)),
            other => Self::parse(other),
        }
    }

    /// The graded level, or `None` when this is `Unknown`.
    pub fn level(self) -> Option<TrustLevel> {
        match self {
            Self::Unknown => None,
            Self::Level(level) => Some(level),
        }
    }

    /// Has the user granted enough trust for this plugin to run?
    ///
    /// Coarse on purpose: it answers "may a hook fire", not "may this tool
    /// write". Per-capability authorization is
    /// `TrustPolicy::allows` against the plugin's declared level, and conflating
    /// the two here would let a `development`-level plugin pass a check meant
    /// for `trusted`.
    pub fn is_granted(self) -> bool {
        matches!(self.level(), Some(TrustLevel::Trusted))
    }
}

impl Default for PluginTrust {
    fn default() -> Self {
        Self::Unknown
    }
}

impl fmt::Display for PluginTrust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a package came from.
///
/// Kept as a tagged JSON value rather than a Rust enum on purpose: the dialect
/// sets are genuinely open — a local directory, a marketplace URL, a remote MCP
/// registry entry — and the registry's job is to store what it was told, not to
/// re-decide whether the source is legal. Path containment is enforced at
/// registration time by the `allowedRoots` gate, not by the shape of this value.
pub type PluginSource = serde_json::Value;

/// A capability a plugin asked for, and whether the user granted it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPermissionGrant {
    pub capability: String,
    /// `workspace` / `session` / `global`, when the plugin narrowed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The plugin's own justification, shown verbatim in the consent dialog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Always explicit. There is no "grant by default when unspecified": an
    /// absent entry is a denial, and `granted: false` is how that is written
    /// down.
    pub granted: bool,
}

/// A piece of behaviour a plugin contributes: an MCP server, a skill directory,
/// a lifecycle hook, a contributed extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginComponentRef {
    pub id: String,
    pub kind: String,
    pub enabled: bool,
    /// Path relative to the install directory. Never absolute, never `..`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

/// An installed plugin package — the registration record.
///
/// This is the **authoritative** description of one install. It deliberately
/// carries no plugin code, no manifest body and no MCP server spec: those load
/// when the plugin is enabled. What it does carry is the identity
/// ([`Self::plugin_id`]), the bytes' location ([`Self::install_dir`]), and
/// enough provenance ([`Self::origin`], [`Self::source`]) for the host to decide
/// whether it is allowed to touch that location at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPackageRecord {
    pub plugin_id: PluginId,
    pub name: String,
    /// Pin, not a range. A registry row that says `^1.2` cannot be resolved
    /// against a directory named after a concrete version.
    pub version: String,
    pub format: PluginFormat,
    pub origin: PluginOrigin,
    pub source: PluginSource,
    /// Absolute path of the installed tree, inside a registered root. Host-core
    /// re-derives the legal location from policy and refuses a path that
    /// escapes it; this field records where the installer actually put things.
    pub install_dir: String,
    /// The user's configuration, opaque to the host.
    #[serde(default)]
    pub config: serde_json::Value,
    pub permissions: Vec<PluginPermissionGrant>,
    pub components: Vec<PluginComponentRef>,
    pub trust: PluginTrust,
    pub status: PluginStatus,
    pub enabled: bool,
    /// Monotonic per plugin. Bumped when the package is replaced or disabled,
    /// so a tool contribution minted against an older generation can be
    /// rejected rather than silently outliving its plugin.
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl PluginPackageRecord {
    /// Reject a row that could not describe a real install.
    ///
    /// The checks exist because each one, unchecked, produces a state the rest
    /// of the system would have to guess about: a blank id cannot be deleted,
    /// a floating version makes a snapshot unresolvable, an `enabled` row
    /// marked untrusted claims a consent that never happened, and a component
    /// entry pointing outside the package is a path escape that only a later
    /// read would discover.
    pub fn validate(&self) -> ProtocolResult<()> {
        if self.plugin_id.as_str().trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "pluginId must not be blank",
            ));
        }
        require_text("name", &self.name)?;
        require_text("version", &self.version)?;
        if is_floating_version(&self.version) {
            return Err(ProtocolError::invalid_request(
                "version must be a concrete pin, never \"latest\"",
            ));
        }
        require_text("installDir", &self.install_dir)?;
        if self.generation == 0 {
            return Err(ProtocolError::invalid_request(
                "generation starts at 1; zero has no meaning and would pass a fence",
            ));
        }
        if self.enabled && !self.trust.is_granted() {
            return Err(ProtocolError::invalid_request(
                "an enabled plugin must be trusted — enable is the grant, and trust is its precondition",
            ));
        }
        if self.status == PluginStatus::Enabled && !self.enabled {
            return Err(ProtocolError::invalid_request(
                "status \"enabled\" contradicts enabled=false",
            ));
        }
        for component in &self.components {
            require_text("components[].id", &component.id)?;
            require_text("components[].kind", &component.kind)?;
            if let Some(entry) = &component.entry {
                validate_relative_entry(entry)?;
            }
        }
        for permission in &self.permissions {
            require_text("permissions[].capability", &permission.capability)?;
        }
        Ok(())
    }
}

/// The **cold read** shape: catalog metadata only.
///
/// A separate type from [`PluginPackageRecord`], for the same reason
/// `SkillCatalogEntry` and `ExpertCatalogEntry` are: a listing must not pay for
/// — or leak — what a plugin contains. This type has no field that could hold
/// a manifest, a hook body, or an MCP server spec, so the omission cannot be
/// undone by a future field addition without it being visible here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCatalogEntry {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub format: PluginFormat,
    pub origin: PluginOrigin,
    pub status: PluginStatus,
    pub trust: PluginTrust,
    pub enabled: bool,
    /// Counts only. A catalog row is not a file listing.
    pub component_counts: PluginComponentCounts,
    pub installed_at: i64,
    pub updated_at: i64,
}

/// How many components of each kind a package contributes. Sizes, never names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginComponentCounts {
    pub mcp: u32,
    pub skill: u32,
    pub hook: u32,
    pub extension: u32,
}

impl PluginCatalogEntry {
    /// The one place a catalog row is built.
    ///
    /// Callers cannot hand-assemble an entry, so a field cannot be "forgotten"
    /// in one place and set in another.
    pub fn from_record(record: &PluginPackageRecord, now: i64) -> Self {
        let mut counts = PluginComponentCounts::default();
        for component in &record.components {
            match component.kind.as_str() {
                "mcp" => counts.mcp += 1,
                "skill" => counts.skill += 1,
                "hook" => counts.hook += 1,
                "extension" => counts.extension += 1,
                // An unknown kind still counts as something. Silently dropping
                // it would make a new component type look like a smaller
                // package, which is a lie the UI cannot detect.
                _ => {}
            }
        }
        Self {
            plugin_id: record.plugin_id.as_str().to_string(),
            name: record.name.clone(),
            version: record.version.clone(),
            format: record.format,
            origin: record.origin,
            status: record.status,
            trust: record.trust,
            enabled: record.enabled,
            component_counts: counts,
            installed_at: now,
            updated_at: now,
        }
    }

    /// Whether this row states a fact about *this machine's* catalog.
    ///
    /// The single definition of the boundary. `list` filters on it, and so
    /// does any consumer deciding what the user can remove.
    pub fn is_authoritative(&self) -> bool {
        self.origin.is_authoritative()
    }
}

fn is_floating_version(version: &str) -> bool {
    matches!(
        version.trim().to_ascii_lowercase().as_str(),
        "latest" | "newest" | "head" | "*"
    )
}

fn require_text(field: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{field} must not be blank"
        )));
    }
    Ok(())
}

/// A component entry is a path *inside* the package. Anything that could climb
/// out of it is refused at registration, because the only alternative is
/// discovering it when a hook executes.
fn validate_relative_entry(entry: &str) -> ProtocolResult<()> {
    let normalized = entry.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.contains('\0')
        || normalized
            .split('/')
            .any(|segment| segment == "..")
    {
        return Err(ProtocolError::invalid_request(format!(
            "components[].entry must stay inside the package: {entry}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> PluginPackageRecord {
        PluginPackageRecord {
            plugin_id: PluginId::new("demo"),
            name: "Demo".into(),
            version: "1.2.0".into(),
            format: PluginFormat::AgentPlugins,
            origin: PluginOrigin::User,
            source: serde_json::json!({ "kind": "local", "path": "/tmp/demo.zip" }),
            install_dir: "C:/opencot/plugins/demo/1.2.0".into(),
            config: serde_json::json!({}),
            permissions: vec![],
            components: vec![],
            trust: PluginTrust::Unknown,
            status: PluginStatus::Installed,
            enabled: false,
            generation: 1,
            last_error: None,
        }
    }

    #[test]
    fn a_record_round_trips_and_defaults_its_origin_to_user() {
        let value = serde_json::to_value(&record()).unwrap();
        assert_eq!(value["origin"], serde_json::json!("user"));
        let back: PluginPackageRecord = serde_json::from_value(value).unwrap();
        assert_eq!(back.origin, PluginOrigin::User);
        assert_eq!(back.plugin_id.as_str(), "demo");
    }

    #[test]
    fn only_a_user_install_is_removable_but_bundled_is_still_authoritative() {
        assert!(PluginOrigin::User.is_removable());
        assert!(PluginOrigin::User.is_authoritative());
        // The distinction that matters: a bundled plugin belongs in the
        // catalog, it just is not the user's to delete.
        assert!(!PluginOrigin::Bundled.is_removable());
        assert!(PluginOrigin::Bundled.is_authoritative());
        assert!(!PluginOrigin::External.is_removable());
        assert!(!PluginOrigin::External.is_authoritative());
    }

    #[test]
    fn an_unknown_origin_is_refused_rather_than_defaulted() {
        assert!(PluginOrigin::parse("external-ish").is_none());
        assert_eq!(PluginOrigin::parse("bundled"), Some(PluginOrigin::Bundled));
    }

    #[test]
    fn an_enabled_but_untrusted_row_is_rejected() {
        let mut row = record();
        row.enabled = true;
        row.status = PluginStatus::Enabled;
        assert!(row.validate().is_err());
        row.trust = PluginTrust::Level(TrustLevel::Trusted);
        assert!(row.validate().is_ok());
    }

    #[test]
    fn a_status_that_contradicts_the_flag_is_rejected() {
        let mut row = record();
        row.status = PluginStatus::Enabled;
        assert!(row.validate().is_err());
    }

    #[test]
    fn generation_zero_is_refused() {
        let mut row = record();
        row.generation = 0;
        assert!(row.validate().is_err());
        row.generation = 1;
        assert!(row.validate().is_ok());
    }

    #[test]
    fn a_floating_version_is_refused() {
        let mut row = record();
        row.version = "latest".into();
        assert!(row.validate().is_err());
        row.version = "1.2.0".into();
        assert!(row.validate().is_ok());
    }

    #[test]
    fn a_component_entry_cannot_climb_out_of_the_package() {
        for entry in ["../evil", "a/../../evil", "/etc/passwd", "a\\..\\..\\evil"] {
            let mut row = record();
            row.components = vec![PluginComponentRef {
                id: "mcp".into(),
                kind: "mcp".into(),
                enabled: true,
                entry: Some(entry.into()),
            }];
            assert!(row.validate().is_err(), "entry {entry} should be refused");
        }
        let mut row = record();
        row.components = vec![PluginComponentRef {
            id: "mcp".into(),
            kind: "mcp".into(),
            enabled: true,
            entry: Some("mcp.json".into()),
        }];
        assert!(row.validate().is_ok());
    }

    #[test]
    fn the_cold_read_carries_no_manifest_or_install_path() {
        let mut row = record();
        row.source = serde_json::json!({ "kind": "local", "path": "C:/secret/path" });
        let entry = PluginCatalogEntry::from_record(&row, 1_700_000_000_000);
        let value = serde_json::to_value(&entry).unwrap();
        let object = value.as_object().unwrap();
        for banned in ["source", "manifest", "installDir", "dataPath", "config", "lastError"] {
            assert!(
                !object.contains_key(banned),
                "a cold read must not carry {banned}"
            );
        }
    }

    #[test]
    fn an_external_row_is_visible_but_not_authoritative() {
        let mut row = record();
        row.origin = PluginOrigin::External;
        let entry = PluginCatalogEntry::from_record(&row, 0);
        assert!(!entry.is_authoritative());
        row.origin = PluginOrigin::Bundled;
        assert!(PluginCatalogEntry::from_record(&row, 0).is_authoritative());
    }

    #[test]
    fn component_counts_keep_every_kind_visible() {
        let mut row = record();
        row.components = vec![
            PluginComponentRef { id: "a".into(), kind: "mcp".into(), enabled: true, entry: None },
            PluginComponentRef { id: "b".into(), kind: "hook".into(), enabled: true, entry: None },
            // A kind the host does not know yet. It is not counted, but it
            // also does not make the package look smaller than it is.
            PluginComponentRef { id: "c".into(), kind: "widget".into(), enabled: true, entry: None },
        ];
        let counts = PluginCatalogEntry::from_record(&row, 0).component_counts;
        assert_eq!((counts.mcp, counts.hook, counts.skill, counts.extension), (1, 1, 0, 0));
    }

    #[test]
    fn the_format_accept_list_only_names_dialects_with_a_loader() {
        assert_eq!(
            PluginFormat::parse("agent-plugins"),
            Some(PluginFormat::AgentPlugins)
        );
        assert_eq!(
            PluginFormat::parse("claude-code"),
            Some(PluginFormat::ClaudeCode)
        );
        // `.cot` is deliberately not accepted until a loader exists.
        assert!(PluginFormat::parse("cot").is_none());
    }

    #[test]
    fn trust_is_exactly_the_four_trust_levels_plus_unknown() {
        // The whole point of the type: the graded levels are a `TrustLevel`,
        // so this list cannot fall behind the enum it wraps.
        for level in TrustLevel::ALL {
            let trust = PluginTrust::Level(level);
            assert_eq!(PluginTrust::parse(trust.as_str()), Some(trust));
            assert_eq!(trust.level(), Some(level));
        }
        assert_eq!(PluginTrust::parse("unknown"), Some(PluginTrust::Unknown));
        assert_eq!(PluginTrust::Unknown.level(), None);
        // `rejected` belonged to the old JSON-store vocabulary. It is still
        // *readable* through `from_legacy`, but it is not a value this type can
        // represent, so a strict parse must refuse it.
        assert!(PluginTrust::parse("rejected").is_none());
        assert_eq!(
            PluginTrust::from_legacy("rejected"),
            Some(PluginTrust::Level(TrustLevel::Untrusted))
        );
    }

    #[test]
    fn the_trust_spelling_is_the_one_serde_emits() {
        // `PluginTrust::as_str` is hand-written, serde's rename_all is not.
        // If one changed without the other the wire would silently split, so
        // pin them against each other rather than against a literal.
        for level in TrustLevel::ALL {
            let via_serde = serde_json::to_value(level).unwrap();
            assert_eq!(via_serde, serde_json::json!(level.as_str()));
        }
        assert_eq!(
            serde_json::to_value(PluginTrust::Unknown).unwrap(),
            serde_json::json!("unknown")
        );
        let round: PluginTrust =
            serde_json::from_value(serde_json::json!("workspace")).unwrap();
        assert_eq!(round, PluginTrust::Level(TrustLevel::Workspace));
    }

    #[test]
    fn only_trusted_is_granted_and_unknown_is_not_untrusted() {
        assert!(PluginTrust::Level(TrustLevel::Trusted).is_granted());
        for other in [
            PluginTrust::Unknown,
            PluginTrust::Level(TrustLevel::Development),
            PluginTrust::Level(TrustLevel::Workspace),
            PluginTrust::Level(TrustLevel::Untrusted),
        ] {
            assert!(!other.is_granted(), "{other} must not be treated as granted");
        }
        // The distinction the UI needs: "never judged" is not "judged negative".
        assert_ne!(PluginTrust::Unknown, PluginTrust::Level(TrustLevel::Untrusted));
    }
}
