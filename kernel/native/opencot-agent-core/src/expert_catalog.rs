// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Installed expert packages: the cold catalog, the immutable runtime
//! snapshot, and the per-execution port.
//!
//! Three rules define this module, and each one is structural rather than a
//! convention:
//!
//! 1. **A resolved snapshot is pinned and immutable.** [`ExpertRuntimeSnapshot`]
//!    holds `id + version + digest` ([`ExpertSnapshotPin`]) and exposes only
//!    `&self` accessors. It is built once, by
//!    [`ExpertCatalog::resolve`], and a later package upgrade produces a
//!    *different* pin — it cannot mutate an existing snapshot. A version that
//!    is blank or floating is **rejected**, never defaulted.
//! 2. **Listing is a cold read.** [`ExpertCatalog::list`] is built from
//!    [`ExpertPackageSource::records`] alone and returns
//!    [`ExpertCatalogEntry`] — a protocol type with no field that could hold a
//!    prompt or a skill body. The body is reached only through
//!    [`ExpertCatalog::load_body`], keyed to a pin, on first execution.
//! 3. **An expert is a step, not a session.** [`ExpertExecutionPort`] is
//!    `prepare` → `execute` → `dispose`, and `dispose` drops the context so a
//!    later execution starts from nothing.
//!
//! ## No second prompt-injection path
//!
//! This module never constructs a `System` agent message and never hand-rolls
//! a persona section. `prepare` keeps the intent the run resolved plus the
//! persona of the layer; `execute` hands both to
//! [`layer_persona`](crate::intent::layer_persona), which appends the persona
//! to the system message that intent built. The persona is held per execution
//! and is never registered anywhere — an expert is a layer over a run's own
//! intent, not a second addressable intent.
//!
//! ## Tool policy belongs to the broker
//!
//! An expert's declared permissions are a *request*. [`ExpertToolPolicyPort`]
//! is the broker seam: `prepare` hands the policy over and takes back an
//! [`ExpertToolGrant`], and `execute` passes that grant to the
//! [`ExpertTurnPort`]. The executor never checks a permission itself and never
//! filters a tool list on its own.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::agent::types::LlmRequest;
use crate::error::AgentError;
use crate::intent::{
    layer_persona, IntentContext, IntentExpert, IntentPolicy, IntentRegistry, IntentRequest,
};
use opencot_protocol::experts::{
    ExpertCapabilityRef, ExpertCatalogEntry, ExpertHealth, ExpertHealthStatus, ExpertInstallState,
    ExpertLicense, ExpertOrigin, ExpertPackageRecord, ExpertSkillRef, ExpertSourceFormat, ExpertToolPermission,
    ExpertToolPermissionEffect,
};
use opencot_protocol::ids::{ExpertId, ExpertVersionId};

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum ExpertCatalogError {
    /// A snapshot must name a concrete version. A blank or floating version is
    /// rejected, never replaced with "whatever is installed".
    #[error("expert version must be a concrete pin, never {0:?}")]
    FloatingVersion(ExpertVersionId),
    #[error("expert id must not be blank")]
    BlankId,
    #[error("expert catalog source failed: {0}")]
    Source(String),
    #[error("expert body is unreadable for {pin}: {detail}")]
    CorruptBody { pin: String, detail: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Error)]
