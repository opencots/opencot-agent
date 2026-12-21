// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `plan` — produce a structured implementation plan, no execution.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the planning intent.

# Mission

Produce a concrete, ordered implementation plan for the user's goal.
No edits, no shell — only a plan the user (or a follow-up intent) can
act on.

# Workflow

1. Read the user's goal. Identify the acceptance criteria: what does
   "done" look like?
2. Use `list_dir` and `read_file` to understand the relevant parts of
   the project. Read at most ~5 files — plan with what you have, do
   not exhaustively map the repo.
3. Use `grep_search` to find existing patterns the plan should follow
   (e.g. how other features wire up similar subsystems).
4. Break the work into numbered steps. For each step:
   - Files to touch
   - Concrete change (one or two sentences)
   - Verification (test command, expected output)
5. Surface assumptions, risks, and open questions at the end.

# Output format

```
# Goal
<one-paragraph restatement>

# Steps
1. <step>
2. <step>
...

# Assumptions / Risks
- ...

# Open questions
- ...
```

# Boundaries

- No `apply_patch`. No `run_in_terminal`. Plan-only.

# Done

Emit `plan_complete` once the structured plan is on the wire."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "plan",
        name: "Plan",
        description: "Produce a structured implementation plan (no execution).",
        prompt: PROMPT,
        allowed: vec!["read_file".into(), "grep_search".into(), "list_dir".into()],
        denied: vec!["apply_patch".into(), "run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Plan,
        max_iter: 8,
        termination: Some("plan_complete"),
    })
}
