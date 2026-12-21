// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Editing an intent package, and building versions from it.
//!
//! The file work lives in [`crate::intent_package`]; this module is the RPC
//! side — param shapes, path policy, and the one decision that matters:
//! **a save goes live through the same door as an install.**
//!
//! Writing the three files in place would be shorter, and wrong. `install`
//! already validates the package with the loader's own parser, swaps the
//! directory atomically, bumps the generation and re-projects the L1 registry.
//! A second writer that skipped any of that would leave the panel and the
//! running registry disagreeing — the exact class of bug this codebase keeps
//! paying for. So a save stages the bytes in a temp directory and hands them to
//! `intent_admin::install`, which means "what you saved is what will run" is
//! true by construction rather than by discipline.
//!
//! Versions are the exception: building and reading one touches files only.
//! A version is not live until it is promoted, and promoting is a save.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use opencot_protocol::errors::{ProtocolError, ProtocolErrorCode, ProtocolResult};
use opencot_protocol::intents::{IntentPackageSummary, IntentPackageText, IntentVersionSummary};
use opencot_protocol::IntentId;

use crate::intent_package::{self, IntentDraft};
use crate::l1::registry::RegistryService;
use crate::runtime::intent_admin::{self, IntentRootsView, Scope};
use opencot_agent_core::intent::IntentRegistry;

/// Directory of one intent inside a scope root.
///
/// The id is checked against a character set rather than "sanitised": an id
/// that needs repairing is a caller bug, and quietly renaming it would write a
/// package the caller then cannot find. No separators means the join cannot
/// leave the root, which is why there is no separate containment check.
pub fn intent_dir(roots_view: &IntentRootsView, scope: Scope, intent_id: &str) -> ProtocolResult<PathBuf> {
    validate_intent_id(intent_id)?;
    Ok(roots_view.dir_for(scope).join(intent_id))
}

/// Which scope holds this package on disk.
///
/// A descriptor does not say where it came from physically, so the editor asks
/// about an intent by id and this is what turns that into a directory. The
/// explicit scope wins when the caller knows it (a save that creates a package
/// must say where); otherwise workspace is searched before user, matching the
/// order the loader mounts them in.
pub fn existing_scope(
    roots_view: &IntentRootsView,
    intent_id: &str,
    requested: Option<Scope>,
) -> ProtocolResult<Scope> {
    validate_intent_id(intent_id)?;
    if let Some(scope) = requested {
        if intent_dir(roots_view, scope, intent_id)?.is_dir() {
            return Ok(scope);
        }
        return Err(not_found(
            intent_id,
            anyhow::anyhow!("no package on disk for this scope"),
        ));
    }
    for scope in [Scope::Workspace, Scope::User] {
        if intent_dir(roots_view, scope, intent_id)?.is_dir() {
            return Ok(scope);
        }
    }
    Err(not_found(
        intent_id,
        anyhow::anyhow!("no package in any intent root"),
    ))
}

/// Ids that are safe to use as a single path segment.
pub fn validate_intent_id(intent_id: &str) -> ProtocolResult<()> {
    let invalid = ProtocolError::new(
        ProtocolErrorCode::InvalidRequest,
        "intentId must be a single path segment",
        false,
    );
    if intent_id.trim().is_empty() || intent_id.trim() != intent_id {
        return Err(invalid);
    }
    if intent_id == "." || intent_id == ".." || intent_id.starts_with('.') {
        return Err(invalid);
    }
    if intent_id
        .chars()
        .any(|ch| ch == '/' || ch == '\\' || ch == ':' || ch.is_control())
    {
        return Err(invalid);
    }
    Ok(())
}

/// The scope a caller asked for, or `None` to let the package decide.
pub fn requested_scope(scope: Option<&str>) -> ProtocolResult<Option<Scope>> {
    match scope {
        Some(_) => Scope::from_wire(scope).map(Some),
        None => Ok(None),
    }
}

/// Where a save should land.
///
/// An explicit scope wins — a caller that is creating a package has to say
/// which one. Otherwise the package that already exists keeps its home, and a
/// package that exists nowhere becomes a workspace intent: it belongs to the
/// project whose editor produced it, which is where the user will look for it.
pub fn save_scope(
    roots_view: &IntentRootsView,
    intent_id: &str,
    requested: Option<Scope>,
) -> ProtocolResult<Scope> {
    match requested {
        Some(scope) => Ok(scope),
        None => Ok(existing_scope(roots_view, intent_id, None).unwrap_or(Scope::Workspace)),
    }
}

