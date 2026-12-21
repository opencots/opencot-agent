// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Which tools a run may use.
//!
//! Two layers, no more:
//!
//! - **The agent says what it is for.** `AGENT.md` carries `tools:` — absent
//!   means "no opinion" and everything stays available, `tools: none` means
//!   none, and a comma-separated list is the exact set. Living in the file is
//!   the point: it is diffable, reviewable and travels with the agent.
//!
//!   The file is the source, and the session **freezes** it: `composition::save`
//!   resolves the list once and stores it in `agent_session_compositions`, so an
//!   edit applies to the next conversation, not to one that is already running.
//!   A session created before that column has no pin and reads the file — which
//!   is what it was actually running with.
//! - **The session may narrow it.** `tool_enablement` holds per-session
//!   overrides, because a conversation sometimes needs one tool off *now*
//!   without editing the agent everyone else shares.
//!
//! Deliberately no global or workspace layer: the agent file already is the
//! workspace-level statement, and a third layer is where a mistake hides.
//!
//! Deny wins over allow because the agent's list and the session's override are
//! two authorities, and only one of them can be "off" safely.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

/// The agent's tool list, as the wire carries it.
///
/// Re-exported rather than defined here: `Agent`, the update request and the
/// composition pin all move this value between the host and the renderer, and a
/// second struct with the same shape is where a conversion gets forgotten.
pub use opencot_protocol::agents::AgentToolPolicy;

/// Does the agent's own list permit this name?
///
/// Uses the same selector semantics as the intent policy
/// (`tool_filter::selector_matches`) so `glob` and `vscode_ext_*` mean the same
/// thing in both places.
pub fn permits(policy: &AgentToolPolicy, tool_name: &str) -> bool {
    match &policy.allow {
        None => true,
        Some(list) => list.iter().any(|selector| {
            opencot_agent_core::agent::r#loop::tool_filter::selector_matches(selector, tool_name)
        }),
    }
}

/// Whether the list narrows anything at all (`tools:` present).
pub fn is_filtered(policy: &AgentToolPolicy) -> bool {
    policy.allow.is_some()
}

/// The agent list with the session's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveToolPolicy {
    pub agent: AgentToolPolicy,
    /// Session-scoped decisions: `true` = forced on, `false` = forced off.
    pub overrides: std::collections::BTreeMap<String, bool>,
    /// Set when the policy had to be read from somewhere other than the agent
    /// file (a missing file, an unreadable row). Named so a caller can say why
    /// the answer is what it is instead of presenting a default as a decision.
    pub note: Option<String>,
}

impl Default for EffectiveToolPolicy {
    fn default() -> Self {
        Self {
            agent: AgentToolPolicy::unfiltered(),
            overrides: std::collections::BTreeMap::new(),
            note: None,
        }
    }
}

impl EffectiveToolPolicy {
    /// Is the tool usable by this run?
    pub fn allows(&self, tool_name: &str) -> bool {
        // A session override is an explicit decision about this name and beats
        // both the agent's silence and its list.
        if let Some(enabled) = self.overrides.get(tool_name) {
            return *enabled;
        }
        permits(&self.agent, tool_name)
    }

    /// Why a tool is not available, for the catalog's benefit.
    ///
    /// Reads the same way `allows` does, including the override that turns a
    /// tool back *on*: a reason that contradicts the answer beside it is worse
    /// than no explanation.
    pub fn reason(&self, tool_name: &str) -> Option<String> {
        if let Some(enabled) = self.overrides.get(tool_name) {
            return (!*enabled).then(|| "switched off for this conversation".to_owned());
        }
        if !permits(&self.agent, tool_name) {
            return Some("not in this agent's `tools:` list".to_owned());
        }
        None
    }
}

/// The session's override rows.
pub fn session_overrides(conn: &Connection, session_id: &str) -> Result<std::collections::BTreeMap<String, bool>> {
    let mut statement = conn
        .prepare("SELECT item, enabled FROM tool_enablement WHERE session_id = ?1 ORDER BY item")
        .context("prepare tool enablement")?;
    let rows = statement
        .query_map(params![session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0))
        })
        .context("read tool enablement")?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let (item, enabled) = row.context("tool enablement row")?;
        out.insert(item, enabled);
    }
    Ok(out)
}

