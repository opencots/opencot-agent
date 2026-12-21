// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Which intents a run may use, decided at three scopes.
//!
//! A card is a suite of nineteen prompts. In practice a project wants eight of
//! them, and a single conversation wants one of those eight muted for an
//! afternoon. Without a place to say so the only switch is the whole card, and
//! the workaround is to edit the prompt to say "do not use this" — a decision
//! that then travels into the frozen version and cannot be taken back without a
//! rebuild.
//!
//! ## Three scopes, most specific wins
//!
//! `session` beats `workspace` beats `global`. A row is an explicit decision;
//! no row at any scope means "enabled", because a card that mounts something is
//! already a decision to use it. This is deliberately the same layering VS Code
//! uses for customization enablement (`global` / `workspace` / `session`), and
//! for the same reason: the *same* prompt set serves a repo, a person and one
//! conversation, and each of them has a different opinion about which parts are
//! relevant.
//!
//! `intent_id` is a member id, or the empty string for the card itself. A card
//! that a session turned off mounts nothing; a card enabled at the workspace but
//! muted for one conversation mounts nothing there, and both say so in the
//! manifest note rather than looking like "this agent has no intents".

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// Where a decision was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Global,
    Workspace,
    Session,
}

impl ScopeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ScopeKind::Global => "global",
            ScopeKind::Workspace => "workspace",
            ScopeKind::Session => "session",
        }
    }

    /// The wire spelling, accepted as-is. An unknown name is refused rather than
    /// defaulted: "global" and "session" differ in how far a mistake reaches.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "global" => Some(ScopeKind::Global),
            "workspace" => Some(ScopeKind::Workspace),
            "session" => Some(ScopeKind::Session),
            _ => None,
        }
    }

    /// The `scope_key` a kind expects.
    pub fn key<'a>(self, workspace_id: Option<&'a str>, session_id: Option<&'a str>) -> &'a str {
        match self {
            ScopeKind::Global => "",
            ScopeKind::Workspace => workspace_id.unwrap_or(""),
            ScopeKind::Session => session_id.unwrap_or(""),
        }
    }
}

/// One row: a card or a member, explicitly on or off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub scope: ScopeKind,
    pub set_id: String,
    pub intent_id: String,
    pub enabled: bool,
}

/// The state a caller needs: what is on, and who decided it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Effective {
    /// `intent_id` → enabled, for every member that has an explicit decision.
    /// A member with no entry is enabled.
    pub members: std::collections::HashMap<String, bool>,
    /// The card's own decision, when one exists.
    pub card: Option<bool>,
    /// The scope that decided, when something in this resolution was decided
    /// below `global`. Reported so the UI can say "this session muted it"
    /// instead of presenting a local choice as if it were the default.
    pub decided_by: Option<ScopeKind>,
}

impl Effective {
    /// Is this member usable? The card's own switch wins over the members':
    /// a disabled card mounts nothing regardless of what its members say.
    pub fn allows(&self, intent_id: &str) -> bool {
        if self.card == Some(false) {
            return false;
        }
        self.members.get(intent_id).copied().unwrap_or(true)
    }

    pub fn card_allows(&self) -> bool {
        self.card.unwrap_or(true)
    }
}

/// Record a decision. An `enabled` that matches the default is stored too —
/// "this workspace turns it back on although global turned it off" is a real
/// decision and dropping it would silently hand the choice back to global.
pub fn set(
    conn: &Connection,
    scope: ScopeKind,
    scope_key: &str,
    set_id: &str,
    intent_id: &str,
    enabled: bool,
    now: i64,
) -> Result<()> {
    if scope != ScopeKind::Global && scope_key.trim().is_empty() {
        anyhow::bail!(
            "{} scope needs a key (workspace id or session id)",
            scope.as_str()
        );
    }
    conn.execute(
        "INSERT INTO intent_enablement (scope_kind, scope_key, set_id, intent_id, enabled, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(scope_kind, scope_key, set_id, intent_id) DO UPDATE SET
           enabled = excluded.enabled,
           updated_at = excluded.updated_at",
        params![
            scope.as_str(),
            scope_key,
            set_id,
            intent_id,
            i64::from(enabled),
            now
        ],
    )
    .context("write intent enablement")?;
    Ok(())
}

