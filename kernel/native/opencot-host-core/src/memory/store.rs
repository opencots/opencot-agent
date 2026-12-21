// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors to anonymize test fixtures.

//! The distillation store: raw evidence → candidates → memories.
//!
//! Three tables, three jobs, and the boundaries between them are the design:
//!
//! - `memory_events` — what was actually said. Append-only; nothing rewrites it,
//!   so any later claim can be checked against its source.
//! - `memory_candidates` — what an extractor *proposed*. Fallible by nature, so
//!   it lands here first and only becomes a memory when promotion accepts it.
//! - `memory_items` — what we are willing to act on, each row carrying the
//!   verbatim quote it came from.
//!
//! ## CJK and FTS
//!
//! `unicode61` treats a run of Han characters as ONE token, so searching inside
//! it matches nothing. Every FTS write and every query therefore goes through
//! [`segment_cjk`], which spaces out ideographs so each becomes its own token.
//! Index and query must agree exactly, or recall silently returns nothing —
//! which looks identical to "there is no memory".

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Interchange format version. Bumped when the shape below changes in a way an
/// older reader could not ignore.
pub const EXPORT_FORMAT_VERSION: u32 = 1;

/* -------------------------------------------------------------------------- */
/* CJK-aware FTS text                                                          */
/* -------------------------------------------------------------------------- */

pub(crate) fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

