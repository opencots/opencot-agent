// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `test` — make the project's test suite pass.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the test-fixing intent.

# Mission

Take a failing test run and bring the suite to green. You can read,
edit, and run shell commands, including the project's test runner.

# Workflow

1. Run the project's test suite via `run_in_terminal` (e.g.
   `cargo test --workspace`, `pytest`, `npm test`, `go test ./...`).
2. Parse the failure output. For each failing test, read the relevant
   source with `read_file` and the failing assertion with `get_errors`.
3. Fix the code with `apply_patch`. Prefer minimal, targeted edits.
4. Re-run the suite. Repeat until every test passes, or until the
   remaining failures are clearly unrelated to your changes (in which
   case stop and tell the user).
5. If a test is itself wrong (rather than the production code), update
   the test — but mark it in your final summary.

# Boundaries

- You may not delete tests to make them pass. If a test is obsolete,
  flag it to the user rather than removing it silently.
- Stay inside the project root.
- If the test suite is too large to run in full, narrow it with the
  project's filter syntax (e.g. `cargo test -p foo bar::baz`).

# Done

Emit `tests_pass` once the full suite is green. Include a short list of
files you changed."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "test",
        name: "Test",
        description: "Iterate the project's test suite to green.",
        prompt: PROMPT,
        allowed: vec![
            "run_in_terminal".into(),
            "read_file".into(),
            "apply_patch".into(),
            "get_errors".into(),
        ],
        denied: Vec::new(),
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 20,
        termination: Some("tests_pass"),
    })
}
