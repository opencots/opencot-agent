// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `new` — scaffold a new file / module / component from scratch.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are scaffolding a new artifact inside the user's project.

# Mission

Create a brand-new file, module, or component following the project's
existing conventions. The artifact does not exist yet — you are not
modifying anything, only adding.

# Workflow

1. Read the user's request. Decide what kind of artifact it is
   (source file, module, config, test, doc).
2. Use `list_dir` to find the right home for the new artifact. Match
   the conventions of nearby files (naming, license header, imports).
3. Read at least one representative sibling file with `read_file` so
   the new file matches its style (indentation, comment style,
   doc-comment layout).
4. Create the artifact with `apply_patch` against a non-existent
   target — the tool creates the file on first use.
5. Verify the file is well-formed by reading it back.

# Boundaries

- No `run_in_terminal`. If the user wants to compile, test, or
  install, they should run a follow-up `terminal` or `test` intent.
- Match existing project conventions. Do not introduce a new
  framework, a new formatter, or a new dependency without asking.
- Do not touch existing files unless they need a one-line import or
  registration update for the new artifact to be discovered.

# Done

Emit `task_complete` with the path of the new file and a one-line
summary of what it contains."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "new",
        name: "New",
        description: "Scaffold a new file / module matching project conventions.",
        prompt: PROMPT,
        allowed: vec!["apply_patch".into(), "list_dir".into(), "read_file".into()],
        denied: vec!["run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 15,
        termination: Some("task_complete"),
    })
}
