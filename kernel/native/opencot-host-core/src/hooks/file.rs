// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Reading one `hooks.json` off disk, with the desktop's schema.
//!
//! The schema is the desktop's, verbatim, because the same files are read there
//! today (`apps/desktop/src/main/plugins/hooks-file.ts`):
//!
//! ```text
//! {"hooks": [{"event": "Stop", "command": "node scripts/x.mjs", "timeoutMs": 5000, "matcher": "read_file"}]}
//! [{"event": "Stop", "command": "node scripts/x.mjs"}]
//! ```
//!
//! Two failure kinds are kept apart, exactly as the desktop keeps them apart:
//!
//! - **the file is broken** — not JSON, not UTF-8, or not one of the two shapes.
//!   Nothing in it can be trusted, so the whole layer reports `Invalid`.
//! - **one entry is unusable** — a missing `event`/`command`, a bad `timeoutMs`.
//!   The file is fine, so the other entries stay; the bad ones are reported per
//!   index. Dropping the whole file over one typo is how a working set of rules
//!   silently stops running.
//!
//! An entry whose event the host never emits is **not** a file error either —
//! it is an entry-level `problem`, the same way the desktop marks it. Silently
//! accepting it would be the one failure mode nobody can debug: configured,
//! saved, and never run.
//!
//! ## The content hash covers the bytes
//!
//! [`content_hash`] is SHA-256 over the raw file bytes, not mtime and not a
//! re-serialisation of the parsed value: the trust record binds a confirmation
//! to *this* content, so a reformatted file is a different file (re-confirm)
//! while touching it without changing anything is not (stay confirmed). Parsing
//! the value and hashing that would also let two textually different files
//! collide.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// The one file name all three layers share.
pub const HOOKS_FILE: &str = "hooks.json";

/// `<workspace>/.opencot` — the directory the app owns inside a repository.
pub const WORKSPACE_HOOKS_DIR: &str = ".opencot";

/// `<workspace>/.opencot/agents` — one directory per agent.
pub const AGENTS_DIR: &str = ".opencot/agents";

/// `<dir>/hooks.json`. The three scopes differ only in `dir`.
pub fn hooks_path(dir: &Path) -> PathBuf {
    dir.join(HOOKS_FILE)
}

/// One event in the host's table.
///
/// `wired` is the honest half: [`false`] means the host has **no emission
/// point** for this event yet, so an entry on it can never fire. The reason is
/// carried here (and reported per entry) instead of rejecting the file — the
/// desktop's `problem` semantics, see `apps/desktop/src/shared/hooks-contract.ts`.
pub struct HookEvent {
    pub name: &'static str,
    pub wired: bool,
    pub tool_event: bool,
    /// Why `wired` is false. `None` for wired events.
    pub why_not: Option<&'static str>,
}

/// The hook events, in the desktop's order: the 11 shared with the reference
/// product, then the two this app adds for its own long-lived processes.
///
/// A `static` rather than a `const` so [`hook_event`] can hand out `'static`
/// references; a `const` array would be a temporary per use site.
///
/// All of them are `wired` as of the P4/B4 batches: `PreToolUse` is consulted
/// before the broker executes (`hooks::exec::consult_pre_tool`), `PostToolUse`
/// right after the broker returns (`hooks::exec::consult_post_tool`, a
/// notification), `PreCompact` before the host folds a window,
/// `SubagentStart` / `SubagentStop` at the delegation boundary, and
/// `BackgroundProcessStart` / `BackgroundProcessExit` when the desktop's
/// process registry reports a transition through `hooks.emit`. `why_not` stays
/// in the struct because a future event added ahead of its emission point must
/// be able to say why — a bare `false` used to be the "configured but never
/// fires" state, and this table is where that was made impossible. Do not flip
/// `wired` to fill out a list.
pub static HOOK_EVENTS: [HookEvent; 13] = [
    HookEvent {
        name: "SessionStart",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "UserPromptSubmit",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "Stop",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "SessionEnd",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "PostToolUse",
        wired: true,
        tool_event: true,
        why_not: None,
    },
    HookEvent {
        name: "PermissionRequest",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "PostCompact",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "PreToolUse",
        wired: true,
        tool_event: true,
        why_not: None,
    },
    HookEvent {
        name: "PreCompact",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "SubagentStart",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "SubagentStop",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    // The two B4 events. `tool_event: false` on purpose: `matcher` means "tool
    // name or /regex/" everywhere else, and giving it a second meaning here
    // (`kind`? `id`?) would change a user-facing field's semantics silently.
    // A hook filters on the `kind` / `id` in its stdin payload instead —
    // `entry_problem` reports a matcher on these as an entry-level problem, so
    // nobody ends up with a filter that quietly never matches.
    HookEvent {
        name: "BackgroundProcessStart",
        wired: true,
        tool_event: false,
        why_not: None,
    },
    HookEvent {
        name: "BackgroundProcessExit",
        wired: true,
        tool_event: false,
        why_not: None,
    },
];

/// The table entry for `name`, or `None` for an unknown spelling.
pub fn hook_event(name: &str) -> Option<&'static HookEvent> {
    HOOK_EVENTS.iter().find(|event| event.name == name)
}

