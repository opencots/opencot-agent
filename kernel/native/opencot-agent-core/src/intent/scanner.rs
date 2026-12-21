// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `IntentScanner` — walks an [`IntentRoots`] set deterministically and
//! produces a flat `Vec<ScannedContribution>` of [`NormalizedIntentPackage`]s.
//!
//! ## Scope ordering
//!
//! ```text
//! workspace → user → extra (declaration order)
//! ```
//!
//! Within a single root, sub-directories are visited in **alphabetical**
//! order by directory name. The scanner never deduplicates or chooses a
//! "winner" when the same id appears in multiple scopes — that is
//! [`crate::intent::IntentRegistry`]'s job (Task 3). Same-id occurrences
//! simply yield multiple `ScannedContribution` entries in deterministic
//! order so the registry can apply its priority policy.
//!
//! ## Bad-directory handling
//!
//! A sub-directory that fails `normalize_intent_dir` (missing meta.json,
//! parse error, symlink escape, etc.) is **reported through `on_warn`
//! and skipped** — the scanner never aborts on a single bad package.
//! The caller decides whether to log, surface to UI, or drop.

use crate::intent::expert::{IntentError, IntentResult};
use crate::intent::schema::{normalize_intent_dir, NormalizedIntentPackage};
use std::path::{Path, PathBuf};

/// Roots the scanner walks. Each is independent — `workspace` and
/// `user` are conventional; `extra` is for skill/expert-scoped roots
/// that pass a scope label alongside the path.
#[derive(Debug, Clone, Default)]
pub struct IntentRoots {
    pub workspace: Option<PathBuf>,
    pub user: Option<PathBuf>,
    /// `(scope_label, root)` pairs. Order is preserved.
    pub extra: Vec<(String, PathBuf)>,
}

/// Where a scanned package came from. The string label on
/// [`IntentScope::Configured`] / [`IntentScope::Skill`] /
/// [`IntentScope::Expert`] lets downstream code distinguish roots that
/// share a logical scope (e.g. two expert bundles).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentScope {
    Workspace,
    User,
    Configured(String),
    Skill(String),
    Expert(String),
}

/// One scanned package + its scope. Dedup / priority resolution lives
/// in the registry (Task 3).
#[derive(Debug, Clone)]
pub struct ScannedContribution {
    pub scope: IntentScope,
    pub package: NormalizedIntentPackage,
}

/// Trivial stateless scanner — instantiate per call (or hold one and
/// share).
#[derive(Debug, Default, Clone, Copy)]
pub struct IntentScanner;

impl IntentScanner {
    pub fn new() -> Self {
        Self
    }

    /// Walk every root, enumerate sub-directories, and emit one
    /// `ScannedContribution` per successfully normalised package.
    ///
    /// Failures per-directory are reported through `on_warn` (the
    /// offending `Path` and the [`IntentError`]); the walk continues.
    /// IO failures at the root level (e.g. `read_dir` denied) are
    /// returned as an `IntentResult::Err` — there is no recovery from
    /// a totally-unreadable root.
    pub fn scan_all<F>(
        roots: &IntentRoots,
        mut on_warn: F,
    ) -> IntentResult<Vec<ScannedContribution>>
    where
        F: FnMut(&Path, &IntentError),
    {
        let mut out = Vec::new();

        if let Some(root) = roots.workspace.as_ref() {
            scan_root(root, IntentScope::Workspace, &mut out, &mut on_warn)?;
        }
        if let Some(root) = roots.user.as_ref() {
            scan_root(root, IntentScope::User, &mut out, &mut on_warn)?;
        }
        for (label, root) in &roots.extra {
            // Extra roots are labelled by the caller's scope tag. We
            // promote a `skill:` / `expert:` prefix to the dedicated
            // variant when present, otherwise fall back to
            // `Configured`.
            let scope = match label.split_once(':') {
                Some(("skill", rest)) => IntentScope::Skill(rest.to_string()),
                Some(("expert", rest)) => IntentScope::Expert(rest.to_string()),
                _ => IntentScope::Configured(label.clone()),
            };
            scan_root(root, scope, &mut out, &mut on_warn)?;
        }

        Ok(out)
    }
}

