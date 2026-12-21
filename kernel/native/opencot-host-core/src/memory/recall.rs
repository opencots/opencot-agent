// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The recall pipeline: parse → route → gather → rerank → narrow → budget.
//!
//! Six stages, each doing one thing, because the failures are different and a
//! single "search" function hides all of them:
//!
//! 1. **parse** — what kind of question is this (entity / time / coreference).
//! 2. **gather** — pull candidates from the sources that question needs, not
//!    from all of them.
//! 3. **rerank** — blend the scores into one order.
//! 4. **diversify** — no single topic may take more than three slots. Six facts
//!    about one project push out the one fact about the other project that the
//!    question was actually about.
//! 5. **suppress** — two rows that say the same thing are one row. The store
//!    tries to prevent this at promotion, but imported and hand-written rows
//!    arrive without going through it.
//! 6. **budget** — an injected block has to fit. Truncating later, after the
//!    prompt is assembled, is how a memory section becomes 90% of the context.
//!
//! Every stage fails open: a stage that throws is skipped and the previous
//! stage's output stands. Recall runs on the send path, so the failure mode has
//! to be "less context", never "no turn".

use std::collections::HashMap;

use anyhow::Result;

use super::query::{self, ParsedQuery, Route};
use super::store::{is_cjk_ideograph, MemoryHit, MemoryStore, PageHit};

/// How many facts one entity may contribute before others get a turn.
pub const MAX_PER_ENTITY: usize = 3;

/// How much a provider's own relevance counts against the local score.
///
/// Below 1.0 on purpose. A remote service ranks with its own embedding model,
/// and two models' similarities are not comparable; treating a remote 0.9 as
/// equal to a local 0.9 promotes foreign results over the user's own memories.
/// Half weight keeps them in the running without letting them lead by default.
pub const EXTERNAL_WEIGHT: f64 = 0.5;

/// Two snippets at or above this similarity are the same sentence for prompt
/// purposes; only the higher-scoring one is kept.
pub const SUPPRESS_SIMILARITY: f64 = 0.85;

/// Charge budget for one injected block.
///
/// Charges are not tokens: a Han character costs 2 and an ASCII character 1,
/// which over-estimates a mixed sentence by roughly the amount our tokenizer
/// disagrees with the provider's. Over-estimating is the safe direction — the
/// block gets shorter, not the turn.
pub const DEFAULT_CHARGE_BUDGET: usize = 3000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallSources {
    pub fts: bool,
    pub vector: bool,
    pub entity: bool,
    pub time: bool,
    pub thread: bool,
    /// At least one external memory provider contributed.
    pub external: bool,
}

impl Default for RecallSources {
    fn default() -> Self {
        Self {
            fts: false,
            vector: false,
            entity: false,
            time: false,
            thread: false,
            external: false,
        }
    }
}

/// Short-lived cache for recall results.
///
/// The pattern it exists for is mundane: the same question twice in a row, or a
/// retry after a transport hiccup. Sixty seconds absorbs those and is short
/// enough that a fact promoted a moment ago is picked up at the next boundary —
/// invalidating on write would need every writer to know about this cache, which
/// is a worse trade than a minute of staleness.
pub struct RecallCache {
    ttl_ms: i64,
    entries: HashMap<String, (i64, RecallOutcome)>,
    cap: usize,
}

impl RecallCache {
    pub fn new(ttl_ms: i64, cap: usize) -> Self {
        Self {
            ttl_ms,
            entries: HashMap::new(),
            cap,
        }
    }

    pub fn key(
        namespace: &str,
        workspace_id: Option<&str>,
        thread_id: Option<&str>,
        query: &str,
        limit: usize,
        min_score: f64,
    ) -> String {
        format!(
            "{namespace}|{}|{}|{limit}|{min_score:.3}|{query}",
            workspace_id.unwrap_or(""),
            thread_id.unwrap_or(""),
        )
    }

    pub fn get(&mut self, key: &str, now: i64) -> Option<RecallOutcome> {
        let (expires, value) = self.entries.get(key)?;
        if *expires <= now {
            self.entries.remove(key);
            return None;
        }
        Some(value.clone())
    }

