// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Filesystem adapter for the `Patch → Commit → apply_commit`
//! pipeline. Wraps the pure commit logic in a `SecureFs` that
//! routes every path through `secure_path` + `IgnorePatternSet`
//! and surfaces filesystem failures as [`ToolError`].
//!
//! Mirrors the `OpenFn` / `WriteFn` / `RemoveFn` injection in
//! `srd/patch.go::processPatch` — but instead of three loose
//! function pointers we package the security checks behind a
//! single async [`FileSystem`] trait so the surface stays narrow.

use super::commit::{patch_to_commit, AppliedSummary};
use super::parser::{text_to_patch, ActionType};
use crate::error::ToolError;
use crate::security::paths::secure_path;
use crate::security::IgnorePatternSet;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Result of [`apply_patch`] — either a structured summary of
/// every file touched, or a parse / commit error.
pub type ApplyOutcome = Result<AppliedSummary, ToolError>;

/// Read / write / remove abstraction. Lets the pipeline be tested
/// without touching disk.
pub trait FileSystem: Send + Sync {
    fn open<'a>(
        &'a self,
        path: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, ToolError>> + Send + 'a>>;
    fn write<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>;
    fn remove<'a>(
        &'a self,
        path: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>;
}

/// Real-disk implementation that enforces workspace-relative paths
/// and the supplied ignore patterns. Owns both ends so it can live
/// inside `ApplyPatchTool` without leaking memory.
#[derive(Clone)]
pub struct SecureFs {
    pub root: PathBuf,
    pub ignore: Arc<IgnorePatternSet>,
}

impl FileSystem for SecureFs {
    fn open<'a>(
        &'a self,
        path: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, ToolError>> + Send + 'a>>
    {
        Box::pin(async move {
            let safe = secure_path(&self.root, path)?;
            // Missing files surface as `NotFound` so the loader
            // skips them — matches `srd/patch.go::loadFiles`. The
            // parser then sees the path as absent, which is what
            // `UpdateMissingWithContext` and `DeleteMissingFile`
            // check for.
            if !safe.exists() {
                return Err(ToolError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("{} does not exist", path.display()),
                )));
            }
            if self.ignore.is_ignored(&safe) {
                return Err(ToolError::PathDenied {
                    path: path.display().to_string(),
                });
            }
            Ok(tokio::fs::read_to_string(&safe).await?)
        })
    }

    fn write<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>
    {
        Box::pin(async move {
            let safe = secure_path(&self.root, path)?;
            if self.ignore.is_ignored(&safe) {
                return Err(ToolError::PathDenied {
                    path: path.display().to_string(),
                });
            }
            if let Some(parent) = safe.parent() {
                if !parent.as_os_str().is_empty() {
                    tokio::fs::create_dir_all(parent).await?;
                }
            }
            tokio::fs::write(&safe, content.as_bytes()).await?;
            Ok(())
        })
    }

    fn remove<'a>(
        &'a self,
        path: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>
    {
        Box::pin(async move {
            let safe = secure_path(&self.root, path)?;
            if self.ignore.is_ignored(&safe) {
                return Err(ToolError::PathDenied {
                    path: path.display().to_string(),
                });
            }
            if safe.exists() {
                tokio::fs::remove_file(&safe).await?;
            }
            Ok(())
        })
    }
}

