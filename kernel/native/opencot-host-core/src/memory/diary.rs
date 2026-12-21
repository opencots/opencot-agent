// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The diary layer: episodes, periodic digests, and the audit journal.
//!
//! These three are grouped because they share one property the fact store does
//! not have: they are **about time**. An episode happened, a digest covers a
//! window, a journal entry is a timestamped decision. Recall over facts asks
//! "is this true"; recall over the diary asks "when".
//!
//! Episodes are deliberately not merged into `memory_items`. A fact answers a
//! question and carries a quote; an episode carries who was there and how it
//! felt. Storing them together makes every factual recall drag mood along.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::store::{fts_match, normalize_namespace, now_ms, segment_cjk, sha256_hex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeRow {
    pub id: String,
    pub session_id: Option<String>,
    pub occurred_at: i64,
    pub summary: String,
    pub verbatim_quote: String,
    pub people: Vec<String>,
    pub topics: Vec<String>,
    pub emotion: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewEpisode {
    pub session_id: Option<String>,
    pub occurred_at: Option<i64>,
    pub summary: String,
    #[serde(default)]
    pub verbatim_quote: String,
    #[serde(default)]
    pub people: Vec<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub emotion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestRow {
    pub id: String,
    pub period: String,
    pub start_at: i64,
    pub end_at: i64,
    pub summary: String,
    pub stats: serde_json::Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalRow {
    pub id: String,
    pub action: String,
    pub actor: String,
    pub target_kind: Option<String>,
    pub target_id: Option<String>,
    pub note: String,
    pub created_at: i64,
}

pub struct MemoryDiary<'a> {
    connection: &'a Connection,
    namespace: String,
}

impl<'a> MemoryDiary<'a> {
    pub fn new(connection: &'a Connection, namespace: &str) -> Self {
        Self {
            connection,
            namespace: normalize_namespace(namespace),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /* ---- episodes ------------------------------------------------------- */

    pub fn add_episode(&self, episode: &NewEpisode) -> Result<String> {
        let summary = episode.summary.trim();
        if summary.is_empty() {
            anyhow::bail!("episode summary must not be empty");
        }
        let occurred_at = episode.occurred_at.unwrap_or_else(now_ms);
        // The id is derived from what the episode says and when, so replaying
        // the same capture twice updates nothing and creates nothing.
        let id = format!(
            "epi-{}",
            &sha256_hex(&format!("{}|{}|{}", self.namespace, occurred_at, summary))[..24]
        );
        let now = now_ms();
        let people = serde_json::to_string(&episode.people).unwrap_or_else(|_| "[]".to_string());
        let topics = serde_json::to_string(&episode.topics).unwrap_or_else(|_| "[]".to_string());
        let inserted = self.connection.execute(
            "INSERT OR IGNORE INTO memory_episodes
               (id, namespace, session_id, occurred_at, summary, verbatim_quote,
                people, topics, emotion, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                self.namespace,
                episode.session_id,
                occurred_at,
                summary,
                episode.verbatim_quote.trim(),
                people,
                topics,
                episode.emotion.as_deref(),
                now
            ],
        )?;
        if inserted == 1 {
            self.connection.execute(
                "INSERT INTO memory_episodes_fts
                   (episode_id, namespace, summary, verbatim, people, topics)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    self.namespace,
                    segment_cjk(summary),
                    segment_cjk(episode.verbatim_quote.trim()),
                    segment_cjk(&episode.people.join(" ")),
                    segment_cjk(&episode.topics.join(" "))
                ],
            )?;
        }
        Ok(id)
    }

    fn episode_rows(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<EpisodeRow>> {
        let mut statement = self.connection.prepare(sql)?;
        let rows = statement
            .query_map(args, |row| {
                Ok(EpisodeRow {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    occurred_at: row.get(2)?,
                    summary: row.get(3)?,
                    verbatim_quote: row
                        .get::<_, Option<String>>(4)?
                        .unwrap_or_default(),
                    people: serde_json::from_str(&row.get::<_, String>(5)?).unwrap_or_default(),
                    topics: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
                    emotion: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    const EPISODE_COLUMNS: &'static str = "id, session_id, occurred_at, summary, verbatim_quote,
                                          people, topics, emotion, created_at";

    /// Episodes in a window, newest first. Both bounds are optional so the same
    /// call answers "recent", "last week", and "before X".
    pub fn list_episodes(
        &self,
        limit: usize,
        after: Option<i64>,
        before: Option<i64>,
    ) -> Result<Vec<EpisodeRow>> {
        let sql = format!(
            "SELECT {} FROM memory_episodes
             WHERE namespace = ?1
               AND (?2 IS NULL OR occurred_at >= ?2)
               AND (?3 IS NULL OR occurred_at <= ?3)
             ORDER BY occurred_at DESC LIMIT ?4",
            Self::EPISODE_COLUMNS
        );
        self.episode_rows(&sql, &[&self.namespace, &after, &before, &(limit as i64)])
    }

    pub fn search_episodes(&self, query: &str, limit: usize) -> Result<Vec<EpisodeRow>> {
        let expression = fts_match(query);
        if expression.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {} FROM memory_episodes e
             WHERE e.namespace = ?2
               AND e.id IN (
                 SELECT f.episode_id FROM memory_episodes_fts f
                 WHERE memory_episodes_fts MATCH ?1
                 ORDER BY bm25(memory_episodes_fts)
               )
             ORDER BY e.occurred_at DESC LIMIT ?3",
            Self::EPISODE_COLUMNS
                .split(", ")
                .map(|column| format!("e.{column}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.episode_rows(&sql, &[&expression, &self.namespace, &(limit as i64)])
    }

    pub fn count_episodes(&self) -> Result<i64> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM memory_episodes WHERE namespace = ?1",
            [&self.namespace],
            |row| row.get(0),
        )?)
    }

    /* ---- digests -------------------------------------------------------- */

    pub fn write_digest(
        &self,
        period: &str,
        start_at: i64,
        end_at: i64,
        summary: &str,
        stats: &serde_json::Value,
    ) -> Result<String> {
        let period = period.trim();
        if period.is_empty() {
            anyhow::bail!("digest period must not be empty");
        }
        let id = format!(
            "dig-{}",
            &sha256_hex(&format!("{}|{}|{}", self.namespace, period, end_at))[..24]
        );
        self.connection.execute(
            "INSERT INTO memory_digests
               (id, namespace, period, start_at, end_at, summary, stats, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(namespace, period, end_at) DO UPDATE SET
               summary = excluded.summary,
               stats = excluded.stats",
            params![
                id,
                self.namespace,
                period,
                start_at,
                end_at,
                summary.trim(),
                stats.to_string(),
                now_ms()
            ],
        )?;
        Ok(id)
    }

    pub fn list_digests(&self, limit: usize) -> Result<Vec<DigestRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, period, start_at, end_at, summary, stats, created_at
             FROM memory_digests WHERE namespace = ?1
             ORDER BY end_at DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![self.namespace, limit as i64], |row| {
                Ok(DigestRow {
                    id: row.get(0)?,
                    period: row.get(1)?,
                    start_at: row.get(2)?,
                    end_at: row.get(3)?,
                    summary: row.get(4)?,
                    stats: serde_json::from_str(&row.get::<_, String>(5)?)
                        .unwrap_or(serde_json::Value::Null),
                    created_at: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /* ---- journal -------------------------------------------------------- */

    /// Append one audit entry. Never fails the caller's operation — a missing
    /// audit row is a smaller problem than a promotion that rolled back because
    /// its bookkeeping did.
    pub fn append(
        &self,
        action: &str,
        actor: &str,
        target_kind: Option<&str>,
        target_id: Option<&str>,
        note: &str,
    ) -> Result<String> {
        let now = now_ms();
        let id = format!(
            "jnl-{}",
            &sha256_hex(&format!(
                "{}|{}|{}|{}",
                self.namespace,
                action,
                target_id.unwrap_or(""),
                now
            ))[..24]
        );
        self.connection.execute(
            "INSERT OR IGNORE INTO memory_journal
               (id, namespace, action, actor, target_kind, target_id, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                self.namespace,
                action,
                actor,
                target_kind,
                target_id,
                note,
                now
            ],
        )?;
        Ok(id)
    }

    pub fn list_journal(&self, limit: usize, action: Option<&str>) -> Result<Vec<JournalRow>> {
        let action = action.map(str::trim).filter(|value| !value.is_empty());
        let mut statement = self.connection.prepare(
            "SELECT id, action, actor, target_kind, target_id, note, created_at
             FROM memory_journal
             WHERE namespace = ?1 AND (?2 IS NULL OR action = ?2)
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![self.namespace, action, limit as i64], |row| {
                Ok(JournalRow {
                    id: row.get(0)?,
                    action: row.get(1)?,
                    actor: row.get(2)?,
                    target_kind: row.get(3)?,
                    target_id: row.get(4)?,
                    note: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn find_by_target(&self, target_id: &str) -> Result<Option<JournalRow>> {
        let row = self
            .connection
            .query_row(
                "SELECT id, action, actor, target_kind, target_id, note, created_at
                 FROM memory_journal
                 WHERE namespace = ?1 AND target_id = ?2
                 ORDER BY created_at DESC LIMIT 1",
                params![self.namespace, target_id],
                |row| {
                    Ok(JournalRow {
                        id: row.get(0)?,
                        action: row.get(1)?,
                        actor: row.get(2)?,
                        target_kind: row.get(3)?,
                        target_id: row.get(4)?,
                        note: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn with_state<T>(run: impl FnOnce(&crate::HostState) -> T) -> T {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        run(&state)
    }

    #[test]
    fn episodes_round_trip_and_are_searchable_in_chinese() {
        with_state(|state| {
            let diary = MemoryDiary::new(&state.memory, "agent_test");
            let episode = NewEpisode {
                session_id: Some("s1".into()),
                occurred_at: Some(1_700_000_000_000),
                summary: "和团队讨论了记忆系统的分层设计。".into(),
                verbatim_quote: "我们先把 L0 到 L2 打通".into(),
                people: vec!["小A".into()],
                topics: vec!["架构".into()],
                emotion: Some("专注".into()),
            };
            let id = diary.add_episode(&episode).unwrap();
            // Same capture twice is one episode, not two.
            assert_eq!(diary.add_episode(&episode).unwrap(), id);
            assert_eq!(diary.count_episodes().unwrap(), 1);

            let listed = diary.list_episodes(10, None, None).unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].people, vec!["小A".to_string()]);
            assert_eq!(listed[0].emotion.as_deref(), Some("专注"));

            // Han text goes through the same segmenter as everything else.
            assert_eq!(diary.search_episodes("分层设计", 5).unwrap().len(), 1);
            assert!(diary.search_episodes("完全无关", 5).unwrap().is_empty());

            // A window that excludes it returns nothing.
            assert!(diary
                .list_episodes(10, Some(1_800_000_000_000), None)
                .unwrap()
                .is_empty());
        });
    }

    #[test]
    fn a_digest_is_upserted_per_window() {
        with_state(|state| {
            let diary = MemoryDiary::new(&state.memory, "agent_test");
            diary
                .write_digest("daily", 0, 100, "第一版", &json!({"episodes": 1}))
                .unwrap();
            diary
                .write_digest("daily", 0, 100, "修正版", &json!({"episodes": 2}))
                .unwrap();
            let listed = diary.list_digests(10).unwrap();
            assert_eq!(listed.len(), 1, "same window is one digest");
            assert_eq!(listed[0].summary, "修正版");
            assert_eq!(listed[0].stats["episodes"], 2);
        });
    }

    #[test]
    fn the_journal_records_what_happened_and_can_be_filtered() {
        with_state(|state| {
            let diary = MemoryDiary::new(&state.memory, "agent_test");
            diary
                .append("merge", "auto", Some("item"), Some("mem-1"), "merged into mem-2")
                .unwrap();
            diary
                .append("archive", "auto", Some("item"), Some("mem-3"), "expired")
                .unwrap();
            assert_eq!(diary.list_journal(10, None).unwrap().len(), 2);
            let merges = diary.list_journal(10, Some("merge")).unwrap();
            assert_eq!(merges.len(), 1);
            assert_eq!(merges[0].target_id.as_deref(), Some("mem-1"));
            assert!(diary.find_by_target("mem-3").unwrap().is_some());
        });
    }
}
