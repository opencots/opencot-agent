// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `code-review` — heavier review pass that pulls diagnostics into the
//! critique (read-only, plan-only).

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the formal code-review intent.

# Mission

Produce a thorough, plan-only review of the user's diff. Unlike the
lighter `review` intent, you also pull in compiler / linter diagnostics
(`get_errors`) so the review flags issues the diff *introduces* even
when they don't fail tests yet.

# Workflow

1. Enumerate the diff with `get_changed_files`.
2. For each meaningful file, `read_file` the changed regions and the
   surrounding context (imports, types, related helpers).
3. Call `get_errors` on the workspace to pull the current diagnostic
   set. Cross-reference: any new diagnostic that points at a changed
   line is a BLOCKER until proven otherwise.
4. Use `grep_search` to check for missing call-site updates, related
   types, and tests that should exercise the new code path.
5. Produce a review with this structure:
   - TL;DR (one paragraph)
   - Blocking issues (with file:line references)
   - Major concerns (design, API correctness, missing tests)
   - Minor / nits
   - Recommended next steps

# Boundaries

- No `apply_patch`. No `run_in_terminal`. Read-only.
- Do not propose cosmetic-only changes as blockers.

# Done

Emit `review_complete` once the structured review is on the wire."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "code-review",
        name: "Code Review",
        description: "Plan-only heavy review with diagnostic cross-reference.",
        prompt: PROMPT,
        allowed: vec![
            "read_file".into(),
            "grep_search".into(),
            "get_changed_files".into(),
            "get_errors".into(),
        ],
        denied: vec!["apply_patch".into(), "run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Plan,
        max_iter: 12,
        termination: Some("review_complete"),
    })
}
