// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The `skill_load` building blocks: an id check and a bounded document read.
//!
//! An agent on `skills: auto` is told the names and one-line descriptions of
//! every installed skill, which is enough to *choose* one and not enough to
//! *use* it. The instructions live in `<skill dir>/SKILL.md` — outside the
//! project root, so the ordinary `read` tool cannot reach them.
//!
//! There is no executor here on purpose. Which directory a skill id resolves to
//! is not a filesystem question: one id can exist in three roots at once (a
//! workspace override, a user-installed copy, the bundled one) and the catalog
//! table is the only thing that knows which copy is installed and where. So the
//! host owns the executor and this module owns the two parts that must not vary
//! between callers — what a valid id is, and how much of a document may be
//! pulled into a transcript.
//!
//! ## Why an id rather than a path
//!
//! `read` takes a path and confines it with `secure_path`; that machinery exists
//! because its root is a workspace a person can put anything in. A skill id is a
//! *name from a list the host produced*, so the honest contract is "give me the
//! id you saw": a value containing a separator, a drive letter or `..` fails to
//! match any directory and is refused before the filesystem is touched. That is
//! a smaller surface than canonicalising an arbitrary path, and it cannot be
//! walked out of by construction.
//!
//! ## Why a ceiling
//!
//! The body lands in the transcript, so an unbounded read is a way to spend a
//! context window in one call. Installed skills are a few kilobytes; the cap is
//! generous for a real one and small enough that a pathological file is reported
//! rather than swallowed.

use crate::error::ToolError;
use std::path::{Path, PathBuf};

pub const SKILL_LOAD_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "skillId": {"type": "string", "minLength": 1}
    },
    "required": ["skillId"],
    "additionalProperties": false
}"#;

/// The document an Anthropic-style package carries.
pub const SKILL_DOCUMENT: &str = "SKILL.md";

/// The document OpenCoT's own two-file packages carry (`body.md` + `meta.json`).
///
/// Both shapes are installed side by side — six of the bundled skills are
/// `body.md`, the rest are `SKILL.md` — and the catalog does not record which,
/// because that is a property of the files rather than of the row. A loader
/// that only knew `SKILL.md` would refuse to open the most-used bundled skills.
pub const SKILL_BODY: &str = "body.md";

/// Enough for a real skill and small enough that a runaway file is reported.
pub const MAX_SKILL_BYTES: usize = 64 * 1024;

/// One skill's instructions, and where they came from.
#[derive(Debug)]
pub struct SkillDocument {
    pub path: PathBuf,
    pub body: String,
}

/// An id is a directory name, never a path.
///
/// The same rule `agents::store::checked_id` applies to agent ids, for the same
/// reason: a value that could address a parent directory would make "read one
/// skill" a way to read anything.
pub fn checked_skill_id(raw: &str) -> Result<&str, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidArguments(
            "skill_load requires a skillId string".into(),
        ));
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains(':')
    {
        return Err(ToolError::InvalidArguments(format!(
            "skillId {trimmed:?} must be an id, not a path"
        )));
    }
    Ok(trimmed)
}

/// Read a skill directory's instructions, in either package shape.
///
/// A named skill with no document is a real answer rather than a crash: the
/// caller read the id from a catalog that can be stale, and "not installed"
/// tells it to re-list instead of retrying the same call.
pub async fn read_skill_document(
    directory: &Path,
    skill_id: &str,
) -> Result<SkillDocument, ToolError> {
    let mut seen: Vec<&str> = Vec::with_capacity(2);
    for name in [SKILL_DOCUMENT, SKILL_BODY] {
        let path = directory.join(name);
        let metadata = match tokio::fs::metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                seen.push(name);
                continue;
            }
            Err(error) => {
                return Err(ToolError::Io(std::io::Error::new(
                    error.kind(),
                    format!("read {}: {error}", path.display()),
                )))
            }
        };
        if metadata.len() as usize > MAX_SKILL_BYTES {
            return Err(ToolError::InvalidArguments(format!(
                "skill {skill_id} is {} bytes, over the {MAX_SKILL_BYTES}-byte ceiling",
                metadata.len()
            )));
        }
        let body = tokio::fs::read_to_string(&path).await.map_err(|error| {
            ToolError::Io(std::io::Error::new(
                error.kind(),
                format!("read {}: {error}", path.display()),
            ))
        })?;
        return Ok(SkillDocument { path, body });
    }
    Err(ToolError::InvalidArguments(format!(
        "skill {skill_id} is not installed at {} — it has no {}",
        directory.display(),
        seen.join(" or "),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn package(root: &Path, id: &str, body: &str) -> std::path::PathBuf {
        package_with(root, id, SKILL_DOCUMENT, body)
    }

    fn package_with(root: &Path, id: &str, name: &str, body: &str) -> std::path::PathBuf {
        let directory = root.join(id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(name), body).unwrap();
        directory
    }

    #[tokio::test]
    async fn an_installed_skill_returns_its_document() {
        let temp = tempfile::tempdir().unwrap();
        let directory = package(temp.path(), "github", "# GitHub\n\nUse gh.");
        let document = read_skill_document(&directory, "github")
            .await
            .expect("a body");
        assert!(document.body.contains("Use gh."));
        assert!(document.path.ends_with(SKILL_DOCUMENT));
    }

    #[tokio::test]
    async fn an_opencot_two_file_package_reads_its_body() {
        let temp = tempfile::tempdir().unwrap();
        // `code-review`, `commit`, `review` … ship as `body.md` + `meta.json`;
        // reading only `SKILL.md` would refuse the most-used bundled skills.
        let directory = package_with(temp.path(), "code-review", SKILL_BODY, "# Review\n");
        let document = read_skill_document(&directory, "code-review")
            .await
            .expect("a body");
        assert!(document.body.contains("# Review"));
        assert!(document.path.ends_with(SKILL_BODY));

        // `SKILL.md` wins when a package carries both.
        fs::write(directory.join(SKILL_DOCUMENT), "# Newer\n").unwrap();
        let document = read_skill_document(&directory, "code-review")
            .await
            .expect("a body");
        assert!(document.body.contains("# Newer"));

        // A directory with neither document is reported, not read as empty.
        let empty = temp.path().join("hollow");
        fs::create_dir_all(&empty).unwrap();
        let error = read_skill_document(&empty, "hollow")
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("no SKILL.md or body.md"), "{error}");
    }

    #[test]
    fn an_id_that_is_a_path_is_refused() {
        for bad in ["../etc", "a/b", "C:\\x", ".."] {
            let error = checked_skill_id(bad).expect_err("must refuse");
            assert!(
                matches!(error, ToolError::InvalidArguments(_)),
                "{bad}: {error:?}"
            );
        }
        assert_eq!(checked_skill_id(" github ").unwrap(), "github");
    }

    #[tokio::test]
    async fn a_skill_that_is_not_installed_says_so() {
        let temp = tempfile::tempdir().unwrap();
        let error = read_skill_document(temp.path(), "ghost")
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("not installed"), "{error}");
    }

    #[tokio::test]
    async fn a_document_over_the_ceiling_is_reported_not_swallowed() {
        let temp = tempfile::tempdir().unwrap();
        let directory = package(temp.path(), "huge", &"x".repeat(MAX_SKILL_BYTES + 1));
        let error = read_skill_document(&directory, "huge")
            .await
            .expect_err("must refuse");
        assert!(format!("{error}").contains("ceiling"), "{error}");
    }
}
