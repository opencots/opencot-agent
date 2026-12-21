// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `get_changed_files` — diff a git repository and return the paths
//! the agent has touched. Mirrors Copilot's
//! `getChangedFilesTool.tsx` (source / staged / any).

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::{canonical_root, secure_path},
    security::IgnorePatternSet,
};
use async_trait::async_trait;
use git2::{DiffDelta, DiffOptions, Repository, StatusOptions};
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const GET_CHANGED_FILES_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "repositoryPath": {"type": "string"},
        "sourceControlState": {
            "type": "string",
            "enum": ["workingTree", "staged", "any"],
            "default": "workingTree"
        }
    },
    "additionalProperties": false
}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceControlState {
    WorkingTree,
    Staged,
    Any,
}

impl SourceControlState {
    fn parse(value: Option<&str>) -> Result<Self, ToolError> {
        match value.unwrap_or("workingTree") {
            "workingTree" => Ok(Self::WorkingTree),
            "staged" => Ok(Self::Staged),
            "any" => Ok(Self::Any),
            other => Err(ToolError::InvalidArguments(format!(
                "get_changed_files: unknown sourceControlState `{other}`"
            ))),
        }
    }
}

pub struct GetChangedFilesTool {
    root: PathBuf,
    ignore: Arc<IgnorePatternSet>,
}

impl GetChangedFilesTool {
    pub fn new(root: impl AsRef<Path>, ignore: Arc<IgnorePatternSet>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            ignore,
        })
    }
}

