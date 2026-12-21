// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `Patch → Commit → apply_commit` pipeline. Modelled on
//! `srd/patch.go::getUpdatedFile`, `patchToCommit`, `applyCommit`,
//! and `processPatch`.
//!
//! The Commit stage is the bridge between a parsed [`Patch`] and the
//! filesystem operations that actually mutate disk: it materialises
//! the new file content for every Update (so we can verify
//! monotonicity + offset bounds in one place), captures old content
//! for Add-overwrites, and folds the `*** Move to:` rename into the
//! target path.

use super::parser::{ActionType, Patch, PatchAction};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// One resolved file change ready for the filesystem adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub action_type: ActionType,
    pub old_content: Option<String>,
    pub new_content: Option<String>,
    /// Rename target — set on Update when `*** Move to:` was used.
    /// `None` for Add / Delete.
    pub move_path: Option<PathBuf>,
}

/// A batch of file changes ready for atomic application.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub changes: BTreeMap<PathBuf, FileChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitError {
    /// Chunk's `orig_index` exceeds the file length.
    OrigIndexOutOfRange {
        path: PathBuf,
        index: usize,
        length: usize,
    },
    /// Chunks overlap or are out of order.
    OverlappingChunks {
        path: PathBuf,
        prev_end: usize,
        next_start: usize,
    },
    /// Add action without `new_file` content (should be unreachable).
    AddMissingContent { path: PathBuf },
    /// Update action without `new_content` (should be unreachable).
    UpdateMissingContent { path: PathBuf },
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OrigIndexOutOfRange {
                path,
                index,
                length,
            } => write!(
                f,
                "{}: chunk.orig_index {index} exceeds file length {length}",
                path.display()
            ),
            Self::OverlappingChunks {
                path,
                prev_end,
                next_start,
            } => write!(
                f,
                "{}: overlapping chunks at {prev_end} > {next_start}",
                path.display()
            ),
            Self::AddMissingContent { path } => {
                write!(f, "ADD action without file content: {}", path.display())
            }
            Self::UpdateMissingContent { path } => {
                write!(f, "UPDATE change for {} has no new content", path.display())
            }
        }
    }
}

impl std::error::Error for CommitError {}

/// Build a [`Commit`] from a parsed [`Patch`] and the original file
/// contents. `orig` is the snapshot taken by the filesystem
/// adapter (`load_files` in the Go reference); the Update branch
/// uses it to materialise the new content, while Add captures it
/// for `old_content` so overwrites can be reported.
pub fn patch_to_commit(
    patch: Patch,
    orig: &std::collections::HashMap<PathBuf, String>,
) -> Result<Commit, CommitError> {
    let mut commit = Commit::default();
    for (path, action) in patch.actions {
        let change = match action.action_type {
            ActionType::Delete => FileChange {
                action_type: ActionType::Delete,
                old_content: orig.get(&path).cloned(),
                new_content: None,
                move_path: None,
            },
            ActionType::Add => {
                let new_content = action
                    .new_file
                    .ok_or_else(|| CommitError::AddMissingContent { path: path.clone() })?;
                let old_content = orig.get(&path).cloned();
                FileChange {
                    action_type: ActionType::Add,
                    old_content,
                    new_content: Some(new_content),
                    move_path: None,
                }
            }
            ActionType::Update => {
                let old = orig.get(&path).cloned().unwrap_or_default();
                let new_content = get_updated_file(&old, &action, &path)?;
                FileChange {
                    action_type: ActionType::Update,
                    old_content: Some(old),
                    new_content: Some(new_content),
                    move_path: action.move_path.clone(),
                }
            }
        };
        commit.changes.insert(path, change);
    }
    Ok(commit)
}

