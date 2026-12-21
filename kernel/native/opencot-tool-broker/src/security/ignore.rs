// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Workspace ignore-file parsing (`.copencignore` / `.copilotignore`).
//!
//! We support both filenames for cross-compatibility with Copilot users.
//! `.copilotignore` is loaded first (when present) so legacy users get
//! their existing behaviour; `.copencignore` overrides / extends it.
//! Empty lines and `#` comments are skipped; everything else is fed to
//! [`globset::Glob`] verbatim. Patterns are matched against the path
//! relative to the workspace root.

use crate::error::ToolError;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Default excludes — applied before any ignore file is read so that
/// even an empty workspace never exposes its dependency / build
/// directories to a tool. Mirrors the Copilot defaults in
/// `defaultIgnore.ts`.
pub const DEFAULT_IGNORES: &[&str] = &[
    "node_modules",
    ".git",
    ".next",
    ".nuxt",
    "dist",
    "build",
    "out",
    "target",
    ".opencot",
    ".vscode",
];

const IGNORE_FILES: &[&str] = &[".copilotignore", ".copencignore"];

/// Expand a single ignore pattern into the equivalent globset
/// patterns. Patterns mirror gitignore semantics:
/// - `"secret"`  → matches `secret` (root) or `**/secret` (nested)
/// - `"secret/"` → also matches anything under `secret/`
/// - `"*.tmp"`   → matches at any depth (recursive via `**/*.tmp`)
fn expand_pattern(pattern: &str) -> Vec<String> {
    let trimmed = pattern.trim_end_matches('/');
    let mut out = vec![trimmed.to_owned(), format!("**/{trimmed}")];
    // Treat trailing slash as "and everything inside", and a
    // single-segment pattern (no slash) as "match the directory at any
    // depth and its contents".
    let is_directory_like = pattern.ends_with('/') || !trimmed.contains('/');
    if is_directory_like {
        out.push(format!("{trimmed}/**"));
        out.push(format!("**/{trimmed}/**"));
    }
    out
}

#[derive(Clone)]
pub struct IgnorePatternSet {
    root: PathBuf,
    patterns: Arc<GlobSet>,
}

impl IgnorePatternSet {
    /// Build a pattern set for `workspace_root`. Missing ignore files
    /// are not an error; only IO failures when reading an existing file
    /// propagate.
    pub fn load(workspace_root: &Path) -> Result<Self, ToolError> {
        let root = workspace_root.to_path_buf();
        let mut builder = GlobSetBuilder::new();
        for default in DEFAULT_IGNORES {
            for pattern in expand_pattern(default) {
                let glob = Glob::new(&pattern).map_err(|error| {
                    ToolError::InvalidArguments(format!(
                        "invalid default ignore pattern {pattern}: {error}"
                    ))
                })?;
                builder.add(glob);
            }
        }
        for ignore_file in IGNORE_FILES {
            let path = root.join(ignore_file);
            if !path.exists() {
                continue;
            }
            let raw = std::fs::read_to_string(&path)?;
            Self::extend_from_lines(&mut builder, &raw, ignore_file)?;
        }
        let patterns = Arc::new(builder.build().map_err(|error| {
            ToolError::InvalidArguments(format!("invalid ignore glob set: {error}"))
        })?);
        Ok(Self { root, patterns })
    }

    fn extend_from_lines(
        builder: &mut GlobSetBuilder,
        raw: &str,
        ignore_file: &str,
    ) -> Result<(), ToolError> {
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            for pattern in expand_pattern(line) {
                let glob = Glob::new(&pattern).map_err(|error| {
                    ToolError::InvalidArguments(format!(
                        "invalid ignore pattern {pattern} in {ignore_file}: {error}"
                    ))
                })?;
                builder.add(glob);
            }
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// True when `path` is ignored. `path` may be absolute or relative
    /// to the workspace root; both forms are matched through the
    /// expanded glob set, so callers can pass either without thinking
    /// about canonicalisation.
    pub fn is_ignored(&self, path: &Path) -> bool {
        if self.patterns.is_match(path) {
            return true;
        }
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        self.patterns.is_match(relative)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[test]
    fn defaults_always_match_common_artifacts() {
        let dir = tempdir().unwrap();
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        for ignored in ["node_modules", "dist", "build", "target", ".git"] {
            assert!(
                set.is_ignored(Path::new(ignored)),
                "expected {ignored} to be ignored"
            );
        }
        assert!(!set.is_ignored(Path::new("src/main.rs")));
    }

    #[test]
    fn copencignore_extends_the_default_set() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "secret/\n# comment\n\n*.tmp\n");
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("secret/keys.env")));
        assert!(set.is_ignored(Path::new("logs/scratch.tmp")));
        assert!(!set.is_ignored(Path::new("src/lib.rs")));
    }

    #[test]
    fn copilotignore_is_picked_up_for_back_compat() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copilotignore", "legacy/\n");
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("legacy/file.txt")));
    }

    #[test]
    fn both_ignore_files_coexist() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copilotignore", "a/\n");
        write(dir.path(), ".copencignore", "b/\n");
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("a/x")));
        assert!(set.is_ignored(Path::new("b/x")));
    }

    #[test]
    fn missing_ignore_file_is_not_an_error() {
        let dir = tempdir().unwrap();
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("node_modules/foo")));
        assert!(!set.is_ignored(Path::new("src/lib.rs")));
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            ".copencignore",
            "# header\n\nsecret/\n   \n# trailing\n",
        );
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("secret/keys.env")));
    }

    #[test]
    fn nested_match_under_root() {
        let dir = tempdir().unwrap();
        write(dir.path(), ".copencignore", "*.log\n");
        let set = IgnorePatternSet::load(dir.path()).unwrap();
        assert!(set.is_ignored(Path::new("pkg/inner.log")));
    }
}
