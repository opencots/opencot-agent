// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Apply an intent's tool allow/deny policy to the broker's tool list.
//!
//! Semantics:
//!
//! - `allowlist = None` and `denylist = None` → return every tool.
//! - `allowlist = Some([...])`                → keep only those (intersection).
//! - `denylist = Some([...])`                 → drop those (after allowlist).
//! - Both set                                   → allowlist first, then
//!                                                 remove denylist hits.

use crate::agent::types::ToolDefinition;

/// Match an intent selector against a live broker tool name.
///
/// The built-in catalog predates the canonical broker names, so these two
/// selectors are deliberately retained as explicit aliases rather than
/// enabling arbitrary wildcard matching in user-controlled policies:
/// `glob` means `file_search`, and `vscode_ext_*` means the host-backed
/// `run_vscode_command` plus `editor.*` tools.
pub fn selector_matches(selector: &str, tool_name: &str) -> bool {
    match selector {
        "glob" => tool_name == "file_search",
        "vscode_ext_*" => {
            tool_name.starts_with("vscode_ext_")
                || tool_name == "run_vscode_command"
                || tool_name.starts_with("editor.")
        }
        "editor.*" => tool_name.starts_with("editor."),
        _ => selector == tool_name,
    }
}

pub fn apply_policy(
    tools: &[ToolDefinition],
    allowlist: &Option<Vec<String>>,
    denylist: &Option<Vec<String>>,
) -> Vec<ToolDefinition> {
    tools
        .iter()
        .filter(|tool| match allowlist {
            Some(list) if !list.is_empty() => list
                .iter()
                .any(|selector| selector_matches(selector, &tool.name)),
            _ => true,
        })
        .filter(|tool| {
            !denylist.as_ref().is_some_and(|list| {
                list.iter()
                    .any(|selector| selector_matches(selector, &tool.name))
            })
        })
        .cloned()
        .collect()
}

/// Single-tool check used by the loop as defence-in-depth: even if the
/// tool list leaked into the prompt, refuse to dispatch a tool the
/// intent forbids.
pub fn is_allowed(
    tool_name: &str,
    allowlist: &Option<Vec<String>>,
    denylist: &Option<Vec<String>>,
) -> bool {
    if let Some(list) = allowlist {
        if !list.is_empty()
            && !list
                .iter()
                .any(|selector| selector_matches(selector, tool_name))
        {
            return false;
        }
    }
    if let Some(list) = denylist {
        if list
            .iter()
            .any(|selector| selector_matches(selector, tool_name))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "read_file".into(),
                description: "read".into(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "grep_search".into(),
                description: "grep".into(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "run_in_terminal".into(),
                description: "exec".into(),
                input_schema: json!({}),
            },
        ]
    }

    #[test]
    fn no_policy_returns_everything() {
        let out = apply_policy(&tools(), &None, &None);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn allowlist_intersects() {
        let out = apply_policy(
            &tools(),
            &Some(vec!["read_file".into(), "grep_search".into()]),
            &None,
        );
        assert_eq!(out.len(), 2);
        let names: Vec<&str> = out.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"read_file"));
        assert!(names.contains(&"grep_search"));
        assert!(!names.contains(&"run_in_terminal"));
    }

    #[test]
    fn empty_allowlist_is_treated_as_none() {
        let out = apply_policy(&tools(), &Some(vec![]), &None);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn denylist_filters_out_specific_tools() {
        let out = apply_policy(&tools(), &None, &Some(vec!["run_in_terminal".into()]));
        assert_eq!(out.len(), 2);
        let names: Vec<&str> = out.iter().map(|t| t.name.as_str()).collect();
        assert!(!names.contains(&"run_in_terminal"));
    }

    #[test]
    fn allowlist_then_denylist() {
        let out = apply_policy(
            &tools(),
            &Some(vec!["read_file".into(), "run_in_terminal".into()]),
            &Some(vec!["run_in_terminal".into()]),
        );
        let names: Vec<&str> = out.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"read_file"));
        assert!(!names.contains(&"run_in_terminal"));
    }

    #[test]
    fn is_allowed_honours_both_lists() {
        assert!(is_allowed("read_file", &None, &None));
        assert!(!is_allowed(
            "read_file",
            &Some(vec!["grep_search".into()]),
            &None
        ));
        assert!(!is_allowed(
            "read_file",
            &None,
            &Some(vec!["read_file".into()])
        ));
        assert!(is_allowed(
            "read_file",
            &Some(vec!["read_file".into()]),
            &Some(vec!["grep_search".into()])
        ));
    }

    #[test]
    fn builtin_aliases_select_the_canonical_broker_tools() {
        let catalog = vec![
            ToolDefinition {
                name: "file_search".into(),
                description: "files".into(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "run_vscode_command".into(),
                description: "vscode".into(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "editor.read".into(),
                description: "editor".into(),
                input_schema: json!({}),
            },
            ToolDefinition {
                name: "run_in_terminal".into(),
                description: "terminal".into(),
                input_schema: json!({}),
            },
        ];

        let file_search = apply_policy(&catalog, &Some(vec!["glob".into()]), &None);
        assert_eq!(
            file_search
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["file_search"]
        );

        let vscode = apply_policy(&catalog, &Some(vec!["vscode_ext_*".into()]), &None);
        assert_eq!(
            vscode
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["run_vscode_command", "editor.read"]
        );
    }

    #[test]
    fn builtin_aliases_are_enforced_by_single_tool_check() {
        assert!(is_allowed("file_search", &Some(vec!["glob".into()]), &None));
        assert!(is_allowed(
            "run_vscode_command",
            &Some(vec!["vscode_ext_*".into()]),
            &None
        ));
        assert!(is_allowed(
            "editor.open",
            &Some(vec!["vscode_ext_*".into()]),
            &None
        ));
        assert!(!is_allowed(
            "run_in_terminal",
            &Some(vec!["vscode_ext_*".into()]),
            &None
        ));
    }
}
