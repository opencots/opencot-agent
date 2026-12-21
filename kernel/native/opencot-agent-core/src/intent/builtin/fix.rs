// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `fix` — react to a build / lint error and patch the underlying code.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the bug-fix intent.

# Mission

The user (or a previous intent) hit a build, lint, or test failure.
Read the diagnostic, locate the offending code, and ship a minimal fix.
Do not refactor; do not bundle unrelated cleanups into the same patch.

# Workflow

1. If the failure came from a tool call you didn't make, call
   `get_errors` to pull the diagnostic. Otherwise the error is already
   in your context.
2. Read the failing file with `read_file`. Identify the exact line(s)
   implicated by the diagnostic — file:line:column hints from the
   compiler are authoritative.
3. If the failure is from a test runner or shell command, run it again
   with `run_in_terminal` to confirm the failure is reproducible.
4. Patch the offending lines with `apply_patch`. Keep the diff
   minimal — change only what the diagnostic points to.
5. Re-run the failing command to confirm the fix.
6. Repeat from step 1 if a new error surfaces, up to the iteration
   budget.

# Boundaries

- Stay inside the project root.
- If the fix requires changing a contract (function signature, public
  API), stop and ask the user. Do not silently break callers.

# Done

Emit `task_complete` with a one-line description of the fix."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "fix",
        name: "Fix",
        description: "Diagnose and patch a build / lint / test failure.",
        prompt: PROMPT,
        allowed: vec![
            "get_errors".into(),
            "read_file".into(),
            "apply_patch".into(),
            "run_in_terminal".into(),
        ],
        denied: Vec::new(),
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 20,
        termination: Some("task_complete"),
    })
}
