// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Read a session's stored settings back as the settings a run should use.
//!
//! ## Why this is a separate step
//!
//! `session.settings.update` writes a `settings_json` blob on
//! `logical_sessions`. Something has to turn that blob back into
//! [`AgentRunSettings`], and before this module nothing did: `start_run_with_id`
//! spread `..AgentRunSettings::default()`, so every session run used
//! `thinking_level: Off` regardless of what the user had picked. The composer's
//! thinking control was a local-only toggle — it moved the button and changed
//! nothing about the request.
//!
//! Storing a setting and *applying* it are separate steps, and the gap between
//! them is invisible: the write succeeds, the UI updates, the run ignores it.
//!
//! ## Why defaults are resolved here
//!
//! An absent key means "the user has not said", which is different from "the
//! user said off". Collapsing the two would make it impossible to express a
//! default, so every read resolves absence against [`DEFAULTS`] and only an
//! explicit value overrides it.
//!
//! A malformed stored value falls back to the default rather than failing the
//! run. The value was validated on write, so a bad one can only come from a
//! hand-edited database or an older schema — neither is a reason to refuse to
//! start a conversation.

use anyhow::Result;
use opencot_agent_core::agent::types::AgentRunSettings;
use opencot_protocol::{PermissionMode, ThinkingLevel};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// The values the settings RPC accepts for `thinkingLevel`.
///
/// Kept as a plain list rather than derived from the enum so the error message
/// can name every option in the order a picker shows them.
pub const THINKING_LEVELS: [&str; 7] = [
    "off", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// The values the settings RPC accepts for `permissionMode`.
///
/// Spelled in the enum's own `kebab-case` serde form, because that is what the
/// protocol type will be deserialised from — a second spelling here would make
/// a value that round-trips through one path fail on the other.
pub const PERMISSION_MODES: [&str; 5] = [
    "inherit",
    "ask",
    "accept-edits",
    "auto",
    "plan",
];

/// What a session uses when it has expressed no preference.
pub const DEFAULTS: RunDefaults = RunDefaults {
    thinking_level: ThinkingLevel::Off,
    permission_mode: PermissionMode::Inherit,
    max_output_tokens: None,
    context_budget: None,
    auto_compact_at: None,
};

/// How many tools one session may whitelist.
///
/// A whitelist is a promise the user made once and does not look at again, so
/// it has to stay short enough to read back. Sixty-four is far more than a
/// working set and far less than "every tool the host has".
pub const MAX_ALLOWED_TOOLS: usize = 64;

/// Longest stored tool name. Anything longer cannot be one this host
/// dispatches, so storing it would only hide a bad write.
pub const MAX_TOOL_NAME_LEN: usize = 128;

/// Drop junk from a whitelist and keep the rest in order.
///
/// Shared by the write path (which reject-instead-of-silently-drop on
/// malformed input) and the read path (which must survive a hand-edited row),
/// so both agree on what a valid entry looks like.
pub fn is_valid_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_TOOL_NAME_LEN
        // A tool name is an identifier, not a path or a sentence.
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

/// The resolved generation settings for one run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunDefaults {
    pub thinking_level: ThinkingLevel,
    pub permission_mode: PermissionMode,
    pub max_output_tokens: Option<u64>,
    /// Token budget for the whole conversation, when the user set one.
    ///
    /// Not part of `AgentRunSettings` because it bounds the conversation rather
    /// than a single response — it is what the compaction policy reads.
    pub context_budget: Option<u64>,
    /// 用到预算的多少比例时自动折叠。
    pub auto_compact_at: Option<f64>,
}

impl Default for RunDefaults {
    fn default() -> Self {
        DEFAULTS
    }
}

/// A session's settings, parsed once.
///
/// Reading is a single row fetch; parsing happens per field with a fallback, so
/// one bad key cannot cost the other three.
pub struct SessionSettings {
    raw: Value,
}