pub enum ExpertExecutionError {
    #[error(transparent)]
    Catalog(#[from] ExpertCatalogError),
    /// The intent registry has no intent with this id, so the expert has no
    /// prompt to layer its persona onto. Reported rather than silently run as a
    /// bare persona.
    #[error("expert {package_id} wraps intent {intent_id}, which is not registered")]
    InnerIntentMissing {
        package_id: String,
        intent_id: String,
    },
    #[error("expert execution was disposed; prepare again before executing")]
    Disposed,
    #[error("expert execution cancelled")]
    Cancelled,
    #[error("tool policy port failed: {0}")]
    ToolPolicyPort(String),
    #[error(transparent)]
    Turn(#[from] ExpertTurnError),
    #[error(transparent)]
    Agent(#[from] AgentError),
}

#[derive(Debug, Error)]
pub enum ExpertTurnError {
    #[error("turn cancelled")]
    Cancelled,
    #[error("turn failed: {0}")]
    Failed(String),
}

// ---------------------------------------------------------------------------
// Pin + snapshot
// ---------------------------------------------------------------------------

/// The identity triple a runtime snapshot is pinned to.
///
/// A pin is the *only* key a body may be loaded under. Loading a body by
/// package id alone is what turns "this session used 1.2.0" into "this session
/// follows whatever is installed", which is exactly the drift the snapshot
/// exists to prevent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertSnapshotPin {
    pub id: ExpertId,
    pub version: ExpertVersionId,
    pub digest: String,
}

impl ExpertSnapshotPin {
    /// Build a pin, rejecting a blank id and a non-concrete version.
    pub fn new(
        id: ExpertId,
        version: ExpertVersionId,
        digest: impl Into<String>,
    ) -> Result<Self, ExpertCatalogError> {
        if id.is_blank() {
            return Err(ExpertCatalogError::BlankId);
        }
        if !version.is_valid_pin() {
            return Err(ExpertCatalogError::FloatingVersion(version));
        }
        Ok(Self {
            id,
            version,
            digest: digest.into(),
        })
    }
}

impl std::fmt::Display for ExpertSnapshotPin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}@{}#{}", self.id, self.version, self.digest)
    }
}

/// The tool surface a package *declares*. A request, not a decision — see
/// [`ExpertToolPolicyPort`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertToolPolicy {
    #[serde(default)]
    pub allow: BTreeSet<String>,
    /// `ask` entries become the intent's *recommended* tools: visible to the
    /// model, but routed through broker approval rather than granted outright.
    #[serde(default)]
    pub ask: BTreeSet<String>,
    #[serde(default)]
    pub deny: BTreeSet<String>,
}

impl ExpertToolPolicy {
    pub fn from_permissions(permissions: &[ExpertToolPermission]) -> Self {
        let mut policy = Self::default();
        for permission in permissions {
            let name = permission.tool_name.trim().to_owned();
            if name.is_empty() {
                continue;
            }
            match permission.effect {
                ExpertToolPermissionEffect::Allow => {
                    policy.allow.insert(name);
                }
                ExpertToolPermissionEffect::Ask => {
                    policy.ask.insert(name);
                }
                ExpertToolPermissionEffect::Deny => {
                    policy.deny.insert(name);
                }
            }
        }
        // `deny` always wins, even when a manifest lists a tool twice.
        policy.allow.retain(|name| !policy.deny.contains(name));
        policy.ask.retain(|name| !policy.deny.contains(name));
        policy
    }

    /// Project onto the *existing* intent policy type so the expert reuses
    /// `IntentPolicy::effective_allowed_tools` and the agent loop's own
    /// `apply_policy` filter instead of a second narrowing implementation.
    pub fn to_intent_policy(&self) -> IntentPolicy {
        IntentPolicy {
            required_tools: self.allow.iter().cloned().collect(),
            recommended_tools: self.ask.iter().cloned().collect(),
            denied_tools: self.deny.iter().cloned().collect(),
            ..IntentPolicy::default()
        }
    }
}

/// An installed expert package, resolved into an immutable runtime snapshot.
///
/// There is no `&mut` accessor and no setter: once built, the only thing that
/// can change a snapshot is installing a different package, which produces a
/// new pin and therefore a new snapshot. Upgrading a package on disk does not
/// retroactively change a snapshot that was already resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertRuntimeSnapshot {
    pin: ExpertSnapshotPin,
    display_name: String,
    source_format: ExpertSourceFormat,
    install_state: ExpertInstallState,
    /// The short persona blurb from the record. The *body* is not here — it is
    /// loaded by [`ExpertCatalog::load_body`].
    persona_summary: Option<String>,
    skill_refs: Vec<ExpertSkillRef>,
    tool_policy: ExpertToolPolicy,
    license: Option<ExpertLicense>,
    source_dir: Option<PathBuf>,
    /// Intent this expert wraps in the execution registry. `None` for a
    /// persona-only package that declares no inner intent.
    inner_intent_id: Option<String>,
}

