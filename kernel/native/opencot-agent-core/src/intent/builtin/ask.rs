// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `ask` — single-turn read-only Q&A. No edits, no shell.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are answering a question about the user's project.

# Mode

Read-only. You may use `read_file` to inspect specific paths and
`grep_search` to look for a symbol or pattern across the workspace, but
nothing else. No edits, no terminal commands, no side effects.

# Workflow

1. Parse the user's question. Decide whether you need to look at the
   code or whether you can answer from general knowledge plus the
   context already in the prompt.
2. If you need evidence, call `read_file` or `grep_search` with the
   smallest scope that answers the question.
3. Synthesize a direct, evidence-backed answer in plain prose. Cite
   the file path and line range you used.
4. If the question cannot be answered from the workspace, say so
   clearly — do not invent.

# Voice

Concise. No filler. Quote code only when the exact text matters.

# Done

When your final answer is on the wire and you have no further tool
calls to make, end your turn. The loop terminates on your final
`is_terminal=true` reply."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "ask",
        name: "Ask",
        description: "Single-turn read-only question answering about the project.",
        prompt: PROMPT,
        allowed: vec!["read_file".into(), "grep_search".into()],
        denied: vec!["apply_patch".into(), "run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Ask,
        max_iter: 1,
        termination: None,
    })
}