#[async_trait]
impl ToolExecutor for GetChangedFilesTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        // The scope carries the workspace this call belongs to; the field is
        // only the directory the host process happened to start in.
        let scope_root = request.workspace_root_or(&self.root);
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let state = SourceControlState::parse(
            request
                .arguments
                .get("sourceControlState")
                .and_then(|value| value.as_str()),
        )?;
        let repo_path = match request
            .arguments
            .get("repositoryPath")
            .and_then(|value| value.as_str())
        {
            Some(relative) => secure_path(&scope_root, relative)?,
            None => scope_root.clone(),
        };

        let ignore = Arc::clone(&self.ignore);
        let root = scope_root.clone();
        let outcome =
            tokio::task::spawn_blocking(move || collect(repo_path, state, &root, &ignore))
                .await
                .map_err(|error| {
                    ToolError::Io(std::io::Error::other(format!(
                        "get_changed_files: blocking task panicked: {error}"
                    )))
                })??;

        Ok(ToolResult::json(json!({
            "results": outcome.entries,
            "count": outcome.entries.len(),
            "state": outcome.state_label,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

#[derive(Default)]
struct DiffOutcome {
    entries: Vec<serde_json::Value>,
    state_label: &'static str,
}

fn collect(
    repo_path: PathBuf,
    state: SourceControlState,
    root: &Path,
    ignore: &IgnorePatternSet,
) -> Result<DiffOutcome, ToolError> {
    let repo = Repository::open(&repo_path).map_err(|error| {
        ToolError::InvalidArguments(format!(
            "get_changed_files: `{}` is not a git repository: {error}",
            repo_path.display()
        ))
    })?;
    let workdir = repo
        .workdir()
        .ok_or_else(|| ToolError::InvalidArguments("bare repository has no working tree".into()))?;
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let state_label: &'static str;

    match state {
        SourceControlState::WorkingTree => {
            state_label = "workingTree";
            let mut options = DiffOptions::new();
            options.include_untracked(true).include_ignored(false);
            let diff = repo
                .diff_index_to_workdir(None, Some(&mut options))
                .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
            for delta in diff.deltas() {
                record_delta(&delta, root, ignore, &mut entries)?;
            }
        }
        SourceControlState::Staged => {
            state_label = "staged";
            let head_tree = repo.head().ok().and_then(|head| head.peel_to_tree().ok());
            let mut options = DiffOptions::new();
            options.include_untracked(false);
            let tree = head_tree.ok_or_else(|| {
                ToolError::InvalidArguments("repository has no HEAD commit".into())
            })?;
            let diff = repo
                .diff_tree_to_index(Some(&tree), None, Some(&mut options))
                .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
            for delta in diff.deltas() {
                record_delta(&delta, root, ignore, &mut entries)?;
            }
        }
        SourceControlState::Any => {
            state_label = "any";
            let mut options = StatusOptions::new();
            options
                .include_untracked(true)
                .include_ignored(false)
                .recurse_untracked_dirs(true);
            let statuses = repo
                .statuses(Some(&mut options))
                .map_err(|error| ToolError::Io(std::io::Error::other(error.to_string())))?;
            for entry in statuses.iter() {
                let path = entry.path().map(PathBuf::from).ok_or_else(|| {
                    ToolError::Io(std::io::Error::other("status entry missing path"))
                })?;
                if path.as_os_str().is_empty() {
                    continue;
                }
                let full = workdir.join(&path);
                if ignore.is_ignored(&full) {
                    continue;
                }
                let relative = full.strip_prefix(root).map_or_else(
                    |_| path.display().to_string(),
                    |p| p.to_string_lossy().replace('\\', "/"),
                );
                entries.push(json!({
                    "path": relative,
                    "status": label_status(entry.status()),
                }));
            }
        }
    }
    // Sort by path for stable output.
    entries.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or("")
            .cmp(b["path"].as_str().unwrap_or(""))
    });
    Ok(DiffOutcome {
        entries,
        state_label,
    })
}

fn record_delta(
    delta: &DiffDelta,
    root: &Path,
    ignore: &IgnorePatternSet,
    entries: &mut Vec<serde_json::Value>,
) -> Result<(), ToolError> {
    let path = delta
        .new_file()
        .path()
        .or_else(|| delta.old_file().path())
        .ok_or_else(|| ToolError::Io(std::io::Error::other("delta missing path")))?;
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let full = root.join(path);
    if ignore.is_ignored(&full) {
        return Ok(());
    }
    let relative = full.strip_prefix(root).map_or_else(
        |_| path.display().to_string(),
        |p| p.to_string_lossy().replace('\\', "/"),
    );
    entries.push(json!({
        "path": relative,
        "status": label_delta(delta.status()),
    }));
    Ok(())
}

fn label_status(status: git2::Status) -> &'static str {
    if status.is_conflicted() {
        return "conflicted";
    }
    if status.is_index_renamed() || status.is_wt_renamed() {
        return "renamed";
    }
    if status.is_index_typechange() || status.is_wt_typechange() {
        return "typechange";
    }
    if status.is_index_deleted() || status.is_wt_deleted() {
        return "deleted";
    }
    if status.is_index_modified() || status.is_wt_modified() {
        return "modified";
    }
    if status.is_index_new() || status.is_wt_new() {
        return "new";
    }
    "unknown"
}

fn label_delta(status: git2::Delta) -> &'static str {
    match status {
        git2::Delta::Added => "added",
        git2::Delta::Deleted => "deleted",
        git2::Delta::Modified => "modified",
        git2::Delta::Renamed => "renamed",
        git2::Delta::Copied => "copied",
        git2::Delta::Typechange => "typechange",
        git2::Delta::Unmodified => "unmodified",
        git2::Delta::Untracked => "untracked",
        git2::Delta::Ignored => "ignored",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::Repository;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> GetChangedFilesTool {
        let ignore = Arc::new(IgnorePatternSet::load(dir).unwrap());
        GetChangedFilesTool::new(dir, ignore).unwrap()
    }

    fn init_repo(dir: &Path) -> Repository {
        let repo = Repository::init(dir).unwrap();
        // The host's `init.defaultBranch` may be `main` (git 2.28+);
        // git2 0.19 still resolves HEAD via `refs/heads/master` in
        // some code paths, so force the initial branch name through
        // the local config (always writable) before any commit.
        repo.set_head("refs/heads/master").unwrap();
        // Configure a user so the initial commit works on platforms
        // where Git refuses to commit without one.
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Tester").unwrap();
            config.set_str("user.email", "tester@example.com").unwrap();
        }
        std::fs::write(dir.join("seed.txt"), "seed\n").unwrap();
        let commit_oid = {
            let mut index = repo.index().unwrap();
            index.add_path(Path::new("seed.txt")).unwrap();
            index.write().unwrap();
            let tree_id = index.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = repo.signature().unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
                .unwrap()
        };
        // Move the ref to `refs/heads/master` explicitly because git2
        // picked whatever the host's `init.defaultBranch` said.
        repo.reference(
            "refs/heads/master",
            commit_oid,
            true,
            "test: rename initial branch to master",
        )
        .unwrap();
        repo.set_head("refs/heads/master").unwrap();
        repo
    }

    #[tokio::test]
    async fn detects_working_tree_modifications() {
        let dir = tempdir().unwrap();
        let _repo = init_repo(dir.path());
        std::fs::write(dir.path().join("seed.txt"), "seed\nmore\n").unwrap();
        std::fs::write(dir.path().join("added.txt"), "new\n").unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_changed_files",
                    json!({"sourceControlState": "workingTree"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"added.txt"));
        assert!(paths.contains(&"seed.txt"));
        assert_eq!(result.output["state"], json!("workingTree"));
    }

    #[tokio::test]
    async fn detects_staged_changes() {
        let dir = tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::write(dir.path().join("staged.txt"), "stage\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("staged.txt")).unwrap();
        index.write().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_changed_files",
                    json!({"sourceControlState": "staged"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"staged.txt"));
    }

    #[tokio::test]
    async fn rejects_non_git_directory() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(ToolInvocationId::new("i"), "get_changed_files", json!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn rejects_invalid_source_state() {
        let dir = tempdir().unwrap();
        let _repo = init_repo(dir.path());
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_changed_files",
                    json!({"sourceControlState": "garbage"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("unknown sourceControlState"));
    }

    #[tokio::test]
    async fn respects_ignore_patterns() {
        let dir = tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        std::fs::write(dir.path().join("node_modules/x.txt"), "x").unwrap();
        std::fs::write(dir.path().join("kept.txt"), "k").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("node_modules/x.txt")).unwrap();
        index.add_path(Path::new("kept.txt")).unwrap();
        index.write().unwrap();
        std::fs::write(dir.path().join(".copencignore"), "node_modules/\n").unwrap();
        // Use `any` so we see both staged-new entries together; `workingTree`
        // only diffs index→workdir and would not report a file that's already
        // in both. The ignore-pattern filter is what we want to exercise here.
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "get_changed_files",
                    json!({"sourceControlState": "any"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let paths: Vec<&str> = result.output["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert!(
            paths.iter().any(|p| p.ends_with("kept.txt")),
            "kept.txt should be returned, got: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains("node_modules")),
            "node_modules/* should be filtered, got: {paths:?}"
        );
    }
}