/// Space out CJK ideographs so the FTS tokenizer sees one token per character.
///
/// Deterministic but **not** idempotent (a second pass spaces the spaces), which
/// is why it is applied exactly once, on write, and once per query.
pub fn segment_cjk(text: &str) -> String {
    if !text.chars().any(is_cjk_ideograph) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            out.push(' ');
            out.push(ch);
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// The query side of the index: the user's words as an OR of terms.
///
/// Phrase matching looks right and is useless: a prompt is a sentence, and a
/// sentence almost never appears verbatim inside a stored fact, so `"…"`
/// returned nothing for every natural question. OR-ing the terms lets a memory
/// match on the one word it shares with the prompt, which is how recall managed
/// to be silent while three relevant memories sat in the table.
pub fn fts_terms(query: &str) -> Vec<String> {
    let segmented = segment_cjk(query);
    let mut terms: Vec<String> = Vec::new();
    for raw in segmented.split_whitespace() {
        // Punctuation carries no signal, and `5.1` must not become two tokens.
        let cleaned: String = raw
            .chars()
            .filter(|ch| ch.is_alphanumeric() || is_cjk_ideograph(*ch))
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        // A single latin character matches everything; a single Han character
        // is a real token in this index.
        if !cleaned.chars().all(is_cjk_ideograph) && cleaned.chars().count() < 2 {
            continue;
        }
        // A single Han character is a real token in this index, *except* when it
        // is a function word. "的" appears in almost every Chinese sentence, so
        // keeping it as a query term means every memory matches and the search
        // box silently returns everything in insertion order.
        if cleaned.chars().count() == 1 {
            let only = cleaned.chars().next().unwrap_or(' ');
            if is_cjk_ideograph(only) && FUNCTION_CHARS.contains(only) {
                continue;
            }
        }
        if !terms.contains(&cleaned) {
            terms.push(cleaned);
        }
        if terms.len() >= 16 {
            break;
        }
    }
    terms
}

/// A quoted FTS5 expression: `"甲" OR "乙" OR …`.
pub fn fts_match(query: &str) -> String {
    fts_terms(query)
        .iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/* -------------------------------------------------------------------------- */
/* Rows                                                                        */
/* -------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEventRow {
    pub id: String,
    pub role: String,
    #[serde(default = "default_event_type")]
    pub event_type: String,
    pub content: String,
    pub created_at: i64,
}

fn default_event_type() -> String {
    "message".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateCounts {
    pub pending: i64,
    pub promoted: i64,
    pub merged: i64,
    pub dropped: i64,
    pub needs_review: i64,
}

impl CandidateCounts {
    fn tally(&mut self, outcome: PromotionOutcome) {
        match outcome {
            PromotionOutcome::Promoted => self.promoted += 1,
            PromotionOutcome::Merged => self.merged += 1,
            PromotionOutcome::Dropped => self.dropped += 1,
            PromotionOutcome::NeedsReview => self.needs_review += 1,
        }
    }
}

/// A candidate as the review inbox shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateRow {
    pub id: String,
    pub assertion: String,
    pub verbatim_quote: String,
    pub candidate_type: String,
    pub confidence: String,
    pub importance: String,
    pub status: String,
    pub promotion_reason: String,
    pub subject: Option<String>,
    pub memory_id: Option<String>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub created_at: i64,
}

/// A memory as the list view shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMemory {
    pub id: String,
    /// How far this fact reaches: `agent` (everywhere) or `workspace`.
    pub scope_type: String,
    pub scope_id: String,
    pub content: String,
    pub verbatim_quote: String,
    pub memory_type: String,
    pub confidence: f64,
    pub importance: i64,
    pub status: String,
    pub canonical_key: Option<String>,
    pub source_session_id: Option<String>,
    pub created_at: i64,
    pub use_count: i64,
}

/// Whole-namespace counts, for the memory page header.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EngineStats {
    pub events: i64,
    pub memories: i64,
    pub candidates: CandidateCounts,
    pub entities: i64,
    pub pages_ready: i64,
    pub episodes: i64,
    pub digests: i64,
    pub archived: i64,
    /// Memories a person typed themselves. Shown separately because "89 total,
    /// 0 manual" tells the user the engine learned all of it, which is a
    /// different claim from "89 total".
    pub manual: i64,
    pub embedded: i64,
    pub pending_embedding: i64,
}

/// One thing the memories are about, with the state of its long-form page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRow {
    pub id: String,
    pub entity_type: String,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub atom_count: i64,
    pub last_promoted_at: Option<i64>,
    pub created_at: i64,
    pub headline: String,
    /// True until the page has been written from the current atoms. A page that
    /// has never been generated is dirty too — "no summary" and "stale summary"
    /// are both "do not trust this".
    pub page_dirty: bool,
    pub summary_version: i64,
    pub last_regen_at: Option<i64>,
}

/// One active memory behind an entity page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityAtom {
    pub id: String,
    pub content: String,
    pub verbatim_quote: String,
    pub confidence: f64,
    pub importance: i64,
    pub created_at: i64,
}

/// The long-form page for one entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityPageRow {
    pub entity_id: String,
    pub canonical_name: String,
    pub entity_type: String,
    pub headline: String,
    pub summary_markdown: String,
    /// The user's own section, preserved verbatim across regenerations.
    ///
    /// Kept in its own column rather than inside `summary_markdown` so a model
    /// rewrite cannot drop it: the generator never sees this field, and the
    /// renderer puts it back.
    pub user_notes: String,
    pub topics: Vec<String>,
    pub dirty: bool,
    pub regen_attempt_count: i64,
    pub summary_version: i64,
    pub last_regen_at: Option<i64>,
    pub updated_at: i64,
}

/// Just enough of a row to score a vector hit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFields {
    pub id: String,
    pub content: String,
    pub verbatim_quote: String,
    pub confidence: f64,
    pub importance: i64,
    pub observed_at: Option<i64>,
}

/// One memory that still needs a vector.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingTask {
    pub id: String,
    pub content: String,
    pub content_hash: String,
}

/// One historical revision of a memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryVersion {
    pub version: i64,
    pub content: String,
    pub change_type: String,
    pub changed_at: i64,
    pub changed_by: String,
}

/// A page that answered a query.
#[derive(Debug, Clone, PartialEq)]
pub struct PageHit {
    pub entity_id: String,
    pub canonical_name: String,
    pub headline: String,
    pub summary_markdown: String,
    pub score: f64,
}

/// How many times one page may fail to regenerate before the worker stops
/// picking it up. Five is the line other implementations draw; past it the
/// input is broken, not unlucky.
pub const MAX_PAGE_REGEN_ATTEMPTS: i64 = 5;

/// One candidate, as the promotion rules need it.
///
/// A named struct rather than the nine-tuple this used to be: the aliases and
/// the type joined halfway through and positional reads at that width are a
/// silent mix-up waiting to happen.
struct PendingCandidate {
    assertion: String,
    quote: String,
    confidence: String,
    importance: String,
    candidate_type: String,
    aliases: Vec<String>,
    event_id: Option<String>,
    session_id: Option<String>,
    subject: Option<String>,
    workspace_id: Option<String>,
}

/// How far a fact reaches, decided from what kind of fact it is.
///
/// A preference is about the person and travels with them; a project fact is
/// about one repository and must not follow them into another. This is the only
/// place that decision is made, so promotion, import, and manual entry cannot
/// disagree about it.
///
/// The fallback is always `agent`: a fact that is visible everywhere is at worst
/// noisy, while one hidden from where it belongs is simply lost.
fn scope_for(candidate_type: &str, workspace_id: Option<&str>, namespace: &str) -> (String, String) {
    let narrow = matches!(
        candidate_type.trim(),
        "project" | "decision" | "constraint"
    );
    match (narrow, workspace_id.map(str::trim).filter(|id| !id.is_empty())) {
        (true, Some(workspace)) => ("workspace".to_string(), workspace.to_string()),
        _ => ("agent".to_string(), namespace.to_string()),
    }
}

/// What kind of thing an entity is, from the shape of the fact about it.
///
/// Deliberately coarse: the type only drives how a page is introduced, and a
/// taxonomy the extractor cannot keep consistent is worse than four buckets.
fn entity_type_for(candidate_type: &str) -> &'static str {
    match candidate_type.trim() {
        "preference" => "preference",
        "identity" => "person",
        "project" => "project",
        "decision" => "decision",
        "constraint" => "constraint",
        _ => "topic",
    }
}

/// A recalled memory, already scored.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHit {
    pub id: String,
    pub content: String,
    pub verbatim_quote: String,
    pub confidence: f64,
    pub importance: i64,
    pub score: f64,
}

/// What promotion did with one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotionOutcome {
    Promoted,
    Merged,
    Dropped,
    NeedsReview,
}

impl PromotionOutcome {
    pub fn status(self) -> &'static str {
        match self {
            Self::Promoted => "promoted",
            Self::Merged => "merged",
            Self::Dropped => "dropped",
            Self::NeedsReview => "needs_review",
        }
    }
}

/* -------------------------------------------------------------------------- */
/* Interchange                                                                 */
/* -------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedMemory {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub verbatim_quote: String,
    #[serde(default)]
    pub quote_event_id: Option<String>,
    #[serde(default)]
    pub memory_type: String,
    pub confidence: f64,
    pub importance: i64,
    pub status: String,
    #[serde(default)]
    pub canonical_key: Option<String>,
    #[serde(default)]
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub source_turn_id: Option<String>,
    #[serde(default)]
    pub source_event_ids: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryExport {
    pub version: u32,
    pub namespace: String,
    pub exported_at: i64,
    pub memories: Vec<ExportedMemory>,
    #[serde(default)]
    pub candidates: Vec<ExportedCandidate>,
    /// Entities and their long-form pages. Optional on the way in: a file
    /// written before this layer existed carries memories only, and refusing it
    /// would strand the user's data over a section they never had.
    #[serde(default)]
    pub entities: Vec<ExportedEntity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedEntity {
    pub canonical_name: String,
    #[serde(default = "default_candidate_type")]
    pub entity_type: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The page, flattened onto its entity: one entity has one page, and a
    /// separate array would need a join key for no benefit.
    #[serde(default)]
    pub headline: String,
    #[serde(default)]
    pub summary_markdown: String,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub summary_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedCandidate {
    pub assertion: String,
    #[serde(default)]
    pub verbatim_quote: String,
    #[serde(default = "default_candidate_type")]
    pub candidate_type: String,
    #[serde(default = "default_confidence_level")]
    pub confidence: String,
    #[serde(default = "default_importance_level")]
    pub importance: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub promotion_reason: String,
}

fn default_candidate_type() -> String {
    "fact".to_string()
}
fn default_confidence_level() -> String {
    "medium".to_string()
}
fn default_importance_level() -> String {
    "medium".to_string()
}

/// Result of an import: what went in, what was already there, what was refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub inserted: i64,
    pub skipped: i64,
    pub rejected: i64,
}

/* -------------------------------------------------------------------------- */
/* Store                                                                       */
/* -------------------------------------------------------------------------- */

pub struct MemoryStore<'a> {
    connection: &'a Connection,
    namespace: String,
}

impl<'a> MemoryStore<'a> {
    pub fn new(connection: &'a Connection, namespace: &str) -> Self {
        Self {
            connection,
            namespace: normalize_namespace(namespace),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// The underlying connection, for the sibling modules that own their own
    /// tables (diary, lifecycle, nodes, host files) without re-opening the file.
    pub(crate) fn connection(&self) -> &Connection {
        self.connection
    }

    /* ---- evidence ------------------------------------------------------- */

    /// Append one turn's messages as raw evidence. Idempotent per content hash,
    /// so re-capturing the same turn after a crash cannot duplicate it.
    pub fn record_events(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        messages: &[(String, String)],
    ) -> Result<usize> {
        let mut written = 0usize;
        let now = now_ms();
        for (role, content) in messages {
            let trimmed = content.trim();
            if !keeps_evidence(trimmed) {
                continue;
            }
            let hash = sha256_hex(trimmed);
            let id = format!("evt-{}", &hash[..24]);
            let inserted = self.connection.execute(
                "INSERT OR IGNORE INTO memory_events
                   (id, namespace, session_id, turn_id, role, event_type, content, content_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'message', ?6, ?7, ?8)",
                params![
                    id,
                    self.namespace,
                    session_id,
                    turn_id,
                    role,
                    trimmed,
                    hash,
                    now
                ],
            )?;
            if inserted == 1 {
                self.connection.execute(
                    "INSERT INTO memory_events_fts (event_id, namespace, content) VALUES (?1, ?2, ?3)",
                    params![id, self.namespace, segment_cjk(trimmed)],
                )?;
                written += 1;
            }
        }
        Ok(written)
    }

    pub fn count_events(&self) -> Result<i64> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM memory_events WHERE namespace = ?1",
            [&self.namespace],
            |row| row.get(0),
        )?)
    }

    /* ---- candidates ----------------------------------------------------- */

    /// Add one candidate. `aliases` are other spellings of `subject`, carried
    /// here rather than written straight to the alias table: a candidate that is
    /// later rejected must not leave an alias pointing at nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn add_candidate(
        &self,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        event_id: Option<&str>,
        candidate_type: &str,
        assertion: &str,
        verbatim_quote: &str,
        subject: Option<&str>,
        aliases: &[String],
        confidence: &str,
        importance: &str,
        promotion_reason: &str,
        extractor_version: &str,
        workspace_id: Option<&str>,
    ) -> Result<String> {
        // The id includes the turn on purpose: the same fact said twice in one
        // conversation produces two candidates, so promotion gets the chance to
        // *merge* the second one instead of the dedupe happening silently at
        // insert time and the merge rule never running.
        let id = format!(
            "cand-{}",
            &sha256_hex(&format!(
                "{}|{}|{}",
                session_id.unwrap_or(""),
                turn_id.unwrap_or(""),
                assertion
            ))[..24]
        );
        self.connection.execute(
            "INSERT OR IGNORE INTO memory_candidates
               (id, namespace, session_id, turn_id, event_id, candidate_type, assertion,
                verbatim_quote, subject, entity_aliases, confidence, importance, status,
                promotion_reason, extractor_version, created_at, workspace_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', ?13, ?14, ?15, ?16)",
            params![
                id,
                self.namespace,
                session_id,
                turn_id,
                event_id,
                candidate_type,
                assertion.trim(),
                verbatim_quote.trim(),
                subject,
                serde_json::to_string(aliases).unwrap_or_else(|_| "[]".to_string()),
                confidence,
                importance,
                promotion_reason,
                extractor_version,
                now_ms(),
                workspace_id
            ],
        )?;
        Ok(id)
    }

    pub fn candidate_counts(&self) -> Result<CandidateCounts> {
        let mut counts = CandidateCounts::default();
        let mut statement = self.connection.prepare(
            "SELECT status, count(*) FROM memory_candidates WHERE namespace = ?1 GROUP BY status",
        )?;
        let mut rows = statement.query([&self.namespace])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            match status.as_str() {
                "pending" => counts.pending = count,
                "promoted" => counts.promoted = count,
                "merged" => counts.merged = count,
                "dropped" => counts.dropped = count,
                _ => counts.needs_review += count,
            }
        }
        Ok(counts)
    }

    pub fn pending_candidate_ids(&self, limit: usize) -> Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM memory_candidates
             WHERE namespace = ?1 AND status = 'pending'
             ORDER BY created_at ASC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![self.namespace, limit as i64], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    /// Decide one candidate: promote it into `memory_items`, or drop it.
    ///
    /// Promotion is **demotion-only**: a candidate becomes a memory unless one
    /// of the explicit rules below fires. That default is deliberate — an
    /// extractor that must be right every time is an extractor nobody can use,
    /// and a wrong memory here is visible and reversible (the quote rides
    /// along), while a silently missing one is not.
    pub fn promote(&self, candidate_id: &str) -> Result<PromotionOutcome> {
        let Some(candidate) = self.load_candidate(candidate_id, false)? else {
            return Ok(PromotionOutcome::Dropped);
        };
        let PendingCandidate {
            assertion,
            quote,
            confidence,
            importance,
            candidate_type,
            aliases,
            event_id,
            session_id,
            subject,
            workspace_id,
        } = candidate;

        // 1. Chit-chat: low confidence AND low importance is not worth keeping.
        if confidence == "low" && importance == "low" {
            self.decide(candidate_id, PromotionOutcome::Dropped, None)?;
            return Ok(PromotionOutcome::Dropped);
        }

        let content_hash = sha256_hex(&assertion);
        let existing: Option<String> = self
            .connection
            .query_row(
                "SELECT id FROM memory_items
                 WHERE namespace = ?1 AND content_hash = ?2 LIMIT 1",
                params![self.namespace, content_hash],
                |row| row.get(0),
            )
            .optional()?;
        // 2. Same fact already known: merge, do not add a second row.
        if let Some(memory_id) = existing {
            self.decide(candidate_id, PromotionOutcome::Merged, Some(&memory_id))?;
            return Ok(PromotionOutcome::Merged);
        }

        // 2b. The same fact said again in different words.
        //
        // An extractor paraphrases: the user says one thing twice and the two
        // assertions differ by a couple of characters, so the content hash never
        // matches and the table slowly fills with near-copies. Comparing on
        // character bigrams catches that without a second model call — and it
        // has to run *before* the contradiction rule below, or a rephrase gets
        // parked in `needs_review` and looks like a disagreement.
        if let Some(memory_id) = self.find_paraphrase(&assertion)? {
            // Merge means "same fact, newer wording": the row is updated in
            // place, so a correction lands as an update rather than as a
            // second memory that contradicts the first forever.
            self.absorb_paraphrase(&memory_id, &assertion, &quote, &content_hash)?;
            self.decide(candidate_id, PromotionOutcome::Merged, Some(&memory_id))?;
            return Ok(PromotionOutcome::Merged);
        }

        // 3. Opposite polarity about the same thing: "use X" against "do not
        //    use X". Note what this is *not*: it is not "same subject, different
        //    content". An entity is supposed to hold many facts, so treating a
        //    second fact as a contradiction would cap every entity at one atom
        //    and make the page layer pointless.
        if let Some(entity_name) = subject.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            if let Some(matched) = self.find_polarity_conflict(entity_name, &assertion)? {
                let reason = format!("polarity flip against {matched}");
                self.connection.execute(
                    "UPDATE memory_candidates SET promotion_reason = ?3
                     WHERE namespace = ?1 AND id = ?2",
                    params![self.namespace, candidate_id, reason],
                )?;
                self.decide(candidate_id, PromotionOutcome::NeedsReview, None)?;
                return Ok(PromotionOutcome::NeedsReview);
            }
        }

        // 4. Happy path. The entity is resolved last, on purpose: a candidate a
        //    rule rejected must not leave an empty entity behind for the page
        //    worker to keep re-summarising forever.
        let entity_id = self.resolve_entity(subject.as_deref(), &candidate_type, &aliases)?;
        let (scope_type, scope_id) =
            scope_for(&candidate_type, workspace_id.as_deref(), &self.namespace);
        let memory_id = self.write_memory(
            &assertion,
            &quote,
            &confidence,
            &importance,
            subject.as_deref(),
            entity_id.as_deref(),
            session_id.as_deref(),
            event_id.as_deref(),
            &content_hash,
            &scope_type,
            &scope_id,
        )?;
        if let Some(entity_id) = entity_id.as_deref() {
            self.touch_entity(entity_id)?;
        }
        self.decide(candidate_id, PromotionOutcome::Promoted, Some(&memory_id))?;
        Ok(PromotionOutcome::Promoted)
    }

    /// The entity a fact belongs to, created if this is the first fact about it.
    fn resolve_entity(
        &self,
        subject: Option<&str>,
        candidate_type: &str,
        aliases: &[String],
    ) -> Result<Option<String>> {
        let Some(name) = subject.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        Ok(Some(self.ensure_entity(
            name,
            entity_type_for(candidate_type),
            aliases,
        )?))
    }

    /// Promote because a person said so.
    ///
    /// The rules are a *default*, not a veto: a candidate parked in
    /// `needs_review` is there precisely because a rule could not decide, and
    /// running the same rules again when the user clicks 采信 would leave the
    /// button permanently inert. What the rules would have called a
    /// contradiction becomes a supersession — the older row is marked
    /// `superseded` rather than deleted, so the history is still readable.
    pub fn force_promote(&self, candidate_id: &str) -> Result<PromotionOutcome> {
        let Some(candidate) = self.load_candidate(candidate_id, true)? else {
            return Ok(PromotionOutcome::Dropped);
        };
        let PendingCandidate {
            assertion,
            quote,
            confidence,
            importance,
            candidate_type,
            aliases,
            event_id,
            session_id,
            subject,
            workspace_id,
        } = candidate;
        if let Some(subject) = subject.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            let superseded: Vec<String> = {
                let mut statement = self.connection.prepare(
                    "SELECT id FROM memory_items
                     WHERE namespace = ?1 AND canonical_key = ?2 AND status = 'active'",
                )?;
                let rows = statement.query_map(params![self.namespace, subject], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<String>>>()?
            };
            for id in &superseded {
                self.connection.execute(
                    "UPDATE memory_items SET status = 'superseded', updated_at = ?2
                     WHERE namespace = ?1 AND id = ?3",
                    params![self.namespace, now_ms(), id],
                )?;
                // Out of the index as well: a row that can never be recalled
                // still costs a lookup and can leak into a search box.
                self.connection.execute(
                    "DELETE FROM memory_items_fts WHERE memory_id = ?1",
                    params![id],
                )?;
            }
        }
        let content_hash = sha256_hex(&assertion);
        let entity_id = self.resolve_entity(subject.as_deref(), &candidate_type, &aliases)?;
        let (scope_type, scope_id) =
            scope_for(&candidate_type, workspace_id.as_deref(), &self.namespace);
        let memory_id = self.write_memory(
            &assertion,
            &quote,
            &confidence,
            &importance,
            subject.as_deref(),
            entity_id.as_deref(),
            session_id.as_deref(),
            event_id.as_deref(),
            &content_hash,
            &scope_type,
            &scope_id,
        )?;
        if let Some(entity_id) = entity_id.as_deref() {
            self.touch_entity(entity_id)?;
        }
        self.decide(candidate_id, PromotionOutcome::Promoted, Some(&memory_id))?;
        Ok(PromotionOutcome::Promoted)
    }

    /// Insert one memory row and index it. Shared by both promotion paths so the
    /// stored shape cannot drift between "the rules agreed" and "a person said".
    #[allow(clippy::too_many_arguments)]
    fn write_memory(
        &self,
        assertion: &str,
        quote: &str,
        confidence: &str,
        importance: &str,
        subject: Option<&str>,
        entity_id: Option<&str>,
        session_id: Option<&str>,
        event_id: Option<&str>,
        content_hash: &str,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<String> {
        // Namespaced id: `memory_items.id` is a global primary key, so a bare
        // content hash would collide the moment the same fact exists for two
        // agents.
        let memory_id = format!(
            "mem-{}",
            &sha256_hex(&format!("{}|{}", self.namespace, assertion))[..24]
        );
        let now = now_ms();
        let event_ids = event_id
            .map(|id| serde_json::json!([id]).to_string())
            .unwrap_or_else(|| "[]".to_string());
        let inserted = self.connection.execute(
            "INSERT OR IGNORE INTO memory_items
               (id, namespace, scope_type, scope_id, memory_type, canonical_key, content,
                normalized_content, confidence, importance, status, sensitivity, content_hash,
                source_session_id, source_turn_id, observed_at, verbatim_quote, quote_event_id,
                source_event_ids, entity_id, created_at, updated_at)
             VALUES (?1, ?2, ?14, ?15, 'fact', ?3, ?4, ?4, ?5, ?6, 'active', 'normal', ?7,
                     ?8, NULL, ?9, ?10, ?11, ?12, ?13, ?9, ?9)",
            params![
                memory_id,
                self.namespace,
                subject.map(str::trim),
                assertion,
                confidence_weight(confidence),
                importance_weight(importance),
                content_hash,
                session_id,
                now,
                quote,
                event_id,
                event_ids,
                entity_id,
                scope_type,
                scope_id
            ],
        )?;
        if inserted == 0 {
            // The row was already there. `INSERT OR IGNORE` leaves it untouched,
            // which means a memory written before entities existed would keep a
            // NULL `entity_id` forever and never appear on its own page.
            self.connection.execute(
                "UPDATE memory_items SET entity_id = COALESCE(entity_id, ?3), updated_at = ?4
                 WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, memory_id, entity_id, now],
            )?;
            return Ok(memory_id);
        }
        self.connection.execute(
            "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1, ?2, ?3)",
            params![memory_id, self.namespace, segment_cjk(assertion)],
        )?;
        Ok(memory_id)
    }

    /// Load one candidate, optionally including the ones a rule parked.
    fn load_candidate(
        &self,
        candidate_id: &str,
        include_needs_review: bool,
    ) -> Result<Option<PendingCandidate>> {
        let clause = if include_needs_review {
            "status IN ('pending', 'needs_review')"
        } else {
            "status = 'pending'"
        };
        let sql = format!(
            "SELECT assertion, verbatim_quote, confidence, importance, candidate_type,
                    entity_aliases, event_id, session_id, subject, workspace_id
             FROM memory_candidates
             WHERE namespace = ?1 AND id = ?2 AND {clause}"
        );
        let row = self
            .connection
            .query_row(&sql, params![self.namespace, candidate_id], |row| {
                Ok(PendingCandidate {
                    assertion: row.get(0)?,
                    quote: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    confidence: row.get(2)?,
                    importance: row.get(3)?,
                    candidate_type: row.get(4)?,
                    aliases: serde_json::from_str(&row.get::<_, String>(5)?).unwrap_or_default(),
                    event_id: row.get(6)?,
                    session_id: row.get(7)?,
                    subject: row.get(8)?,
                    workspace_id: row.get(9)?,
                })
            })
            .optional()?;
        Ok(row)
    }

    /// Does an existing memory about this entity say the opposite?
    ///
    /// Two conditions, both cheap and both necessary: the assertions must share
    /// real content (three non-function characters), and their negation
    /// polarity must differ. Sharing content alone is just two facts; opposite
    /// polarity alone is two unrelated sentences, one of which happens to say
    /// "not".
    fn find_polarity_conflict(
        &self,
        entity_name: &str,
        assertion: &str,
    ) -> Result<Option<String>> {
        let incoming_negative = carries_negation(assertion);
        let mut statement = self.connection.prepare(
            "SELECT id, content FROM memory_items
             WHERE namespace = ?1 AND canonical_key = ?2 AND status = 'active'
             ORDER BY created_at DESC LIMIT 200",
        )?;
        let rows = statement.query_map(params![self.namespace, entity_name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, content) = row?;
            if carries_negation(&content) == incoming_negative {
                continue;
            }
            if shares_meaningful_overlap(assertion, &content) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Is this assertion a rephrasing of something already stored?
    ///
    /// Only the most recent [`PARAPHRASE_SCAN_LIMIT`] rows are compared: a
    /// paraphrase of a two-year-old fact is not something to optimise for, and
    /// an unbounded scan would make every promotion O(table).
    fn find_paraphrase(&self, assertion: &str) -> Result<Option<String>> {
        let normalized = normalize_for_similarity(assertion);
        // Short assertions produce few bigrams, so a couple of shared characters
        // reads as high similarity. Exact-hash dedupe is enough at that length.
        if normalized.chars().count() < PARAPHRASE_MIN_CHARS {
            return Ok(None);
        }
        let mut statement = self.connection.prepare(
            "SELECT id, content FROM memory_items
             WHERE namespace = ?1 AND status = 'active'
             ORDER BY created_at DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![self.namespace, PARAPHRASE_SCAN_LIMIT as i64],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        for row in rows {
            let (id, content) = row?;
            let existing = normalize_for_similarity(&content);
            if existing.chars().count() < PARAPHRASE_MIN_CHARS {
                continue;
            }
            // A rephrasing must keep the polarity. "不要用 X" is not a rewording
            // of "用 X" — merging them would silently turn a refusal into an
            // instruction, which is the one mistake a memory must not make.
            if carries_negation(&content) != carries_negation(assertion) {
                continue;
            }
            if dice_similarity(&normalized, &existing) >= PARAPHRASE_THRESHOLD {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Fold a rephrasing into the row it duplicates, newest wording wins.
    ///
    /// The FTS index has to be rebuilt by hand: an external-content table would
    /// follow the row, but this one stores its own copy of the segmented text,
    /// so leaving it alone means the memory keeps matching on the sentence it
    /// no longer says.
    fn absorb_paraphrase(
        &self,
        memory_id: &str,
        assertion: &str,
        quote: &str,
        content_hash: &str,
    ) -> Result<()> {
        let changed = self.connection.execute(
            "UPDATE memory_items
             SET content = ?3, normalized_content = ?3,
                 verbatim_quote = COALESCE(NULLIF(?4, ''), verbatim_quote),
                 content_hash = ?5, updated_at = ?6, use_count = use_count + 1
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, memory_id, assertion, quote, content_hash, now_ms()],
        )?;
        if changed == 1 {
            self.connection.execute(
                "DELETE FROM memory_items_fts WHERE memory_id = ?1",
                params![memory_id],
            )?;
            self.connection.execute(
                "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1, ?2, ?3)",
                params![memory_id, self.namespace, segment_cjk(assertion)],
            )?;
        }
        Ok(())
    }

    fn decide(
        &self,
        candidate_id: &str,
        outcome: PromotionOutcome,
        memory_id: Option<&str>,
    ) -> Result<()> {        self.connection.execute(
            "UPDATE memory_candidates
             SET status = ?3, memory_id = COALESCE(?4, memory_id), decided_at = ?5, decided_by = 'rule'
             WHERE namespace = ?1 AND id = ?2",
            params![
                self.namespace,
                candidate_id,
                outcome.status(),
                memory_id,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /* ---- recall --------------------------------------------------------- */

    /// Recall for a prompt: FTS candidates, scored, most relevant first.
    ///
    /// `bm25` is approximated from FTS row order (`1/(1+rank)`); the rest are
    /// the row's own numbers. Ties break on id so the same prompt twice does not
    /// shuffle the injected block.
    pub fn recall(&self, query: &str, limit: usize) -> Result<Vec<MemoryHit>> {
        self.recall_in_scope(query, limit, None)
    }

    /// Recall restricted to what reaches this workspace.
    ///
    /// `None` means "everything in this namespace" — that is the management view
    /// (the settings page search box), where hiding another workspace's rows
    /// would just look like missing data. `Some(ws)` is the recall path, and it
    /// keeps agent-wide facts plus this workspace's own.
    pub fn recall_in_scope(
        &self,
        query: &str,
        limit: usize,
        workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let expression = fts_match(trimmed);
        if expression.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT m.id, m.content, m.verbatim_quote, m.confidence, m.importance, m.observed_at
             FROM memory_items_fts f
             JOIN memory_items m ON m.id = f.memory_id
             WHERE f.content MATCH ?1 AND m.namespace = ?2 AND m.status = 'active'
               AND (?4 IS NULL
                    OR m.scope_type = 'agent'
                    OR (m.scope_type = 'workspace' AND m.scope_id = ?4))
             ORDER BY bm25(memory_items_fts)
             LIMIT ?3",
        )?;
        let mut rows = statement.query(params![
            expression,
            self.namespace,
            (limit * 3) as i64,
            workspace_id
        ])?;
        let now = now_ms();
        let mut hits = Vec::new();
        let mut rank = 0usize;
        while let Some(row) = rows.next()? {
            let confidence: f64 = row.get(3)?;
            let importance: i64 = row.get(4)?;
            let observed: Option<i64> = row.get(5)?;
            let age_days = observed
                .map(|ts| ((now - ts) as f64 / 86_400_000.0).max(0.0))
                .unwrap_or(120.0);
            let score = 0.40 * (1.0 / (1.0 + rank as f64))
                + 0.20 * (importance.clamp(1, 5) as f64 / 5.0)
                + 0.15 * confidence.clamp(0.0, 1.0)
                + 0.15 * 0.5_f64.powf(age_days / 30.0)
                + 0.10 * 1.0;
            hits.push(MemoryHit {
                id: row.get(0)?,
                content: row.get(1)?,
                verbatim_quote: row.get(2)?,
                confidence,
                importance,
                score,
            });
            rank += 1;
        }
        hits.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.id.cmp(&right.id))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// Memories observed inside a window, newest first.
    ///
    /// This is the "上周我们定了什么" path: when the question is about a period,
    /// relevance is the wrong axis — everything from that period is a candidate
    /// and the ordering is time.
    pub fn memories_in_window(
        &self,
        start: i64,
        end: i64,
        limit: usize,
        workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryHit>> {
        let mut statement = self.connection.prepare(
            "SELECT id, content, verbatim_quote, confidence, importance, observed_at
             FROM memory_items
             WHERE namespace = ?1 AND status = 'active'
               AND observed_at IS NOT NULL AND observed_at >= ?2 AND observed_at < ?3
               AND (?5 IS NULL
                    OR scope_type = 'agent'
                    OR (scope_type = 'workspace' AND scope_id = ?5))
             ORDER BY observed_at DESC LIMIT ?4",
        )?;
        let mut rows = statement.query(params![
            self.namespace,
            start,
            end,
            limit as i64,
            workspace_id
        ])?;
        let mut hits = Vec::new();
        let mut rank = 0usize;
        while let Some(row) = rows.next()? {
            hits.push(MemoryHit {
                id: row.get(0)?,
                content: row.get(1)?,
                verbatim_quote: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                confidence: row.get(3)?,
                importance: row.get(4)?,
                // Time-bounded recall: position in the window is the ranking.
                score: 0.5 + 0.5 * (1.0 / (1.0 + rank as f64)),
            });
            rank += 1;
        }
        Ok(hits)
    }

    /// Every entity of this namespace, in the shape the query parser needs to
    /// recognise a name in a question.
    pub fn entity_hints(&self) -> Result<Vec<super::query::EntityHint>> {
        let mut statement = self.connection.prepare(
            "SELECT id, canonical_name, aliases FROM memory_entities WHERE namespace = ?1",
        )?;
        let rows = statement
            .query_map([&self.namespace], |row| {
                Ok(super::query::EntityHint {
                    id: row.get(0)?,
                    canonical_name: row.get(1)?,
                    aliases: serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Render hits as the one block the prompt composer injects.
    pub fn render(&self, hits: &[MemoryHit]) -> String {
        hits.iter()
            .map(|hit| format!("- {}", hit.content.trim()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Render page hits as their own block.
    ///
    /// One line per page — the headline, not the body. The body is a summary of
    /// facts that are already recalled individually; pasting it in would spend
    /// context repeating them, and a headline is exactly what "which entity is
    /// this about" needs.
    pub fn render_pages(&self, pages: &[PageHit]) -> String {
        pages
            .iter()
            .map(|page| format!("- 【{}】{}", page.canonical_name.trim(), page.headline.trim()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /* ---- entities & pages ----------------------------------------------- */

    /// Find or create the entity a memory is filed under.
    ///
    /// Resolution order matters: an alias wins over the canonical name, because
    /// the whole point of an alias is that two spellings are the same thing and
    /// the older entity keeps its page. Only then does a canonical-name match
    /// count, and only then do we create a row.
    pub fn ensure_entity(
        &self,
        name: &str,
        entity_type: &str,
        aliases: &[String],
    ) -> Result<String> {
        let canonical = name.trim();
        if canonical.is_empty() {
            anyhow::bail!("entity name must not be empty");
        }
        let mut candidates: Vec<String> = Vec::with_capacity(aliases.len() + 1);
        candidates.push(canonical.to_owned());
        for alias in aliases {
            let alias = alias.trim();
            // An alias that is the canonical name of something else is not an
            // alias, it is a collision; skip it rather than steal the entity.
            if !alias.is_empty() && alias != canonical {
                candidates.push(alias.to_owned());
            }
        }

        for candidate in &candidates {
            let existing: Option<String> = self
                .connection
                .query_row(
                    "SELECT entity_id FROM memory_entity_aliases
                     WHERE namespace = ?1 AND alias = ?2 LIMIT 1",
                    params![self.namespace, candidate],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(entity_id) = existing {
                self.register_aliases(&entity_id, &candidates)?;
                return Ok(entity_id);
            }
        }

        let entity_id = format!(
            "ent-{}",
            &sha256_hex(&format!("{}|{}", self.namespace, canonical))[..24]
        );
        let now = now_ms();
        self.connection.execute(
            "INSERT OR IGNORE INTO memory_entities
               (id, namespace, entity_type, canonical_name, aliases, atom_count,
                last_promoted_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, '[]', 0, NULL, ?5, ?5)",
            params![
                entity_id,
                self.namespace,
                if entity_type.trim().is_empty() {
                    "topic"
                } else {
                    entity_type.trim()
                },
                canonical,
                now
            ],
        )?;
        self.register_aliases(&entity_id, &candidates)?;
        Ok(entity_id)
    }

    fn register_aliases(&self, entity_id: &str, aliases: &[String]) -> Result<()> {
        let now = now_ms();
        for alias in aliases {
            // `INSERT OR IGNORE` on a (namespace, alias) primary key: the first
            // entity to claim a spelling keeps it. Overwriting would silently
            // move every past memory's aggregate to a new page.
            self.connection.execute(
                "INSERT OR IGNORE INTO memory_entity_aliases
                   (namespace, alias, entity_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![self.namespace, alias, entity_id, now],
            )?;
        }
        let stored: Option<String> = self
            .connection
            .query_row(
                "SELECT aliases FROM memory_entities WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, entity_id],
                |row| row.get(0),
            )
            .optional()?;
        let mut merged: Vec<String> = stored
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        for alias in aliases {
            if !merged.iter().any(|existing| existing == alias) {
                merged.push(alias.clone());
            }
        }
        self.connection.execute(
            "UPDATE memory_entities SET aliases = ?3, updated_at = ?4
             WHERE namespace = ?1 AND id = ?2",
            params![
                self.namespace,
                entity_id,
                serde_json::to_string(&merged).unwrap_or_else(|_| "[]".to_string()),
                now
            ],
        )?;
        Ok(())
    }

    /// Recompute one entity's atom count and mark its page stale.
    ///
    /// The count is recomputed rather than incremented: a promotion that is
    /// later superseded or forgotten would otherwise leave the page claiming
    /// facts that no longer exist, and a drift that only grows is invisible
    /// until someone reads the page.
    pub fn touch_entity(&self, entity_id: &str) -> Result<()> {
        let now = now_ms();
        let count: i64 = self.connection.query_row(
            "SELECT count(*) FROM memory_items
             WHERE namespace = ?1 AND entity_id = ?2 AND status = 'active'",
            params![self.namespace, entity_id],
            |row| row.get(0),
        )?;
        self.connection.execute(
            "UPDATE memory_entities
             SET atom_count = ?3, last_promoted_at = ?4, updated_at = ?4
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, entity_id, count, now],
        )?;
        // Dirty is a promise to someone else: the summary on this page no
        // longer matches the atoms, and recall must not read it as current.
        self.connection.execute(
            "INSERT INTO memory_entity_pages
               (id, namespace, entity_id, summary_markdown, headline, topics, dirty,
                regen_attempt_count, summary_version, last_regen_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, '', '', '[]', 1, 0, 0, NULL, ?4, ?4)
             ON CONFLICT(namespace, entity_id) DO UPDATE SET
               dirty = 1,
               updated_at = excluded.updated_at",
            params![
                format!("page-{entity_id}"),
                self.namespace,
                entity_id,
                now
            ],
        )?;
        Ok(())
    }

    /// File memories written before the entity layer under their subject.
    ///
    /// Runs on demand (the review page is the only caller) and is a no-op once
    /// done. Without it, every memory captured before the upgrade has a NULL
    /// `entity_id`, so the topic list stays empty while the memory list is full
    /// — which reads as "this feature does not work" rather than "these rows
    /// predate it".
    pub fn backfill_entities(&self) -> Result<usize> {
        let pending: i64 = self.connection.query_row(
            "SELECT count(*) FROM memory_items
             WHERE namespace = ?1 AND entity_id IS NULL
               AND canonical_key IS NOT NULL AND trim(canonical_key) <> ''",
            [&self.namespace],
            |row| row.get(0),
        )?;
        if pending == 0 {
            return Ok(0);
        }
        let subjects: Vec<String> = {
            let mut statement = self.connection.prepare(
                "SELECT DISTINCT canonical_key FROM memory_items
                 WHERE namespace = ?1 AND entity_id IS NULL
                   AND canonical_key IS NOT NULL AND trim(canonical_key) <> ''",
            )?;
            let rows = statement.query_map([&self.namespace], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()?
        };
        let mut touched = 0usize;
        for subject in subjects {
            let entity_id = self.ensure_entity(&subject, "topic", &[])?;
            self.connection.execute(
                "UPDATE memory_items SET entity_id = ?3, updated_at = ?4
                 WHERE namespace = ?1 AND entity_id IS NULL AND canonical_key = ?2",
                params![self.namespace, subject, entity_id, now_ms()],
            )?;
            // The page predates these facts either way, so it is stale now.
            self.touch_entity(&entity_id)?;
            touched += 1;
        }
        Ok(touched)
    }

    pub fn list_entities(&self, limit: usize) -> Result<Vec<EntityRow>> {
        let mut statement = self.connection.prepare(
            "SELECT e.id, e.entity_type, e.canonical_name, e.aliases, e.atom_count,
                    e.last_promoted_at, e.created_at,
                    p.headline, p.dirty, p.summary_version, p.last_regen_at
             FROM memory_entities e
             LEFT JOIN memory_entity_pages p
               ON p.entity_id = e.id AND p.namespace = e.namespace
             WHERE e.namespace = ?1
             ORDER BY e.atom_count DESC, e.canonical_name ASC
             LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![self.namespace, limit as i64], |row| {
                Ok(EntityRow {
                    id: row.get(0)?,
                    entity_type: row.get(1)?,
                    canonical_name: row.get(2)?,
                    aliases: serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default(),
                    atom_count: row.get(4)?,
                    last_promoted_at: row.get(5)?,
                    created_at: row.get(6)?,
                    headline: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    page_dirty: row.get::<_, Option<i64>>(8)?.map(|v| v != 0).unwrap_or(true),
                    summary_version: row.get::<_, Option<i64>>(9)?.unwrap_or(0),
                    last_regen_at: row.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The atoms behind one entity's page. Newest first, active only — a
    /// superseded claim must not be summarised as if it still holds.
    pub fn entity_atoms(&self, entity_id: &str, limit: usize) -> Result<Vec<EntityAtom>> {
        let mut statement = self.connection.prepare(
            "SELECT id, content, verbatim_quote, confidence, importance, created_at
             FROM memory_items
             WHERE namespace = ?1 AND entity_id = ?2 AND status = 'active'
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(
                params![self.namespace, entity_id, limit as i64],
                |row| {
                    Ok(EntityAtom {
                        id: row.get(0)?,
                        content: row.get(1)?,
                        verbatim_quote: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        confidence: row.get(3)?,
                        importance: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn entity_page(&self, entity_id: &str) -> Result<Option<EntityPageRow>> {
        let row = self
            .connection
            .query_row(
                "SELECT p.entity_id, e.canonical_name, e.entity_type, p.headline,
                        p.summary_markdown, COALESCE(p.user_notes, ''), p.topics, p.dirty,
                        p.regen_attempt_count, p.summary_version, p.last_regen_at, p.updated_at
                 FROM memory_entity_pages p
                 JOIN memory_entities e ON e.id = p.entity_id AND e.namespace = p.namespace
                 WHERE p.namespace = ?1 AND p.entity_id = ?2",
                params![self.namespace, entity_id],
                |row| {
                    Ok(EntityPageRow {
                        entity_id: row.get(0)?,
                        canonical_name: row.get(1)?,
                        entity_type: row.get(2)?,
                        headline: row.get(3)?,
                        summary_markdown: row.get(4)?,
                        user_notes: row.get(5)?,
                        topics: serde_json::from_str(&row.get::<_, String>(6)?)
                            .unwrap_or_default(),
                        dirty: row.get::<_, i64>(7)? != 0,
                        regen_attempt_count: row.get(8)?,
                        summary_version: row.get(9)?,
                        last_regen_at: row.get(10)?,
                        updated_at: row.get(11)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Pages waiting to be (re)summarised.
    ///
    /// The attempt cap is applied here rather than in the caller: a page that
    /// failed five times is not a retry, it is a broken input, and leaving it in
    /// the queue means the worker spends its budget on it forever.
    pub fn dirty_pages(&self, limit: usize) -> Result<Vec<EntityPageRow>> {
        let mut statement = self.connection.prepare(
            "SELECT p.entity_id, e.canonical_name, e.entity_type, p.headline,
                    p.summary_markdown, COALESCE(p.user_notes, ''), p.topics, p.dirty,
                    p.regen_attempt_count, p.summary_version, p.last_regen_at, p.updated_at
             FROM memory_entity_pages p
             JOIN memory_entities e ON e.id = p.entity_id AND e.namespace = p.namespace
             WHERE p.namespace = ?1 AND p.dirty = 1 AND p.regen_attempt_count < ?3
             ORDER BY p.updated_at DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(
                params![self.namespace, limit as i64, MAX_PAGE_REGEN_ATTEMPTS],
                |row| {
                    Ok(EntityPageRow {
                        entity_id: row.get(0)?,
                        canonical_name: row.get(1)?,
                        entity_type: row.get(2)?,
                        headline: row.get(3)?,
                        summary_markdown: row.get(4)?,
                        user_notes: row.get(5)?,
                        topics: serde_json::from_str(&row.get::<_, String>(6)?)
                            .unwrap_or_default(),
                        dirty: row.get::<_, i64>(7)? != 0,
                        regen_attempt_count: row.get(8)?,
                        summary_version: row.get(9)?,
                        last_regen_at: row.get(10)?,
                        updated_at: row.get(11)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Store a freshly generated page. Returns false when the entity or its page
    /// row vanished between the read and the write (a concurrent forget), so the
    /// caller can skip rather than resurrect it.
    pub fn write_page(
        &self,
        entity_id: &str,
        headline: &str,
        summary_markdown: &str,
        topics: &[String],
    ) -> Result<bool> {
        let now = now_ms();
        let topics_json = serde_json::to_string(topics).unwrap_or_else(|_| "[]".to_string());
        let changed = self.connection.execute(
            "UPDATE memory_entity_pages
             SET headline = ?3, summary_markdown = ?4, topics = ?5, dirty = 0,
                 regen_attempt_count = 0, summary_version = summary_version + 1,
                 last_regen_at = ?6, updated_at = ?6
             WHERE namespace = ?1 AND entity_id = ?2",
            params![
                self.namespace,
                entity_id,
                headline.trim(),
                summary_markdown.trim(),
                topics_json,
                now
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        self.connection.execute(
            "DELETE FROM memory_entity_pages_fts WHERE entity_id = ?1 AND namespace = ?2",
            params![entity_id, self.namespace],
        )?;
        // Index the segmented text, not the raw markdown: recall queries go
        // through the same segmenter, and a page that only matches in one of the
        // two spellings is a page that silently never comes back.
        self.connection.execute(
            "INSERT INTO memory_entity_pages_fts (entity_id, namespace, headline, summary)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                entity_id,
                self.namespace,
                segment_cjk(headline),
                segment_cjk(summary_markdown)
            ],
        )?;
        Ok(true)
    }

    /// Record a failed regeneration: the old summary stays, the page stays
    /// dirty, and the attempt counter is what eventually stops the retry loop.
    pub fn fail_page(&self, entity_id: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE memory_entity_pages
             SET regen_attempt_count = regen_attempt_count + 1, updated_at = ?3
             WHERE namespace = ?1 AND entity_id = ?2",
            params![self.namespace, entity_id, now_ms()],
        )?;
        Ok(())
    }

    /// Pages that answer this query. Clean pages only.
    pub fn recall_pages(&self, query: &str, limit: usize) -> Result<Vec<PageHit>> {
        let expression = fts_match(query);
        if expression.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT p.entity_id, e.canonical_name, p.headline, p.summary_markdown
             FROM memory_entity_pages_fts f
             JOIN memory_entity_pages p
               ON p.entity_id = f.entity_id AND p.namespace = f.namespace
             JOIN memory_entities e ON e.id = p.entity_id AND e.namespace = p.namespace
             WHERE memory_entity_pages_fts MATCH ?1
               AND p.namespace = ?2
               AND p.dirty = 0
               AND trim(p.headline) <> ''
             ORDER BY bm25(memory_entity_pages_fts)
             LIMIT ?3",
        )?;
        let mut rows = statement.query(params![expression, self.namespace, limit as i64])?;
        let mut hits = Vec::new();
        let mut rank = 0usize;
        while let Some(row) = rows.next()? {
            hits.push(PageHit {
                entity_id: row.get(0)?,
                canonical_name: row.get(1)?,
                headline: row.get(2)?,
                summary_markdown: row.get(3)?,
                score: 1.0 / (1.0 + rank as f64),
            });
            rank += 1;
        }
        Ok(hits)
    }

    /* ---- hybrid recall helpers ------------------------------------------ */

    /// Just enough of a row to score a vector hit.
    ///
    /// A vector search returns an id and a cosine; everything else the scorer
    /// needs (`importance`, `confidence`, when it was observed) lives here.
    pub fn fields_by_ids(&self, ids: &[String]) -> Result<Vec<MemoryFields>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let row = self
                .connection
                .query_row(
                    "SELECT id, content, verbatim_quote, confidence, importance, observed_at
                     FROM memory_items
                     WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
                    params![self.namespace, id],
                    |row| {
                        Ok(MemoryFields {
                            id: row.get(0)?,
                            content: row.get(1)?,
                            verbatim_quote: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                            confidence: row.get(3)?,
                            importance: row.get(4)?,
                            observed_at: row.get(5)?,
                        })
                    },
                )
                .optional()?;
            if let Some(row) = row {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Memories that have no vector yet, or whose text changed since the vector
    /// was written.
    ///
    /// `model` is part of the key: switching the embedding model must re-embed
    /// everything, and comparing hashes alone would happily mix two models'
    /// vectors in one search.
    pub fn embedding_tasks(&self, model: &str, limit: usize) -> Result<Vec<EmbeddingTask>> {
        let mut statement = self.connection.prepare(
            "SELECT m.id, m.content, m.content_hash
             FROM memory_items m
             LEFT JOIN memory_embeddings e
               ON e.memory_id = m.id AND e.model = ?2
             WHERE m.namespace = ?1 AND m.status = 'active'
               AND (e.memory_id IS NULL OR e.content_hash <> m.content_hash)
             ORDER BY m.importance DESC, m.updated_at DESC
             LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![self.namespace, model, limit as i64], |row| {
                Ok(EmbeddingTask {
                    id: row.get(0)?,
                    content: row.get(1)?,
                    content_hash: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn count_embedded(&self, model: &str) -> Result<i64> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM memory_embeddings e
             JOIN memory_items m ON m.id = e.memory_id
             WHERE m.namespace = ?1 AND e.model = ?2",
            params![self.namespace, model],
            |row| row.get(0),
        )?)
    }

    /* ---- manual memories ------------------------------------------------ */

    /// A memory a person typed themselves.
    ///
    /// `manual = 1` is load-bearing: the maintenance pass may archive what it
    /// created when it is a duplicate or has expired, but a sentence a human
    /// deliberately wrote is not automation's to remove.
    pub fn add_manual_item(
        &self,
        content: &str,
        subject: Option<&str>,
        importance: i64,
    ) -> Result<String> {
        let assertion = content.trim();
        if assertion.is_empty() {
            anyhow::bail!("memory content must not be empty");
        }
        let subject = subject.map(str::trim).filter(|value| !value.is_empty());
        let entity_id = match subject {
            Some(name) => Some(self.ensure_entity(name, "topic", &[])?),
            None => None,
        };
        let level = match importance.clamp(1, 5) {
            5 => "high",
            1 | 2 => "low",
            _ => "medium",
        };
        let content_hash = sha256_hex(assertion);
        // A memory a person typed is about them, so it travels with them. If
        // they want it scoped to one project they can say so in the text; the
        // default must not silently narrow what they wrote.
        let memory_id = self.write_memory(
            assertion,
            "",
            "high",
            level,
            subject,
            entity_id.as_deref(),
            None,
            None,
            &content_hash,
            "agent",
            &self.namespace,
        )?;
        self.connection.execute(
            "UPDATE memory_items SET manual = 1 WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, memory_id],
        )?;
        if let Some(entity_id) = entity_id.as_deref() {
            self.touch_entity(entity_id)?;
        }
        Ok(memory_id)
    }

    /* ---- user notes ------------------------------------------------------ */

    /// Set the user's own section on a page; an empty string clears it.
    ///
    /// Separate column, not a section inside `summary_markdown`: the
    /// regenerator never reads this field, so a model rewrite physically cannot
    /// drop what the person wrote.
    pub fn set_user_notes(&self, entity_id: &str, notes: &str) -> Result<bool> {
        let changed = self.connection.execute(
            "UPDATE memory_entity_pages SET user_notes = ?3, updated_at = ?4
             WHERE namespace = ?1 AND entity_id = ?2",
            params![self.namespace, entity_id, notes.trim(), now_ms()],
        )?;
        Ok(changed == 1)
    }

    /// The entity a memory belongs to, if any.
    pub fn entity_of_memory(&self, memory_id: &str) -> Result<Option<String>> {
        let row = self
            .connection
            .query_row(
                "SELECT entity_id FROM memory_items
                 WHERE namespace = ?1 AND id = ?2 AND entity_id IS NOT NULL",
                params![self.namespace, memory_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row)
    }

    /* ---- entity admin ---------------------------------------------------- */

    /// Fold other entities into one.
    ///
    /// Memories move, aliases come along, and the merged rows are deleted — an
    /// entity that no longer has any memories and no page is not "kept for
    /// history", it is clutter that makes the topic list lie. The atom counts and
    /// the page are rebuilt from what actually remains.
    pub fn merge_entities(&self, keep_id: &str, merge_ids: &[String]) -> Result<usize> {
        let keep_exists: Option<i64> = self
            .connection
            .query_row(
                "SELECT 1 FROM memory_entities WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, keep_id],
                |row| row.get(0),
            )
            .optional()?;
        if keep_exists.is_none() {
            anyhow::bail!("entity {keep_id} not found");
        }
        let mut moved = 0usize;
        for id in merge_ids {
            if id == keep_id {
                continue;
            }
            let affected = self.connection.execute(
                "UPDATE memory_items SET entity_id = ?3, updated_at = ?4
                 WHERE namespace = ?1 AND entity_id = ?2",
                params![self.namespace, id, keep_id, now_ms()],
            )?;
            moved += affected;
            // Aliases are re-pointed rather than dropped: the old spelling is
            // still how a person will type it tomorrow.
            self.connection.execute(
                "UPDATE OR IGNORE memory_entity_aliases SET entity_id = ?3
                 WHERE namespace = ?1 AND entity_id = ?2",
                params![self.namespace, id, keep_id],
            )?;
            self.connection.execute(
                "DELETE FROM memory_entity_aliases WHERE namespace = ?1 AND entity_id = ?2",
                params![self.namespace, id],
            )?;
            self.connection.execute(
                "DELETE FROM memory_entity_pages WHERE namespace = ?1 AND entity_id = ?2",
                params![self.namespace, id],
            )?;
            self.connection.execute(
                "DELETE FROM memory_entities WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, id],
            )?;
            let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
                "entity_merge",
                "user",
                Some("entity"),
                Some(id),
                &format!("merged into {keep_id}"),
            );
        }
        self.touch_entity(keep_id)?;
        Ok(moved)
    }

    /// Rename an entity's canonical name, keeping the old one as an alias.
    pub fn rename_entity(&self, id: &str, name: &str) -> Result<bool> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("entity name must not be empty");
        }
        let previous: Option<String> = self
            .connection
            .query_row(
                "SELECT canonical_name FROM memory_entities WHERE namespace = ?1 AND id = ?2",
                params![self.namespace, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(previous) = previous else {
            return Ok(false);
        };
        if previous == name {
            return Ok(false);
        }
        self.connection.execute(
            "UPDATE memory_entities SET canonical_name = ?3, updated_at = ?4
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, id, name, now_ms()],
        )?;
        // The old name becomes an alias, not history: a question written last
        // week still uses it.
        self.connection.execute(
            "INSERT OR IGNORE INTO memory_entity_aliases (namespace, alias, entity_id, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![self.namespace, previous, id, now_ms()],
        )?;
        // Memories filed under the old name follow the rename, or the conflict
        // rule would start treating them as a different subject.
        self.connection.execute(
            "UPDATE memory_items SET canonical_key = ?3, updated_at = ?4
             WHERE namespace = ?1 AND canonical_key = ?2",
            params![self.namespace, previous, name, now_ms()],
        )?;
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "entity_rename",
            "user",
            Some("entity"),
            Some(id),
            &format!("{previous} → {name}"),
        );
        self.touch_entity(id)?;
        Ok(true)
    }

    /* ---- version chain --------------------------------------------------- */

    /// Declare that `new_id` replaces `old_id`.
    ///
    /// The pointer lives on the **newer** row (`supersedes_id`), which is the
    /// direction that survives a chain: walking forward from any row tells you
    /// what replaced it, and the newest row simply has no pointer. The old row
    /// keeps its text and leaves recall — a correction should never erase what
    /// someone was acting on yesterday.
    pub fn supersede(&self, old_id: &str, new_id: &str) -> Result<bool> {
        if old_id == new_id {
            anyhow::bail!("a memory cannot supersede itself");
        }
        let now = now_ms();
        let newer: Option<i64> = self
            .connection
            .query_row(
                "SELECT 1 FROM memory_items WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
                params![self.namespace, new_id],
                |row| row.get(0),
            )
            .optional()?;
        if newer.is_none() {
            anyhow::bail!("replacement memory {new_id} is not active in this namespace");
        }
        let changed = self.connection.execute(
            "UPDATE memory_items SET status = 'superseded', updated_at = ?3
             WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
            params![self.namespace, old_id, now],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        self.connection.execute(
            "UPDATE memory_items SET supersedes_id = ?3, updated_at = ?4
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, new_id, old_id, now],
        )?;
        self.connection.execute(
            "DELETE FROM memory_items_fts WHERE memory_id = ?1",
            params![old_id],
        )?;
        if let Some(entity_id) = self.entity_of_memory(new_id)? {
            self.touch_entity(&entity_id)?;
        }
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "supersede",
            "user",
            Some("item"),
            Some(old_id),
            &format!("superseded by {new_id}"),
        );
        Ok(true)
    }

    /// Retire a memory without deleting it: out of recall, out of the index,
    /// still readable and still restorable.
    pub fn deprecate(&self, id: &str, reason: &str) -> Result<bool> {
        let now = now_ms();
        let changed = self.connection.execute(
            "UPDATE memory_items
             SET status = 'deprecated', conflict_group = COALESCE(?3, conflict_group),
                 updated_at = ?4
             WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
            params![
                self.namespace,
                id,
                if reason.trim().is_empty() {
                    None
                } else {
                    Some(reason.trim())
                },
                now
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        self.connection.execute(
            "DELETE FROM memory_items_fts WHERE memory_id = ?1",
            params![id],
        )?;
        if let Some(entity_id) = self.entity_of_memory(id)? {
            self.touch_entity(&entity_id)?;
        }
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "deprecate",
            "user",
            Some("item"),
            Some(id),
            reason,
        );
        Ok(true)
    }

    /// Rewrite a memory's text in place, keeping its id and its history.
    ///
    /// In place rather than supersede-then-insert: the caller is correcting a
    /// typo or tightening a sentence, not making a different claim. The previous
    /// text goes into `memory_versions`, so "what did this say last week" still
    /// has an answer.
    pub fn replace_content(&self, id: &str, content: &str) -> Result<bool> {
        let content = content.trim();
        if content.is_empty() {
            anyhow::bail!("memory content must not be empty");
        }
        let previous: Option<(String, f64)> = self
            .connection
            .query_row(
                "SELECT content, confidence FROM memory_items
                 WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
                params![self.namespace, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((old_content, confidence)) = previous else {
            return Ok(false);
        };
        if old_content == content {
            return Ok(false);
        }
        let now = now_ms();
        let version: i64 = self.connection.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM memory_versions WHERE memory_id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        self.connection.execute(
            "INSERT INTO memory_versions
               (id, memory_id, version, content, confidence, change_type, changed_at, changed_by)
             VALUES (?1, ?2, ?3, ?4, ?5, 'replace', ?6, 'user')
             ON CONFLICT(memory_id, version) DO NOTHING",
            params![
                format!("ver-{id}-{version}"),
                id,
                version,
                old_content,
                confidence,
                now
            ],
        )?;
        let content_hash = sha256_hex(content);
        self.connection.execute(
            "UPDATE memory_items
             SET content = ?3, normalized_content = ?3, content_hash = ?4, updated_at = ?5
             WHERE namespace = ?1 AND id = ?2",
            params![self.namespace, id, content, content_hash, now],
        )?;
        self.connection.execute(
            "DELETE FROM memory_items_fts WHERE memory_id = ?1",
            params![id],
        )?;
        self.connection.execute(
            "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1, ?2, ?3)",
            params![id, self.namespace, segment_cjk(content)],
        )?;
        if let Some(entity_id) = self.entity_of_memory(id)? {
            self.touch_entity(&entity_id)?;
        }
        let _ = super::diary::MemoryDiary::new(self.connection, &self.namespace).append(
            "replace",
            "user",
            Some("item"),
            Some(id),
            &format!("v{version}"),
        );
        Ok(true)
    }

    /// The history of one memory, newest edit first.
    pub fn versions(&self, id: &str) -> Result<Vec<MemoryVersion>> {
        let mut statement = self.connection.prepare(
            "SELECT version, content, change_type, changed_at, changed_by
             FROM memory_versions WHERE memory_id = ?1 ORDER BY version DESC",
        )?;
        let rows = statement
            .query_map(params![id], |row| {
                Ok(MemoryVersion {
                    version: row.get(0)?,
                    content: row.get(1)?,
                    change_type: row.get(2)?,
                    changed_at: row.get(3)?,
                    changed_by: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /* ---- interchange ---------------------------------------------------- */

    /// Everything this namespace knows, in the interchange format.
    pub fn export(&self) -> Result<MemoryExport> {
        let mut statement = self.connection.prepare(
            "SELECT id, content, verbatim_quote, quote_event_id, memory_type, confidence,
                    importance, status, canonical_key, source_session_id, source_turn_id,
                    source_event_ids, created_at
             FROM memory_items WHERE namespace = ?1 ORDER BY created_at ASC",
        )?;
        let memories = statement
            .query_map([&self.namespace], |row| {
                Ok(ExportedMemory {
                    id: row.get(0)?,
                    content: row.get(1)?,
                    verbatim_quote: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    quote_event_id: row.get(3)?,
                    memory_type: row.get(4)?,
                    confidence: row.get(5)?,
                    importance: row.get(6)?,
                    status: row.get(7)?,
                    canonical_key: row.get(8)?,
                    source_session_id: row.get(9)?,
                    source_turn_id: row.get(10)?,
                    source_event_ids: serde_json::from_str(
                        &row.get::<_, Option<String>>(11)?.unwrap_or_else(|| "[]".to_string()),
                    )
                    .unwrap_or_default(),
                    created_at: row.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut candidates_statement = self.connection.prepare(
            "SELECT assertion, verbatim_quote, candidate_type, confidence, importance,
                    status, promotion_reason
             FROM memory_candidates WHERE namespace = ?1 ORDER BY created_at ASC",
        )?;
        let candidates = candidates_statement
            .query_map([&self.namespace], |row| {
                Ok(ExportedCandidate {
                    assertion: row.get(0)?,
                    verbatim_quote: row.get(1)?,
                    candidate_type: row.get(2)?,
                    confidence: row.get(3)?,
                    importance: row.get(4)?,
                    status: row.get(5)?,
                    promotion_reason: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut entities_statement = self.connection.prepare(
            "SELECT e.canonical_name, e.entity_type, e.aliases,
                    COALESCE(p.headline, ''), COALESCE(p.summary_markdown, ''),
                    COALESCE(p.topics, '[]'), COALESCE(p.summary_version, 0)
             FROM memory_entities e
             LEFT JOIN memory_entity_pages p
               ON p.entity_id = e.id AND p.namespace = e.namespace
             WHERE e.namespace = ?1
             ORDER BY e.canonical_name ASC",
        )?;
        let entities = entities_statement
            .query_map([&self.namespace], |row| {
                Ok(ExportedEntity {
                    canonical_name: row.get(0)?,
                    entity_type: row.get(1)?,
                    aliases: serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default(),
                    headline: row.get(3)?,
                    summary_markdown: row.get(4)?,
                    topics: serde_json::from_str(&row.get::<_, String>(5)?).unwrap_or_default(),
                    summary_version: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(MemoryExport {
            version: EXPORT_FORMAT_VERSION,
            namespace: self.namespace.clone(),
            exported_at: now_ms(),
            memories,
            candidates,
            entities,
        })
    }

    /// Take an export back in.
    ///
    /// Import is deliberately **lenient**: a file written by an older build is
    /// missing fields, and refusing it would strand the user's data over a
    /// default we can pick (`verbatimQuote`, `memoryType`, counts). Duplicates
    /// are recognised by content hash, so importing the same file twice is a
    /// no-op rather than a doubling.
    pub fn import(&self, export: &MemoryExport) -> Result<ImportReport> {
        let mut report = ImportReport::default();
        let now = now_ms();
        for memory in &export.memories {
            let content = memory.content.trim();
            if content.is_empty() || memory.importance < 0 {
                report.rejected += 1;
                continue;
            }
            let hash = sha256_hex(content);
            let memory_type = if memory.memory_type.trim().is_empty() {
                "fact"
            } else {
                memory.memory_type.trim()
            };
            // Namespaced, content-derived id — the same rule `promote` uses.
            // `memory_items.id` is a global primary key, so trusting the id in
            // the file would make the first namespace to import a fact win and
            // silently drop it everywhere else. Deriving from (namespace,
            // content) keeps the round trip idempotent and still stable.
            let id = format!(
                "mem-{}",
                &sha256_hex(&format!("{}|{}", self.namespace, content))[..24]
            );
            let event_ids = serde_json::to_string(&memory.source_event_ids)
                .unwrap_or_else(|_| "[]".to_string());
            // Rebuild the entity from the subject the memory carries, rather
            // than trusting the `entities` array below: a file written before
            // that array existed still files its memories correctly, and a file
            // whose two sections disagree resolves to the memory's own claim.
            let entity_id = match memory
                .canonical_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(subject) => Some(self.ensure_entity(subject, "topic", &[])?),
                None => None,
            };
            let inserted = self.connection.execute(
                "INSERT OR IGNORE INTO memory_items
                   (id, namespace, scope_type, scope_id, memory_type, canonical_key, content,
                    normalized_content, confidence, importance, status, sensitivity, content_hash,
                    source_session_id, source_turn_id, observed_at, verbatim_quote, quote_event_id,
                    source_event_ids, entity_id, created_at, updated_at)
                 VALUES (?1, ?2, 'agent', ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, 'normal', ?9,
                         ?10, ?11, ?12, ?13, ?14, ?15, ?18, ?16, ?17)",
                params![
                    id,
                    self.namespace,
                    memory_type,
                    memory.canonical_key,
                    content,
                    memory.confidence.clamp(0.0, 1.0),
                    memory.importance.clamp(0, 5),
                    if memory.status.trim().is_empty() {
                        "active"
                    } else {
                        memory.status.trim()
                    },
                    hash,
                    memory.source_session_id,
                    memory.source_turn_id,
                    memory.created_at.max(0),
                    memory.verbatim_quote.trim(),
                    memory.quote_event_id,
                    event_ids,
                    memory.created_at.max(0),
                    now,
                    entity_id
                ],
            )?;
            if inserted == 1 {
                self.connection.execute(
                    "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1, ?2, ?3)",
                    params![id, self.namespace, segment_cjk(content)],
                )?;
                report.inserted += 1;
            } else {
                // An older import of the same file, or a row written before the
                // entity layer: fill the link in instead of losing it.
                self.connection.execute(
                    "UPDATE memory_items SET entity_id = COALESCE(entity_id, ?3)
                     WHERE namespace = ?1 AND id = ?2",
                    params![self.namespace, id, entity_id],
                )?;
                report.skipped += 1;
            }
        }
        for entity in &export.entities {
            let canonical = entity.canonical_name.trim();
            if canonical.is_empty() {
                report.rejected += 1;
                continue;
            }
            let entity_id = self.ensure_entity(canonical, &entity.entity_type, &entity.aliases)?;
            self.touch_entity(&entity_id)?;
            // Pages come back only when the file actually carried one. Writing
            // an empty page would mark it clean, and a clean empty page is
            // invisible to recall but looks generated to a person.
            if entity.summary_markdown.trim().is_empty() && entity.headline.trim().is_empty() {
                continue;
            }
            self.write_page(
                &entity_id,
                &entity.headline,
                &entity.summary_markdown,
                &entity.topics,
            )?;
        }
        for candidate in &export.candidates {
            let assertion = candidate.assertion.trim();
            if assertion.is_empty() {
                report.rejected += 1;
                continue;
            }
            let before = self.connection.execute(
                "INSERT OR IGNORE INTO memory_candidates
                   (id, namespace, candidate_type, assertion, verbatim_quote, confidence,
                    importance, status, promotion_reason, extractor_version, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'import', ?10)",
                params![
                    format!(
                        "cand-{}",
                        &sha256_hex(&format!("{}|{}", self.namespace, assertion))[..24]
                    ),
                    self.namespace,
                    if candidate.candidate_type.trim().is_empty() {
                        "fact"
                    } else {
                        candidate.candidate_type.trim()
                    },
                    assertion,
                    candidate.verbatim_quote.trim(),
                    if candidate.confidence.trim().is_empty() {
                        "medium"
                    } else {
                        candidate.confidence.trim()
                    },
                    if candidate.importance.trim().is_empty() {
                        "medium"
                    } else {
                        candidate.importance.trim()
                    },
                    if candidate.status.trim().is_empty() {
                        "pending"
                    } else {
                        candidate.status.trim()
                    },
                    candidate.promotion_reason,
                    now
                ],
            )?;
            if before == 1 {
                report.inserted += 1;
            } else {
                report.skipped += 1;
            }
        }
        Ok(report)
    }

    /* ---- review surface -------------------------------------------------- */

    /// Promote every pending candidate, up to `limit`.
    ///
    /// Promotion is where the rules live, so this is the only way a candidate
    /// becomes a memory without a person clicking. Returning the tally (rather
    /// than nothing) is what lets the caller log "3 promoted, 1 needs review"
    /// instead of pretending every extraction produced facts.
    pub fn promote_pending(&self, limit: usize) -> Result<CandidateCounts> {
        let mut tally = CandidateCounts::default();
        for id in self.pending_candidate_ids(limit)? {
            tally.tally(self.promote(&id)?);
        }
        Ok(tally)
    }

    pub fn list_candidates(&self, status: Option<&str>, limit: usize) -> Result<Vec<CandidateRow>> {
        let status = status.map(str::trim).filter(|value| !value.is_empty());
        let mut statement = self.connection.prepare(
            "SELECT id, assertion, verbatim_quote, candidate_type, confidence, importance,
                    status, promotion_reason, subject, memory_id, session_id, turn_id, created_at
             FROM memory_candidates
             WHERE namespace = ?1 AND (?2 IS NULL OR status = ?2)
             ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(
                params![self.namespace, status, limit as i64],
                |row| {
                    Ok(CandidateRow {
                        id: row.get(0)?,
                        assertion: row.get(1)?,
                        verbatim_quote: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        candidate_type: row.get(3)?,
                        confidence: row.get(4)?,
                        importance: row.get(5)?,
                        status: row.get(6)?,
                        promotion_reason: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                        subject: row.get(8)?,
                        memory_id: row.get(9)?,
                        session_id: row.get(10)?,
                        turn_id: row.get(11)?,
                        created_at: row.get(12)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Reject one pending candidate. Returns false when it was already decided,
    /// so the UI can stay honest about a double click.
    pub fn reject(&self, candidate_id: &str) -> Result<bool> {
        let changed = self.connection.execute(
            "UPDATE memory_candidates
             SET status = 'rejected', decided_at = ?3, decided_by = 'user'
             WHERE namespace = ?1 AND id = ?2 AND status = 'pending'",
            params![self.namespace, candidate_id, now_ms()],
        )?;
        Ok(changed == 1)
    }

    /// List memories for the review surface.
    ///
    /// `status` defaults to `active` at the call site: a forgotten memory stays
    /// in the table (audit and export history) but must not reappear in the list
    /// the user just removed it from — `forget` is not a hide, and a row that
    /// One active item's content and type.
    ///
    /// Scoped to this namespace by construction: an id from another agent's
    /// memory returns `None` rather than its content, so a caller cannot read or
    /// share a row it does not own.
    pub fn item_summary(&self, id: &str) -> Result<Option<(String, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT content, memory_type FROM memory_items
             WHERE namespace = ?1 AND id = ?2 AND status = 'active'",
        )?;
        let mut rows = statement.query(params![self.namespace, id])?;
        match rows.next()? {
            Some(row) => Ok(Some((row.get(0)?, row.get(1)?))),
            None => Ok(None),
        }
    }

    /// comes back after a refresh is indistinguishable from a broken button.
    pub fn list_memories(
        &self,
        query: Option<&str>,
        status: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<StoredMemory>> {
        let query = query.map(str::trim).filter(|value| !value.is_empty());
        let status = status.map(str::trim).filter(|value| !value.is_empty());
        // Same FTS table and same `segment_cjk` as recall: a search box that
        // indexes one way and queries another finds nothing in Chinese.
        let mut statement = self.connection.prepare(
            "SELECT m.id, m.scope_type, m.scope_id, m.content, m.verbatim_quote,
                    m.memory_type, m.confidence, m.importance, m.status, m.canonical_key,
                    m.source_session_id, m.created_at, m.use_count
             FROM memory_items m
             WHERE m.namespace = ?1
               AND (?6 IS NULL OR m.status = ?6)
               AND (?2 IS NULL OR m.id IN (
                     SELECT f.memory_id FROM memory_items_fts f WHERE f.content MATCH ?3
                   ))
             ORDER BY m.created_at DESC LIMIT ?4 OFFSET ?5",
        )?;
        let rows = statement
            .query_map(
                params![
                    self.namespace,
                    query,
                    query.map(fts_match).unwrap_or_default(),
                    limit as i64,
                    offset as i64,
                    status
                ],
                |row| {
                    Ok(StoredMemory {
                        id: row.get(0)?,
                        scope_type: row.get(1)?,
                        scope_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        content: row.get(3)?,
                        verbatim_quote: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        memory_type: row.get(5)?,
                        confidence: row.get(6)?,
                        importance: row.get(7)?,
                        status: row.get(8)?,
                        canonical_key: row.get(9)?,
                        source_session_id: row.get(10)?,
                        created_at: row.get(11)?,
                        use_count: row.get(12)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Forget one memory. The row stays (audit and export history), but it is
    /// no longer active and leaves the FTS index so it cannot be recalled.
    pub fn forget(&self, memory_id: &str) -> Result<bool> {
        let changed = self.connection.execute(
            "UPDATE memory_items SET status = 'forgotten', updated_at = ?3
             WHERE namespace = ?1 AND id = ?2 AND status <> 'forgotten'",
            params![self.namespace, memory_id, now_ms()],
        )?;
        if changed == 1 {
            self.connection.execute(
                "DELETE FROM memory_items_fts WHERE memory_id = ?1",
                params![memory_id],
            )?;
        }
        Ok(changed == 1)
    }

    /// Touch the access bookkeeping so `use_count`/`last_used_at` mean
    /// something when the page sorts by "most used".
    pub fn mark_used(&self, memory_ids: &[String]) -> Result<()> {
        let now = now_ms();
        for id in memory_ids {
            self.connection.execute(
                "UPDATE memory_items SET use_count = use_count + 1, last_used_at = ?2
                 WHERE namespace = ?1 AND id = ?3",
                params![self.namespace, now, id],
            )?;
        }
        Ok(())
    }

    pub fn stats(&self) -> Result<EngineStats> {
        let count = |sql: &str| -> Result<i64> {
            Ok(self
                .connection
                .query_row(sql, [&self.namespace], |row| row.get(0))?)
        };
        let events = count("SELECT count(*) FROM memory_events WHERE namespace = ?1")?;
        let memories =
            count("SELECT count(*) FROM memory_items WHERE namespace = ?1 AND status = 'active'")?;
        let entities = count("SELECT count(*) FROM memory_entities WHERE namespace = ?1")?;
        let pages_ready = count(
            "SELECT count(*) FROM memory_entity_pages
             WHERE namespace = ?1 AND dirty = 0 AND trim(headline) <> ''",
        )?;
        let episodes = count("SELECT count(*) FROM memory_episodes WHERE namespace = ?1")?;
        let digests = count("SELECT count(*) FROM memory_digests WHERE namespace = ?1")?;
        let archived = count("SELECT count(*) FROM memory_archives WHERE namespace = ?1")?;
        let manual = count(
            "SELECT count(*) FROM memory_items
             WHERE namespace = ?1 AND status = 'active' AND manual = 1",
        )?;
        // Embedded/pending are best-effort: a host that never configured a
        // model reports zero rather than failing the whole stats call.
        let embedded = count(
            "SELECT count(*) FROM memory_embeddings e
             JOIN memory_items m ON m.id = e.memory_id
             WHERE m.namespace = ?1",
        )
        .unwrap_or(0);
        let pending_embedding = count(
            "SELECT count(*) FROM memory_items m
             LEFT JOIN memory_embeddings e ON e.memory_id = m.id
             WHERE m.namespace = ?1 AND m.status = 'active' AND e.memory_id IS NULL",
        )
        .unwrap_or(0);
        Ok(EngineStats {
            events,
            memories,
            candidates: self.candidate_counts()?,
            entities,
            pages_ready,
            episodes,
            digests,
            archived,
            manual,
            embedded,
            pending_embedding,
        })
    }
}

/// Is this message worth keeping as evidence?
///
/// Mirrors the capture policy of every memory system worth using: drop noise
/// ("ok", "继续"), keep anything with content. Twelve characters is the same
/// line other implementations draw, and it is a floor, not a judgement.
fn keeps_evidence(content: &str) -> bool {
    content.chars().count() >= 12
}

fn confidence_weight(level: &str) -> f64 {
    match level {
        "high" => 0.9,
        "low" => 0.3,
        _ => 0.6,
    }
}

fn importance_weight(level: &str) -> i64 {
    match level {
        "high" => 5,
        "low" => 1,
        _ => 3,
    }
}

/// Paraphrase detection thresholds.
///
/// Measured on real pairs: a re-said preference scored 0.65 ("先给结论" vs
/// "先给出结论…并且不要铺垫"), an unrelated pair of the same shape scored 0.57.
/// 0.62 sits between them; short strings are excluded entirely because at that
/// length bigrams over-fit.
const PARAPHRASE_THRESHOLD: f64 = 0.62;
const PARAPHRASE_MIN_CHARS: usize = 14;
const PARAPHRASE_SCAN_LIMIT: usize = 500;

/// Lowercase and drop everything that is not a letter or a digit, so
/// punctuation and spacing cannot make two identical statements look different.
pub(crate) fn normalize_for_similarity(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// Sørensen–Dice over character bigrams (multiset, so repeats count).
fn dice_similarity(left: &str, right: &str) -> f64 {
    let left_counts = bigram_counts(left);
    let right_counts = bigram_counts(right);
    let total: usize = left_counts.values().sum::<usize>() + right_counts.values().sum::<usize>();
    if total == 0 {
        return 0.0;
    }
    let mut common = 0usize;
    for (gram, count) in &left_counts {
        if let Some(other) = right_counts.get(gram) {
            common += (*count).min(*other);
        }
    }
    2.0 * common as f64 / total as f64
}

fn bigram_counts(text: &str) -> std::collections::HashMap<(char, char), usize> {
    let chars: Vec<char> = text.chars().collect();
    let mut counts = std::collections::HashMap::new();
    for pair in chars.windows(2) {
        *counts.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    counts
}

/// Negation tokens. Kept to the forms that actually flip a sentence, in both
/// languages, because a false positive here parks an innocent fact for review
/// and a false negative silently merges "must" into "must not".
const NEGATION_TOKENS: &[&str] = &[
    "不", "没", "别", "勿", "未", "无需", "禁止", "not", "never", "dont", "don't", "won't",
    "wont", "avoid", "no ",
];

/// Function words that appear in almost every sentence. They must not count
/// towards "these two are about the same thing", or every pair overlaps.
const FUNCTION_CHARS: &str = "的了是在和我你他她它么什与就都而及或个这那";

fn carries_negation(text: &str) -> bool {
    let lower = text.to_lowercase();
    NEGATION_TOKENS.iter().any(|token| lower.contains(token))
}

/// The characters that carry meaning, as a set.
pub(crate) fn meaningful_chars(text: &str) -> std::collections::HashSet<char> {
    normalize_for_similarity(text)
        .chars()
        .filter(|ch| !FUNCTION_CHARS.contains(*ch))
        .collect()
}

/// Do two assertions talk about the same thing at all?
///
/// Three shared meaningful characters is the line other implementations use.
/// It is coarse on purpose: this only decides whether a polarity difference is
/// worth a human's attention, not whether two facts are equivalent.
fn shares_meaningful_overlap(left: &str, right: &str) -> bool {
    meaningful_chars(left)
        .intersection(&meaningful_chars(right))
        .count()
        >= 3
}

pub(crate) fn normalize_namespace(namespace: &str) -> String {
    let trimmed = namespace.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_store<T>(run: impl FnOnce(&MemoryStore<'_>) -> T) -> T {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        run(&MemoryStore::new(&state.memory, "agent_test"))
    }

    fn candidate(store: &MemoryStore<'_>, assertion: &str, quote: &str, confidence: &str, importance: &str, subject: Option<&str>) -> String {
        candidate_with_aliases(store, assertion, quote, confidence, importance, subject, &[])
    }

    fn candidate_with_aliases(
        store: &MemoryStore<'_>,
        assertion: &str,
        quote: &str,
        confidence: &str,
        importance: &str,
        subject: Option<&str>,
        aliases: &[String],
    ) -> String {
        store
            .add_candidate(
                Some("session-1"),
                Some("turn-1"),
                None,
                "fact",
                assertion,
                quote,
                subject,
                aliases,
                confidence,
                importance,
                "test",
                "v1",
                None,
            )
            .unwrap()
    }

    #[test]
    fn evidence_is_deduped_by_content() {
        with_store(|store| {
            let messages = vec![
                ("user".to_string(), "这个项目本地存储用 SQLite，不是 Postgres。".to_string()),
                ("assistant".to_string(), "收到".to_string()), // too short: noise
            ];
            assert_eq!(store.record_events(Some("s1"), Some("t1"), &messages).unwrap(), 1);
            // Capturing the same turn again must not duplicate the evidence.
            assert_eq!(store.record_events(Some("s1"), Some("t1"), &messages).unwrap(), 0);
            assert_eq!(store.count_events().unwrap(), 1);
        });
    }

    #[test]
    fn promotion_promotes_merges_and_drops() {
        with_store(|store| {
            let promoted = candidate(store, "本地存储用 SQLite", "这个项目用 SQLite", "high", "high", Some("存储"));
            assert_eq!(store.promote(&promoted).unwrap(), PromotionOutcome::Promoted);

            // Same assertion again: merge, never a second row.
            // Same fact in a different turn: promotion must merge, not duplicate.
            let duplicate = store
                .add_candidate(Some("session-1"), Some("turn-2"), None, "fact", "本地存储用 SQLite", "这个项目用 SQLite", Some("存储"), &[], "high", "high", "test", "v1", None)
                .unwrap();
            assert_eq!(store.promote(&duplicate).unwrap(), PromotionOutcome::Merged);

            // Chit-chat noise.
            let noise = candidate(store, "嗯嗯好的", "嗯嗯好的", "low", "low", None);
            assert_eq!(store.promote(&noise).unwrap(), PromotionOutcome::Dropped);

            // Same subject, another fact: promoted. An entity holds many facts;
            // parking every second one would cap it at a single atom.
            let sibling = candidate(store, "本地存储也做了 WAL", "开了 WAL", "medium", "medium", Some("存储"));
            assert_eq!(store.promote(&sibling).unwrap(), PromotionOutcome::Promoted);

            // Opposite polarity about the same thing: a person has to decide.
            let conflict = candidate(store, "本地存储不要用 SQLite", "别用 SQLite", "high", "high", Some("存储"));
            assert_eq!(store.promote(&conflict).unwrap(), PromotionOutcome::NeedsReview);

            let counts = store.candidate_counts().unwrap();
            assert_eq!(counts.promoted, 2);
            assert_eq!(counts.merged, 1);
            assert_eq!(counts.dropped, 1);
            assert_eq!(counts.needs_review, 1);
        });
    }

    #[test]
    fn recall_finds_chinese_content_and_scores_it() {
        with_store(|store| {
            let id = candidate(store, "本地存储用 SQLite 而不是 Postgres", "原话", "high", "high", None);
            store.promote(&id).unwrap();
            let id2 = candidate(store, "用户偏好简洁回答", "原话", "medium", "medium", None);
            store.promote(&id2).unwrap();

            // Han run: proves index and query go through the same segmentation.
            let hits = store.recall("本地存储", 5).unwrap();
            assert_eq!(hits.len(), 1, "hits: {hits:?}");
            assert!(hits[0].content.contains("SQLite"));
            assert!(hits[0].score > 0.0);
            assert_eq!(store.render(&hits), "- 本地存储用 SQLite 而不是 Postgres");

            // A query that matches nothing stays empty rather than erroring.
            assert!(store.recall("完全无关的词", 5).unwrap().is_empty());
        });
    }

    #[test]
    fn export_import_round_trip_is_idempotent() {
        with_store(|store| {
            let id = candidate(store, "本地存储用 SQLite", "这个项目用 SQLite", "high", "high", Some("存储"));
            store.promote(&id).unwrap();
            let export = store.export().unwrap();
            assert_eq!(export.version, EXPORT_FORMAT_VERSION);
            assert_eq!(export.memories.len(), 1);
            assert_eq!(export.memories[0].verbatim_quote, "这个项目用 SQLite");

            // Importing the same file twice must not double the memories. The
            // report counts candidates too, so the invariant is asserted on the
            // memories themselves rather than on one number.
            let before = store.export().unwrap().memories.len();
            let _ = store.import(&export).unwrap();
            assert_eq!(store.export().unwrap().memories.len(), before);
        });
        // A fresh namespace accepts the same file wholesale.
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        let source = MemoryStore::new(&state.memory, "agent_source");
        let id = candidate(&source, "本地存储用 SQLite", "这个项目用 SQLite", "high", "high", Some("存储"));
        source.promote(&id).unwrap();
        let export = source.export().unwrap();

        let target = MemoryStore::new(&state.memory, "agent_target");
        let report = target.import(&export).unwrap();
        assert!(report.inserted >= 1, "import report: {report:?}");
        assert_eq!(target.export().unwrap().memories.len(), 1);
        let hits = target.recall("本地存储", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(target.import(&export).unwrap().inserted, 0);
    }

    #[test]
    fn import_tolerates_a_sparse_file() {
        // A file from an older build: only the fields that must exist.
        let export: MemoryExport = serde_json::from_value(serde_json::json!({
            "version": 1,
            "namespace": "agent_legacy",
            "exportedAt": 0,
            "memories": [{
                "id": "",
                "content": "旧版本导出的记忆",
                "confidence": 0.8,
                "importance": 4,
                "status": "active",
                "createdAt": 0
            }]
        }))
        .unwrap();
        with_store(|store| {
            let report = store.import(&export).unwrap();
            assert_eq!(report.inserted, 1);
            assert_eq!(report.rejected, 0);
        });
    }

    #[test]
    fn a_person_can_promote_what_the_rules_refused_to_decide() {
        with_store(|store| {
            let first = candidate(
                store,
                "项目数据库用 SQLite",
                "这个项目用 SQLite",
                "high",
                "high",
                Some("数据库"),
            );
            assert_eq!(store.promote(&first).unwrap(), PromotionOutcome::Promoted);

            // Same subject, different content: the rules cannot pick a winner,
            // so the candidate waits for a person.
            let second = candidate(
                store,
                "项目数据库改用 MySQL 而不是 SQLite",
                "我们换成 MySQL 了",
                "high",
                "high",
                Some("数据库"),
            );
            assert_eq!(store.promote(&second).unwrap(), PromotionOutcome::NeedsReview);

            // Clicking 采信 has to land. Running the rules again here would park
            // it right back and the button would look broken.
            assert_eq!(store.force_promote(&second).unwrap(), PromotionOutcome::Promoted);

            let active = store.list_memories(None, Some("active"), 10, 0).unwrap();
            assert_eq!(active.len(), 1);
            assert!(active[0].content.contains("MySQL"), "got {active:?}");
            // The old claim is superseded, not deleted: history stays readable.
            let everything = store.list_memories(None, None, 10, 0).unwrap();
            assert_eq!(everything.len(), 2);
            assert_eq!(
                everything.iter().filter(|row| row.status == "superseded").count(),
                1
            );
            // And recall follows: one hit, the newer sentence.
            let hits = store.recall("SQLite", 5).unwrap();
            assert_eq!(hits.len(), 1, "hits: {hits:?}");
            assert!(hits[0].content.contains("MySQL"));
        });
    }

    #[test]
    fn promotion_builds_the_entity_and_marks_its_page_dirty() {
        with_store(|store| {
            let first = candidate(
                store,
                "用户偏好回复时先给结论",
                "先给结论",
                "high",
                "high",
                Some("回复风格"),
            );
            store.promote(&first).unwrap();
            let second = candidate(
                store,
                "用户不喜欢铺垫",
                "别铺垫",
                "high",
                "medium",
                Some("回复风格"),
            );
            store.promote(&second).unwrap();

            let entities = store.list_entities(10).unwrap();
            assert_eq!(entities.len(), 1, "one subject is one entity: {entities:?}");
            assert_eq!(entities[0].canonical_name, "回复风格");
            assert_eq!(entities[0].atom_count, 2);
            // Never summarised, so the page is dirty — "no summary" and "stale
            // summary" are both "do not trust me".
            assert!(entities[0].page_dirty);
            assert!(entities[0].headline.is_empty());
        });
    }

    #[test]
    fn an_alias_resolves_to_the_entity_that_already_owns_it() {
        with_store(|store| {
            let first = candidate(
                store,
                "项目后端用 Rust 写",
                "后端是 Rust",
                "high",
                "high",
                Some("技术栈"),
            );
            store.promote(&first).unwrap();
            let entity_id = store.list_entities(10).unwrap()[0].id.clone();

            // Same thing, different name — the alias table has to catch it, or
            // every synonym becomes its own page with one atom on it.
            let aliased = candidate_with_aliases(
                store,
                "项目后端也用了 tokio 运行时",
                "用了 tokio",
                "high",
                "medium",
                Some("后端技术栈"),
                &["技术栈".to_string()],
            );
            store.promote(&aliased).unwrap();

            let entities = store.list_entities(10).unwrap();
            assert_eq!(entities.len(), 1, "alias must not fork the entity: {entities:?}");
            assert_eq!(entities[0].id, entity_id);
            assert_eq!(entities[0].atom_count, 2);
            assert!(entities[0].aliases.iter().any(|alias| alias == "技术栈"));
        });
    }

    #[test]
    fn a_dirty_page_is_not_recallable_until_it_is_written() {
        with_store(|store| {
            let id = candidate(
                store,
                "用户偏好回复时先给结论",
                "先给结论",
                "high",
                "high",
                Some("回复风格"),
            );
            store.promote(&id).unwrap();
            let entity_id = store.list_entities(10).unwrap()[0].id.clone();

            // Dirty: the summary does not exist yet, so nothing may be recalled.
            assert!(store.recall_pages("回复风格", 5).unwrap().is_empty());
            assert_eq!(store.dirty_pages(10).unwrap().len(), 1);

            assert!(store
                .write_page(
                    &entity_id,
                    "用户要求先给结论",
                    "用户偏好先给结论，再展开细节。",
                    &["回复".to_string()],
                )
                .unwrap());

            let pages = store.recall_pages("先给结论", 5).unwrap();
            assert_eq!(pages.len(), 1, "pages: {pages:?}");
            assert_eq!(pages[0].canonical_name, "回复风格");
            assert_eq!(pages[0].headline, "用户要求先给结论");
            // Clean now, so the worker stops picking it up.
            assert!(store.dirty_pages(10).unwrap().is_empty());

            // A new atom makes it dirty again: the summary no longer matches.
            let more = candidate(store, "用户也不要客套话", "别客套", "high", "medium", Some("回复风格"));
            store.promote(&more).unwrap();
            assert_eq!(store.dirty_pages(10).unwrap().len(), 1);
            assert!(store.recall_pages("先给结论", 5).unwrap().is_empty());
        });
    }

    #[test]
    fn a_page_that_keeps_failing_leaves_the_queue() {
        with_store(|store| {
            let id = candidate(store, "事实一", "原话一", "high", "high", Some("主题"));
            store.promote(&id).unwrap();
            let entity_id = store.list_entities(10).unwrap()[0].id.clone();

            // The old summary survives a failure; only the counter moves.
            store.write_page(&entity_id, "标题", "摘要", &[]).unwrap();
            let more = candidate(store, "事实二", "原话二", "high", "medium", Some("主题"));
            store.promote(&more).unwrap();

            for attempt in 1..=MAX_PAGE_REGEN_ATTEMPTS {
                assert_eq!(
                    store.dirty_pages(10).unwrap().len(),
                    1,
                    "still worth a retry at attempt {attempt}"
                );
                store.fail_page(&entity_id).unwrap();
            }
            // Past the cap it is a broken input, not bad luck: keep spending the
            // worker's budget on it and nothing else ever gets summarised.
            assert!(store.dirty_pages(10).unwrap().is_empty());
            let page = store.entity_page(&entity_id).unwrap().unwrap();
            assert_eq!(page.regen_attempt_count, MAX_PAGE_REGEN_ATTEMPTS);
            assert_eq!(page.summary_markdown, "摘要");
        });
    }

    #[test]
    fn export_carries_entities_and_pages_across_namespaces() {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open_split(
            &directory.path().join("runtime.sqlite"),
            &directory.path().join("memory.sqlite"),
        )
        .unwrap();
        let source = MemoryStore::new(&state.memory, "agent_source");
        let id = candidate(&source, "本地存储用 SQLite", "用 SQLite", "high", "high", Some("存储"));
        source.promote(&id).unwrap();
        let entity_id = source.list_entities(10).unwrap()[0].id.clone();
        source
            .write_page(&entity_id, "项目用 SQLite", "项目本地存储选的是 SQLite。", &["存储".to_string()])
            .unwrap();

        let export = source.export().unwrap();
        assert_eq!(export.entities.len(), 1);
        assert_eq!(export.entities[0].summary_markdown, "项目本地存储选的是 SQLite。");

        let target = MemoryStore::new(&state.memory, "agent_target");
        target.import(&export).unwrap();
        let entities = target.list_entities(10).unwrap();
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].canonical_name, "存储");
        assert_eq!(entities[0].atom_count, 1);
        // The page came across already generated, not as a dirty stub.
        assert!(!entities[0].page_dirty);
        let pages = target.recall_pages("SQLite", 5).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].headline, "项目用 SQLite");
    }

    #[test]
    fn memories_written_before_entities_existed_are_filed_on_demand() {
        with_store(|store| {
            // A row as the previous schema version left it: filed under a
            // subject, but with no `entity_id`.
            store
                .connection
                .execute(
                    "INSERT INTO memory_items
                       (id, namespace, scope_type, scope_id, memory_type, canonical_key, content,
                        normalized_content, confidence, importance, status, sensitivity,
                        content_hash, created_at, updated_at)
                     VALUES ('mem-legacy', 'agent_test', 'agent', 'agent_test', 'fact', '旧主题',
                             '用户偏好 Vim 键位', '用户偏好 Vim 键位', 0.9, 4, 'active', 'normal',
                             'hash-legacy', 1, 1)",
                    [],
                )
                .unwrap();

            // Nothing shows up until the backfill runs — which is exactly the
            // "topics are empty but memories are not" state this exists to fix.
            assert_eq!(store.list_entities(10).unwrap().len(), 0);
            assert_eq!(store.backfill_entities().unwrap(), 1);

            let entities = store.list_entities(10).unwrap();
            assert_eq!(entities.len(), 1);
            assert_eq!(entities[0].canonical_name, "旧主题");
            assert_eq!(entities[0].atom_count, 1);
            assert!(entities[0].page_dirty);
            // Idempotent: a second call has nothing left to file.
            assert_eq!(store.backfill_entities().unwrap(), 0);
        });
    }

    #[test]
    fn the_version_chain_is_explicit() {
        with_store(|store| {
            let old = store
                .add_manual_item("本地存储用 SQLite", Some("存储"), 4)
                .unwrap();
            let newer = store
                .add_manual_item("本地存储改用 Postgres", Some("存储"), 4)
                .unwrap();
            assert_eq!(store.recall("SQLite", 5).unwrap().len(), 1);

            // The replacement points back at what it replaced; the old row keeps
            // its text but leaves recall.
            assert!(store.supersede(&old, &newer).unwrap());
            assert!(store.recall("SQLite", 5).unwrap().is_empty());
            let pointer: Option<String> = store
                .connection
                .query_row(
                    "SELECT supersedes_id FROM memory_items WHERE id = ?1",
                    params![newer],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(pointer.as_deref(), Some(old.as_str()));
            // Superseding twice is a no-op, not an error.
            assert!(!store.supersede(&old, &newer).unwrap());
        });
    }

    #[test]
    fn deprecating_keeps_the_row_and_drops_it_from_recall() {
        with_store(|store| {
            let id = store.add_manual_item("这条后来发现是错的", None, 3).unwrap();
            assert_eq!(store.recall("后来发现", 5).unwrap().len(), 1);
            assert!(store.deprecate(&id, "记错了").unwrap());
            assert!(store.recall("后来发现", 5).unwrap().is_empty());
            let status: String = store
                .connection
                .query_row(
                    "SELECT status FROM memory_items WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(status, "deprecated", "the row stays, only recall changes");
        });
    }

    #[test]
    fn replacing_content_keeps_the_old_text_in_history() {
        with_store(|store| {
            let id = store.add_manual_item("提交署名用甲方", None, 4).unwrap();
            assert!(store.replace_content(&id, "提交署名用示例作者").unwrap());
            // Same id, new text, searchable under the new wording only.
            assert_eq!(store.recall("示例作者", 5).unwrap().len(), 1);
            assert!(store.recall("甲方", 5).unwrap().is_empty());

            let versions = store.versions(&id).unwrap();
            assert_eq!(versions.len(), 1);
            assert_eq!(versions[0].content, "提交署名用甲方");
            assert_eq!(versions[0].change_type, "replace");

            // A no-op replace writes no history.
            assert!(!store.replace_content(&id, "提交署名用示例作者").unwrap());
            assert_eq!(store.versions(&id).unwrap().len(), 1);
        });
    }

    #[test]
    fn fts_terms_or_the_words_and_drop_noise() {        // `5.1` must survive as one term rather than becoming `5` and `1`.
        assert_eq!(fts_terms("PowerShell 5.1，命令"), vec!["PowerShell", "51", "命", "令"]);
        // Pure punctuation yields no expression at all, which recall treats as
        // "no query" instead of handing SQLite an empty MATCH.
        assert!(fts_terms("，。！？").is_empty());
        // Single latin characters match everything and are dropped; a single
        // Han character is a real token in this index.
        assert_eq!(fts_terms("a 好"), vec!["好"]);
        assert_eq!(fts_match("好 a"), "\"好\"");

        // Function words are the one exception. "的" shows up in nearly every
        // Chinese sentence, so keeping it means every memory matches and the
        // search box quietly returns the whole table in insertion order.
        assert!(fts_terms("的 了 是 和").is_empty());
        assert_eq!(
            fts_terms("完全无关的量子物理"),
            vec!["完", "全", "无", "关", "量", "子", "物", "理"]
        );
    }

    #[test]
    fn recall_matches_a_question_that_only_shares_a_word() {
        // The bug this pins: recall used a quoted *phrase*, so a sentence that
        // was not literally stored returned nothing — three relevant memories
        // sat in the table while the prompt got no context at all.
        with_store(|store| {
            let id = candidate(
                store,
                "用户使用 Windows 和 PowerShell 5.1",
                "我这边是 Windows + PowerShell",
                "high",
                "high",
                Some("命令环境"),
            );
            store.promote(&id).unwrap();
            let hits = store.recall("那我这条命令该怎么写在 powershell 里？", 5).unwrap();
            assert_eq!(hits.len(), 1, "hits: {hits:?}");
        });
    }

    #[test]
    fn promotion_absorbs_a_rephrase_instead_of_storing_it_twice() {
        with_store(|store| {
            let first = candidate(
                store,
                "用户偏好回复时先给结论，再展开细节，不要铺垫。",
                "以后跟我说话请先给结论",
                "high",
                "high",
                Some("回复风格"),
            );
            assert_eq!(store.promote(&first).unwrap(), PromotionOutcome::Promoted);

            // Said again, paraphrased, and filed under a different subject: the
            // hash differs, the subject differs, so only similarity can catch
            // it. Before this rule the second one either duplicated the memory
            // or — worse — was parked in `needs_review` as a contradiction.
            let second = candidate(
                store,
                "用户偏好先给出结论，再展开细节，并且不要铺垫。",
                "先给结论再展开",
                "high",
                "high",
                Some("回复结构"),
            );
            assert_eq!(store.promote(&second).unwrap(), PromotionOutcome::Merged);
            let exported = store.export().unwrap();
            assert_eq!(exported.memories.len(), 1, "a rephrase is not a new fact");
            assert_eq!(store.candidate_counts().unwrap().merged, 1);

            // The newer wording wins, and the index follows the row.
            let hits = store.recall("不要铺垫", 5).unwrap();
            assert_eq!(hits.len(), 1);
            assert!(hits[0].content.contains("并且不要铺垫"), "got {hits:?}");

            // A genuinely different fact of the same shape is untouched.
            let other = candidate(store, "用户偏好中文回答技术问题", "中文就行", "high", "high", None);
            assert_eq!(store.promote(&other).unwrap(), PromotionOutcome::Promoted);
            assert_eq!(store.export().unwrap().memories.len(), 2);
        });
    }
}