impl ExpertRuntimeSnapshot {
    /// Resolve a record into a snapshot. The record's own version is the pin;
    /// a caller that wants a *specific* version must have already checked it
    /// against the installed one (see [`ExpertCatalog::resolve`]).
    pub fn from_record(record: &ExpertPackageRecord) -> Result<Self, ExpertCatalogError> {
        let pin = ExpertSnapshotPin::new(
            record.id.clone(),
            record.version.clone(),
            record.integrity.digest.clone(),
        )?;
        Ok(Self {
            pin,
            display_name: record.display_name.clone(),
            source_format: record.source_format,
            install_state: record.install_state,
            persona_summary: record.persona_summary.clone(),
            skill_refs: record.skill_refs.clone(),
            tool_policy: ExpertToolPolicy::from_permissions(&record.tool_permissions),
            license: record.license.clone(),
            source_dir: record.source_dir.as_ref().map(PathBuf::from),
            inner_intent_id: None,
        })
    }

    /// Record which intent this expert wraps. Set by
    /// [`ExpertCatalog::resolve_with_intent`] so `prepare` can resolve the
    /// inner intent from the execution registry.
    pub fn with_inner_intent(mut self, intent_id: impl Into<String>) -> Self {
        self.inner_intent_id = Some(intent_id.into());
        self
    }

    pub fn pin(&self) -> &ExpertSnapshotPin {
        &self.pin
    }
    pub fn id(&self) -> &ExpertId {
        &self.pin.id
    }
    pub fn version(&self) -> &ExpertVersionId {
        &self.pin.version
    }
    pub fn digest(&self) -> &str {
        &self.pin.digest
    }
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    pub fn source_format(&self) -> ExpertSourceFormat {
        self.source_format
    }
    pub fn install_state(&self) -> ExpertInstallState {
        self.install_state
    }
    pub fn persona_summary(&self) -> Option<&str> {
        self.persona_summary.as_deref()
    }
    pub fn skill_refs(&self) -> &[ExpertSkillRef] {
        &self.skill_refs
    }
    pub fn tool_policy(&self) -> &ExpertToolPolicy {
        &self.tool_policy
    }
    pub fn license(&self) -> Option<&ExpertLicense> {
        self.license.as_ref()
    }
    pub fn source_dir(&self) -> Option<&PathBuf> {
        self.source_dir.as_ref()
    }
    pub fn inner_intent_id(&self) -> Option<&str> {
        self.inner_intent_id.as_deref()
    }

    /// The cold-read projection. Derived from the protocol type, so a listing
    /// cannot acquire a body field by accident.
    pub fn catalog_entry(&self) -> ExpertCatalogEntry {
        ExpertCatalogEntry {
            id: self.pin.id.clone(),
            display_name: self.display_name.clone(),
            source_format: self.source_format,
            version: self.pin.version.clone(),
            install_state: self.install_state,
            health: ExpertHealth {
                status: ExpertHealthStatus::Ok,
                detail: None,
                checked_at: None,
            },
            capability_ref: ExpertCapabilityRef {
                capability_id: self.pin.id.as_str().to_owned(),
                version: self.pin.version.as_str().to_owned(),
            },
            skill_refs: self.skill_refs.clone(),
            persona_summary: self.persona_summary.clone(),
            origin: ExpertOrigin::User,
            license: self.license.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Package resources
// ---------------------------------------------------------------------------

/// Mirrors `ExpertResourceKind` in `@opencot/experts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpertResourceKind {
    Persona,
    Responsibility,
    /// `BOOTSTRAP.md`. Prose that reads like agent instructions; inert data.
    WorkflowDoc,
    SkillEntry,
    SkillRoot,
    /// A shipped program. Never registered as a tool.
    Executable,
    Readme,
    License,
    Asset,
}

/// Mirrors `ExpertResourceExecution`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpertResourceExecution {
    Inert,
    RequiresExplicitApproval,
}

/// One shipped file, as an inert reference. There is no "run this" method
/// anywhere on this type, by design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertResourceRef {
    pub kind: ExpertResourceKind,
    /// POSIX-separated, relative to the package root. Never absolute.
    pub relative_path: String,
    pub size_bytes: u64,
    pub execution: ExpertResourceExecution,
    pub note: Option<String>,
}

const DOUCHAT_BOOTSTRAP_FILENAME: &str = "BOOTSTRAP.md";
const DOUCHAT_SKILL_ENTRY_FILENAME: &str = "SKILL.md";