impl SessionSettings {
    /// Load a session's settings. A missing row is an empty object, not an
    /// error: a session created before this table existed has no settings and
    /// should still be runnable.
    pub fn load(conn: &Connection, session_id: &str) -> Result<Self> {
        let raw = conn
            .query_row(
                "SELECT settings_json FROM logical_sessions WHERE id = ?1",
                [session_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|json| serde_json::from_str::<Value>(&json).ok())
            .unwrap_or(Value::Object(Default::default()));
        Ok(Self { raw })
    }

    /// Parse from a settings object already in hand.
    pub fn from_value(raw: Value) -> Self {
        Self { raw }
    }

    fn get(&self, key: &str) -> Option<&Value> {
        self.raw.get(key).filter(|value| !value.is_null())
    }

    /// The generation settings for the next run of this session.
    pub fn run_settings(&self) -> RunDefaults {
        RunDefaults {
            thinking_level: self
                .thinking_level()
                .unwrap_or(DEFAULTS.thinking_level),
            permission_mode: self
                .permission_mode()
                .unwrap_or(DEFAULTS.permission_mode),
            max_output_tokens: self.max_output_tokens(),
            context_budget: self.context_budget(),
            auto_compact_at: self.auto_compact_at(),
        }
    }

    pub fn thinking_level(&self) -> Option<ThinkingLevel> {
        // Matched by name rather than by deserialising: a stored string is
        // untrusted input here, and `serde_json::from_value` on the whole enum
        // would turn one bad key into a hard error instead of a fallback.
        match self.get("thinkingLevel")?.as_str()? {
            "off" => Some(ThinkingLevel::Off),
            "minimal" => Some(ThinkingLevel::Minimal),
            "low" => Some(ThinkingLevel::Low),
            "medium" => Some(ThinkingLevel::Medium),
            "high" => Some(ThinkingLevel::High),
            "xhigh" => Some(ThinkingLevel::Xhigh),
            "max" => Some(ThinkingLevel::Max),
            _ => None,
        }
    }

    pub fn permission_mode(&self) -> Option<PermissionMode> {
        match self.get("permissionMode")?.as_str()? {
            "inherit" => Some(PermissionMode::Inherit),
            "ask" => Some(PermissionMode::Ask),
            "accept-edits" => Some(PermissionMode::AcceptEdits),
            "auto" => Some(PermissionMode::Auto),
            "plan" => Some(PermissionMode::Plan),
            _ => None,
        }
    }

    pub fn max_output_tokens(&self) -> Option<u64> {
        self.get("maxOutputTokens")?.as_u64().filter(|n| *n > 0)
    }

    /// The tools this session has already agreed to run without asking.
    ///
    /// Absent, malformed, or oversized entries are dropped rather than
    /// failing: a whitelist that cannot be parsed must not take the session
    /// with it, and the fail-closed direction here is "ask the user", which is
    /// what an empty list produces.
    pub fn allowed_tools(&self) -> Vec<String> {
        let Some(items) = self.get("allowedTools").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        for item in items {
            let Some(name) = item.as_str() else { continue };
            let name = name.trim();
            if !is_valid_tool_name(name) || out.iter().any(|existing| existing == name) {
                continue;
            }
            out.push(name.to_string());
            if out.len() >= MAX_ALLOWED_TOOLS {
                break;
            }
        }
        out
    }

    /// 自动折叠阈值。默认 0.9 —— 留 10% 给“这一轮还要再塞进去的东西”。
    pub fn auto_compact_at(&self) -> Option<f64> {
        self.get("autoCompactAt")
            .and_then(Value::as_f64)
            .filter(|ratio| *ratio > 0.0 && *ratio <= 1.0)
    }

    pub fn context_budget(&self) -> Option<u64> {
        self.get("contextBudget")?.as_u64().filter(|n| *n > 0)
    }

    /// 折叠次数达到多少时自动轮换（交接给新会话）。默认 None = 不自动轮换。
    ///
    /// 与 [`Self::auto_compact_at`] 是两回事：折叠治「这一轮太长」，轮换治
    /// 「这个会话太老」。两者默认都关闭，且不同时触发。
    pub fn auto_rotate_after_folds(&self) -> Option<usize> {
        self.get("autoRotateAfterFolds")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n as usize)
    }