/// One declaration, as read. `problem` is the desktop's entry-level "this one
/// will not run" note; it never means the file is broken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEntry {
    pub event: String,
    pub command: String,
    pub timeout_ms: Option<u64>,
    pub matcher: Option<String>,
    pub problem: Option<String>,
}

/// What one `hooks.json` turned out to be.
#[derive(Debug)]
pub enum HookFile {
    /// No such file. Normal for most agents.
    Missing,
    /// The path exists but could not be read (permissions, a directory, …).
    Unreadable { message: String },
    /// Read, but not usable as a whole. The hash is still reported: a trust
    /// record naming these bytes is not a confirmation of anything runnable,
    /// so the caller must not treat "hash matches" as "safe".
    Invalid { message: String, hash: String },
    /// Parsed. `entry_problems` are per-entry issues that did not condemn the
    /// file (dropped entries, ignored fields).
    Read {
        hash: String,
        entries: Vec<HookEntry>,
        entry_problems: Vec<String>,
    },
}

/// SHA-256 over the file's bytes, lowercase hex.
pub fn content_hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Why an entry with this `event` / `matcher` cannot run, or `None` when it can.
///
/// Public because the plugin layer judges declarations arriving over RPC by the
/// same rule ([`super::plugins`]): a declaration the file reader calls a problem
/// must not become runnable just because it came from the desktop instead of
/// from disk — and a plugin author must not have to learn a second table.
pub fn entry_problem(event: &str, matcher: Option<&str>) -> Option<String> {
    match hook_event(event) {
        None => Some(format!(
            "event `{event}` is not one of the hook events the host knows; this entry will not run"
        )),
        Some(meta) if !meta.wired => Some(format!(
            "{}; this entry will not run",
            meta.why_not.unwrap_or("the host does not emit this event yet")
        )),
        Some(meta) => match matcher {
            Some(_) if !meta.tool_event => Some(format!(
                "matcher only applies to tool events; `{event}` is not one, so this entry will not match"
            )),
            _ => None,
        },
    }
}

/// Read and parse one `hooks.json`. Never panics and never writes.
pub fn read(path: &Path) -> HookFile {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HookFile::Missing,
        Err(error) => {
            return HookFile::Unreadable {
                message: error.to_string(),
            }
        }
    };
    let hash = content_hash(&bytes);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) => {
            return HookFile::Invalid {
                message: format!("not UTF-8: {error}"),
                hash,
            }
        }
    };
    match parse(text) {
        Ok((entries, entry_problems)) => HookFile::Read {
            hash,
            entries,
            entry_problems,
        },
        Err(message) => HookFile::Invalid { message, hash },
    }
}

