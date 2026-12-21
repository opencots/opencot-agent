// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `skill_load` — read one installed skill's instructions by id.
//!
//! An agent on `skills: auto` is handed the id, name and one-line description
//! of every installed skill (see `agents::pinned`). That is enough to choose
//! one and not enough to use it, so the prompt tells the model to call this.
//!
//! ## Why the catalog decides the directory
//!
//! One id can exist in several roots at once — `<workspace>/.opencot/skills/`,
//! the user-data root, a plugin's `skills/`, the app bundle — and the loader's
//! precedence (`workspace > user > plugin > app`) is what says which copy is
//! the skill. Guessing a single root would be wrong for both of the common
//! cases: bundled skills (`code-review`, `commit`, …) live in the app directory
//! and are absent from the user root, and a workspace override lives nowhere
//! else. `skill_packages` already holds the answer per row — `sourceDir` — so
//! this tool reads the same table the prompt was built from, and the two can
//! never disagree about which file is "the" skill.
//!
//! ## Why a second connection instead of the host state
//!
//! `HostState.runtime` is a `rusqlite::Connection` behind a `Mutex`, and a tool
//! runs during a turn, not during the RPC that built the state. Reaching for
//! that lock from here would either serialise every read behind the write path
//! or deadlock against a caller that already holds it. `runtime_path` exists for
//! exactly this (see its docs — the provider gateway needed the same thing), and
//! a short read-only connection to a WAL database is cheaper than the risk.

use crate::skill_store;
use async_trait::async_trait;
use opencot_protocol::ids::SkillId;
use opencot_protocol::skills::SkillPackageRecord;
use opencot_protocol::ToolInvocationId;
use opencot_tool_broker::execution::ToolExecutor;
use opencot_tool_broker::{
    checked_skill_id, read_skill_document, ToolError, ToolInvocation, ToolResult,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

pub struct SkillLoadTool {
    runtime_path: PathBuf,
}

impl SkillLoadTool {
    pub fn new(runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime_path: runtime_path.into(),
        }
    }
}

#[async_trait]
impl ToolExecutor for SkillLoadTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        let raw = request
            .arguments
            .get("skillId")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("skill_load requires a skillId string".into())
            })?;
        let skill_id = checked_skill_id(raw)?.to_owned();
        let scopes = invocation_scopes(&request);

        let runtime_path = self.runtime_path.clone();
        let lookup = skill_id.clone();
        let directory = tokio::task::spawn_blocking(move || {
            resolve_skill_dir(&runtime_path, &lookup, &scopes)
        })
        .await
        .map_err(|error| {
            ToolError::Io(std::io::Error::other(format!(
                "skill_load lookup task failed: {error}"
            )))
        })??;

        let Some(directory) = directory else {
            return Err(ToolError::InvalidArguments(format!(
                "skill {skill_id} is not installed — list the catalog again before choosing one"
            )));
        };
        let document = read_skill_document(&directory, &skill_id).await?;
        Ok(ToolResult {
            output: json!({
                "skillId": skill_id,
                "path": document.path.to_string_lossy(),
                "body": document.body,
            }),
            operation_id: None,
        })
    }

    /// Reading is a single filesystem call with nothing to abort half-way; the
    /// trait requires the member, and a no-op is the honest implementation.
    async fn cancel(&self, _id: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

/// The workspace scopes this invocation may be resolved against, best first.
///
/// A row's `scope_key` is the workspace *root*; the id is carried as well
/// because a caller that only knows the id should still match its own override
/// rather than silently falling through to the machine-wide copy.
fn invocation_scopes(request: &ToolInvocation) -> Vec<String> {
    let Some(scope) = request.scope.as_ref() else {
        return Vec::new();
    };
    [scope.workspace_root.clone(), scope.workspace_id.clone()]
        .into_iter()
        .flatten()
        .filter(|value| !value.trim().is_empty())
        .collect()
}

/// Ask the catalog which directory a skill id lives in.
fn resolve_skill_dir(
    runtime_path: &Path,
    skill_id: &str,
    scopes: &[String],
) -> Result<Option<PathBuf>, ToolError> {
    use rusqlite::{Connection, OpenFlags};

    let conn = Connection::open_with_flags(runtime_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| {
            ToolError::Io(std::io::Error::other(format!(
                "open skill catalog {}: {error}",
                runtime_path.display()
            )))
        })?;
    let rows = skill_store::records_by_id(&conn, &SkillId::new(skill_id)).map_err(|error| {
        ToolError::Io(std::io::Error::other(format!(
            "read skill catalog {}: {error:#}",
            runtime_path.display()
        )))
    })?;
    Ok(chosen_row(&rows, scopes)
        .and_then(|row| row.source_dir.as_deref())
        .map(PathBuf::from))
}

/// Which row of one id is the skill.
///
/// `(names_this_workspace, authority_rank)` in one comparison, so the loader's
/// precedence is expressed once: a row naming this workspace beats every
/// machine-wide one, and among those `user > plugin > builtin`. A row with no
/// `source_dir` cannot be read and is dropped rather than chosen and then failed
/// on — a stale row must not shadow a real copy.
fn chosen_row<'a>(
    rows: &'a [SkillPackageRecord],
    scopes: &[String],
) -> Option<&'a SkillPackageRecord> {
    rows.iter()
        .filter(|row| {
            row.source_dir
                .as_deref()
                .is_some_and(|directory| !directory.trim().is_empty())
        })
        .max_by_key(|row| {
            (
                names_this_workspace(row, scopes),
                row.origin.authority_rank(),
            )
        })
}

fn names_this_workspace(row: &SkillPackageRecord, scopes: &[String]) -> bool {
    let key = normalise(&row.scope_key);
    if key.is_empty() {
        return false;
    }
    scopes.iter().any(|scope| normalise(scope) == key)
}