/// Top-level entry point — `srd/patch.go::processPatch` with the
/// security wrapper. Loads every file the patch mentions, parses,
/// builds the Commit, and dispatches via the supplied
/// [`FileSystem`].
pub async fn apply_patch<F: FileSystem + ?Sized>(fs: &F, patch_text: &str) -> ApplyOutcome {
    let trimmed =
        patch_text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\n' || ch == '\r');
    let normalised = format!("{trimmed}\n");

    // 1. Load originals for every file the patch mentions. Missing
    // files are left out of the map entirely (matching Go's
    // `loadFiles`); the parser then distinguishes
    // `UpdateMissingWithContext` (hard error) from a successful
    // only-additions Update-on-missing (converted to Add).
    let needed_paths = identify_files_needed(&normalised);
    let mut orig: HashMap<PathBuf, String> = HashMap::with_capacity(needed_paths.len());
    for path in needed_paths {
        match fs.open(&path).await {
            Ok(content) => {
                orig.insert(path, content);
            }
            Err(ToolError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(other) => return Err(other),
        }
    }

    // 2. Parse the patch.
    let (patch, _fuzz) = text_to_patch(&normalised, &orig)
        .map_err(|error| ToolError::InvalidArguments(format!("apply_patch: {error}")))?;

    // 3. Materialise the commit.
    let commit = patch_to_commit(patch, &orig)
        .map_err(|error| ToolError::InvalidArguments(format!("apply_patch: {error}")))?;

    // 4. Dispatch.
    let mut summary = AppliedSummary::default();
    for (path, change) in commit.changes {
        match change.action_type {
            ActionType::Delete => {
                fs.remove(&path).await?;
                summary.deleted.push(path);
            }
            ActionType::Add => {
                let content = change.new_content.as_ref().ok_or_else(|| {
                    ToolError::InvalidArguments(format!(
                        "apply_patch: ADD action without content for `{}`",
                        path.display()
                    ))
                })?;
                fs.write(&path, content).await?;
                summary.added.push(path);
            }
            ActionType::Update => {
                let content = change.new_content.as_ref().ok_or_else(|| {
                    ToolError::InvalidArguments(format!(
                        "apply_patch: UPDATE action without new content for `{}`",
                        path.display()
                    ))
                })?;
                let target = change.move_path.clone().unwrap_or_else(|| path.clone());
                fs.write(&target, content).await?;
                summary.modified.push(path.clone());
                if change.move_path.is_some() {
                    fs.remove(&path).await?;
                    summary.moved.push((path, target));
                }
            }
        }
    }
    Ok(summary)
}

/// Scan the patch text for file paths it references. Order:
/// Update first, then Delete, then Add. Mirrors the Go
/// `identifyFilesNeeded` + `identifyFilesAdded` combination so
/// every relevant file is loaded before the parser runs.
pub fn identify_files_needed(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("*** Update File: ") {
            out.push(PathBuf::from(path.trim()));
        }
    }
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("*** Delete File: ") {
            out.push(PathBuf::from(path.trim()));
        }
    }
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            out.push(PathBuf::from(path.trim()));
        }
    }
    out
}