/// Every decision recorded for one card at one scope.
pub fn list(
    conn: &Connection,
    scope: ScopeKind,
    scope_key: &str,
    set_id: &str,
) -> Result<Vec<Decision>> {
    let mut statement = conn
        .prepare(
            "SELECT intent_id, enabled FROM intent_enablement
             WHERE scope_kind = ?1 AND scope_key = ?2 AND set_id = ?3
             ORDER BY intent_id",
        )
        .context("prepare intent enablement list")?;
    let rows = statement
        .query_map(params![scope.as_str(), scope_key, set_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .context("read intent enablement")?;
    let mut decisions = Vec::new();
    for row in rows {
        let (intent_id, enabled) = row.context("intent enablement row")?;
        decisions.push(Decision {
            scope,
            set_id: set_id.to_owned(),
            intent_id,
            enabled: enabled != 0,
        });
    }
    Ok(decisions)
}

/// Resolve one card across the three scopes.
///
/// Reads the rows once and layers them global → workspace → session, so the
/// later write wins. `decided_by` records the most specific scope that had
/// anything to say about *this card at all* — which is what a person means by
/// "why is this off here".
pub fn resolve(
    conn: &Connection,
    set_id: &str,
    workspace_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<Effective> {
    let mut effective = Effective::default();
    let layers = [
        (ScopeKind::Global, ""),
        (
            ScopeKind::Workspace,
            ScopeKind::Workspace.key(workspace_id, session_id),
        ),
        (
            ScopeKind::Session,
            ScopeKind::Session.key(workspace_id, session_id),
        ),
    ];
    for (scope, key) in layers {
        if scope != ScopeKind::Global && key.is_empty() {
            continue;
        }
        let decisions = list(conn, scope, key, set_id)?;
        if decisions.is_empty() {
            continue;
        }
        effective.decided_by = Some(scope);
        for decision in decisions {
            if decision.intent_id.is_empty() {
                effective.card = Some(decision.enabled);
            } else {
                effective
                    .members
                    .insert(decision.intent_id, decision.enabled);
            }
        }
    }
    Ok(effective)
}

/// A card id used with `resolve` — the empty string means "no card mounted",
/// which has no decisions and is always allowed.
pub fn allows_card(effective: &Effective) -> bool {
    effective.card_allows()
}

/// The row for one member, or `None` when nothing decided it.
pub fn decision_for(
    conn: &Connection,
    scope: ScopeKind,
    scope_key: &str,
    set_id: &str,
    intent_id: &str,
) -> Result<Option<bool>> {
    conn.query_row(
        "SELECT enabled FROM intent_enablement
         WHERE scope_kind = ?1 AND scope_key = ?2 AND set_id = ?3 AND intent_id = ?4",
        params![scope.as_str(), scope_key, set_id, intent_id],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|value| value.map(|enabled| enabled != 0))
    .context("read one intent enablement row")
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
    fn nothing_recorded_means_everything_is_on() {
        let conn = database();
        let effective = resolve(&conn, "basic", Some("ws-1"), Some("s-1")).unwrap();
        assert!(effective.allows("review"));
        assert!(effective.card_allows());
        assert_eq!(effective.decided_by, None);
    }

    #[test]
    fn the_most_specific_scope_wins() {
        let conn = database();
        set(&conn, ScopeKind::Global, "", "basic", "review", false, 1).unwrap();
        set(&conn, ScopeKind::Workspace, "ws-1", "basic", "review", true, 2).unwrap();
        set(&conn, ScopeKind::Session, "s-1", "basic", "review", false, 3).unwrap();

        assert!(!resolve(&conn, "basic", Some("ws-1"), Some("s-1"))
            .unwrap()
            .allows("review"));
        // A different session in the same workspace still has the workspace's
        // decision: a session mute is not a workspace edit.
        assert!(resolve(&conn, "basic", Some("ws-1"), Some("s-2"))
            .unwrap()
            .allows("review"));
        // And a workspace with nothing recorded falls through to global.
        assert!(!resolve(&conn, "basic", Some("ws-2"), Some("s-3"))
            .unwrap()
            .allows("review"));
    }

    #[test]
    fn a_card_switch_beats_its_members() {
        let conn = database();
        set(&conn, ScopeKind::Session, "s-1", "basic", "", false, 1).unwrap();
        set(&conn, ScopeKind::Session, "s-1", "basic", "review", true, 2).unwrap();

        let effective = resolve(&conn, "basic", None, Some("s-1")).unwrap();
        assert!(!effective.card_allows());
        assert!(
            !effective.allows("review"),
            "a muted card mounts nothing, whatever its members say"
        );
        assert_eq!(effective.decided_by, Some(ScopeKind::Session));
    }

    #[test]
    fn a_scope_that_needs_a_key_refuses_to_write_without_one() {
        let conn = database();
        assert!(set(&conn, ScopeKind::Session, "", "basic", "review", false, 1).is_err());
        assert!(set(&conn, ScopeKind::Workspace, "  ", "basic", "review", false, 1).is_err());
        assert!(set(&conn, ScopeKind::Global, "", "basic", "review", false, 1).is_ok());
    }
}
