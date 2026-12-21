// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! Append-only JSONL rollout log for sessions.
//!
//! Every session gets a dedicated file at
//! `<home>/sessions/<session_id>/rollout.jsonl`. Events are appended one per
//! line through [`RolloutWriter`]. To reconstruct the transcript, [`replay`]
//! streams the file back into a [`RolloutReplay`].
//!
//! The log captures the full session lifecycle:
//! `SessionMeta` → `Settings` → repeated (`TurnBegin` → `Message*` → `TurnEnd`).
//! `ToolCall` / `ToolResult` are reserved for future tool-execution tracking.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// File handle that appends JSONL events to a session's rollout log.
///
/// The constructor creates the per-session directory if missing. Every
/// [`append`](Self::append) call writes one line, flushes, and returns. The
/// handle is intentionally not shared between threads.
pub struct RolloutWriter {
    path: PathBuf,
    file: File,
}

/// Single line in the rollout JSONL. Serialized with `{"type": "..."}` tag.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RolloutEvent {
    /// Header written on `session.create`. Establishes runtime identity.
    SessionMeta {
        id: String,
        runtime: String,
        project_path: Option<String>,
        title: String,
        kind: String,
        created_at: i64,
    },
    /// Settings snapshot written on `session.settings.update`.
    Settings {
        at: i64,
        settings: serde_json::Value,
    },
    /// Start of a turn, written from `turn.begin`.
    TurnBegin {
        turn_id: String,
        provider_id: Option<String>,
        model_id: Option<String>,
        at: i64,
    },
    /// Single chat message. Carries the caller-supplied `id` so `session.get`
    /// can return the same `messages[].id` shape the SQLite path used to.
    Message {
        id: String,
        turn_id: String,
        seq: i64,
        role: String,
        content_json: String,
        at: i64,
    },
    /// Reserved for future tool execution tracking.
    #[allow(dead_code)]
    ToolCall {
        turn_id: String,
        seq: i64,
        name: String,
        args: String,
        at: i64,
    },
    /// Reserved for future tool execution tracking.
    #[allow(dead_code)]
    ToolResult {
        turn_id: String,
        seq: i64,
        name: String,
        result: String,
        at: i64,
    },
    /// End of a turn, written from `turn.finish`.
    TurnEnd {
        turn_id: String,
        status: String,
        input_tokens: i64,
        output_tokens: i64,
        memory_usage_json: Option<String>,
        at: i64,
    },
}

/// Captured `SessionMeta` event.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SessionMeta {
    pub id: String,
    pub runtime: String,
    pub project_path: Option<String>,
    pub title: String,
    pub kind: String,
    pub created_at: i64,
}

/// Per-turn summary reconstructed from `TurnBegin` + `TurnEnd` pair.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TurnSummary {
    pub turn_id: String,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub began_at: i64,
    pub ended_at: Option<i64>,
    pub status: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub memory_usage_json: Option<String>,
}

/// Reconstructed chat message (matches the old `messages` row shape).
#[derive(Debug, Clone)]
pub struct MessageRecord {
    pub id: String,
    pub turn_id: Option<String>,
    pub role: String,
    pub content_json: String,
    pub seq: i64,
    pub created_at: i64,
}

/// In-memory assembly of a session's rollout log, populated by [`replay`].
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct RolloutReplay {
    pub meta: Option<SessionMeta>,
    pub settings: Vec<(i64, serde_json::Value)>,
    pub turns: Vec<TurnSummary>,
    pub messages: Vec<MessageRecord>,
}