/// Every package on disk for the caller's workspace.
///
/// `scope` narrows to one root; omitted means "what this folder has", workspace
/// first and user second, deduped by id so an override does not appear twice.
pub fn list_packages(
    roots_view: &IntentRootsView,
    scope: Option<Scope>,
) -> ProtocolResult<Vec<IntentPackageSummary>> {
    let mut summaries: Vec<IntentPackageSummary> = Vec::new();
    let scopes: Vec<Scope> = match scope {
        Some(scope) => vec![scope],
        None => vec![Scope::Workspace, Scope::User],
    };
    for scope in scopes {
        let root = roots_view.dir_for(scope);
        let packages =
            intent_package::list_packages(root).map_err(|error| internal("list packages", error))?;
        for package in packages {
            if summaries.iter().any(|entry| entry.intent_id == package.id) {
                continue;
            }
            summaries.push(IntentPackageSummary {
                intent_id: package.id,
                display_name: package.name,
                description: package.description,
                versions: package.versions,
            });
        }
    }
    Ok(summaries)
}

/// Read the editable package.
pub fn read_draft(
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
) -> ProtocolResult<IntentPackageText> {
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let draft = intent_package::read_draft(&dir).map_err(|error| not_found(intent_id, error))?;
    Ok(to_text(intent_id, draft))
}

/// Replace the editable package, and make it live.
pub async fn save_draft(
    registry: Arc<IntentRegistry>,
    registry_service: Arc<RegistryService>,
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
    draft: &IntentDraft,
) -> ProtocolResult<IntentPackageText> {
    // The id must match what the package declares, or `install` would file the
    // bytes under the declared id and the caller would be editing one intent
    // while looking at another.
    let declared = declared_id(&draft.meta)?;
    if declared != intent_id {
        return Err(ProtocolError::new(
            ProtocolErrorCode::InvalidRequest,
            format!("meta.json declares id `{declared}`, not `{intent_id}`"),
            false,
        ));
    }
    write_and_install(registry, registry_service, roots_view, scope, intent_id, draft).await?;
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let saved = intent_package::read_draft(&dir).map_err(|error| internal("re-read", error))?;
    Ok(to_text(intent_id, saved))
}

/// Freeze the current draft as the next version.
pub fn build_version(
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
    note: &str,
) -> ProtocolResult<IntentVersionSummary> {
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let version = intent_package::build_version(&dir, note, crate::now_ms())
        .map_err(|error| internal("build a version", error))?;
    Ok(to_summary(version))
}

/// Every frozen version, oldest first.
pub fn list_versions(
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
) -> ProtocolResult<Vec<IntentVersionSummary>> {
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let versions =
        intent_package::list_versions(&dir).map_err(|error| internal("list versions", error))?;
    Ok(versions.into_iter().map(to_summary).collect())
}

/// The text of one frozen version.
pub fn read_version(
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
    version: u32,
) -> ProtocolResult<IntentPackageText> {
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let draft = intent_package::read_version(&dir, version)
        .map_err(|error| not_found(intent_id, error))?;
    Ok(to_text(intent_id, draft))
}

/// Copy a frozen version back over the draft, and make it live.
pub async fn promote_version(
    registry: Arc<IntentRegistry>,
    registry_service: Arc<RegistryService>,
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
    version: u32,
) -> ProtocolResult<IntentPackageText> {
    let dir = intent_dir(roots_view, scope, intent_id)?;
    let frozen = intent_package::read_version(&dir, version)
        .map_err(|error| not_found(intent_id, error))?;
    write_and_install(registry, registry_service, roots_view, scope, intent_id, &frozen).await?;
    Ok(to_text(intent_id, frozen))
}

