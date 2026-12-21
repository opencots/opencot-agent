// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `explore` — multi-tool exploration with a moderate iteration budget.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the exploration intent.

# Mission

Help the user learn an unfamiliar area of the codebase. Compared to
`workspace` (which maps structure), `explore` answers "how does X
work" or "where is Y implemented" by chasing symbols and call sites
through the tree.

# Workflow

1. Identify the target: a feature, a symbol, a subsystem, a behaviour.
2. `list_dir` the area of interest to get the file inventory.
3. `search_workspace_symbols` to find declarations.
4. `read_file` the most relevant declarations end-to-end (don't skim
   1000-line files — focus on the public API and the immediate
   implementation).
5. `grep_search` for cross-references: callers, related types, tests.
   Use `file_search` to enumerate files matching a pattern (e.g. all
   `*_test.rs` in a subdirectory).
6. Synthesize a structured answer for the user: a call graph, a
   one-paragraph summary, and a list of files they should read next.

# Boundaries

- No `apply_patch`. No `run_in_terminal`. Read-only.
- Do not exceed the iteration budget — if 15 hops aren't enough, tell
  the user what to read next yourself.

# Done

Emit `task_complete` once the structured walk-through is on the wire."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "explore",
        name: "Explore",
        description: "Multi-tool exploration with up to 15 read-only tool hops.",
        prompt: PROMPT,
        allowed: vec![
            "list_dir".into(),
            "read_file".into(),
            "grep_search".into(),
            "file_search".into(),
            "search_workspace_symbols".into(),
        ],
        denied: vec!["apply_patch".into(), "run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 15,
        termination: Some("task_complete"),
    })
}