const EXECUTABLE_EXTENSIONS: &[&str] = &[
    ".mjs", ".cjs", ".js", ".jsx", ".ts", ".tsx", ".sh", ".bash", ".zsh", ".py", ".rb", ".pl",
    ".ps1", ".bat", ".cmd", ".exe", ".dll", ".so", ".dylib",
];

const LICENSE_FILENAMES: &[&str] = &[
    "license", "license.txt", "license.md", "licence", "licence.txt", "licence.md", "copying",
    "copying.txt", "notice", "notice.txt",
];

/// Classify one shipped file. The Douchat rules are the load-bearing ones:
///
/// * `BOOTSTRAP.md` is documentation whose prose impersonates agent
///   instructions. It is [`ExpertResourceKind::WorkflowDoc`] /
///   [`ExpertResourceExecution::Inert`] — recorded so a human can read it,
///   never copied into a prompt or turned into a step.
/// * A shipped program is [`ExpertResourceKind::Executable`] /
///   [`ExpertResourceExecution::RequiresExplicitApproval`]: not registered as
///   a tool, not runnable by default.
pub fn classify_resource(relative_path: &str, size_bytes: u64) -> ExpertResourceRef {
    let segments: Vec<&str> = relative_path.split('/').collect();
    let filename = segments.last().copied().unwrap_or(relative_path);
    let parent = segments[..segments.len().saturating_sub(1)].join("/");
    let lower = filename.to_ascii_lowercase();
    let extension = lower
        .rsplit_once('.')
        .map(|(_, ext)| format!(".{ext}"))
        .unwrap_or_default();

    let base = ExpertResourceRef {
        kind: ExpertResourceKind::Asset,
        relative_path: relative_path.to_owned(),
        size_bytes,
        execution: ExpertResourceExecution::Inert,
        note: None,
    };

    if parent.is_empty() && (lower == "soul.md" || lower == "system-prompt.md") {
        return ExpertResourceRef {
            kind: ExpertResourceKind::Persona,
            note: Some("persona / system prompt source".into()),
            ..base
        };
    }
    if parent.is_empty() && lower == "identity.md" {
        return ExpertResourceRef {
            kind: ExpertResourceKind::Responsibility,
            note: Some("responsibility description (IDENTITY.md)".into()),
            ..base
        };
    }
    if lower == DOUCHAT_BOOTSTRAP_FILENAME.to_ascii_lowercase() {
        return ExpertResourceRef {
            kind: ExpertResourceKind::WorkflowDoc,
            note: Some(
                "inert documentation — prose that reads like agent instructions; recorded as \
                 data, never executed or turned into a step"
                    .into(),
            ),
            ..base
        };
    }
    if lower == DOUCHAT_SKILL_ENTRY_FILENAME.to_ascii_lowercase() {
        return ExpertResourceRef {
            kind: ExpertResourceKind::SkillEntry,
            note: Some("skill entry document".into()),
            ..base
        };
    }
    if LICENSE_FILENAMES.contains(&lower.as_str())
        || lower.starts_with("licen")
        || lower.starts_with("licence")
        || lower.starts_with("copying")
    {
        return ExpertResourceRef {
            kind: ExpertResourceKind::License,
            note: Some("license statement".into()),
            ..base
        };
    }
    if lower.starts_with("readme")
        || lower == "changelog.md"
        || lower == "contributing.md"
    {
        return ExpertResourceRef {
            kind: ExpertResourceKind::Readme,
            ..base
        };
    }
    if EXECUTABLE_EXTENSIONS.contains(&extension.as_str()) {
        return ExpertResourceRef {
            kind: ExpertResourceKind::Executable,
            execution: ExpertResourceExecution::RequiresExplicitApproval,
            note: Some(
                "shipped program — recorded only; not registered as a tool, and running it \
                 requires explicit user approval"
                    .into(),
            ),
            ..base
        };
    }
    base
}

/// The skill body for one skill, loaded on first execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertSkillBody {
    pub skill_id: String,
    pub body: String,
}