impl RolloutReplay {
    fn apply(&mut self, ev: RolloutEvent) {
        match ev {
            RolloutEvent::SessionMeta {
                id,
                runtime,
                project_path,
                title,
                kind,
                created_at,
            } => {
                self.meta = Some(SessionMeta {
                    id,
                    runtime,
                    project_path,
                    title,
                    kind,
                    created_at,
                });
            }
            RolloutEvent::Settings { at, settings } => {
                self.settings.push((at, settings));
            }
            RolloutEvent::TurnBegin {
                turn_id,
                provider_id,
                model_id,
                at,
            } => {
                self.turns.push(TurnSummary {
                    turn_id,
                    provider_id,
                    model_id,
                    began_at: at,
                    ended_at: None,
                    status: None,
                    input_tokens: None,
                    output_tokens: None,
                    memory_usage_json: None,
                });
            }
            RolloutEvent::Message {
                id,
                turn_id,
                seq,
                role,
                content_json,
                at,
            } => {
                self.messages.push(MessageRecord {
                    id,
                    turn_id: Some(turn_id),
                    role,
                    content_json,
                    seq,
                    created_at: at,
                });
            }
            RolloutEvent::ToolCall { .. } | RolloutEvent::ToolResult { .. } => {
                // Reserved for future use; not surfaced through replay yet.
            }
            RolloutEvent::TurnEnd {
                turn_id,
                status,
                input_tokens,
                output_tokens,
                memory_usage_json,
                at,
            } => {
                if let Some(t) = self.turns.iter_mut().find(|t| t.turn_id == turn_id) {
                    t.ended_at = Some(at);
                    t.status = Some(status);
                    t.input_tokens = Some(input_tokens);
                    t.output_tokens = Some(output_tokens);
                    t.memory_usage_json = memory_usage_json;
                }
            }
        }
    }
}

/// Translate a session id into a filesystem-safe directory name. Caller-
/// supplied ids frequently contain characters that are illegal on Windows
/// (e.g. `:` from `runtime:sess` or subagent ids shaped like
/// `parent:subagent:<task>`), so we normalize them here. The original id
/// is preserved inside the JSONL file.
fn safe_dir_name(session_id: &str) -> String {
    let mut out = String::with_capacity(session_id.len());
    for ch in session_id.chars() {
        match ch {
            ':' | '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*' | '\0' => out.push('_'),
            other => out.push(other),
        }
    }
    if out.is_empty() {
        "_empty".to_string()
    } else {
        out
    }
}

impl RolloutWriter {
    /// Open (or create) the rollout log for `session_id` rooted at `home`.
    pub fn open(home: &Path, session_id: &str) -> Result<Self> {
        let dir = home.join("sessions").join(safe_dir_name(session_id));
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create rollout dir {}", dir.display()))?;
        let path = dir.join("rollout.jsonl");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("open rollout log {}", path.display()))?;
        Ok(Self { path, file })
    }

    /// Append a single event as one JSON line and flush.
    pub fn append(&mut self, ev: &RolloutEvent) -> Result<()> {
        let line = serde_json::to_string(ev).context("serialize rollout event")?;
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        Ok(())
    }

    /// Absolute path to the JSONL file backing this writer.
    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Compute the rollout path for a session without opening anything.
pub fn rollout_path(home: &Path, session_id: &str) -> PathBuf {
    home.join("sessions")
        .join(safe_dir_name(session_id))
        .join("rollout.jsonl")
}

