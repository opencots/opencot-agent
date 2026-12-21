// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Bridge helpers between the agent-core `IntentPermissions` bool
//! projection and the broker's [`ToolPermissions`].
//!
//! `IntentPermissions` lives in `opencot-agent-core`, so this module
//! intentionally does NOT import it. The agent-core projection function
//! `intent_permissions_to_capabilities` emits the canonical string
//! names (`"read"`, `"write"`, `"execute"`, `"network"`), which the
//! host-core (the only crate that depends on **both** `agent-core` and
//! `opencot-tool-broker`) feeds into [`ToolPermissions::from_capability_names`]
//! via [`capabilities_from_names`].
//!
//! The free-function [`capabilities_from_names`] here is a thin
//! convenience wrapper that returns the same [`ToolPermissions`] value
//! the method produces; it exists so the broker side has a
//! non-`impl`-qualified entry point for callers that prefer a function
//! shape (e.g. tests, the host's bootstrap integration).
//!
//! The same "project, do not decide" rule governs
//! [`expert_grant_from_crew_policy`]: an expert's declared `{allow, ask, deny}`
//! is a *request*, and the effective crew policy is what narrows it. The expert
//! names are `BTreeSet<String>` rather than agent-core's types for the same
//! reason this module does not import `IntentPermissions` — the broker is the
//! lower crate, and the intersection must be computable without it.

use crate::policy::{CrewToolPolicy, ToolPermissions};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Parse the canonical capability string list (the output of
/// `opencot_agent_core::intent::policy_projection::intent_permissions_to_capabilities`)
/// into a [`ToolPermissions`].
///
/// Empty / unknown names are dropped (see
/// [`ToolPermissions::from_capability_names`]).
pub fn capabilities_from_names(names: &[String]) -> ToolPermissions {
    ToolPermissions::from_capability_names(names)
}

/// What one expert execution is actually allowed to reach.
///
/// The three sets mirror `ExpertToolPolicy { allow, ask, deny }` from
/// `opencot-agent-core`; this is the same information, narrowed by the
/// effective crew policy, expressed with the broker's own types so the
/// intersection can be checked here instead of trusted from a caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpertToolGrant {
    /// Granted outright. A subset of what the expert declared.
    #[serde(default)]
    pub allow: BTreeSet<String>,
    /// Declared, permitted by policy, and still routed through a human.
    #[serde(default)]
    pub ask: BTreeSet<String>,
    /// Refused. The union of the expert's own denylist and everything the
    /// effective crew policy denies.
    #[serde(default)]
    pub deny: BTreeSet<String>,
}

impl ExpertToolGrant {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.ask.is_empty()
    }
}

/// Narrow an expert's declared tool policy by the effective crew policy.
///
/// Narrowing only, and it says so structurally: `allow` and `ask` are built by
/// *filtering* the expert's own names, so no name can enter them that the
/// expert did not declare. A name the crew policy denies is moved to `deny`,
/// which is what makes "the expert asked for it" and "the expert may have it"
/// two different statements.
pub fn expert_grant_from_crew_policy(
    declared_allow: &BTreeSet<String>,
    declared_ask: &BTreeSet<String>,
    declared_deny: &BTreeSet<String>,
    effective: &CrewToolPolicy,
) -> ExpertToolGrant {
    let mut grant = ExpertToolGrant {
        allow: BTreeSet::new(),
        ask: BTreeSet::new(),
        deny: declared_deny.clone(),
    };
    for name in declared_allow.iter().chain(declared_ask.iter()) {
        if effective.allows(name) {
            if declared_ask.contains(name) {
                grant.ask.insert(name.clone());
            } else {
                grant.allow.insert(name.clone());
            }
        } else {
            grant.deny.insert(name.clone());
        }
    }
    grant
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::ToolCapability;

    #[test]
    fn capabilities_from_names_round_trip() {
        let names = vec!["read".to_string(), "write".to_string()];
        let perms = capabilities_from_names(&names);
        assert!(perms.capabilities.contains(&ToolCapability::Read));
        assert!(perms.capabilities.contains(&ToolCapability::Write));
        assert!(!perms.capabilities.contains(&ToolCapability::Execute));
    }

    #[test]
    fn capabilities_from_names_unknown_drops() {
        let perms = capabilities_from_names(&["bogus".to_string()]);
        assert_eq!(perms, ToolPermissions::none());
    }

    /* ------------------------------------------------------------------ */
    /* Expert grant                                                        */
    /* ------------------------------------------------------------------ */

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn allow_only(dimensions: &[crate::policy::CrewPolicyDimension]) -> CrewToolPolicy {
        CrewToolPolicy {
            dimensions: dimensions
                .iter()
                .map(|dimension| (*dimension, crate::policy::CrewPolicyDimensionState::Allow))
                .collect(),
            ..CrewToolPolicy::default()
        }
    }

    #[test]
    fn an_expert_cannot_ask_for_a_tool_the_crew_policy_denies() {
        let effective = allow_only(&[crate::policy::CrewPolicyDimension::WebSearch]);
        let grant = expert_grant_from_crew_policy(
            &names(&["fetch_webpage", "run_in_terminal"]),
            &names(&["run_tests"]),
            &names(&["push_channel"]),
            &effective,
        );
        assert_eq!(grant.allow, names(&["fetch_webpage"]));
        assert_eq!(grant.ask, names(&[]));
        assert_eq!(
            grant.deny,
            names(&["run_in_terminal", "run_tests", "push_channel"])
        );
    }

    #[test]
    fn an_ask_stays_an_ask_when_the_policy_permits_it() {
        let effective = allow_only(&[crate::policy::CrewPolicyDimension::BashExecution]);
        let grant = expert_grant_from_crew_policy(
            &names(&[]),
            &names(&["run_tests"]),
            &names(&[]),
            &effective,
        );
        assert_eq!(grant.allow, names(&[]));
        assert_eq!(grant.ask, names(&["run_tests"]));
        assert_eq!(grant.deny, names(&[]));
    }

    #[test]
    fn an_expert_with_no_declared_names_gets_no_grant() {
        let effective = allow_only(&crate::policy::CrewPolicyDimension::ALL);
        let grant =
            expert_grant_from_crew_policy(&names(&[]), &names(&[]), &names(&[]), &effective);
        assert!(grant.is_empty());
    }
}