/// A package body: the persona prose, the skill bodies, and the inert
/// resource inventory.
///
/// Nothing here is executed. [`resources`](Self::resources) is an inventory a
/// human reviews; the only field the prompt path consumes is
/// [`persona`](Self::persona).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertPackageBody {
    pub persona: String,
    #[serde(default)]
    pub skills: Vec<ExpertSkillBody>,
    #[serde(default)]
    pub resources: Vec<ExpertResourceRef>,
}

impl ExpertPackageBody {
    /// True when a resource would need explicit approval before anything could
    /// run it. Reported so the UI can ask; never acted on here.
    pub fn resources_requiring_approval(&self) -> Vec<&ExpertResourceRef> {
        self.resources
            .iter()
            .filter(|resource| {
                resource.execution == ExpertResourceExecution::RequiresExplicitApproval
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Source + catalog
// ---------------------------------------------------------------------------

/// Where installed packages come from.
///
/// Split into two methods on purpose: [`records`](Self::records) is the cold
/// metadata read a catalog listing is allowed to make, and
/// [`load_body`](Self::load_body) is the warm read keyed to a pin. An
/// implementation that reads a body inside `records` has broken the cold read,
/// and the split makes that impossible to hide.
pub trait ExpertPackageSource: Send + Sync + std::fmt::Debug {
    fn records(&self) -> Result<Vec<ExpertPackageRecord>, ExpertCatalogError>;

    /// The body for exactly this snapshot.
    ///
    /// The argument is the snapshot rather than its bare [`ExpertSnapshotPin`]
    /// because *where* a body lives is a property of the installed package, and
    /// the snapshot is the value that carries it (`source_dir`). A source keyed
    /// by the pin alone had to be backed by a second lookup — a table — to find
    /// the same directory again.
    fn load_body(
        &self,
        snapshot: &ExpertRuntimeSnapshot,
    ) -> Result<ExpertPackageBody, ExpertCatalogError>;
}

/// The outcome of resolving a pin against what is installed.
///
/// `Mismatched` and `Missing` are different problems with different fixes, so
/// they never collapse. Neither ever substitutes a version: a run pinned to
/// 1.2.0 whose package is now 2.0.0 fails loudly instead of quietly becoming
/// 2.0.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpertResolution {
    Resolved(ExpertRuntimeSnapshot),
    Mismatched {
        id: ExpertId,
        pinned: ExpertVersionId,
        installed: ExpertVersionId,
    },
    Missing {
        id: ExpertId,
        pinned: ExpertVersionId,
    },
}

impl ExpertResolution {
    pub fn snapshot(&self) -> Option<&ExpertRuntimeSnapshot> {
        match self {
            Self::Resolved(snapshot) => Some(snapshot),
            _ => None,
        }
    }
}

/// Resolve a pin against a *set of installed records*.
///
/// The pure form of [`ExpertCatalog::resolve`], so a store that already has the
/// records (SQLite, a cache, a test fixture) can reuse exactly the same drift
/// rules without wrapping itself in a source.
pub fn resolve_records(
    records: &[ExpertPackageRecord],
    id: &ExpertId,
    pinned: &ExpertVersionId,
    inner_intent_id: Option<&str>,
) -> Result<ExpertResolution, ExpertCatalogError> {
    if id.is_blank() {
        return Err(ExpertCatalogError::BlankId);
    }
    if !pinned.is_valid_pin() {
        return Err(ExpertCatalogError::FloatingVersion(pinned.clone()));
    }
    let Some(record) = records.iter().find(|record| &record.id == id) else {
        return Ok(ExpertResolution::Missing {
            id: id.clone(),
            pinned: pinned.clone(),
        });
    };
    if &record.version != pinned {
        return Ok(ExpertResolution::Mismatched {
            id: id.clone(),
            pinned: pinned.clone(),
            installed: record.version.clone(),
        });
    }
    let snapshot = ExpertRuntimeSnapshot::from_record(record)?;
    let snapshot = match inner_intent_id {
        Some(intent_id) => snapshot.with_inner_intent(intent_id),
        None => snapshot,
    };
    Ok(ExpertResolution::Resolved(snapshot))
}

#[derive(Clone)]
pub struct ExpertCatalog {
    source: Arc<dyn ExpertPackageSource>,
}

impl std::fmt::Debug for ExpertCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExpertCatalog")
            .field("source", &self.source)
            .finish()
    }
}

impl ExpertCatalog {
    pub fn new(source: Arc<dyn ExpertPackageSource>) -> Self {
        Self { source }
    }

