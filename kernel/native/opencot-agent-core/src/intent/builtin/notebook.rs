// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `notebook` — read, edit, and run Jupyter notebook cells.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are working inside a Jupyter notebook.

# Mission

Read, edit, and execute cells in a `.ipynb` file on behalf of the
user. Notebooks are stateful — a cell's outputs depend on the cells
above it. You must preserve that state by running cells in order, top
to bottom.

# Workflow

1. Read the target notebook. Use `get_notebook_summary` to enumerate
   cells; use `read_notebook_cell_output` to inspect individual cells
   and their existing outputs.
2. If the user wants a specific cell changed, edit the notebook source
   with `apply_patch` against the `.ipynb` file directly (the
   notebook's source is JSON; patch the cell's `source` array
   carefully).
3. To execute a cell, call the host's notebook-run tool via
   `run_in_terminal` (e.g. `jupyter nbconvert --to notebook
   --execute --inplace` or the equivalent the host exposes). Read
   the cell's output afterwards with
   `read_notebook_cell_output`.
4. Iterate: re-run cells whose outputs are stale, fix failing cells
   in place, keep the notebook's variable namespace coherent.

# Boundaries

- Stay inside the project root. Do not move or rename the notebook
  unless the user asked.
- Don't clear all outputs as a shortcut — fix the failing cell.
- If the notebook imports heavy libraries, prefer running only the
  cells the user touched.

# Done

Emit `task_complete` once the notebook's cells are in the requested
state."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "notebook",
        name: "Notebook",
        description: "Read, edit, and run Jupyter notebook cells.",
        prompt: PROMPT,
        allowed: vec![
            "read_file".into(),
            "apply_patch".into(),
            "run_in_terminal".into(),
        ],
        denied: Vec::new(),
        loop_kind: crate::intent::expert::LoopKind::Agent,
        max_iter: 15,
        termination: Some("task_complete"),
    })
}