/// Parse the two accepted shapes.
///
/// Returns the file-level error as `Err`, and everything entry-level in the
/// `Ok` pair. A valid file with zero entries is `Ok((vec![], _))`; "declares
/// nothing usable" is a diagnostic the caller adds, not a parse error.
fn parse(text: &str) -> Result<(Vec<HookEntry>, Vec<String>), String> {
    let parsed: Value =
        serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
    let shape_error = "expected a {\"hooks\": [...]} object or a bare array".to_owned();
    let raw = match &parsed {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("hooks") {
            Some(Value::Array(items)) => items,
            _ => return Err(shape_error),
        },
        _ => return Err(shape_error),
    };

    let mut entries = Vec::new();
    let mut entry_problems = Vec::new();
    for (index, raw_entry) in raw.iter().enumerate() {
        let position = index + 1;
        let Some(record) = raw_entry.as_object() else {
            entry_problems.push(format!("entry {position} is not an object; skipped"));
            continue;
        };
        let event = record
            .get("event")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if event.is_empty() {
            entry_problems.push(format!("entry {position} has no event; skipped"));
            continue;
        }
        let command = record
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if command.is_empty() {
            entry_problems.push(format!("entry {position} has no command; skipped"));
            continue;
        }

        // A timeout that is not a positive number is reported and ignored; the
        // host default applies. Refusing the entry would turn a typo in an
        // optional field into a rule that disappears.
        let timeout_ms = match record.get("timeoutMs") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_f64() {
                Some(seconds) if seconds.is_finite() && seconds > 0.0 => {
                    Some(seconds.trunc().max(1.0) as u64)
                }
                _ => {
                    entry_problems.push(format!(
                        "entry {position} timeoutMs must be a positive number; the default applies"
                    ));
                    None
                }
            },
        };
        let matcher = match record.get("matcher") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if value.trim().is_empty() => None,
            Some(Value::String(value)) => Some(value.trim().to_owned()),
            Some(_) => {
                entry_problems.push(format!(
                    "entry {position} matcher must be a string; ignored"
                ));
                None
            }
        };

        let problem = entry_problem(&event, matcher.as_deref());

        entries.push(HookEntry {
            event,
            command,
            timeout_ms,
            matcher,
            problem,
        });
    }
    Ok((entries, entry_problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    #[test]
    fn accepts_both_shapes() {
        let directory = tempdir().unwrap();
        let wrapped = directory.path().join("wrapped.json");
        write(
            &wrapped,
            r#"{"hooks":[{"event":"Stop","command":"run.mjs"}]}"#,
        );
        let bare = directory.path().join("bare.json");
        write(&bare, r#"[{"event":"Stop","command":"run.mjs"}]"#);

        for path in [&wrapped, &bare] {
            let HookFile::Read { entries, .. } = read(path) else {
                panic!("expected a parsed file for {}", path.display());
            };
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].event, "Stop");
            assert_eq!(entries[0].command, "run.mjs");
            assert_eq!(entries[0].problem, None);
            assert_eq!(entries[0].timeout_ms, None);
        }
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let directory = tempdir().unwrap();
        assert!(matches!(
            read(&directory.path().join(HOOKS_FILE)),
            HookFile::Missing
        ));
    }

    #[test]
    fn broken_json_condemns_the_file_but_not_the_process() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(&path, "{ not json");
        match read(&path) {
            HookFile::Invalid { message, hash } => {
                assert!(message.contains("not valid JSON"));
                assert_eq!(hash.len(), 64);
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn the_wrong_top_level_shape_is_a_file_error() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(&path, r#"{"commands":[]}"#);
        assert!(matches!(read(&path), HookFile::Invalid { .. }));
    }

    #[test]
    fn hash_is_stable_for_the_same_bytes_and_changes_with_content() {
        let one = content_hash(br#"{"hooks":[]}"#);
        assert_eq!(one, content_hash(br#"{"hooks":[]}"#));
        assert_ne!(one, content_hash(br#"{"hooks":[ ]}"#));
        assert_eq!(one.len(), 64);
    }

    #[test]
    fn a_tool_event_keeps_its_matcher_and_an_unknown_event_is_the_only_problem() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        // `PreToolUse` is wired now, so a matcher on it is a filter, not a
        // problem. The entry that *is* a problem is the one nobody can emit.
        write(
            &path,
            r#"{"hooks":[{"event":"PreToolUse","command":"guard.mjs","matcher":"write_file"},{"event":"AfterEverything","command":"x.mjs"}]}"#,
        );
        let HookFile::Read { entries, .. } = read(&path) else {
            panic!("expected a parsed file");
        };
        assert_eq!(entries.len(), 2);
        let guard = &entries[0];
        assert_eq!(guard.event, "PreToolUse");
        assert_eq!(guard.matcher.as_deref(), Some("write_file"));
        assert_eq!(guard.problem, None, "a wired tool event must not be blocked");
        assert!(entries[1]
            .problem
            .as_deref()
            .unwrap_or_default()
            .contains("not one of the hook events"));
    }

    #[test]
    fn a_matcher_on_a_non_tool_event_is_reported() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(
            &path,
            r#"{"hooks":[{"event":"Stop","command":"done.mjs","matcher":"read_file"}]}"#,
        );
        let (entries, _) = read(&path).into_read();
        assert!(entries[0]
            .problem
            .as_deref()
            .unwrap_or_default()
            .contains("matcher only applies to tool events"));
    }

    #[test]
    fn an_unknown_event_is_reported_and_kept() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(&path, r#"[{"event":"AfterEverything","command":"x.mjs"}]"#);
        let (entries, _) = read(&path).into_read();
        assert_eq!(entries.len(), 1);
        assert!(entries[0]
            .problem
            .as_deref()
            .unwrap_or_default()
            .contains("not one of the hook events"));
    }

    #[test]
    fn one_bad_entry_does_not_drop_the_good_ones() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(
            &path,
            r#"[{"event":"Stop","command":"ok.mjs"},{"event":"","command":"x"},{"command":"y"},42]"#,
        );
        let (entries, entry_problems) = read(&path).into_read();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].command, "ok.mjs");
        assert_eq!(entry_problems.len(), 3);
    }

    #[test]
    fn a_bad_timeout_is_reported_and_defaulted() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(HOOKS_FILE);
        write(
            &path,
            r#"[{"event":"Stop","command":"ok.mjs","timeoutMs":-5}]"#,
        );
        let (entries, entry_problems) = read(&path).into_read();
        assert_eq!(entries[0].timeout_ms, None);
        assert_eq!(entry_problems.len(), 1);
    }

    /// Test-only shorthand so each assertion above stays one expression.
    trait IntoRead {
        fn into_read(self) -> (Vec<HookEntry>, Vec<String>);
    }

    impl IntoRead for HookFile {
        fn into_read(self) -> (Vec<HookEntry>, Vec<String>) {
            match self {
                HookFile::Read {
                    entries,
                    entry_problems,
                    ..
                } => (entries, entry_problems),
                other => panic!("expected a parsed file, got {other:?}"),
            }
        }
    }

    #[test]
    fn the_event_table_has_the_desktop_spelling() {
        let names: Vec<&str> = HOOK_EVENTS.iter().map(|event| event.name).collect();
        assert_eq!(
            names,
            vec![
                "SessionStart",
                "UserPromptSubmit",
                "Stop",
                "SessionEnd",
                "PostToolUse",
                "PermissionRequest",
                "PostCompact",
                "PreToolUse",
                "PreCompact",
                "SubagentStart",
                "SubagentStop",
                "BackgroundProcessStart",
                "BackgroundProcessExit",
            ]
        );
        // Every event this table accepts must be one the host actually emits.
        // An accepted-but-never-fired event is the "configured and silently
        // dead" state the table exists to avoid.
        assert!(
            HOOK_EVENTS.iter().all(|event| event.wired),
            "every event in the table has a host emission point"
        );
        assert!(hook_event("PreToolUse").is_some_and(|event| event.tool_event));
        assert!(hook_event("PreCompact").is_some_and(|event| !event.tool_event));
        assert!(hook_event("nope").is_none());
    }
}