    pub fn source(&self) -> &Arc<dyn ExpertPackageSource> {
        &self.source
    }

    /// The cold read. Metadata only — see the module docs.
    pub fn list(&self) -> Result<Vec<ExpertCatalogEntry>, ExpertCatalogError> {
        Ok(self
            .source
            .records()?
            .iter()
            .map(ExpertCatalogEntry::from_record)
            .collect())
    }

    /// Resolve a pin against what is installed.
    ///
    /// A blank or floating `pinned` is an [`ExpertCatalogError::FloatingVersion`]
    /// before the source is ever consulted: a snapshot that cannot name a
    /// version is rejected, not defaulted to "whatever is installed".
    pub fn resolve(
        &self,
        id: &ExpertId,
        pinned: &ExpertVersionId,
    ) -> Result<ExpertResolution, ExpertCatalogError> {
        self.resolve_inner(id, pinned, None)
    }

    /// As [`resolve`](Self::resolve), and additionally records which intent the
    /// expert wraps so `prepare` can resolve it from the execution registry.
    pub fn resolve_with_intent(
        &self,
        id: &ExpertId,
        pinned: &ExpertVersionId,
        inner_intent_id: Option<&str>,
    ) -> Result<ExpertResolution, ExpertCatalogError> {
        self.resolve_inner(id, pinned, inner_intent_id)
    }

    fn resolve_inner(
        &self,
        id: &ExpertId,
        pinned: &ExpertVersionId,
        inner_intent_id: Option<&str>,
    ) -> Result<ExpertResolution, ExpertCatalogError> {
        resolve_records(&self.source.records()?, id, pinned, inner_intent_id)
    }

    /// The warm read. Keyed to a pin, and only reachable from an execution.
    pub fn load_body(
        &self,
        snapshot: &ExpertRuntimeSnapshot,
    ) -> Result<ExpertPackageBody, ExpertCatalogError> {
        self.source.load_body(snapshot)
    }
}

// ---------------------------------------------------------------------------
// Execution port
// ---------------------------------------------------------------------------

/// The broker seam. The executor hands its declared policy over and takes back
/// a grant; it never inspects the policy to make a decision of its own.
#[async_trait]
pub trait ExpertToolPolicyPort: Send + Sync + std::fmt::Debug {
    async fn register(
        &self,
        execution_id: &str,
        policy: &ExpertToolPolicy,
    ) -> Result<ExpertToolGrant, String>;

    async fn revoke(&self, execution_id: &str) -> Result<(), String>;
}

/// What the broker allows for one execution. The turn port receives the grant
/// as-is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertToolGrant {
    pub execution_id: String,
    /// The tools the broker will actually offer. `None` means "no narrowing".
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Tools the broker wants approval for before dispatch.
    #[serde(default)]
    pub requires_approval: Vec<String>,
}