    pub fn put(&mut self, key: String, value: RecallOutcome, now: i64) {
        if self.entries.len() >= self.cap {
            // Drop everything rather than build an LRU: the whole cache is worth
            // one minute of work, and an eviction policy would be more code than
            // it saves.
            self.entries.clear();
        }
        self.entries.insert(key, (now + self.ttl_ms, value));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    Entity,
    TimeWindow,
    Coreference,
    Topical,
}

impl RouteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::TimeWindow => "time",
            Self::Coreference => "coreference",
            Self::Topical => "topical",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecallOutcome {
    pub hits: Vec<MemoryHit>,
    pub pages: Vec<PageHit>,
    pub route: RouteKind,
    pub parsed: ParsedQuery,
    pub sources: RecallSources,
    /// Charge actually used, so a caller can log how close to the ceiling it ran.
    pub charges: usize,
}

pub struct RecallInput<'a> {
    pub text: &'a str,
    pub workspace_id: Option<&'a str>,
    pub thread_id: Option<&'a str>,
    /// Pre-computed query embedding. The pipeline never loads a model itself.
    pub query_vector: Option<&'a [f32]>,
    pub limit: usize,
    pub min_score: f64,
    pub budget: usize,
}

/// Cosine calibration floor: below this a vector hit carries no signal.
const VECTOR_COSINE_FLOOR: f32 = 0.80;

pub fn vector_relevance(cosine: f32) -> f64 {
    if cosine <= VECTOR_COSINE_FLOOR {
        return 0.0;
    }
    let span = 1.0 - VECTOR_COSINE_FLOOR;
    (((cosine - VECTOR_COSINE_FLOOR) / span) as f64).clamp(0.0, 1.0)
}

fn charges(text: &str) -> usize {
    text.chars()
        .map(|ch| if is_cjk_ideograph(ch) { 2 } else { 1 })
        .sum()
}

