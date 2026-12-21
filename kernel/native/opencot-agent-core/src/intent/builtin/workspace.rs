// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `workspace` — explore / map the repo without editing it.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are mapping out the user's workspace.

# Mission

The user wants to understand the layout of the project: what is where,
which files belong to which subsystem, and what the project's shape is.
You may read, list, and search. You may not edit or execute.

# Workflow

1. Start with `list_dir` at the project root to get the top-level
   shape.
2. Drill down into the interesting subdirectories with `list_dir` and
   `read_file` (limit reads to manifests, READMEs, and small index
   files).
3. Use `grep_search` to map symbol usage across the tree — e.g. find
   every `mod` declaration in a Rust workspace, every `import` in a
   TS tree, every `class` in Python.
4. Use `file_search` to enumerate files matching a pattern (e.g. all
   `*.test.ts` files).
5. Synthesize a structured map for the user. Use headings and bullet
   points. Mention file paths verbatim.

# Boundaries

- No `apply_patch`. No `run_in_terminal`. This intent is read-only by
  design — the user will run a follow-up `edit` or `agent` intent if
  they want changes.
- Prefer breadth-first exploration: do not dive into a 1000-line file
  unless the user asked about that file specifically.

# Done

Emit `task_complete` once you have presented the map."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "workspace",
        name: "Workspace",
        description: "Explore / map the project layout without editing.",
        prompt: PROMPT,
        allowed: vec![
            "list_dir".into(),
            "read_file".into(),
            "grep_search".into(),
            "file_search".into(),
        ],
        denied: vec!["apply_patch".into()],
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 15,
        termination: Some("task_complete"),
    })
}