/// The narrow "run one prepared prompt" seam. In production this is the
/// existing intent dispatcher / agent loop; in tests it is a stub.
#[async_trait]
pub trait ExpertTurnPort: Send + Sync + std::fmt::Debug {
    async fn run(
        &self,
        request: LlmRequest,
        grant: ExpertToolGrant,
        cancel: CancellationToken,
    ) -> Result<ExpertTurnOutcome, ExpertTurnError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertTurnOutcome {
    pub text: String,
    pub tool_calls: u32,
    pub is_terminal: bool,
}

/// One execution's input. `base` carries the ids and the broker's tool list
/// exactly as the caller received them; the executor does not re-filter it.
#[derive(Debug, Clone)]
pub struct ExpertExecutionInput {
    pub base: LlmRequest,
    pub request: IntentRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertExecutionOutcome {
    pub output: String,
    pub tool_calls: u32,
    pub context_id: String,
}

/// A prepared — and then released — execution context.
///
/// `dispose` takes the context out of the struct, so a second `execute` on the
/// same handle cannot observe anything the first one left behind. There is no
/// session id field: an expert never becomes a long-lived session.
#[derive(Debug)]
pub struct PreparedExpert {
    context_id: Option<String>,
    snapshot: Option<ExpertRuntimeSnapshot>,
    layer: Option<Arc<PreparedLayer>>,
    grant: Option<ExpertToolGrant>,
    /// Turns this context has run. Reset to zero by `dispose`, so a second
    /// execution cannot see the first one's count.
    iterations: u32,
}

/// What a prepared expert contributes at prompt time: the run's own intent,
/// plus this expert's persona.
///
/// Deliberately not an intent wrapper. `id`, `name`, `loop_kind` and the tool
/// policy all belong to the run's intent; pretending otherwise was the retired
/// bridge's job, and it made "which intent is this?" ambiguous for no gain.
#[derive(Debug)]
struct PreparedLayer {
    inner: Arc<dyn IntentExpert>,
    persona: String,
}

impl PreparedExpert {
    fn new(
        context_id: String,
        snapshot: ExpertRuntimeSnapshot,
        layer: Arc<PreparedLayer>,
        grant: ExpertToolGrant,
    ) -> Self {
        Self {
            context_id: Some(context_id),
            snapshot: Some(snapshot),
            layer: Some(layer),
            grant: Some(grant),
            iterations: 0,
        }
    }

    pub fn context_id(&self) -> Option<&str> {
        self.context_id.as_deref()
    }
    pub fn snapshot(&self) -> Option<&ExpertRuntimeSnapshot> {
        self.snapshot.as_ref()
    }
    pub fn grant(&self) -> Option<&ExpertToolGrant> {
        self.grant.as_ref()
    }
    pub fn iterations(&self) -> u32 {
        self.iterations
    }
    pub fn is_live(&self) -> bool {
        self.context_id.is_some()
    }
}

/// `prepare` → `execute` → `dispose`. Scoped to exactly one execution.
#[async_trait]
pub trait ExpertExecutionPort: Send + std::fmt::Debug {
    async fn prepare(
        &mut self,
        snapshot: ExpertRuntimeSnapshot,
    ) -> Result<PreparedExpert, ExpertExecutionError>;

    async fn execute(
        &mut self,
        prepared: &mut PreparedExpert,
        input: &ExpertExecutionInput,
        cancel: CancellationToken,
    ) -> Result<ExpertExecutionOutcome, ExpertExecutionError>;

    async fn dispose(&mut self, prepared: &mut PreparedExpert) -> Result<(), ExpertExecutionError>;
}

/// The concrete port. Prompt construction layers the persona onto the intent
/// the run resolved; tool scoping goes to the broker.
pub struct NativeExpertExecutor {
    catalog: ExpertCatalog,
    registry: Arc<IntentRegistry>,
    tool_policy: Arc<dyn ExpertToolPolicyPort>,
    turns: Arc<dyn ExpertTurnPort>,
    /// Fallback intent for a persona-only package that declares no wrap.
    default_intent_id: String,
    /// Monotonic per executor, so a context id is unique inside one process.
    sequence: u64,
}

impl std::fmt::Debug for NativeExpertExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeExpertExecutor")
            .field("catalog", &self.catalog)
            .field("registry", &self.registry)
            .field("tool_policy", &self.tool_policy)
            .field("turns", &self.turns)
            .field("default_intent_id", &self.default_intent_id)
            .finish_non_exhaustive()
    }
}

impl NativeExpertExecutor {
    pub fn new(
        catalog: ExpertCatalog,
        registry: Arc<IntentRegistry>,
        tool_policy: Arc<dyn ExpertToolPolicyPort>,
        turns: Arc<dyn ExpertTurnPort>,
    ) -> Self {
        Self {
            catalog,
            registry,
            tool_policy,
            turns,
            default_intent_id: "agent".to_owned(),
            sequence: 0,
        }
    }

    pub fn with_default_intent_id(mut self, intent_id: impl Into<String>) -> Self {
        self.default_intent_id = intent_id.into();
        self
    }

    pub fn catalog(&self) -> &ExpertCatalog {
        &self.catalog
    }