/// Materialise the new file content from the original text + the
/// chunks of an Update action. Mirrors `srd/patch.go::getUpdatedFile`.
pub fn get_updated_file(
    text: &str,
    action: &PatchAction,
    path: &Path,
) -> Result<String, CommitError> {
    if action.action_type != ActionType::Update {
        return Err(CommitError::UpdateMissingContent {
            path: path.to_path_buf(),
        });
    }
    let orig_lines: Vec<&str> = text.split('\n').collect();
    let mut dest_lines: Vec<String> = Vec::new();
    let mut orig_index = 0usize;
    for chunk in &action.chunks {
        if chunk.orig_index > orig_lines.len() {
            return Err(CommitError::OrigIndexOutOfRange {
                path: path.to_path_buf(),
                index: chunk.orig_index,
                length: orig_lines.len(),
            });
        }
        if orig_index > chunk.orig_index {
            return Err(CommitError::OverlappingChunks {
                path: path.to_path_buf(),
                prev_end: orig_index,
                next_start: chunk.orig_index,
            });
        }
        for line in &orig_lines[orig_index..chunk.orig_index] {
            dest_lines.push((*line).to_owned());
        }
        orig_index = chunk.orig_index;
        dest_lines.extend(chunk.ins_lines.iter().cloned());
        orig_index += chunk.del_lines.len();
    }
    for line in &orig_lines[orig_index..] {
        dest_lines.push((*line).to_owned());
    }
    Ok(dest_lines.join("\n"))
}

/// Apply a [`Commit`] via the supplied write / remove callbacks.
/// The caller is responsible for any security checks (path
/// canonicalisation, ignore patterns, parent directory creation) —
/// the callbacks here are pure side-effects.
///
/// Returns the [`AppliedSummary`] recording what happened.
pub fn apply_commit<W, R>(
    commit: Commit,
    mut write: W,
    mut remove: R,
) -> Result<AppliedSummary, CommitError>
where
    W: FnMut(&Path, &str) -> Result<(), CommitError>,
    R: FnMut(&Path) -> Result<(), CommitError>,
{
    let mut summary = AppliedSummary::default();
    for (path, change) in commit.changes {
        match change.action_type {
            ActionType::Delete => {
                remove(&path)?;
                summary.deleted.push(path);
            }
            ActionType::Add => {
                let content = change
                    .new_content
                    .as_ref()
                    .ok_or_else(|| CommitError::AddMissingContent { path: path.clone() })?;
                write(&path, content)?;
                summary.added.push(path);
            }
            ActionType::Update => {
                let content = change
                    .new_content
                    .as_ref()
                    .ok_or_else(|| CommitError::UpdateMissingContent { path: path.clone() })?;
                let target = change.move_path.clone().unwrap_or_else(|| path.clone());
                write(&target, content)?;
                summary.modified.push(path.clone());
                if change.move_path.is_some() {
                    remove(&path)?;
                    summary.moved.push((path, target));
                }
            }
        }
    }
    Ok(summary)
}

/// Summary of what `apply_commit` actually did. Mirrors the v1
/// `AppliedSummary` shape so the public tool response stays
/// compatible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedSummary {
    pub added: Vec<PathBuf>,
    pub modified: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub moved: Vec<(PathBuf, PathBuf)>,
}

impl AppliedSummary {
    pub fn into_json(self) -> serde_json::Value {
        serde_json::json!({
            "added": self.added,
            "modified": self.modified,
            "deleted": self.deleted,
            "moved": self.moved.into_iter()
                .map(|(from, to)| serde_json::json!({"from": from, "to": to}))
                .collect::<Vec<_>>(),
        })
    }
}

