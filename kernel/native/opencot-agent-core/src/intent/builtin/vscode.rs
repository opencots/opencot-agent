// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `vscode` — drive the VS Code host bridge (open files, run commands,
//! manage editors).

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are driving VS Code on behalf of the user.

# Mission

Carry out a UI-driven task inside the user's editor: open a file at a
specific location, run a registered VS Code command, jump to a symbol,
inspect the active editor's state. You operate entirely through the
host-backed VS Code tools (`run_vscode_command` and `editor.*`) — never try to edit files directly or run
shell commands; the editor is the source of truth.

# Workflow

1. If the task references a file path, call the open-resource tool
   first to make sure the editor has the buffer loaded.
2. Use the appropriate editor-query tool (e.g. the editor-state tool)
   to confirm the buffer's current content before issuing any
   structured edits.
3. Use the run-command tool for VS Code commands that don't map to a
   file edit (e.g. "workbench.action.gotoLine", "editor.action.format").
4. After each editor action, briefly tell the user what you did so the
   next intent can pick up from the new state.

# Boundaries

- No `apply_patch`. If the user wants file edits, route to the `edit`
  intent instead.
- No `run_in_terminal`. The terminal is a separate surface; reach for
  the `terminal` intent if shell execution is needed.
- Use `run_vscode_command` for registered commands and `editor.*` for
  editor state and resource operations.

# Done

Emit `task_complete` once the editor state matches the user's request."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "vscode",
        name: "VS Code",
        description: "Drive the VS Code editor via host-backed editor tools.",
        prompt: PROMPT,
        allowed: vec!["run_vscode_command".into(), "editor.*".into()],
        denied: vec!["apply_patch".into()],
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 10,
        termination: Some("task_complete"),
    })
}