    /// 轮数达到多少时自动轮换。默认 None = 不自动轮换。
    pub fn auto_rotate_after_turns(&self) -> Option<usize> {
        self.get("autoRotateAfterTurns")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n as usize)
    }

    /// 空闲（距上次 `updated_at`）达到多少毫秒时自动轮换。默认 None = 不自动轮换。
    pub fn auto_rotate_after_idle_ms(&self) -> Option<u64> {
        self.get("autoRotateAfterIdleMs")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
    }

    /// The settings as the run should see them, for `spawn_run`.
    ///
    /// `system_prompt` is left to the caller: it is composed from the mode and
    /// workspace rather than stored, and storing it would freeze a prompt that
    /// should track the current workspace.
    pub fn agent_run_settings(&self) -> AgentRunSettings {
        let resolved = self.run_settings();
        AgentRunSettings {
            thinking_level: resolved.thinking_level,
            permission_mode: resolved.permission_mode,
            max_output_tokens: resolved.max_output_tokens,
            // Carried all the way from the composer's budget control: the
            // compaction policy in the agent core reads it. Dropping it here
            // was why setting a budget had no effect on a real run.
            context_budget: resolved.context_budget,
            auto_compact_at: resolved.auto_compact_at,
            ..AgentRunSettings::default()
        }
    }
}

