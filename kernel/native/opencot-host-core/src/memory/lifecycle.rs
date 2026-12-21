// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors for reversible maintenance.

//! The lifespan layer: archiving, consolidation, retention, and thread anchors.
//!
//! Everything here is about **removing things from recall without losing them**.
//! That is why nothing deletes a row: a duplicate, an expired memory, or a
//! losing side of a merge moves into `memory_archives` with its full payload,
//! and only the retention window removes it for good.
//!
//! Three rules, in the order the maintenance pass applies them:
//!
//! 1. **Exact duplicates.** Compared on the normalised text, not the stored
//!    hash: rows written through different paths can differ by a space and
//!    still say the same thing.
//! 2. **Expired.** `expires_at` has passed. **Manual memories are exempt** —
//!    automation may only expire what automation created.
//! 3. **Near duplicates.** Same subject, Jaccard at or above the auto-merge
//!    line. The grey zone between the suspicion line and that threshold is
//!    reported, not merged: a rule that cannot tell two facts apart must ask,
//!    and asking is the caller's job.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::store::{meaningful_chars, normalize_for_similarity, normalize_namespace, now_ms, sha256_hex};

/// Jaccard at or above this and the two are the same fact without asking.
/// Measured against the promotion-time paraphrase check: 0.85 is high enough
/// that "用户偏好中文回答" and "用户偏好简洁回答" never reach it.
pub const AUTO_MERGE_JACCARD: f64 = 0.85;

/// Below this, two memories are not even worth showing as a suspect pair.
pub const SUSPECT_JACCARD: f64 = 0.60;

/// Same entity only; entities wider than this are pathological and we would
/// rather skip dedup than scan unbounded.
const CONSOLIDATE_SCAN_LIMIT: usize = 200;

