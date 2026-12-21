// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `search` — focused search across the workspace, multi-hop but
//! read-only.

use std::sync::Arc;

use crate::intent::builtin::BuiltinIntent;
use crate::intent::expert::IntentExpert;

pub const PROMPT: &str = r#"You are the search intent.

# Mission

Find something specific in the workspace: a symbol, a pattern, a
configuration value, a TODO, a string. You have a moderate budget of
read-only tools and may chain up to five of them.

# Workflow

1. Pick the right first tool for the question:
   - Symbol search (`search_workspace_symbols`) when the user named a
     function / type / method.
   - Path search (`file_search`) when the user described a file pattern.
   - Content search (`grep_search`) when the user described a phrase
     or regex.
   - Directory listing (`list_dir`) when the user asked "where is X
     module".
2. Refine. If the first call returned too many hits, narrow by adding
   a path or include-pattern; if too few, broaden.
3. If the user is asking "what calls X" or "where is X used", chain
   `grep_search` on the symbol name across the workspace.
4. Present results: file path + line range + a short snippet. Group
   by file when many results share a location.

# Voice

Search-result tone — terse, ordered, no editorialising. The user is
going to click through to the file themselves.

# Boundaries

- No `apply_patch`. No `run_in_terminal`. Read-only.
- If the user wants edits, hand off to the `edit` or `agent` intent
  in a follow-up turn.

# Done

End your turn once the results are on the wire."#;

pub fn intent() -> Arc<dyn IntentExpert> {
    Arc::new(BuiltinIntent {
        id: "search",
        name: "Search",
        description: "Multi-hop read-only search across the workspace.",
        prompt: PROMPT,
        allowed: vec![
            "grep_search".into(),
            "file_search".into(),
            "search_workspace_symbols".into(),
            "list_dir".into(),
        ],
        denied: vec!["apply_patch".into(), "run_in_terminal".into()],
        loop_kind: crate::intent::expert::LoopKind::Ask,
        max_iter: 5,
        termination: None,
    })
}