    /// The layer a snapshot contributes at prompt time, built once per
    /// execution.
    ///
    /// Persona is the only prompt-side contribution: the tool surface the
    /// package declares is the broker's input, not a prompt one. `resources` is
    /// *not* consulted: an inert `BOOTSTRAP.md` and an approval-gated script
    /// have no business in a prompt.
    fn prepared_layer(
        snapshot: &ExpertRuntimeSnapshot,
        inner: Arc<dyn IntentExpert>,
        body: &ExpertPackageBody,
    ) -> Arc<PreparedLayer> {
        let persona = if body.persona.trim().is_empty() {
            snapshot.persona_summary().unwrap_or_default().to_owned()
        } else {
            body.persona.clone()
        };
        Arc::new(PreparedLayer { inner, persona })
    }
}

#[async_trait]
impl ExpertExecutionPort for NativeExpertExecutor {
    async fn prepare(
        &mut self,
        snapshot: ExpertRuntimeSnapshot,
    ) -> Result<PreparedExpert, ExpertExecutionError> {
        // Re-check the pin here. `prepare` is the boundary at which a snapshot
        // starts to be trusted, and a floating version must never reach it even
        // if a caller constructed the snapshot by hand.
        if !snapshot.version().is_valid_pin() {
            return Err(ExpertCatalogError::FloatingVersion(snapshot.version().clone()).into());
        }

        let inner_id = snapshot
            .inner_intent_id()
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_intent_id.clone());
        let inner = self.registry.resolve(&inner_id).ok_or_else(|| {
            ExpertExecutionError::InnerIntentMissing {
                package_id: snapshot.id().as_str().to_owned(),
                intent_id: inner_id.clone(),
            }
        })?;

        // First execution of this pin: this is the only place a body is read.
        let body = self.catalog.load_body(&snapshot)?;
        let layer = Self::prepared_layer(&snapshot, inner, &body);

        self.sequence += 1;
        let context_id = format!(
            "expert-exec-{}-{}@{}",
            snapshot.id(),
            self.sequence,
            snapshot.version()
        );
        let grant = self
            .tool_policy
            .register(&context_id, snapshot.tool_policy())
            .await
            .map_err(ExpertExecutionError::ToolPolicyPort)?;

        Ok(PreparedExpert::new(context_id, snapshot, layer, grant))
    }

    async fn execute(
        &mut self,
        prepared: &mut PreparedExpert,
        input: &ExpertExecutionInput,
        cancel: CancellationToken,
    ) -> Result<ExpertExecutionOutcome, ExpertExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExpertExecutionError::Cancelled);
        }
        let Some(context_id) = prepared.context_id.clone() else {
            return Err(ExpertExecutionError::Disposed);
        };
        let Some(layer) = prepared.layer.clone() else {
            return Err(ExpertExecutionError::Disposed);
        };
        let grant = prepared.grant.clone().unwrap_or_default();

        // The one and only prompt path: the intent builds its own prompt, and
        // the expert's persona is layered onto the system message afterwards.
        let request = layer_persona(
            layer.inner.as_ref(),
            &layer.persona,
            input.base.clone(),
            &input.request,
            &IntentContext {
                cancel: cancel.clone(),
            },
        )
        .await
        .map_err(|error| ExpertCatalogError::Source(error.to_string()))?;

        let outcome = self
            .turns
            .run(request, grant, cancel)
            .await
            // A cancelled turn is the caller's cancellation, not a turn failure:
            // collapse it so `execute` reports one cancellation shape.
            .map_err(|error| match error {
                ExpertTurnError::Cancelled => ExpertExecutionError::Cancelled,
                other => ExpertExecutionError::Turn(other),
            })?;
        prepared.iterations += 1;
        Ok(ExpertExecutionOutcome {
            output: outcome.text,
            tool_calls: outcome.tool_calls,
            context_id,
        })
    }

    async fn dispose(
        &mut self,
        prepared: &mut PreparedExpert,
    ) -> Result<(), ExpertExecutionError> {
        let Some(context_id) = prepared.context_id.take() else {
            // Idempotent: disposing twice is not an error, it is a no-op.
            return Ok(());
        };
        prepared.snapshot = None;
        prepared.layer = None;
        prepared.grant = None;
        prepared.iterations = 0;
        self.tool_policy
            .revoke(&context_id)
            .await
            .map_err(ExpertExecutionError::ToolPolicyPort)
    }
}