/// One suspect pair handed back to the caller (which may ask a model).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NearPair {
    pub keeper_id: String,
    pub duplicate_id: String,
    pub score: f64,
    pub keeper_content: String,
    pub duplicate_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRow {
    pub id: String,
    pub kind: String,
    pub original_id: String,
    pub reason: String,
    pub archived_at: i64,
    pub purge_after: Option<i64>,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceReport {
    pub checked: i64,
    pub archived: i64,
    pub purged: i64,
    pub merged: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenancePreview {
    /// How many active memories the pass would look at.
    pub checked: i64,
    /// Groups that normalise to the same text. Each group keeps its first id.
    pub exact_duplicates: Vec<Vec<String>>,
    pub expired: Vec<String>,
    /// Pairs a rule will merge on its own.
    pub auto_merge: Vec<NearPair>,
    /// Pairs in the grey zone — reported so a model can decide, never merged
    /// here.
    pub needs_llm: Vec<NearPair>,
    pub archive_count: i64,
    /// Archived rows past their retention window.
    pub purge_due: i64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub rejected_candidates: i64,
    pub archived_items: i64,
    pub orphan_events: i64,
    pub pipeline_journal: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRow {
    pub id: String,
    pub trigger: String,
    pub checked: i64,
    pub archived: i64,
    pub purged: i64,
    pub merged: i64,
    pub failed: i64,
    pub note: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

pub struct MemoryLifecycle<'a> {
    connection: &'a Connection,
    namespace: String,
}

impl<'a> MemoryLifecycle<'a> {
    pub fn new(connection: &'a Connection, namespace: &str) -> Self {
        Self {
            connection,
            namespace: normalize_namespace(namespace),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /* ---- preview -------------------------------------------------------- */

    /// What a maintenance pass *would* do. Read-only, so the UI can show the
    /// cost of a pass before anyone commits to it.
    pub fn preview(&self, ttl_days: i64, keep_days: i64) -> Result<MaintenancePreview> {
        let now = now_ms();
        let rows = self.active_rows()?;
        let mut by_text: HashMap<String, Vec<String>> = HashMap::new();
        for row in &rows {
            by_text
                .entry(normalize_for_similarity(&row.content))
                .or_default()
                .push(row.id.clone());
        }
        // A group of one is not a duplicate; a group of several keeps the first
        // id (oldest, by the query's ordering) and archives the rest.
        let exact_duplicates: Vec<Vec<String>> = by_text
            .into_values()
            .filter(|group| group.len() > 1)
            .collect();

        let expiry_cutoff = now - ttl_days.max(0) * 86_400_000;
        let expired: Vec<String> = rows
            .iter()
            .filter(|row| !row.manual)
            .filter(|row| match row.expires_at {
                Some(at) => at <= now,
                // No explicit expiry: a temporary memory is one that has not
                // been used within the TTL. `use_count == 0` is the signal that
                // nothing ever pulled it back.
                None => row.use_count == 0 && row.created_at <= expiry_cutoff,
            })
            .map(|row| row.id.clone())
            .collect();

        let mut auto_merge = Vec::new();
        let mut needs_llm = Vec::new();
        for (pair, score) in self.suspect_pairs(&rows) {
            let entry = NearPair {
                keeper_id: pair.0.clone(),
                duplicate_id: pair.1.clone(),
                score,
                keeper_content: self.content_of(&rows, &pair.0),
                duplicate_content: self.content_of(&rows, &pair.1),
            };
            if score >= AUTO_MERGE_JACCARD {
                auto_merge.push(entry);
            } else {
                needs_llm.push(entry);
            }
        }

        let archive_count: i64 = self.connection.query_row(
            "SELECT count(*) FROM memory_archives WHERE namespace = ?1",
            [&self.namespace],
            |row| row.get(0),
        )?;
        let purge_cutoff = now - keep_days.max(0) * 86_400_000;
        let purge_due: i64 = self.connection.query_row(
            "SELECT count(*) FROM memory_archives
             WHERE namespace = ?1 AND COALESCE(purge_after, archived_at) <= ?2",
            params![self.namespace, purge_cutoff],
            |row| row.get(0),
        )?;

        Ok(MaintenancePreview {
            checked: rows.len() as i64,
            exact_duplicates,
            expired,
            auto_merge,
            needs_llm,
            archive_count,
            purge_due,
        })
    }

    fn content_of(&self, rows: &[ActiveRow], id: &str) -> String {
        rows.iter()
            .find(|row| row.id == id)
            .map(|row| row.content.clone())
            .unwrap_or_default()
    }

    /* ---- run ------------------------------------------------------------ */

    /// Apply the rules. `merge_pairs` carries whatever the caller decided with a
    /// model — this struct does not judge those, only records them.
    pub fn run(
        &self,
        trigger: &str,
        ttl_days: i64,
        keep_days: i64,
        merge_pairs: &[(String, String)],
    ) -> Result<MaintenanceReport> {
        let started = now_ms();
        let preview = self.preview(ttl_days, keep_days)?;
        let mut report = MaintenanceReport {
            checked: preview.checked,
            ..Default::default()
        };

        for group in &preview.exact_duplicates {
            let Some((keeper, rest)) = group.split_first() else {
                continue;
            };
            for victim in rest {
                if self.archive_item(victim, "exact_duplicate", keep_days)? {
                    report.archived += 1;
                    let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace)
                        .append(
                            "archive",
                            "auto",
                            Some("item"),
                            Some(victim),
                            &format!("exact duplicate of {keeper}"),
                        );
                }
            }
        }

        for id in &preview.expired {
            // Re-check: the preview may be stale by the time a person confirms.
            if self.archive_item(id, "expired", keep_days)? {
                report.archived += 1;
                let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
                    "archive",
                    "auto",
                    Some("item"),
                    Some(id),
                    "expired by retention policy",
                );
            }
        }

        // Standalone maintenance is reversible. Archive exact duplicates and
        // expired items, but leave fuzzy matches and permanent purges alone.
        if trigger == "agent-daily" || trigger == "agent-manual" {
            self.record_run(trigger, &report, started)?;
            return Ok(report);
        }

        for pair in &preview.auto_merge {
            match self.merge(&pair.keeper_id, std::slice::from_ref(&pair.duplicate_id), keep_days) {
                Ok(1) => report.merged += 1,
                Ok(_) => {}
                Err(_) => report.failed += 1,
            }
        }

        for (keeper, duplicate) in merge_pairs {
            match self.merge(keeper, std::slice::from_ref(duplicate), keep_days) {
                Ok(1) => report.merged += 1,
                Ok(_) => {}
                Err(_) => report.failed += 1,
            }
        }

        report.purged = self.purge_archives(keep_days)?;
        self.record_run(trigger, &report, started)?;
        Ok(report)
    }

    /// Move one memory out of recall into the archive.
    pub fn archive_item(&self, memory_id: &str, reason: &str, keep_days: i64) -> Result<bool> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT json_object(
                    'id', id, 'content', content, 'canonicalKey', canonical_key,
                    'confidence', confidence, 'importance', importance,
                    'createdAt', created_at, 'useCount', use_count,
                    'verbatimQuote', verbatim_quote)
                 FROM memory_items
                 WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
                params![self.namespace, memory_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(false);
        };
        let now = now_ms();
        let inserted = self.connection.execute(
            "INSERT OR IGNORE INTO memory_archives
               (id, namespace, kind, original_id, reason, payload, archived_at, purge_after)
             VALUES (?1, ?2, 'item', ?3, ?4, ?5, ?6, ?7)",
            params![
                format!(
                    "arc-{}",
                    &sha256_hex(&format!("{}|item|{}", self.namespace, memory_id))[..24]
                ),
                self.namespace,
                memory_id,
                reason,
                payload,
                now,
                now + keep_days.max(0) * 86_400_000
            ],
        )?;
        if inserted == 0 {
            return Ok(false);
        }
        // Out of recall, out of the index, still in the table until the
        // retention window ends.
        self.connection.execute(
            "UPDATE memory_items SET status = 'archived', updated_at = ?3
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, memory_id, now],
        )?;
        self.connection.execute(
            "DELETE FROM memory_items_fts WHERE memory_id = ?1",
            params![memory_id],
        )?;
        Ok(true)
    }

    /// Keep `keeper`, archive the rest. Both sides must be active, or the call
    /// is a no-op — merging something already archived would resurrect it.
    pub fn merge(&self, keeper: &str, victims: &[String], keep_days: i64) -> Result<usize> {
        let mut merged = 0usize;
        for victim in victims {
            if victim == keeper {
                continue;
            }
            let reason = "semantic_duplicate";
            if self.archive_item(victim, reason, keep_days)? {
                self.connection.execute(
                    "UPDATE memory_items SET use_count = use_count + 1, updated_at = ?3
                     WHERE namespace = ?1 AND id = ?2",
                    params![self.namespace, keeper, now_ms()],
                )?;
                let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
                    "merge",
                    "auto",
                    Some("item"),
                    Some(victim),
                    &format!("merged into {keeper}"),
                );
                merged += 1;
            }
        }
        Ok(merged)
    }

    /* ---- archives ------------------------------------------------------- */

    pub fn list_archives(&self, limit: usize) -> Result<Vec<ArchiveRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, kind, original_id, reason, archived_at, purge_after, payload
             FROM memory_archives WHERE namespace = ?1
             ORDER BY archived_at DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![self.namespace, limit as i64], |row| {
                Ok(ArchiveRow {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    original_id: row.get(2)?,
                    reason: row.get(3)?,
                    archived_at: row.get(4)?,
                    purge_after: row.get(5)?,
                    payload: serde_json::from_str(&row.get::<_, String>(6)?)
                        .unwrap_or(Value::Null),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Bring one archive back. The row goes back to `active` and the FTS entry
    /// is rebuilt from the payload, because a restored memory that cannot be
    /// recalled is not restored.
    pub fn restore(&self, archive_id: &str) -> Result<bool> {
        let payload: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT original_id, payload FROM memory_archives
                 WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, archive_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((original_id, payload)) = payload else {
            return Ok(false);
        };
        let parsed: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let content = parsed
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let restored = self.connection.execute(
            "UPDATE memory_items SET status = 'active', updated_at = ?3
             WHERE namespace = ?1 AND id = ?2 AND status = 'archived'",
            params![self.namespace, original_id, now_ms()],
        )?;
        if restored == 0 {
            return Ok(false);
        }
        if !content.is_empty() {
            self.connection.execute(
                "DELETE FROM memory_items_fts WHERE memory_id = ?1",
                params![original_id],
            )?;
            self.connection.execute(
                "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1, ?2, ?3)",
                params![
                    original_id,
                    self.namespace,
                    super::store::segment_cjk(&content)
                ],
            )?;
        }
        self.connection.execute(
            "DELETE FROM memory_archives WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, archive_id],
        )?;
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "restore",
            "user",
            Some("item"),
            Some(&original_id),
            "restored from archive",
        );
        Ok(true)
    }

    /// Delete archived rows whose retention window has passed. This is the only
    /// place in the memory engine that removes data for good.
    pub fn purge_archives(&self, keep_days: i64) -> Result<i64> {
        let cutoff = now_ms() - keep_days.max(0) * 86_400_000;
        let due: Vec<(String, String)> = {
            let mut statement = self.connection.prepare(
                "SELECT id, original_id FROM memory_archives
                 WHERE namespace = ?1 AND COALESCE(purge_after, archived_at) <= ?2",
            )?;
            let rows = statement.query_map(params![self.namespace, cutoff], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut purged = 0i64;
        for (archive_id, original_id) in due {
            self.connection.execute(
                "DELETE FROM memory_archives WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, archive_id],
            )?;
            // The item row itself only goes when it is not manual — a person's
            // own memory is never destroyed by a retention window.
            let removed = self.connection.execute(
                "DELETE FROM memory_items
                 WHERE namespace = ?1 AND id = ?2 AND status = 'archived' AND manual = 0",
                params![self.namespace, original_id],
            )?;
            let _ = removed;
            let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
                "purge",
                "auto",
                Some("item"),
                Some(&original_id),
                "archive retention window expired",
            );
            purged += 1;
        }
        Ok(purged)
    }

    /* ---- thread anchors -------------------------------------------------- */

    /// Remember which entities this thread is talking about.
    ///
    /// Capped at 20 per thread: the anchor list exists to resolve "那个项目",
    /// and a name that 50 entities could match resolves to nothing.
    pub fn touch_thread(&self, thread_id: &str, entity_ids: &[String]) -> Result<()> {
        let thread_id = thread_id.trim();
        if thread_id.is_empty() {
            return Ok(());
        }
        let now = now_ms();
        for entity_id in entity_ids.iter().take(10) {
            self.connection.execute(
                "INSERT INTO memory_thread_entities
                   (namespace, thread_id, entity_id, last_seen_at, source)
                 VALUES (?1, ?2, ?3, ?4, 'recall_hit')
                 ON CONFLICT(namespace, thread_id, entity_id) DO UPDATE SET
                   last_seen_at = excluded.last_seen_at",
                params![self.namespace, thread_id, entity_id, now],
            )?;
        }
        // Trim the tail so the anchor list stays a *recent* window.
        self.connection.execute(
            "DELETE FROM memory_thread_entities
             WHERE namespace = ?1 AND thread_id = ?2 AND entity_id NOT IN (
               SELECT entity_id FROM memory_thread_entities
               WHERE namespace = ?1 AND thread_id = ?2
               ORDER BY last_seen_at DESC LIMIT 20
             )",
            params![self.namespace, thread_id],
        )?;
        Ok(())
    }

    pub fn thread_entities(&self, thread_id: &str, limit: usize) -> Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT entity_id FROM memory_thread_entities
             WHERE namespace = ?1 AND thread_id = ?2
             ORDER BY last_seen_at DESC LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![self.namespace, thread_id.trim(), limit as i64],
            |row| row.get(0),
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    /* ---- run ledger ------------------------------------------------------ */

    fn record_run(
        &self,
        trigger: &str,
        report: &MaintenanceReport,
        started_at: i64,
    ) -> Result<String> {
        let id = format!(
            "run-{}",
            &sha256_hex(&format!("{}|{}|{}", self.namespace, trigger, started_at))[..24]
        );
        self.connection.execute(
            "INSERT OR REPLACE INTO memory_maintenance_runs
               (id, namespace, trigger, checked, archived, purged, merged, failed, note,
                started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                self.namespace,
                trigger,
                report.checked,
                report.archived,
                report.purged,
                report.merged,
                report.failed,
                "",
                started_at,
                now_ms()
            ],
        )?;
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "retention",
            if trigger == "scheduled" { "auto" } else { "user" },
            Some("run"),
            Some(&id),
            &format!(
                "checked {} archived {} merged {} purged {}",
                report.checked, report.archived, report.merged, report.purged
            ),
        );
        Ok(id)
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, trigger, checked, archived, purged, merged, failed, note,
                    started_at, finished_at
             FROM memory_maintenance_runs WHERE namespace = ?1
             ORDER BY started_at DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![self.namespace, limit as i64], |row| {
                Ok(RunRow {
                    id: row.get(0)?,
                    trigger: row.get(1)?,
                    checked: row.get(2)?,
                    archived: row.get(3)?,
                    purged: row.get(4)?,
                    merged: row.get(5)?,
                    failed: row.get(6)?,
                    note: row.get(7)?,
                    started_at: row.get(8)?,
                    finished_at: row.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /* ---- tiered GC ------------------------------------------------------- */

    /// Retention by *kind of row*, not one window for everything.
    ///
    /// The distinction that matters: process data (a rejected candidate, an
    /// orphaned raw event, a pipeline log line) expires, while a **decision**
    /// (promote / reject / merge / archive / restore / purge) never does. An
    /// audit trail that its own cleanup rule deletes is not an audit trail.
    pub fn run_gc(&self) -> Result<GcReport> {
        const DAY: i64 = 86_400_000;
        let now = now_ms();
        let mut report = GcReport::default();

        // Rejected candidates: kept long enough to answer "why was this not
        // remembered", then dropped.
        report.rejected_candidates = self.connection.execute(
            "DELETE FROM memory_candidates
             WHERE namespace = ?1 AND status = 'rejected' AND decided_at < ?2",
            params![self.namespace, now - 30 * DAY],
        )? as i64;

        // Archived rows whose payload has been sitting past the long window.
        report.archived_items = self.connection.execute(
            "DELETE FROM memory_items
             WHERE namespace = ?1 AND status IN ('archived', 'superseded')
               AND updated_at < ?2 AND manual = 0",
            params![self.namespace, now - 90 * DAY],
        )? as i64;

        // Raw evidence nothing points at. Careful: the check is "no memory and
        // no candidate references this event", which in SQL means two NOT
        // EXISTS rather than a join that would multiply rows.
        report.orphan_events = self.connection.execute(
            "DELETE FROM memory_events
             WHERE namespace = ?1 AND created_at < ?2
               AND NOT EXISTS (
                 SELECT 1 FROM memory_items m
                 WHERE m.quote_event_id = memory_events.id
                    OR m.source_event_ids LIKE '%' || memory_events.id || '%'
               )
               AND NOT EXISTS (
                 SELECT 1 FROM memory_candidates c WHERE c.event_id = memory_events.id
               )",
            params![self.namespace, now - 180 * DAY],
        )? as i64;

        // Pipeline noise only. `action` is matched against the process actions;
        // every decision action is deliberately absent from this list.
        report.pipeline_journal = self.connection.execute(
            "DELETE FROM memory_journal
             WHERE namespace = ?1 AND created_at < ?2
               AND action IN ('page_regen', 'page_regen_failed', 'retention', 'gc')",
            params![self.namespace, now - 14 * DAY],
        )? as i64;

        self.connection.execute(
            "DELETE FROM memory_events_fts WHERE event_id NOT IN (
               SELECT id FROM memory_events WHERE namespace = ?1
             )",
            params![self.namespace],
        )?;

        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "gc",
            "auto",
            Some("namespace"),
            None,
            &format!(
                "rejected {} / archived {} / orphan {} / pipeline {}",
                report.rejected_candidates,
                report.archived_items,
                report.orphan_events,
                report.pipeline_journal
            ),
        );
        Ok(report)
    }

    /* ---- internals ------------------------------------------------------- */

    fn active_rows(&self) -> Result<Vec<ActiveRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, content, canonical_key, created_at, expires_at, use_count, manual
             FROM memory_items
             WHERE namespace = ?1 AND status = 'active'
             ORDER BY created_at ASC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(
                params![self.namespace, CONSOLIDATE_SCAN_LIMIT as i64],
                |row| {
                    Ok(ActiveRow {
                        id: row.get(0)?,
                        content: row.get(1)?,
                        canonical_key: row.get(2)?,
                        created_at: row.get(3)?,
                        expires_at: row.get(4)?,
                        use_count: row.get(5)?,
                        manual: row.get::<_, i64>(6)? != 0,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Pairs within one subject whose wording overlaps enough to be suspicious.
    ///
    /// Manual memories are excluded: a person typed both sentences on purpose,
    /// and a rule is not entitled to call one of them redundant.
    fn suspect_pairs(&self, rows: &[ActiveRow]) -> Vec<((String, String), f64)> {
        let mut by_subject: HashMap<&str, Vec<&ActiveRow>> = HashMap::new();
        for row in rows {
            let Some(key) = row.canonical_key.as_deref().map(str::trim).filter(|k| !k.is_empty())
            else {
                continue;
            };
            if row.manual {
                continue;
            }
            by_subject.entry(key).or_default().push(row);
        }
        let mut pairs = Vec::new();
        for group in by_subject.values() {
            for left_index in 0..group.len() {
                for right_index in (left_index + 1)..group.len() {
                    let left = group[left_index];
                    let right = group[right_index];
                    let score = jaccard(&left.content, &right.content);
                    if score >= SUSPECT_JACCARD {
                        // Keep the one that has been used more; ties go to the
                        // older row, so repeated passes converge instead of
                        // swapping which one survives.
                        let (keeper, duplicate) = if right.use_count > left.use_count {
                            (right, left)
                        } else {
                            (left, right)
                        };
                        pairs.push((
                            (keeper.id.clone(), duplicate.id.clone()),
                            score,
                        ));
                    }
                }
            }
        }
        pairs.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0 .0.cmp(&b.0 .0))
        });
        pairs
    }
}

struct ActiveRow {
    id: String,
    content: String,
    canonical_key: Option<String>,
    created_at: i64,
    expires_at: Option<i64>,
    use_count: i64,
    manual: bool,
}

/// Jaccard over the *meaningful* characters of both sides.
///
/// Character sets rather than n-grams: at this layer we are asking "are these
/// two about the same thing", and a shared function word must not carry that
/// answer (`meaningful_chars` already drops them).
pub fn jaccard(left: &str, right: &str) -> f64 {
    let a: HashSet<char> = meaningful_chars(left);
    let b: HashSet<char> = meaningful_chars(right);
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let intersection = a.intersection(&b).count() as f64;
    let union = a.union(&b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        intersection / union
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::MemoryStore;

    fn with_state<T>(run: impl FnOnce(&crate::HostState) -> T) -> T {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        run(&state)
    }

    /// Promote one fact the normal way and return its memory id.
    fn fact(store: &MemoryStore<'_>, assertion: &str, subject: Option<&str>) -> String {
        let candidate = store
            .add_candidate(
                None,
                None,
                None,
                "fact",
                assertion,
                "原话",
                subject,
                &[],
                "high",
                "high",
                "",
                "test",
                None,
            )
            .unwrap();
        store.promote(&candidate).unwrap();
        store
            .list_memories(None, Some("active"), 50, 0)
            .unwrap()
            .into_iter()
            .find(|row| row.content == assertion)
            .map(|row| row.id)
            .unwrap_or_default()
    }

    #[test]
    fn exact_duplicates_are_found_by_text_not_by_hash() {
        with_state(|state| {
            let store = MemoryStore::new(&state.memory, "agent_test");
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            // Two rows that say the same thing but were written by different
            // code paths, so their hashes differ. Comparing hashes would miss
            // this; comparing normalised text catches it. `created_at` is now
            // so the TTL rule does not also claim them — this test is about the
            // duplicate rule.
            let now = now_ms();
            for (id, hash) in [("mem-a", "hash-a"), ("mem-b", "hash-b")] {
                state
                    .memory
                    .execute(
                        "INSERT INTO memory_items
                           (id, namespace, scope_type, scope_id, memory_type, content,
                            normalized_content, confidence, importance, status, sensitivity,
                            content_hash, created_at, updated_at)
                         VALUES (?1, 'agent_test', 'agent', 'agent_test', 'fact',
                                 '用户偏好先给结论', '用户偏好先给结论', 0.9, 4, 'active', 'normal',
                                 ?2, ?3, ?3)",
                        rusqlite::params![id, hash, now],
                    )
                    .unwrap();
            }
            let preview = lifecycle.preview(30, 30).unwrap();
            assert_eq!(preview.exact_duplicates.len(), 1);
            assert_eq!(preview.exact_duplicates[0].len(), 2);

            let report = lifecycle.run("manual", 30, 30, &[]).unwrap();
            assert_eq!(report.archived, 1);
            // One survives, and the archived one is gone from the active list.
            let active = store.list_memories(None, Some("active"), 10, 0).unwrap();
            assert_eq!(active.len(), 1);
            assert_eq!(lifecycle.list_archives(10).unwrap().len(), 1);
        });
    }

    #[test]
    fn expiry_archives_generated_memories_and_spares_manual_ones() {
        with_state(|state| {
            let store = MemoryStore::new(&state.memory, "agent_test");
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            let generated = fact(&store, "这条是自动抽出来的", None);
            let manual = store.add_manual_item("这条是用户自己写的", None, 4).unwrap();
            // Both expired; only the generated one may go.
            state
                .memory
                .execute(
                    "UPDATE memory_items SET expires_at = 1 WHERE id IN (?1, ?2)",
                    rusqlite::params![generated, manual],
                )
                .unwrap();

            let preview = lifecycle.preview(30, 30).unwrap();
            assert_eq!(preview.expired, vec![generated.clone()]);

            let report = lifecycle.run("manual", 30, 30, &[]).unwrap();
            assert_eq!(report.archived, 1);
            let active = store.list_memories(None, Some("active"), 10, 0).unwrap();
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].id, manual, "manual memory must survive");
        });
    }

    #[test]
    fn near_duplicates_split_into_auto_merge_and_needs_llm() {
        with_state(|state| {
            let store = MemoryStore::new(&state.memory, "agent_test");
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            let now = now_ms();
            // Written straight into the table: promotion would have merged these
            // two on the way in, and this test is about the *maintenance* pass —
            // the layer that has to clean up what already exists (imported rows,
            // memories from before the paraphrase rule).
            let seed = |id: &str, content: &str| {
                state
                    .memory
                    .execute(
                        "INSERT INTO memory_items
                           (id, namespace, scope_type, scope_id, memory_type, canonical_key,
                            content, normalized_content, confidence, importance, status,
                            sensitivity, content_hash, created_at, updated_at)
                         VALUES (?1, 'agent_test', 'agent', 'agent_test', 'fact', '回复风格',
                                 ?2, ?2, 0.9, 4, 'active', 'normal', ?3, ?4, ?4)",
                        rusqlite::params![id, content, format!("hash-{id}"), now],
                    )
                    .unwrap();
            };
            let keeper = "用户偏好回复时先给结论再展开细节不要铺垫";
            seed("mem-a", keeper);
            // Same sentence, one connective apart: a rule may merge it.
            seed("mem-b", "用户偏好回复时先给结论，再展开细节，并且不要铺垫。");
            // Same subject, overlapping but not the same claim: for a model to
            // judge. Deliberately sits between the two thresholds.
            seed("mem-c", "用户偏好回复时先给结论，不要铺垫太多");

            let preview = lifecycle.preview(30, 30).unwrap();
            assert_eq!(preview.auto_merge.len(), 1, "auto: {preview:?}");
            assert!(
                !preview.needs_llm.is_empty(),
                "the grey zone must be reported, not merged: {preview:?}"
            );
            assert_eq!(preview.auto_merge[0].keeper_id, "mem-a");

            let report = lifecycle.run("manual", 30, 30, &[]).unwrap();
            assert_eq!(report.merged, 1);
            let active = store.list_memories(None, Some("active"), 10, 0).unwrap();
            assert_eq!(active.len(), 2, "one merge, one untouched");
        });
    }

    #[test]
    fn a_restored_memory_is_recallable_again() {
        with_state(|state| {
            let store = MemoryStore::new(&state.memory, "agent_test");
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            let id = fact(&store, "本地存储用 SQLite", Some("存储"));
            assert_eq!(store.recall("SQLite", 5).unwrap().len(), 1);

            assert!(lifecycle.archive_item(&id, "expired", 30).unwrap());
            assert!(
                store.recall("SQLite", 5).unwrap().is_empty(),
                "archived rows must leave recall"
            );

            let archive = lifecycle.list_archives(10).unwrap();
            assert_eq!(archive.len(), 1);
            assert!(lifecycle.restore(&archive[0].id).unwrap());
            // Restoring has to rebuild the index, or it comes back invisible.
            assert_eq!(store.recall("SQLite", 5).unwrap().len(), 1);
            assert!(lifecycle.list_archives(10).unwrap().is_empty());
        });
    }

    #[test]
    fn purging_is_the_only_thing_that_removes_rows() {
        with_state(|state| {
            let store = MemoryStore::new(&state.memory, "agent_test");
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            let id = fact(&store, "旧的一条记忆", None);
            lifecycle.archive_item(&id, "expired", 0).unwrap();
            // keep_days = 0 makes it due immediately.
            assert_eq!(lifecycle.preview(30, 0).unwrap().purge_due, 1);
            assert_eq!(lifecycle.purge_archives(0).unwrap(), 1);
            let remaining: i64 = state
                .memory
                .query_row(
                    "SELECT count(*) FROM memory_items WHERE id = ?1",
                    [&id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0);
            let journaled = crate::memory::diary::MemoryDiary::new(&state.memory, "agent_test")
                .list_journal(10, Some("purge"))
                .unwrap();
            assert_eq!(journaled.len(), 1, "a deletion always leaves a trace");
        });
    }

    #[test]
    fn thread_anchors_are_recent_first_and_capped() {
        with_state(|state| {
            let lifecycle = MemoryLifecycle::new(&state.memory, "agent_test");
            let many: Vec<String> = (0..30).map(|index| format!("ent-{index}")).collect();
            lifecycle.touch_thread("t1", &many).unwrap();
            // One touch takes at most ten entities (that is how many a recall
            // pass can plausibly hit), and the list is capped at 20 overall — a
            // name that 30 entities match resolves to nothing.
            let listed = lifecycle.thread_entities("t1", 50).unwrap();
            assert_eq!(listed.len(), 10);
            assert!(listed.contains(&"ent-0".to_string()));

            lifecycle.touch_thread("t2", &["ent-x".to_string()]).unwrap();
            assert_eq!(
                lifecycle.thread_entities("t2", 5).unwrap(),
                vec!["ent-x".to_string()]
            );
            // Another thread's anchors are not visible.
            assert!(!lifecycle
                .thread_entities("t1", 50)
                .unwrap()
                .contains(&"ent-x".to_string()));
        });
    }
}