/// Decide whether a session is "too old" and should be handed over by
/// [`crate::runtime::HostRuntime::rotate_session`].
///
/// Three independent thresholds, OR'd: at least this many folds, at least this
/// many turns, or at least this much idle time since `updated_at`. `now` is
/// injected so a caller can test the idle boundary without sleeping. When all
/// three thresholds are unset the session never rotates on its own — the
/// default, matching how auto-compaction stays off until a ratio is set.
///
/// This is the *session is old* check, kept apart from auto-compaction's *this
/// turn is long* check: one run end picks at most one of the two, and only the
/// rotation thresholds here trigger a handoff.
pub fn should_rotate_session(conn: &Connection, session_id: &str, now: i64) -> Result<bool> {
    let settings = SessionSettings::load(conn, session_id)?;
    let folds = settings.auto_rotate_after_folds();
    let turns = settings.auto_rotate_after_turns();
    let idle = settings.auto_rotate_after_idle_ms();
    // Fast path: nothing set means the session never rotates on its own.
    if folds.is_none() && turns.is_none() && idle.is_none() {
        return Ok(false);
    }
    if let Some(threshold) = folds {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM session_context_folds WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )?;
        if (count as usize) >= threshold {
            return Ok(true);
        }
    }
    if let Some(threshold) = turns {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM turns WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )?;
        if (count as usize) >= threshold {
            return Ok(true);
        }
    }
    if let Some(threshold) = idle {
        let updated_at: i64 = conn.query_row(
            "SELECT updated_at FROM logical_sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )?;
        if now.saturating_sub(updated_at) as u64 >= threshold {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: Value) -> SessionSettings {
        SessionSettings::from_value(value)
    }

    #[test]
    fn an_absent_level_is_the_default_rather_than_off() {
        // Both are `Off` today, so this pins the *shape* of the resolution:
        // a future non-off default must not be masked by a read that returns
        // `None` and then gets treated as "the user said off".
        assert_eq!(settings(json!({})).run_settings(), DEFAULTS);
        assert_eq!(
            settings(json!({"thinkingLevel": "medium"})).thinking_level(),
            Some(ThinkingLevel::Medium)
        );
    }

    #[test]
    fn an_explicit_off_is_distinguishable_from_absence() {
        assert_eq!(
            settings(json!({"thinkingLevel": "off"})).thinking_level(),
            Some(ThinkingLevel::Off)
        );
        assert_eq!(settings(json!({})).thinking_level(), None);
    }

    #[test]
    fn a_malformed_level_falls_back_instead_of_failing_the_run() {
        let resolved = settings(json!({"thinkingLevel": "turbo", "permissionMode": "ask"}))
            .run_settings();
        assert_eq!(resolved.thinking_level, DEFAULTS.thinking_level);
        assert_eq!(
            resolved.permission_mode,
            PermissionMode::Ask,
            "one bad key must not cost the good ones"
        );
    }

    #[test]
    fn a_malformed_permission_mode_falls_back_too() {
        let resolved = settings(json!({"permissionMode": "yolo", "thinkingLevel": "low"}))
            .run_settings();
        assert_eq!(resolved.permission_mode, DEFAULTS.permission_mode);
        assert_eq!(resolved.thinking_level, ThinkingLevel::Low);
    }

    #[test]
    fn a_null_cap_means_the_model_default() {
        assert_eq!(settings(json!({"maxOutputTokens": null})).max_output_tokens(), None);
        assert_eq!(
            settings(json!({"maxOutputTokens": 4096})).max_output_tokens(),
            Some(4096)
        );
    }

    #[test]
    fn a_zero_cap_is_ignored_because_it_would_silence_every_answer() {
        assert_eq!(settings(json!({"maxOutputTokens": 0})).max_output_tokens(), None);
    }

    #[test]
    fn allowed_tools_keeps_valid_names_and_drops_the_rest() {
        let parsed = settings(json!({
            "allowedTools": [
                "run_in_terminal",
                " run_in_terminal ",   // trimmed duplicate
                "apply_patch",
                "",                    // empty
                "has spaces",          // not an identifier
                42,                    // not a string
                "../escape",           // not an identifier
            ]
        }))
        .allowed_tools();
        assert_eq!(parsed, vec!["run_in_terminal", "apply_patch"]);
    }

    #[test]
    fn a_missing_or_malformed_whitelist_asks_about_everything() {
        // An empty list is what the broker reads as "no exception", so a row
        // that cannot be parsed must degrade to asking rather than to silence.
        assert!(settings(json!({})).allowed_tools().is_empty());
        assert!(settings(json!({"allowedTools": "run_in_terminal"}))
            .allowed_tools()
            .is_empty());
    }

    #[test]
    fn an_oversized_whitelist_is_cut_at_the_ceiling() {
        let names: Vec<String> = (0..MAX_ALLOWED_TOOLS + 10)
            .map(|index| format!("tool_{index}"))
            .collect();
        let parsed = settings(json!({ "allowedTools": names })).allowed_tools();
        assert_eq!(parsed.len(), MAX_ALLOWED_TOOLS);
    }

    #[test]
    fn agent_run_settings_carries_the_resolved_generation_controls() {
        let resolved = settings(json!({
            "thinkingLevel": "high",
            "permissionMode": "accept-edits",
            "maxOutputTokens": 2048
        }))
        .agent_run_settings();
        assert_eq!(resolved.thinking_level, ThinkingLevel::High);
        assert_eq!(resolved.permission_mode, PermissionMode::AcceptEdits);
        assert_eq!(resolved.max_output_tokens, Some(2048));
    }

    #[test]
    fn auto_rotate_thresholds_are_absent_by_default() {
        let resolved = settings(json!({}));
        assert_eq!(resolved.auto_rotate_after_folds(), None);
        assert_eq!(resolved.auto_rotate_after_turns(), None);
        assert_eq!(resolved.auto_rotate_after_idle_ms(), None);
    }

    #[test]
    fn auto_rotate_thresholds_read_positive_integers() {
        let resolved = settings(json!({
            "autoRotateAfterFolds": 5,
            "autoRotateAfterTurns": 20,
            "autoRotateAfterIdleMs": 60000
        }));
        assert_eq!(resolved.auto_rotate_after_folds(), Some(5));
        assert_eq!(resolved.auto_rotate_after_turns(), Some(20));
        assert_eq!(resolved.auto_rotate_after_idle_ms(), Some(60_000));
    }

    #[test]
    fn a_zero_auto_rotate_threshold_is_ignored_as_unset() {
        // A threshold of zero means "rotate after nothing", i.e. always — almost
        // certainly a mis-set value, not a policy. Treat it as unset so a bad
        // key cannot make every completed run hand itself over.
        let resolved = settings(json!({
            "autoRotateAfterFolds": 0,
            "autoRotateAfterTurns": 0,
            "autoRotateAfterIdleMs": 0
        }));
        assert_eq!(resolved.auto_rotate_after_folds(), None);
        assert_eq!(resolved.auto_rotate_after_turns(), None);
        assert_eq!(resolved.auto_rotate_after_idle_ms(), None);
    }
}