/// Record one session-scoped decision. An empty `item` is refused: a "switch
/// everything" row is a policy, and that belongs in the agent file where it can
/// be reviewed.
pub fn set_session_override(
    conn: &Connection,
    session_id: &str,
    item: &str,
    enabled: bool,
    now: i64,
) -> Result<()> {
    if session_id.trim().is_empty() {
        anyhow::bail!("a session override needs a session");
    }
    if item.trim().is_empty() {
        anyhow::bail!("a session override needs a tool name");
    }
    conn.execute(
        "INSERT INTO tool_enablement (session_id, item, enabled, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(session_id, item) DO UPDATE SET
           enabled = excluded.enabled,
           updated_at = excluded.updated_at",
        params![session_id, item.trim(), i64::from(enabled), now],
    )
    .context("write tool enablement")?;
    Ok(())
}

/// Tool names mentioned by the policy that the catalog does not have.
///
/// A renamed MCP tool would otherwise fail to match and — because "not listed"
/// is how the agent asks for *fewer* — silently widen what the agent may do.
/// Naming them is what turns that into a visible problem.
pub fn unmatched_selectors(policy: &AgentToolPolicy, available: &[String]) -> BTreeSet<String> {
    let Some(allow) = &policy.allow else {
        return BTreeSet::new();
    };
    allow
        .iter()
        .filter(|selector| {
            // Wildcard-ish selectors are intentionally not audited: they are
            // patterns, and "no exact match" is their normal state.
            !selector.contains('*')
                && !available.iter().any(|name| {
                    opencot_agent_core::agent::r#loop::tool_filter::selector_matches(selector, name)
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::apply_runtime_migrations;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        apply_runtime_migrations(&conn).unwrap();
        conn
    }

    #[test]
    fn an_absent_list_filters_nothing_and_none_filters_everything() {
        let unfiltered = AgentToolPolicy::unfiltered();
        assert!(permits(&unfiltered, "run_in_terminal"));
        let none = AgentToolPolicy {
            allow: Some(Vec::new()),
        };
        assert!(!permits(&none, "run_in_terminal"));
    }

    #[test]
    fn the_session_beats_the_agent_in_both_directions() {
        let policy = EffectiveToolPolicy {
            agent: AgentToolPolicy {
                allow: Some(vec!["read".into(), "search_workspace_symbols".into()]),
            },
            overrides: std::collections::BTreeMap::from([
                ("run_in_terminal".to_owned(), true),
                ("read".to_owned(), false),
            ]),
            note: None,
        };
        assert!(policy.allows("run_in_terminal"), "the session turned it on");
        assert!(!policy.allows("read"), "the session turned it off");
        assert!(!policy.allows("write"), "the agent never listed it");
        assert_eq!(
            policy.reason("read").as_deref(),
            Some("switched off for this conversation")
        );
        assert_eq!(
            policy.reason("write").as_deref(),
            Some("not in this agent's `tools:` list")
        );
        assert_eq!(policy.reason("run_in_terminal"), None);
    }

    #[test]
    fn selectors_use_the_same_aliases_as_the_intent_policy() {
        let policy = AgentToolPolicy {
            allow: Some(vec!["glob".into(), "editor.*".into()]),
        };
        assert!(permits(&policy, "file_search"));
        assert!(permits(&policy, "editor.list"));
        assert!(!permits(&policy, "read"));
    }

    #[test]
    fn overrides_round_trip_and_need_a_name() {
        let conn = database();
        set_session_override(&conn, "s1", "run_in_terminal", false, 1).unwrap();
        let rows = session_overrides(&conn, "s1").unwrap();
        assert_eq!(rows.get("run_in_terminal"), Some(&false));
        assert!(set_session_override(&conn, "s1", "  ", true, 2).is_err());
        assert!(set_session_override(&conn, "", "read", true, 2).is_err());
    }

    #[test]
    fn a_selector_that_matches_nothing_is_reported() {
        let policy = AgentToolPolicy {
            allow: Some(vec![
                "read".into(),
                "ghost_tool".into(),
                "editor.*".into(),
            ]),
        };
        let available = vec!["read".to_owned(), "editor.list".to_owned()];
        let unmatched = unmatched_selectors(&policy, &available);
        assert_eq!(unmatched.into_iter().collect::<Vec<_>>(), vec!["ghost_tool"]);
    }
}