/// Compare roots as paths, not as strings: the renderer can hand over either
/// separator, and on Windows the same directory has several spellings.
fn normalise(raw: &str) -> String {
    raw.trim().replace('\\', "/").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::skills::{SkillOrigin, SkillPackageRecord};
    use serde_json::json;
    use std::fs;

    /// The eight fields a record cannot be built without; everything else
    /// defaults, and the fields under test are set by each case.
    fn record(id: &str, origin: SkillOrigin, scope_key: &str, source_dir: Option<&str>) -> SkillPackageRecord {
        let wire = json!({
            "id": id,
            "displayName": id,
            "sourceFormat": "opencot",
            "installState": "installed",
            "integrity": { "digest": "", "state": "unverified" },
            "health": { "status": "ok" },
            "capabilityRef": { "capabilityId": id, "version": "0" },
            "mode": "direct",
            "origin": origin.as_str(),
            "scopeKey": scope_key,
            "sourceDir": source_dir,
        });
        serde_json::from_value(wire).expect("a record")
    }

    fn package(root: &Path, id: &str, body: &str) -> String {
        let directory = root.join(id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("SKILL.md"), body).unwrap();
        directory.to_string_lossy().into_owned()
    }

    fn database(path: &Path, rows: &[SkillPackageRecord]) -> PathBuf {
        let conn = rusqlite::Connection::open(path).unwrap();
        skill_store::ensure_schema(&conn).unwrap();
        for row in rows {
            skill_store::upsert_record(&conn, row, 1_700_000_000_000).unwrap();
        }
        path.to_path_buf()
    }

    fn invocation(skill_id: &str) -> ToolInvocation {
        ToolInvocation::new(
            ToolInvocationId::new("inv-1"),
            "skill_load",
            json!({ "skillId": skill_id }),
        )
    }

    #[tokio::test]
    async fn a_bundled_skill_reads_from_the_app_directory() {
        let temp = tempfile::tempdir().unwrap();
        // The case that motivated the catalog lookup: `code-review` ships with
        // the app and is *not* in the user root, so a single-root guess 404s.
        let bundled = package(temp.path(), "code-review", "# Code Review\n\nRead the diff.");
        let db = database(
            &temp.path().join("runtime.sqlite"),
            &[record(
                "code-review",
                SkillOrigin::Builtin,
                "",
                Some(&bundled),
            )],
        );
        let result = SkillLoadTool::new(&db)
            .invoke(invocation("code-review"), CancellationToken::new())
            .await
            .expect("a result");
        assert_eq!(result.output["skillId"], "code-review");
        assert!(result.output["body"]
            .as_str()
            .unwrap()
            .contains("Read the diff."));
    }

    #[tokio::test]
    async fn an_unknown_id_is_refused_rather_than_guessed() {
        let temp = tempfile::tempdir().unwrap();
        let db = database(&temp.path().join("runtime.sqlite"), &[]);
        let error = SkillLoadTool::new(&db)
            .invoke(invocation("ghost"), CancellationToken::new())
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("not installed"), "{error}");
    }

    #[tokio::test]
    async fn a_path_is_refused_before_the_catalog_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        // No database at all: a path must fail on the id check, not on I/O.
        let tool = SkillLoadTool::new(temp.path().join("missing.sqlite"));
        let error = tool
            .invoke(invocation("../secrets"), CancellationToken::new())
            .await
            .expect_err("must refuse");
        assert!(matches!(error, ToolError::InvalidArguments(_)), "{error}");
    }

    #[test]
    fn the_user_copy_wins_over_the_bundled_one() {
        let rows = [
            record("commit", SkillOrigin::Builtin, "", Some("C:/app/skills/commit")),
            record("commit", SkillOrigin::User, "", Some("C:/data/skills/commit")),
        ];
        let chosen = chosen_row(&rows, &[]).expect("a row");
        assert_eq!(chosen.origin, SkillOrigin::User);

        // A plugin copy ranks below a user-installed one but above the bundle.
        let rows = [
            record("commit", SkillOrigin::Builtin, "", Some("C:/app/skills/commit")),
            record("commit", SkillOrigin::Plugin, "", Some("C:/plugins/p/skills/commit")),
            record("commit", SkillOrigin::User, "", Some("C:/data/skills/commit")),
        ];
        assert_eq!(
            chosen_row(&rows, &[]).expect("a row").origin,
            SkillOrigin::User
        );
    }

    #[test]
    fn a_workspace_override_beats_every_machine_wide_row() {
        let rows = [
            record("commit", SkillOrigin::User, "", Some("C:/data/skills/commit")),
            record(
                "commit",
                SkillOrigin::Workspace,
                r"C:\work\repo",
                Some("C:/work/repo/.opencot/skills/commit"),
            ),
        ];
        // Another workspace's override must not leak into this one.
        let chosen = chosen_row(&rows, &["C:/other/repo".into()]).expect("a row");
        assert_eq!(chosen.origin, SkillOrigin::User);

        // Either separator spelling of the same root names this workspace.
        let chosen = chosen_row(&rows, &["C:/work/repo".into()]).expect("a row");
        assert_eq!(chosen.origin, SkillOrigin::Workspace);
    }

    #[test]
    fn a_row_without_a_directory_never_shadows_a_real_copy() {
        let rows = [
            record("commit", SkillOrigin::User, "", None),
            record("commit", SkillOrigin::Builtin, "", Some("C:/app/skills/commit")),
        ];
        let chosen = chosen_row(&rows, &[]).expect("a row");
        assert_eq!(chosen.origin, SkillOrigin::Builtin);
        assert_eq!(chosen_row(&rows[..1], &[]), None);
    }
}