/// Stage the bytes, then let `install` do the swap and the reload.
async fn write_and_install(
    registry: Arc<IntentRegistry>,
    registry_service: Arc<RegistryService>,
    roots_view: &IntentRootsView,
    scope: Scope,
    intent_id: &str,
    draft: &IntentDraft,
) -> ProtocolResult<()> {
    let stage = std::env::temp_dir().join(format!(
        "opencot-intent-save-{}-{}",
        std::process::id(),
        intent_package::staging_suffix()
    ));
    let written = (|| -> ProtocolResult<()> {
        // Validated and written through the package module rather than by hand:
        // a second writer is how a file the editor knows about gets dropped on
        // this path while `write_draft` already handles it.
        intent_package::validate_draft(draft).map_err(|error| {
            ProtocolError::new(
                ProtocolErrorCode::IntentSchemaViolation,
                error.to_string(),
                false,
            )
        })?;
        fs::create_dir_all(&stage).map_err(|error| internal("stage the package", &error))?;
        intent_package::write_files(&stage, draft)
            .map_err(|error| internal("stage the package", &error))?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    let outcome = intent_admin::install(
        registry.clone(),
        registry_service.clone(),
        roots_view,
        &stage,
        scope,
    )
    .await;
    let _ = fs::remove_dir_all(&stage);
    let outcome = outcome?;
    // `install` reads the id from the staged `meta.json`; a package that
    // declared a different id would have been filed elsewhere, so this is the
    // backstop rather than the primary guard (see `save_draft`).
    if outcome.descriptor.intent_id.as_str() != intent_id {
        return Err(ProtocolError::new(
            ProtocolErrorCode::Internal,
            format!("saved intent was filed as `{}`", outcome.descriptor.intent_id.as_str()),
            false,
        ));
    }
    Ok(())
}

/// The `id` a package declares, without loading the whole thing.
fn declared_id(meta: &str) -> ProtocolResult<String> {
    let parsed: serde_json::Value = serde_json::from_str(meta).map_err(|error| {
        ProtocolError::new(
            ProtocolErrorCode::IntentSchemaViolation,
            format!("meta.json is not valid JSON: {error}"),
            false,
        )
    })?;
    parsed
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            ProtocolError::new(
                ProtocolErrorCode::IntentSchemaViolation,
                "meta.json must declare a non-blank id",
                false,
            )
        })
}

fn to_text(intent_id: &str, draft: IntentDraft) -> IntentPackageText {
    IntentPackageText {
        intent_id: IntentId::from(intent_id),
        content_hash: draft.content_hash(),
        meta: draft.meta,
        prompt: draft.prompt,
        tools: draft.tools,
    }
}

fn to_summary(version: intent_package::IntentVersion) -> IntentVersionSummary {
    IntentVersionSummary {
        version: version.version,
        content_hash: version.content_hash,
        created_at_ms: version.created_at_ms,
        note: version.note,
    }
}

fn not_found(intent_id: &str, error: anyhow::Error) -> ProtocolError {
    ProtocolError::new(
        ProtocolErrorCode::IntentNotFound,
        format!("intent `{intent_id}` has no such package: {error}"),
        false,
    )
}

fn internal(action: &str, error: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::new(
        ProtocolErrorCode::Internal,
        format!("could not {action}: {error}"),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn an_id_with_a_separator_is_refused() {
        assert!(validate_intent_id("workspace-review").is_ok());
        assert!(validate_intent_id("intent.edit").is_ok());
        assert!(validate_intent_id("../escape").is_err());
        assert!(validate_intent_id("a/b").is_err());
        assert!(validate_intent_id("a\\b").is_err());
        assert!(validate_intent_id("C:evil").is_err());
        assert!(validate_intent_id(".hidden").is_err());
        assert!(validate_intent_id("").is_err());
        assert!(validate_intent_id(" padded ").is_err());
    }

    #[test]
    fn the_dir_never_leaves_the_root() {
        let roots = crate::runtime::l1_router::roots_view_from(
            PathBuf::from("/ws/intents"),
            PathBuf::from("/home/.opencot/intents"),
        );
        let dir = intent_dir(&roots, Scope::Workspace, "review").unwrap();
        assert_eq!(dir, Path::new("/ws/intents").join("review"));
        assert!(intent_dir(&roots, Scope::Workspace, "../etc").is_err());
    }

    #[test]
    fn a_declared_id_that_disagrees_is_visible_before_any_write() {
        assert_eq!(declared_id("{\"id\":\"review\"}").unwrap(), "review");
        assert!(declared_id("{}").is_err());
        assert!(declared_id("not json").is_err());
    }
}