fn scan_root<F>(
    root: &Path,
    scope: IntentScope,
    out: &mut Vec<ScannedContribution>,
    on_warn: &mut F,
) -> IntentResult<()>
where
    F: FnMut(&Path, &IntentError),
{
    if !root.exists() {
        // A missing root is not an error — it's "no packages from this
        // scope". The registry treats an empty contribution list as
        // "nothing to merge from here".
        return Ok(());
    }
    if !root.is_dir() {
        on_warn(
            root,
            &IntentError::Invalid(format!("scan root `{}` is not a directory", root.display())),
        );
        return Ok(());
    }

    // Collect sub-directory entries, sort by name for determinism.
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            entries.push(path);
        }
    }
    entries.sort();

    for path in entries {
        match normalize_intent_dir(&path) {
            Ok(package) => out.push(ScannedContribution {
                scope: scope.clone(),
                package,
            }),
            Err(error) => on_warn(&path, &error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::expert::LoopKind;
    use serde_json::json;
    use std::cell::RefCell;
    use tempfile::tempdir;

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    fn write_meta(dir: &Path, body: serde_json::Value) {
        write(dir, "meta.json", &serde_json::to_string(&body).unwrap());
    }

    fn make_intent(dir: &Path, id: &str, mode: &str) {
        std::fs::create_dir_all(dir).unwrap();
        write_meta(
            dir,
            json!({
                "id": id,
                "intent": {"default_mode": mode}
            }),
        );
        write(dir, "system-prompt.md", &format!("prompt for {id}\n"));
    }

    #[test]
    fn deterministic_order_workspace_user_extra() {
        let root = tempdir().unwrap();
        // Workspace: a
        let ws = root.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent(&ws.join("a"), "a", "ask");
        // User: b
        let user = root.path().join("user");
        std::fs::create_dir(&user).unwrap();
        make_intent(&user.join("b"), "b", "ask");
        // Extra: c (skill root) and d (expert root)
        let skill_root = root.path().join("s1");
        std::fs::create_dir(&skill_root).unwrap();
        make_intent(&skill_root.join("c"), "c", "ask");
        let expert_root = root.path().join("e1");
        std::fs::create_dir(&expert_root).unwrap();
        make_intent(&expert_root.join("d"), "d", "ask");

        let roots = IntentRoots {
            workspace: Some(ws),
            user: Some(user),
            extra: vec![
                ("skill:s1".to_string(), skill_root),
                ("expert:e1".to_string(), expert_root),
            ],
        };
        let warnings: RefCell<Vec<(PathBuf, String)>> = RefCell::new(Vec::new());
        let out = IntentScanner::scan_all(&roots, |p, e| {
            warnings.borrow_mut().push((p.to_path_buf(), e.to_string()));
        })
        .unwrap();
        let ids: Vec<&str> = out.iter().map(|c| c.package.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c", "d"]);
        // Scopes match.
        assert_eq!(out[0].scope, IntentScope::Workspace);
        assert_eq!(out[1].scope, IntentScope::User);
        assert_eq!(out[2].scope, IntentScope::Skill("s1".to_string()));
        assert_eq!(out[3].scope, IntentScope::Expert("e1".to_string()));
        assert!(warnings.borrow().is_empty());
    }

    #[test]
    fn within_scope_subdirectories_are_alphabetical() {
        let root = tempdir().unwrap();
        let ws = root.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        // Create out of order on purpose.
        for id in ["zeta", "alpha", "mu"] {
            make_intent(&ws.join(id), id, "ask");
        }

        let roots = IntentRoots {
            workspace: Some(ws),
            user: None,
            extra: Vec::new(),
        };
        let out = IntentScanner::scan_all(&roots, |_, _| {}).unwrap();
        let ids: Vec<&str> = out.iter().map(|c| c.package.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "mu", "zeta"]);
    }

    #[test]
    fn bad_directory_triggers_on_warn_but_scan_continues() {
        let root = tempdir().unwrap();
        let ws = root.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        // Good package.
        make_intent(&ws.join("good"), "good", "ask");
        // Broken package: no meta.json.
        let broken = ws.join("broken");
        std::fs::create_dir(&broken).unwrap();
        write(&broken, "system-prompt.md", "x");

        let warnings: RefCell<Vec<(PathBuf, String)>> = RefCell::new(Vec::new());
        let out = IntentScanner::scan_all(
            &IntentRoots {
                workspace: Some(ws),
                user: None,
                extra: Vec::new(),
            },
            |p, e| {
                warnings.borrow_mut().push((p.to_path_buf(), e.to_string()));
            },
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].package.id, "good");
        let warns = warnings.borrow();
        assert_eq!(warns.len(), 1);
        assert!(warns[0].0.ends_with("broken"));
        assert!(warns[0].1.contains("meta.json missing"));
    }

    #[test]
    fn same_id_in_two_scopes_yields_both() {
        let root = tempdir().unwrap();
        let ws = root.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        make_intent(&ws.join("dup"), "dup", "ask");

        let user = root.path().join("user");
        std::fs::create_dir(&user).unwrap();
        make_intent(&user.join("dup"), "dup", "agent");

        let out = IntentScanner::scan_all(
            &IntentRoots {
                workspace: Some(ws),
                user: Some(user),
                extra: Vec::new(),
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].scope, IntentScope::Workspace);
        assert_eq!(out[0].package.id, "dup");
        assert_eq!(out[0].package.loop_kind, LoopKind::Ask);
        assert_eq!(out[1].scope, IntentScope::User);
        assert_eq!(out[1].package.id, "dup");
        assert_eq!(out[1].package.loop_kind, LoopKind::Agent);
    }

    #[test]
    fn missing_root_returns_empty() {
        let roots = IntentRoots {
            workspace: Some(PathBuf::from("/does/not/exist/opencot/intents")),
            user: None,
            extra: Vec::new(),
        };
        let out = IntentScanner::scan_all(&roots, |_, _| {
            panic!("callback must not fire for missing root");
        })
        .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn extra_root_without_scope_prefix_uses_configured() {
        let root = tempdir().unwrap();
        let extra = root.path().join("extras");
        std::fs::create_dir(&extra).unwrap();
        make_intent(&extra.join("custom"), "custom", "ask");

        let out = IntentScanner::scan_all(
            &IntentRoots {
                workspace: None,
                user: None,
                extra: vec![("plugin-bundle".to_string(), extra)],
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].scope,
            IntentScope::Configured("plugin-bundle".to_string())
        );
    }
}