// --- inline tests ---------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::apply_patch::parser::{Chunk, PatchAction};

    fn chunk_at(index: usize, del: &[&str], ins: &[&str]) -> Chunk {
        Chunk {
            orig_index: index,
            del_lines: del.iter().map(|s| s.to_string()).collect(),
            ins_lines: ins.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn get_updated_file_splices_simple_replacement() {
        let text = "alpha\nbeta\ngamma";
        let action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: vec![chunk_at(1, &["beta"], &["BETA"])],
            move_path: None,
        };
        let new = get_updated_file(text, &action, Path::new("a")).unwrap();
        assert_eq!(new, "alpha\nBETA\ngamma");
    }

    #[test]
    fn get_updated_file_handles_multiple_chunks_in_order() {
        let text = "a\nb\nc\nd\ne";
        let action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: vec![
                chunk_at(0, &["a"], &["A"]),
                chunk_at(2, &["c"], &["C"]),
                chunk_at(4, &["e"], &["E"]),
            ],
            move_path: None,
        };
        let new = get_updated_file(text, &action, Path::new("a")).unwrap();
        assert_eq!(new, "A\nb\nC\nd\nE");
    }

    #[test]
    fn get_updated_file_rejects_overlapping_chunks() {
        let text = "a\nb\nc";
        let action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: vec![
                chunk_at(0, &["a", "b"], &["A", "B"]),
                chunk_at(1, &["b"], &["B'"]),
            ],
            move_path: None,
        };
        let err = get_updated_file(text, &action, Path::new("a")).unwrap_err();
        assert!(matches!(err, CommitError::OverlappingChunks { .. }));
    }

    #[test]
    fn get_updated_file_rejects_out_of_range_orig_index() {
        let text = "a\nb";
        let action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: vec![chunk_at(5, &[], &["Z"])],
            move_path: None,
        };
        let err = get_updated_file(text, &action, Path::new("a")).unwrap_err();
        assert!(matches!(err, CommitError::OrigIndexOutOfRange { .. }));
    }

    #[test]
    fn get_updated_file_supports_pure_addition_at_start() {
        // An empty input splits as `[""]` — the trailing empty
        // string is preserved by `get_updated_file` as a trailing
        // empty line. Matches `srd/patch.go::getUpdatedFile`.
        let text = "";
        let action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: vec![chunk_at(0, &[], &["hello", "world"])],
            move_path: None,
        };
        let new = get_updated_file(text, &action, Path::new("a")).unwrap();
        assert_eq!(new, "hello\nworld\n");
    }

    #[test]
    fn patch_to_commit_preserves_old_content_for_overwrite() {
        let mut patch = Patch::default();
        patch.actions.insert(
            PathBuf::from("a.txt"),
            PatchAction {
                action_type: ActionType::Add,
                new_file: Some("new".to_owned()),
                chunks: Vec::new(),
                move_path: None,
            },
        );
        let mut orig = std::collections::HashMap::new();
        orig.insert(PathBuf::from("a.txt"), "old".to_owned());
        let commit = patch_to_commit(patch, &orig).unwrap();
        let change = &commit.changes[&PathBuf::from("a.txt")];
        assert_eq!(change.action_type, ActionType::Add);
        assert_eq!(change.old_content.as_deref(), Some("old"));
        assert_eq!(change.new_content.as_deref(), Some("new"));
    }

    #[test]
    fn apply_commit_dispatches_to_write_and_remove_callbacks() {
        let commit = Commit {
            changes: BTreeMap::from_iter(vec![
                (
                    PathBuf::from("add.txt"),
                    FileChange {
                        action_type: ActionType::Add,
                        old_content: None,
                        new_content: Some("hello".to_owned()),
                        move_path: None,
                    },
                ),
                (
                    PathBuf::from("del.txt"),
                    FileChange {
                        action_type: ActionType::Delete,
                        old_content: None,
                        new_content: None,
                        move_path: None,
                    },
                ),
                (
                    PathBuf::from("rename.txt"),
                    FileChange {
                        action_type: ActionType::Update,
                        old_content: None,
                        new_content: Some("moved".to_owned()),
                        move_path: Some(PathBuf::from("renamed.txt")),
                    },
                ),
            ]),
        };
        let mut written = Vec::<(PathBuf, String)>::new();
        let mut removed = Vec::<PathBuf>::new();
        let summary = apply_commit(
            commit,
            |path, content| {
                written.push((path.to_path_buf(), content.to_owned()));
                Ok(())
            },
            |path| {
                removed.push(path.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written.len(), 2);
        assert!(removed.contains(&PathBuf::from("del.txt")));
        assert!(removed.contains(&PathBuf::from("rename.txt")));
        assert_eq!(summary.added, vec![PathBuf::from("add.txt")]);
        assert_eq!(summary.modified, vec![PathBuf::from("rename.txt")]);
        assert_eq!(summary.deleted, vec![PathBuf::from("del.txt")]);
        assert_eq!(
            summary.moved,
            vec![(PathBuf::from("rename.txt"), PathBuf::from("renamed.txt"))]
        );
    }
}