/// Read a session's rollout JSONL back into a [`RolloutReplay`]. Returns an
/// empty replay if the file does not exist (fresh session).
///
/// Corrupt lines are skipped rather than aborting the whole replay: a
/// torn write (process killed mid-`write`) or a partially-synced fsync
/// should not be able to hide every earlier message in the file. Skipped
/// line counts are reported through the on-process log; callers wanting
/// strict parsing should use [`replay_strict`].
pub fn replay(path: &Path) -> Result<RolloutReplay> {
    if !path.exists() {
        return Ok(RolloutReplay::default());
    }
    let file = File::open(path).with_context(|| format!("open rollout {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut replay = RolloutReplay::default();
    let mut skipped: u64 = 0;
    for (idx, line) in reader.lines().enumerate() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                eprintln!(
                    "[host-core.rollout] {} line {}: read error: {e}",
                    path.display(),
                    idx + 1
                );
                skipped += 1;
                continue;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<RolloutEvent>(&line) {
            Ok(ev) => replay.apply(ev),
            Err(e) => {
                eprintln!(
                    "[host-core.rollout] {} line {}: parse error: {e}",
                    path.display(),
                    idx + 1
                );
                skipped += 1;
            }
        }
    }
    if skipped > 0 {
        eprintln!(
            "[host-core.rollout] {}: skipped {skipped} bad line(s); replayed the rest",
            path.display()
        );
    }
    Ok(replay)
}

/// Strict replay that errors on the first bad line. Useful for tests and
/// for callers that explicitly want to surface corruption instead of
/// silently dropping it.
#[cfg(test)]
pub fn replay_strict(path: &Path) -> Result<RolloutReplay> {
    if !path.exists() {
        return Ok(RolloutReplay::default());
    }
    let file = File::open(path).with_context(|| format!("open rollout {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut replay = RolloutReplay::default();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("read rollout line {}", idx + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let ev: RolloutEvent = serde_json::from_str(&line)
            .with_context(|| format!("parse rollout line {}: {line}", idx + 1))?;
        replay.apply(ev);
    }
    Ok(replay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn writer_round_trips_through_replay() {
        let dir = tempdir().unwrap();
        let mut writer = RolloutWriter::open(dir.path(), "s1").unwrap();
        writer
            .append(&RolloutEvent::SessionMeta {
                id: "s1".into(),
                runtime: "pi".into(),
                project_path: Some("D:/proj".into()),
                title: "demo".into(),
                kind: "root".into(),
                created_at: 100,
            })
            .unwrap();
        writer
            .append(&RolloutEvent::Settings {
                at: 110,
                settings: json!({"embeddingsEnabled": false}),
            })
            .unwrap();
        writer
            .append(&RolloutEvent::TurnBegin {
                turn_id: "t1".into(),
                provider_id: Some("p".into()),
                model_id: Some("m".into()),
                at: 120,
            })
            .unwrap();
        writer
            .append(&RolloutEvent::Message {
                id: "msg1".into(),
                turn_id: "t1".into(),
                seq: 1,
                role: "user".into(),
                content_json: "{\"text\":\"hi\"}".into(),
                at: 121,
            })
            .unwrap();
        writer
            .append(&RolloutEvent::TurnEnd {
                turn_id: "t1".into(),
                status: "completed".into(),
                input_tokens: 3,
                output_tokens: 4,
                memory_usage_json: None,
                at: 130,
            })
            .unwrap();

        let replay = replay(writer.path()).unwrap();
        assert_eq!(replay.meta.as_ref().unwrap().id, "s1");
        assert_eq!(replay.messages.len(), 1);
        assert_eq!(replay.messages[0].id, "msg1");
        assert_eq!(replay.turns.len(), 1);
        assert_eq!(replay.turns[0].status.as_deref(), Some("completed"));
        assert_eq!(replay.turns[0].input_tokens, Some(3));
    }

    #[test]
    fn replay_missing_file_is_empty() {
        let dir = tempdir().unwrap();
        let replay = replay(&rollout_path(dir.path(), "ghost")).unwrap();
        assert!(replay.meta.is_none());
        assert!(replay.messages.is_empty());
    }

    /// Corruption recovery: a half-written final line must not hide the
    /// earlier good events. This is the regression test for the
    /// torn-write / kill-9 scenario that wiped entire session timelines
    /// before replay() learned to skip bad lines.
    #[test]
    fn replay_skips_corrupt_lines_but_keeps_good_ones() {
        let dir = tempdir().unwrap();
        let mut writer = RolloutWriter::open(dir.path(), "s1").unwrap();
        writer
            .append(&RolloutEvent::SessionMeta {
                id: "s1".into(),
                runtime: "opencot".into(),
                project_path: None,
                title: "demo".into(),
                kind: "root".into(),
                created_at: 100,
            })
            .unwrap();
        writer
            .append(&RolloutEvent::Message {
                id: "msg1".into(),
                turn_id: "t1".into(),
                seq: 1,
                role: "user".into(),
                content_json: "{\"text\":\"hi\"}".into(),
                at: 101,
            })
            .unwrap();
        drop(writer);

        // Corrupt the file by appending: a valid empty line, a partial JSON
        // object (simulating torn write), and a junk line.
        let path = rollout_path(dir.path(), "s1");
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f).unwrap();
        f.write_all(b"{\"type\":\"message\",\"id\":\"msg2\",\"turn_")
            .unwrap();
        writeln!(f, "not-json-at-all").unwrap();

        let replay = replay(&path).unwrap();
        // The good events must survive.
        assert_eq!(replay.meta.as_ref().unwrap().id, "s1");
        assert_eq!(replay.messages.len(), 1);
        assert_eq!(replay.messages[0].id, "msg1");
    }

    /// Strict replay still errors on bad lines.
    #[test]
    fn replay_strict_errors_on_corrupt_line() {
        let dir = tempdir().unwrap();
        let path = rollout_path(dir.path(), "s1");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "{\"type\":\"session_meta\",\"id\":\"s1\"\nnot-json\n",
        )
        .unwrap();

        let err = replay_strict(&path).unwrap_err().to_string();
        assert!(err.contains("parse rollout line"), "unexpected err: {err}");
    }
}