// --- inline tests ---------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// In-memory filesystem for end-to-end tests.
    #[derive(Default)]
    struct MemoryFs {
        files: Mutex<BTreeMap<PathBuf, String>>,
    }

    impl MemoryFs {
        fn snapshot(&self, path: &Path) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
    }

    impl FileSystem for MemoryFs {
        fn open<'a>(
            &'a self,
            path: &'a Path,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, ToolError>> + Send + 'a>,
        > {
            Box::pin(async move {
                match self.files.lock().unwrap().get(path).cloned() {
                    Some(content) => Ok(content),
                    None => Err(ToolError::Io(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("{} does not exist", path.display()),
                    ))),
                }
            })
        }

        fn write<'a>(
            &'a self,
            path: &'a Path,
            content: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.files
                    .lock()
                    .unwrap()
                    .insert(path.to_path_buf(), content.to_owned());
                Ok(())
            })
        }

        fn remove<'a>(
            &'a self,
            path: &'a Path,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ToolError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.files.lock().unwrap().remove(path);
                Ok(())
            })
        }
    }

    #[test]
    fn identify_files_needed_collects_update_delete_add_in_priority() {
        let text = "*** Begin Patch\n\
                    *** Update File: a.txt\n\
                    *** Delete File: b.txt\n\
                    *** Add File: c.txt\n\
                    *** End Patch\n";
        let paths = identify_files_needed(text);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("a.txt"),
                PathBuf::from("b.txt"),
                PathBuf::from("c.txt"),
            ]
        );
    }

    #[tokio::test]
    async fn apply_patch_updates_existing_file_with_replace() {
        // Go's chunk model treats ` beta\n+ BETA` as "anchor at
        // beta, insert BETA after" (context preserved). To replace
        // a line, the patch uses `-beta\n+BETA` (delete + insert).
        let fs = MemoryFs::default();
        fs.write_sync(Path::new("a.txt"), "alpha\nbeta\ngamma");
        let patch = "*** Begin Patch\n*** Update File: a.txt\n-beta\n+BETA\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert_eq!(summary.modified, vec![PathBuf::from("a.txt")]);
        assert_eq!(
            fs.snapshot(Path::new("a.txt")).as_deref(),
            Some("alpha\nBETA\ngamma")
        );
    }

    #[tokio::test]
    async fn apply_patch_preserves_context_lines() {
        // Mirror test: context line ` beta` matches "beta" but the
        // context itself is preserved; `+ BETA` inserts after it.
        let fs = MemoryFs::default();
        fs.write_sync(Path::new("a.txt"), "alpha\nbeta\ngamma");
        let patch = "*** Begin Patch\n*** Update File: a.txt\n beta\n+ BETA\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert_eq!(summary.modified, vec![PathBuf::from("a.txt")]);
        assert_eq!(
            fs.snapshot(Path::new("a.txt")).as_deref(),
            Some("alpha\nbeta\n BETA\ngamma")
        );
    }

    #[tokio::test]
    async fn apply_patch_add_overwrites_existing_file() {
        let fs = MemoryFs::default();
        fs.write_sync(Path::new("a.txt"), "old");
        let patch = "*** Begin Patch\n*** Add File: a.txt\n+brand new\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert_eq!(summary.added, vec![PathBuf::from("a.txt")]);
        assert_eq!(
            fs.snapshot(Path::new("a.txt")).as_deref(),
            Some("brand new")
        );
    }

    #[tokio::test]
    async fn apply_patch_delete_removes_existing() {
        let fs = MemoryFs::default();
        fs.write_sync(Path::new("obsolete.txt"), "delete me");
        let patch = "*** Begin Patch\n*** Delete File: obsolete.txt\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert_eq!(summary.deleted, vec![PathBuf::from("obsolete.txt")]);
        assert!(fs.snapshot(Path::new("obsolete.txt")).is_none());
    }

    #[tokio::test]
    async fn apply_patch_missing_begin_is_auto_prepended() {
        let fs = MemoryFs::default();
        let patch = "*** Add File: a.txt\n+hello\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert_eq!(summary.added, vec![PathBuf::from("a.txt")]);
        assert_eq!(fs.snapshot(Path::new("a.txt")).as_deref(), Some("hello"));
    }

    #[tokio::test]
    async fn apply_patch_renames_via_move_to() {
        let fs = MemoryFs::default();
        fs.write_sync(Path::new("old.txt"), "alpha\nbeta\n");
        let patch = "*** Begin Patch\n*** Update File: old.txt\n*** Move to: new.txt\n-beta\n+BETA\n*** End Patch\n";
        let summary = apply_patch(&fs, patch).await.unwrap();
        assert!(fs.snapshot(Path::new("old.txt")).is_none());
        assert_eq!(
            fs.snapshot(Path::new("new.txt")).as_deref(),
            Some("alpha\nBETA\n")
        );
        assert_eq!(
            summary.moved,
            vec![(PathBuf::from("old.txt"), PathBuf::from("new.txt"))]
        );
    }

    impl MemoryFs {
        /// Sync helper for test setup; bypasses the async trait
        /// since `MemoryFs::write` is the only path that mutates
        /// the map and tests construct initial state before any
        /// patch runs.
        fn write_sync(&self, path: &Path, content: &str) {
            self.files
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), content.to_owned());
        }
    }
}