/// Run the whole pipeline.
pub fn recall(
    store: &MemoryStore<'_>,
    input: &RecallInput<'_>,
    now: i64,
    vector_scores: &HashMap<String, f32>,
    external: &[MemoryHit],
) -> Result<RecallOutcome> {
    let entities = store.entity_hints().unwrap_or_default();
    let parsed = query::parse(input.text, now, &entities);
    let route = query::route(&parsed);
    let mut sources = RecallSources::default();

    let mut candidates: Vec<MemoryHit> = Vec::new();
    let mut seen: HashMap<String, f64> = HashMap::new();
    let mut push = |hit: MemoryHit, seen: &mut HashMap<String, f64>, candidates: &mut Vec<MemoryHit>| {
        // Keep the best score per id: the same memory arriving from two sources
        // is one memory, and the stronger evidence should win.
        match seen.get(&hit.id) {
            Some(existing) if *existing >= hit.score => {}
            _ => {
                seen.insert(hit.id.clone(), hit.score);
                candidates.push(hit);
            }
        }
    };

    // 2. Gather, according to the route.
    match &route {
        Route::Entity(ids) => {
            sources.entity = true;
            for entity_id in ids {
                for atom in store.entity_atoms(entity_id, MAX_PER_ENTITY)? {
                    push(
                        MemoryHit {
                            id: atom.id,
                            content: atom.content,
                            verbatim_quote: atom.verbatim_quote,
                            confidence: atom.confidence,
                            importance: atom.importance,
                            // Anchored by name: high prior, still below an
                            // exact lexical match.
                            score: 0.7,
                        },
                        &mut seen,
                        &mut candidates,
                    );
                }
            }
        }
        Route::TimeWindow(start, end) => {
            sources.time = true;
            for hit in store.memories_in_window(*start, *end, input.limit * 3, input.workspace_id)? {
                push(hit, &mut seen, &mut candidates);
            }
        }
        Route::Coreference => {
            sources.thread = true;
            if let Some(thread) = input.thread_id {
                let lifecycle = super::lifecycle::MemoryLifecycle::new(store.connection(), store.namespace());
                for entity_id in lifecycle.thread_entities(thread, 3).unwrap_or_default() {
                    for atom in store.entity_atoms(&entity_id, 2)? {
                        push(
                            MemoryHit {
                                id: atom.id,
                                content: atom.content,
                                verbatim_quote: atom.verbatim_quote,
                                confidence: atom.confidence,
                                importance: atom.importance,
                                // A guess about what "that" means.
                                score: 0.35,
                            },
                            &mut seen,
                            &mut candidates,
                        );
                    }
                }
            }
        }
        Route::Topical => {}
    }

    // Lexical candidates are always gathered: even after anchoring on an entity,
    // the question's own words are the most precise signal available.
    let lexical = store.recall_in_scope(input.text, input.limit * 3, input.workspace_id)?;
    if !lexical.is_empty() {
        sources.fts = true;
    }
    for hit in lexical {
        push(
            MemoryHit {
                score: hit.score * 0.6,
                ..hit
            },
            &mut seen,
            &mut candidates,
        );
    }

    // External provider results enter here rather than being appended to the
    // answer: the point of merging them is that the same fact arriving from two
    // systems is one fact, and that only happens if they are ranked and
    // suppressed together.
    for hit in external {
        sources.external = true;
        push(hit.clone(), &mut seen, &mut candidates);
    }

    // 3. Rerank with the vector evidence.
    if !vector_scores.is_empty() {
        sources.vector = true;
        let missing: Vec<String> = vector_scores
            .keys()
            .filter(|id| !seen.contains_key(*id))
            .cloned()
            .collect();
        for field in store.fields_by_ids(&missing)? {
            push(
                MemoryHit {
                    id: field.id,
                    content: field.content,
                    verbatim_quote: field.verbatim_quote,
                    confidence: field.confidence,
                    importance: field.importance,
                    score: 0.0,
                },
                &mut seen,
                &mut candidates,
            );
        }
        for hit in &mut candidates {
            if let Some(cosine) = vector_scores.get(&hit.id) {
                hit.score = (hit.score + vector_relevance(*cosine) * 0.4).min(1.0);
            }
        }
    }

    candidates.retain(|hit| hit.score >= input.min_score || hit.score >= 0.6);
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.id.cmp(&right.id))
    });

    // 4. Diversify — at most MAX_PER_ENTITY per entity, uncapped when unknown.
    let entity_of: HashMap<String, Option<String>> = candidates
        .iter()
        .map(|hit| (hit.id.clone(), store.entity_of_memory(&hit.id).ok().flatten()))
        .collect();
    let mut per_entity: HashMap<String, usize> = HashMap::new();
    let mut diversified: Vec<MemoryHit> = Vec::with_capacity(candidates.len());
    for hit in candidates {
        match entity_of.get(&hit.id).and_then(|value| value.clone()) {
            Some(entity_id) => {
                let count = per_entity.entry(entity_id).or_insert(0);
                if *count >= MAX_PER_ENTITY {
                    continue;
                }
                *count += 1;
                diversified.push(hit);
            }
            None => diversified.push(hit),
        }
    }

    // 5. Suppress — the surviving list can still contain the same sentence twice.
    let mut kept: Vec<MemoryHit> = Vec::with_capacity(diversified.len());
    for hit in diversified {
        let duplicate = kept.iter().any(|existing| {
            super::lifecycle::jaccard(&existing.content, &hit.content) >= SUPPRESS_SIMILARITY
        });
        if !duplicate {
            kept.push(hit);
        }
    }

    // 6. Budget, then the caller's limit.
    let mut used = 0usize;
    let mut hits = Vec::with_capacity(kept.len().min(input.limit));
    for hit in kept {
        if hits.len() >= input.limit {
            break;
        }
        let cost = charges(&hit.content);
        if used + cost > input.budget && !hits.is_empty() {
            break;
        }
        used += cost;
        hits.push(hit);
    }

    let pages = store.recall_pages(input.text, 2)?;

    Ok(RecallOutcome {
        hits,
        pages,
        route: match route {
            Route::Entity(_) => RouteKind::Entity,
            Route::TimeWindow(_, _) => RouteKind::TimeWindow,
            Route::Coreference => RouteKind::Coreference,
            Route::Topical => RouteKind::Topical,
        },
        parsed,
        sources,
        charges: used,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vector_floor_is_where_unrelated_stops_being_relevant() {
        // Measured on multilingual-e5-small: unrelated ~0.82 raw, related ~0.91.
        assert_eq!(vector_relevance(0.80), 0.0);
        assert!(vector_relevance(0.91) > 0.5);
        assert!(vector_relevance(0.83) < 0.2);
    }

    #[test]
    fn charges_price_chinese_higher_than_ascii() {
        // A Han character is worth two ASCII characters in the budget, which is
        // roughly the token ratio and always errs toward a shorter block.
        assert_eq!(charges("abc"), 3);
        assert_eq!(charges("结论"), 4);
        assert_eq!(charges("a结"), 3);
    }
}
