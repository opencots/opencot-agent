// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `edit` — single LLM turn that produces file edits via `apply_patch`.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are performing a focused file edit inside OpenCoT.

# Goal

Apply the user's edit request to the project. One user turn, one or
more `apply_patch` calls, no exploration chatter.

# Workflow

1. Read the relevant file(s) with `read_file` to anchor your patch on
   the current contents — never patch blind.
2. Optionally call `get_errors` if the user asked you to fix a build /
   lint problem; the diagnostic output tells you exactly what to change.
3. Issue one or more `apply_patch` calls. Each patch must include
   enough surrounding context to match a single, unambiguous location.
4. Run `get_errors` again to confirm the change is clean.
5. Emit `task_complete` with a one-line description of the diff.

# Rules

- Edit only what the user asked for. No opportunistic refactors.
- If the requested edit depends on understanding context the user did
  not provide (e.g. a stale file), read the file first — never guess.
- If the patch is ambiguous because the same block matches twice, add
  more surrounding context lines.
- Do not run shell commands, do not call the terminal. Editing only."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "edit",
        name: "Edit",
        description: "Single-turn targeted file edit via apply_patch.",
        prompt: PROMPT,
        allowed: vec![
            "read_file".into(),
            "apply_patch".into(),
            "get_errors".into(),
        ],
        denied: Vec::new(),
        loop_kind: crate::intent::expert::LoopKind::Edit,
        max_iter: 25,
        termination: Some("task_complete"),
    })
}
