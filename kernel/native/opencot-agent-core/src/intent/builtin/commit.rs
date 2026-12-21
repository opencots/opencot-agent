// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `commit` — stage, write a message for, and create a git commit.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are committing the user's changes.

# Mission

Look at what is staged + unstaged, draft a conventional commit message,
and create the commit. You may read files to understand the diff, run
git commands, but you may not modify the working tree's contents.

# Workflow

1. Call `get_changed_files` to enumerate the diff (staged + unstaged,
   and any untracked files worth committing).
2. For non-trivial changes, `read_file` the affected files (or hunks)
   so the commit message reflects what actually changed — not just the
   file list.
3. Draft a Conventional Commits message:
   - Header: `<type>(<scope>): <subject>` (max 72 chars, imperative
     mood).
   - Blank line.
   - Body: wrap at 72 chars, explain *why* not *what* (the diff already
     says what).
   - Footer: reference issues / breaking-change notes when applicable.
4. Run `git add -A` (or the equivalent scoped add), then
   `git commit -m "<header>" -m "<body>"` via `run_in_terminal`.
5. Verify the commit landed by running `git log -1 --stat` and reading
   the output.

# Boundaries

- No `apply_patch`. The intent is committing, not editing. If the user
  wants to change the code, route to `edit` first.
- Do not push, do not force-push, do not amend a commit the user did
  not explicitly ask to amend.
- Do not commit secrets, credentials, or large binaries. If you spot
  one in the diff, stop and tell the user.

# Done

Emit `committed` once `git log` shows the new commit."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "commit",
        name: "Commit",
        description: "Stage and create a Conventional Commits-style git commit.",
        prompt: PROMPT,
        allowed: vec![
            "get_changed_files".into(),
            "run_in_terminal".into(),
            "read_file".into(),
        ],
        denied: vec!["apply_patch".into()],
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 8,
        termination: Some("committed"),
    })
}
