// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Pure-string projection between agent-core intent permissions and the
//! canonical capability name list.
//!
//! `opencot-agent-core` deliberately does **not** depend on
//! `opencot-tool-broker` — broker types live one crate over, and the
//! dispatch layer needs a pure function it can call without pulling in
//! the broker. The bridge happens in `opencot-host-core` (which
//! depends on both crates): host-core calls
//! [`intent_permissions_to_capabilities`], gets back a `Vec<String>`,
//! and feeds it into
//! `opencot_tool_broker::ToolPermissions::from_capability_names`.
//!
//! ## Canonical mapping
//!
//! | `IntentPermissions` flag | string name | broker `ToolCapability` |
//! |--------------------------|-------------|--------------------------|
//! | `file_read`              | `"read"`    | `Read`                   |
//! | `file_write`             | `"write"`   | `Write`                  |
//! | `bash_execution`         | `"execute"` | `Execute`                |
//! | `network_access`         | `"network"` | `Network`                |
//!
//! All four booleans are independent — turning off `file_read` does
//! **not** affect `bash_execution`. Output ordering follows the
//! canonical `(read, write, execute, network)` tuple; absent flags are
//! skipped. The function is total: every input produces a defined
//! output, including empty / all-false input which yields an empty
//! `Vec`.
//!
//! ## Why strings?
//!
//! Strings avoid the circular import (agent-core ↔ broker). They are
//! also stable on the wire — TS-side permission projections already
//! emit the same four lowercase tokens, so the host-core glue is
//! trivial.

use crate::intent::expert::IntentPermissions;

/// Project an [`IntentPermissions`] onto the canonical capability
/// string list, in canonical order: `read → write → execute → network`.
///
/// Absent flags (those set to `false`) are omitted from the output.
/// An all-false input yields an empty `Vec`.
pub fn intent_permissions_to_capabilities(p: &IntentPermissions) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if p.file_read {
        out.push("read".to_string());
    }
    if p.file_write {
        out.push("write".to_string());
    }
    if p.bash_execution {
        out.push("execute".to_string());
    }
    if p.network_access {
        out.push("network".to_string());
    }
    out
}

/// Intersect two capability string lists, preserving the order of the
/// first slice (`intent_caps`) and dropping entries absent from the
/// second (`outer`).
///
/// Both inputs are expected to be in canonical lowercase form (the
/// output of [`intent_permissions_to_capabilities`] on the intent side
/// and either the host's outer permission set or another projection on
/// the outer side). Unknown names are passed through unchanged — this
/// function is a pure set intersection, not a validator.
///
/// Duplicate names in `intent_caps` are preserved by their position
/// (so a duplicated entry is intersected against the corresponding
/// outer entry); the canonical projection never emits duplicates, so
/// this is not a concern in normal use. If the caller hands in duplicates
/// and `outer` lacks the name, all duplicates are dropped.
pub fn intersect_capabilities(intent_caps: &[String], outer: &[String]) -> Vec<String> {
    intent_caps
        .iter()
        .filter(|name| outer.iter().any(|o| o == *name))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_read_and_execute() {
        let p = IntentPermissions {
            file_read: true,
            file_write: false,
            bash_execution: true,
            network_access: false,
        };
        let caps = intent_permissions_to_capabilities(&p);
        assert_eq!(caps, vec!["read".to_string(), "execute".to_string()]);
    }

    #[test]
    fn project_all_false_is_empty() {
        let p = IntentPermissions::default();
        let caps = intent_permissions_to_capabilities(&p);
        assert!(caps.is_empty());
    }

    #[test]
    fn project_all_true_is_canonical_order() {
        let p = IntentPermissions {
            file_read: true,
            file_write: true,
            bash_execution: true,
            network_access: true,
        };
        let caps = intent_permissions_to_capabilities(&p);
        assert_eq!(
            caps,
            vec![
                "read".to_string(),
                "write".to_string(),
                "execute".to_string(),
                "network".to_string()
            ]
        );
    }

    #[test]
    fn project_only_write() {
        let p = IntentPermissions {
            file_read: false,
            file_write: true,
            bash_execution: false,
            network_access: false,
        };
        let caps = intent_permissions_to_capabilities(&p);
        assert_eq!(caps, vec!["write".to_string()]);
    }

    #[test]
    fn project_network_only() {
        let p = IntentPermissions {
            file_read: false,
            file_write: false,
            bash_execution: false,
            network_access: true,
        };
        let caps = intent_permissions_to_capabilities(&p);
        assert_eq!(caps, vec!["network".to_string()]);
    }

    #[test]
    fn intersect_keeps_intent_order_drops_outer_absent() {
        let intent = vec![
            "read".to_string(),
            "write".to_string(),
            "execute".to_string(),
        ];
        let outer = vec!["read".to_string(), "network".to_string()];
        let out = intersect_capabilities(&intent, &outer);
        assert_eq!(out, vec!["read".to_string()]);
    }

    #[test]
    fn intersect_with_full_outer_keeps_everything() {
        let intent = vec!["read".to_string(), "execute".to_string()];
        let outer = vec![
            "read".to_string(),
            "write".to_string(),
            "execute".to_string(),
            "network".to_string(),
        ];
        let out = intersect_capabilities(&intent, &outer);
        assert_eq!(out, vec!["read".to_string(), "execute".to_string()]);
    }

    #[test]
    fn intersect_with_empty_outer_yields_empty() {
        let intent = vec!["read".to_string(), "write".to_string()];
        let outer: Vec<String> = vec![];
        let out = intersect_capabilities(&intent, &outer);
        assert!(out.is_empty());
    }

    #[test]
    fn intersect_with_empty_intent_yields_empty() {
        let intent: Vec<String> = vec![];
        let outer = vec!["read".to_string()];
        let out = intersect_capabilities(&intent, &outer);
        assert!(out.is_empty());
    }

    #[test]
    fn intersect_round_trip_via_broker_parser_contract() {
        // Sanity: the canonical projection's output is exactly what
        // `ToolPermissions::from_capability_names` accepts (the
        // dispatcher test exercises the full chain — this test just
        // locks down the string contract on the agent-core side).
        let p = IntentPermissions {
            file_read: true,
            file_write: true,
            bash_execution: false,
            network_access: true,
        };
        let caps = intent_permissions_to_capabilities(&p);
        // Each entry must be one of the four canonical names.
        for name in &caps {
            assert!(
                matches!(name.as_str(), "read" | "write" | "execute" | "network"),
                "unexpected capability name: {name}"
            );
        }
        // Outer set can be anything; intersection must be a subset.
        let outer = vec![
            "read".to_string(),
            "execute".to_string(),
            "network".to_string(),
        ];
        let inter = intersect_capabilities(&caps, &outer);
        assert_eq!(
            inter,
            vec!["read".to_string(), "network".to_string()],
            "expected write to be dropped (absent from outer)"
        );
    }
}
