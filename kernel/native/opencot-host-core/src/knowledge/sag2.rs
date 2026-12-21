// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! SAG2 retrieval over the knowledge base.
//!
//! Algorithm adapted from Zleap-AI/SAG-Wiki (MIT, Copyright (c) 2026 sag
//! contributors): local BM25 candidate pool, shared-context evidence scoring,
//! term activation from judged seeds, per-term BM25 expansion interleaved rank
//! by rank, and a final rescoring round. The index here lives in
//! `knowledge.sqlite`; no embedding or offline LLM extraction is involved.

use super::store::{self, KnowledgeCandidate, KnowledgeSettings};
use super::text;
use anyhow::Result;
use opencot_llm_rs::decision::{DecisionConfig, DecisionQuestion};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Process-memory decision key pushed by the desktop when settings are loaded
/// or saved. Never persisted in `knowledge.sqlite`; headless uses the env var.
fn runtime_key_slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub fn set_runtime_key(key: Option<String>) {
    if let Ok(mut slot) = runtime_key_slot().lock() {
        *slot = key.filter(|value| !value.trim().is_empty());
    }
}

fn runtime_key() -> Option<String> {
    runtime_key_slot().lock().ok().and_then(|slot| slot.clone())
}

const EVIDENCE_SCORE_NOTE: &str = "Scores are tentative judgments of each passage's relevance to this original question in the previous scoring round. Ground entity identities and factual relations in the quoted passages. Reassess earlier judgments when the facts require it.";
const FINAL_ROUND_INCOMING_CAP: usize = 20;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub original_query: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    /// Session whose `knowledge_session_refs` constrain the search. When the
    /// session has at least one referenced source, both an empty `source_ids`
    /// and any wider caller-supplied list are narrowed to those refs.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub max_hops: Option<u8>,
    #[serde(default)]
    pub candidate_k: Option<usize>,
    #[serde(default)]
    pub seed_k: Option<usize>,
    #[serde(default)]
    pub expansion_terms: Option<usize>,
    #[serde(default)]
    pub decision: Option<DecisionConfig>,
    /// Convenience alias for `decision.apiKey` so callers can pass the
    /// credential separately from the non-secret settings.
    #[serde(default)]
    pub api_key: Option<String>,
}

fn default_limit() -> usize {
    10
}

#[derive(Debug, Clone)]
struct ScoredCandidate {
    candidate: KnowledgeCandidate,
    jev_score: f64,
    fusion_score: f64,
    previous_score: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TermInfo {
    term: String,
    score: f64,
    unweighted_score: f64,
    seed_weight: f64,
    seed_jev_score: f64,
    term_frequency: usize,
    document_frequency: usize,
    query_context_score: f64,
    seed_document_id: String,
    kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceScope {
    /// No session references and no explicit caller filter: all ready sources.
    Unrestricted,
    /// Only these source ids may be searched; an empty list means no hits.
    Restricted(Vec<String>),
}

fn dedupe_sources(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Resolve the effective source scope for one search.
///
/// A session that references knowledge sources narrows every search to those
/// sources: an empty caller list uses the refs, and a caller list is
/// intersected with them (never widened). A session with no refs keeps the
/// previous global / explicit-source behavior.
pub fn resolve_source_scope(
    conn: &Connection,
    session_id: Option<&str>,
    requested: &[String],
) -> Result<SourceScope> {
    let requested = dedupe_sources(requested);
    if let Some(session_id) = session_id.map(str::trim).filter(|value| !value.is_empty()) {
        let refs = store::session_ref_source_ids(conn, session_id)?;
        if !refs.is_empty() {
            if requested.is_empty() {
                return Ok(SourceScope::Restricted(refs));
            }
            let effective = requested
                .into_iter()
                .filter(|source_id| refs.iter().any(|candidate| candidate == source_id))
                .collect::<Vec<_>>();
            return Ok(SourceScope::Restricted(effective));
        }
    }
    if requested.is_empty() {
        Ok(SourceScope::Unrestricted)
    } else {
        Ok(SourceScope::Restricted(requested))
    }
}

fn open_db(db_path: &Path) -> Result<Connection, String> {
    store::open(db_path).map_err(|error| format!("knowledge database error: {error}"))
}

fn read_settings(db_path: &Path) -> Result<KnowledgeSettings, String> {
    let conn = open_db(db_path)?;
    store::get_settings(&conn).map_err(|error| format!("knowledge settings error: {error}"))
}

fn ranked(mut values: Vec<ScoredCandidate>) -> Vec<ScoredCandidate> {
    values.sort_by(|left, right| {
        right
            .jev_score
            .total_cmp(&left.jev_score)
            .then_with(|| right.fusion_score.total_cmp(&left.fusion_score))
            .then_with(|| left.candidate.id.cmp(&right.candidate.id))
    });
    values
}

fn dedup_candidates(values: Vec<ScoredCandidate>) -> Vec<ScoredCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in values.into_iter().rev() {
        if seen.insert(value.candidate.id) {
            out.push(value);
        }
    }
    out.reverse();
    out
}

fn fast_search(
    db_path: &Path,
    query: &str,
    limit: usize,
    source_ids: &[String],
) -> Result<Vec<KnowledgeCandidate>, String> {
    let conn = open_db(db_path)?;
    let expression = text::match_query(query);
    let mut hits =
        store::retrieve_fts(&conn, &expression, None, &HashSet::new(), source_ids, limit)
            .map_err(|error| format!("knowledge search failed: {error}"))?;
    for (index, hit) in hits.iter_mut().enumerate() {
        hit.score = 1.0 / (1.0 + index as f64);
    }
    Ok(hits)
}

fn fast_response(
    db_path: &Path,
    query: &str,
    limit: usize,
    source_ids: &[String],
    degraded: Option<String>,
    trace: Option<Value>,
) -> Result<Value, String> {
    let hits = fast_search(db_path, query, limit, source_ids)?;
    Ok(json!({
        "mode": "fast",
        "degraded": degraded,
        "hits": hits,
        "trace": trace.unwrap_or_else(|| json!({"engine": "bm25", "rounds": 0})),
    }))
}

fn build_decision_config(settings: &KnowledgeSettings, request: &SearchRequest) -> DecisionConfig {
    // A missing explicit decision block must inherit the stored auth mode; the
    // standalone DecisionConfig default is "bearer", so leave it empty here
    // until the stored settings have been layered in.
    let mut config = request.decision.clone().unwrap_or_else(|| DecisionConfig {
        auth_mode: String::new(),
        ..Default::default()
    });
    if config.url.trim().is_empty() {
        config.url = settings.decision_url.clone();
    }
    if config.model.trim().is_empty() {
        config.model = settings.decision_model.clone();
    }
    if config.auth_mode.trim().is_empty() {
        config.auth_mode = settings.decision_auth_mode.clone();
    }
    if let Some(key) = request
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        config.api_key = Some(key.to_string());
    }
    if config
        .api_key
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        config.api_key = runtime_key().or_else(|| {
            std::env::var("OPENCOT_KNOWLEDGE_DECISION_KEY")
                .ok()
                .filter(|key| !key.trim().is_empty())
        });
    }
    if config.timeout_ms == 0 {
        config.timeout_ms = 8_000;
    }
    config
}

fn expansion_terms(
    conn: &Connection,
    query: &str,
    seeds: &[ScoredCandidate],
    limit: usize,
    excluded: &HashSet<i64>,
    source_ids: &[String],
) -> Result<Vec<TermInfo>> {
    let original_tokens: HashSet<String> = text::index_tokens(query).into_iter().collect();
    let original_terms: HashSet<String> = text::query_terms(query).into_iter().collect();
    let total = store::total_chunks(conn, source_ids)? as f64;
    let mut frequencies: HashMap<String, usize> = HashMap::new();
    let frequency = |term: &str, cache: &mut HashMap<String, usize>| -> usize {
        if let Some(value) = cache.get(term) {
            return *value;
        }
        let value = store::frequency(conn, term, source_ids).unwrap_or(0);
        cache.insert(term.to_string(), value);
        value
    };
    let max_score = seeds.iter().map(|seed| seed.jev_score).fold(0.0, f64::max);
    let mut ranked_terms: HashMap<String, TermInfo> = HashMap::new();

    for seed in seeds {
        let sentences = text::sentences(&seed.candidate.content);
        let mut sentence_terms: Vec<(Vec<String>, Vec<String>)> = Vec::new();
        for sentence in &sentences {
            let words = text::seed_terms(sentence);
            sentence_terms.push((words.clone(), words));
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (_, words) in &sentence_terms {
            for word in words {
                *counts.entry(word.clone()).or_default() += 1;
            }
        }
        let mut context_scores: HashMap<String, f64> = HashMap::new();
        for (_, words) in &sentence_terms {
            let unique_words: HashSet<&String> = words.iter().collect();
            let mut context = 0.0_f64;
            for term in &original_terms {
                if unique_words.contains(term) {
                    let df = frequency(term, &mut frequencies);
                    context += (1.0 + (total - df as f64 + 0.5) / (df as f64 + 0.5)).ln();
                }
            }
            for word in words {
                let existing = context_scores.get(word).copied().unwrap_or(0.0);
                if context > existing {
                    context_scores.insert(word.clone(), context);
                }
            }
        }
        let weight = if max_score > 0.0 {
            0.5 + 0.5 * (seed.jev_score / max_score)
        } else {
            0.5
        };
        for (term, tf) in counts {
            let all_in_query = term
                .split_whitespace()
                .all(|token| original_tokens.contains(token));
            if all_in_query {
                continue;
            }
            let df = frequency(&term, &mut frequencies);
            if df == 0 {
                continue;
            }
            let context = context_scores.get(&term).copied().unwrap_or(0.0);
            let idf = (1.0 + (total - df as f64 + 0.5) / (df as f64 + 0.5)).ln();
            let unweighted = (1.0 + (tf as f64).ln()) * idf * (1.0 + context);
            let score = unweighted * weight;
            let replace = ranked_terms
                .get(&term)
                .map(|existing| score > existing.score)
                .unwrap_or(true);
            if replace {
                ranked_terms.insert(
                    term.clone(),
                    TermInfo {
                        kind: if term.contains(' ') && !term.chars().any(text::is_cjk) {
                            "name_phrase".to_string()
                        } else {
                            "word".to_string()
                        },
                        term,
                        score,
                        unweighted_score: unweighted,
                        seed_weight: weight,
                        seed_jev_score: seed.jev_score,
                        term_frequency: tf,
                        document_frequency: df,
                        query_context_score: context,
                        seed_document_id: seed.candidate.document_id.clone(),
                    },
                );
            }
        }
    }
    let mut terms: Vec<TermInfo> = ranked_terms.into_values().collect();
    terms.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.term.cmp(&right.term))
    });
    // A term that only occurs in already-visited passages cannot contribute a
    // new candidate; drop it before applying the limit so it does not crowd
    // out a usable bridge term with an equal score.
    let mut usable = Vec::with_capacity(limit);
    for term in terms {
        if usable.len() >= limit {
            break;
        }
        if store::has_unseen_match(conn, &term.term, excluded, source_ids).unwrap_or(true) {
            usable.push(term);
        }
    }
    Ok(usable)
}

fn retrieve_expansion(
    conn: &Connection,
    expression: &str,
    terms: &[TermInfo],
    excluded: &HashSet<i64>,
    source_ids: &[String],
    limit: usize,
) -> Result<Vec<KnowledgeCandidate>> {
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut lists = Vec::with_capacity(terms.len());
    // SAG2 ranks each term's list by BM25 over (all activated terms OR the
    // question), then requires the term itself. A next-hop passage may share
    // only the bridge term with its seed and no token with the question, so
    // the question expression must not be an additional requirement.
    let ranking = format!(
        "{} OR ({expression})",
        terms
            .iter()
            .map(|term| text::quote_phrase(&term.term))
            .collect::<Vec<_>>()
            .join(" OR ")
    );
    for term in terms {
        let hits = store::retrieve_fts(
            conn,
            &ranking,
            Some(&term.term),
            excluded,
            source_ids,
            limit,
        )?;
        lists.push(hits);
    }
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    for rank in 0..limit {
        for (index, list) in lists.iter().enumerate() {
            let Some(hit) = list.get(rank) else {
                continue;
            };
            if !seen.insert(hit.id) {
                continue;
            }
            let mut hit = hit.clone();
            hit.expansion_term = Some(terms[index].term.clone());
            hits.push(hit);
            if hits.len() == limit {
                return Ok(hits);
            }
        }
    }
    Ok(hits)
}

async fn deep_search(
    db_path: &Path,
    request: &SearchRequest,
    settings: &KnowledgeSettings,
) -> Result<Value, String> {
    let started = Instant::now();
    let query = request.query.trim();
    let original_query = request
        .original_query
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(query);
    let limit = request.limit.clamp(1, 50);
    let max_hops = request.max_hops.unwrap_or(settings.max_hops).min(2);
    let candidate_k = request
        .candidate_k
        .unwrap_or(settings.candidate_k)
        .clamp(5, 200);
    let seed_k = request.seed_k.unwrap_or(settings.seed_k).clamp(1, 50);
    let term_limit = request
        .expansion_terms
        .unwrap_or(settings.expansion_terms)
        .clamp(1, 100);
    let source_ids = &request.source_ids;

    let config = build_decision_config(settings, request);
    if let Err(reason) = config.validate() {
        return fast_response(
            db_path,
            query,
            limit,
            source_ids,
            Some(format!("decision model unavailable: {reason}")),
            Some(json!({"engine": "sag2", "degraded": true, "rounds": 0})),
        );
    }

    let expression = text::match_query(query);
    if expression.is_empty() {
        return fast_response(db_path, query, limit, source_ids, None, None);
    }

    let mut retained: HashMap<i64, ScoredCandidate> = HashMap::new();
    let mut carried: Vec<ScoredCandidate> = Vec::new();
    let mut protected: Vec<ScoredCandidate> = Vec::new();
    let mut latest: HashMap<i64, ScoredCandidate> = HashMap::new();
    let mut expanded: HashSet<i64> = HashSet::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut frontier: Vec<ScoredCandidate> = Vec::new();
    let mut trace: Vec<Value> = Vec::new();
    let mut judgments = 0usize;
    let mut rounds = 0usize;

    for hop in 0..=max_hops {
        if hop > 0 && frontier.is_empty() {
            break;
        }
        let terms = if hop > 0 {
            let conn = open_db(db_path)?;
            expansion_terms(&conn, query, &frontier, term_limit, &seen, source_ids)
                .map_err(|error| format!("term activation failed: {error}"))?
        } else {
            Vec::new()
        };
        if hop > 0 && terms.is_empty() {
            break;
        }
        let candidates = {
            let conn = open_db(db_path)?;
            if hop == 0 {
                store::retrieve_fts(&conn, &expression, None, &seen, source_ids, candidate_k)
                    .map_err(|error| format!("knowledge search failed: {error}"))?
            } else {
                retrieve_expansion(&conn, &expression, &terms, &seen, source_ids, candidate_k)
                    .map_err(|error| format!("knowledge expansion failed: {error}"))?
            }
        };
        if candidates.is_empty() {
            break;
        }
        let candidates: Vec<ScoredCandidate> = candidates
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| ScoredCandidate {
                candidate,
                jev_score: 0.0,
                fusion_score: 1.0 / (61.0 + index as f64),
                previous_score: None,
            })
            .collect();
        trace.push(json!({
            "stage": if hop == 0 { "bm25" } else { "expansion" },
            "hop": hop,
            "count": candidates.len(),
            "candidateIds": candidates.iter().map(|c| c.candidate.id).collect::<Vec<_>>(),
            "terms": terms.iter().map(|term| json!({
                "term": term.term,
                "score": term.score,
                "seedDocumentId": term.seed_document_id,
                "documentFrequency": term.document_frequency,
            })).collect::<Vec<_>>(),
        }));

        if hop == 0 {
            protected = candidates.iter().take(5).cloned().collect();
        }
        carried.extend(frontier.iter().cloned());
        carried = dedup_candidates(carried);

        let pool = if hop == 0 {
            candidates.clone()
        } else {
            dedup_candidates(
                protected
                    .iter()
                    .cloned()
                    .chain(carried.iter().cloned())
                    .chain(candidates.iter().cloned())
                    .collect(),
            )
        };
        let mut evidence: Vec<ScoredCandidate> = if hop > 0 {
            dedup_candidates(
                carried
                    .iter()
                    .cloned()
                    .chain(candidates.iter().take(seed_k).cloned())
                    .collect(),
            )
        } else {
            Vec::new()
        };
        let mut pool = pool;
        if hop == 2 {
            let history_values: Vec<ScoredCandidate> = pool
                .iter()
                .filter(|candidate| latest.contains_key(&candidate.candidate.id))
                .cloned()
                .collect();
            let incoming: Vec<ScoredCandidate> = pool
                .iter()
                .filter(|candidate| !latest.contains_key(&candidate.candidate.id))
                .take(FINAL_ROUND_INCOMING_CAP)
                .cloned()
                .collect();
            let previous = ranked(latest.values().cloned().collect());
            let mut history = dedup_candidates(
                history_values
                    .into_iter()
                    .chain(previous)
                    .collect::<Vec<_>>(),
            );
            let keep = pool.len().saturating_sub(incoming.len());
            history.truncate(keep);
            history.extend(incoming);
            pool = history;
            evidence = ranked(retained.values().cloned().collect())
                .into_iter()
                .take(10)
                .map(|mut candidate| {
                    candidate.previous_score = Some(candidate.jev_score);
                    candidate
                })
                .collect();
        }

        let state_data = {
            let mut state = json!({
                "original_question": original_query,
                "previously_retrieved_evidence": evidence.iter().map(|candidate| {
                    let mut item = json!({
                        "title": candidate.candidate.title,
                        "passage": candidate.candidate.content,
                    });
                    if !candidate.candidate.heading.is_empty() {
                        item["heading"] = json!(candidate.candidate.heading);
                    }
                    if let Some(previous) = candidate.previous_score {
                        item["previous_jev_score"] = json!(previous);
                    }
                    item
                }).collect::<Vec<_>>()
            });
            if evidence
                .iter()
                .any(|candidate| candidate.previous_score.is_some())
            {
                state["evidence_score_note"] = json!(EVIDENCE_SCORE_NOTE);
            }
            state
        };
        let questions: Vec<DecisionQuestion> = pool
            .iter()
            .map(|candidate| DecisionQuestion {
                name: format!("candidate_{}", candidate.candidate.id),
                candidate_title: candidate.candidate.title.clone(),
                candidate_heading: if candidate.candidate.heading.is_empty() {
                    None
                } else {
                    Some(candidate.candidate.heading.clone())
                },
                candidate_passage: candidate.candidate.content.clone(),
            })
            .collect();
        judgments += questions.len();
        rounds += 1;
        let outcome = match config.score(&state_data, &questions).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // A scoring failure falls back to local BM25 and reports why.
                return fast_response(
                    db_path,
                    query,
                    limit,
                    source_ids,
                    Some(format!("sag2 scoring failed: {error}")),
                    Some(json!({
                        "engine": "sag2",
                        "degraded": true,
                        "rounds": rounds,
                        "judgments": judgments,
                        "failedAtHop": hop,
                    })),
                );
            }
        };
        let mut scored_pool: Vec<ScoredCandidate> = Vec::with_capacity(pool.len());
        for mut candidate in pool {
            let key = format!("candidate_{}", candidate.candidate.id);
            let Some(score) = outcome.scores.get(&key).copied() else {
                return fast_response(
                    db_path,
                    query,
                    limit,
                    source_ids,
                    Some(format!("sag2 scoring returned no score for {key}")),
                    Some(json!({"engine": "sag2", "degraded": true, "rounds": rounds})),
                );
            };
            candidate.jev_score = score;
            candidate.candidate.score = score;
            latest.insert(candidate.candidate.id, candidate.clone());
            scored_pool.push(candidate);
        }
        let scored_pool = ranked(scored_pool);
        retained = scored_pool
            .iter()
            .map(|candidate| (candidate.candidate.id, candidate.clone()))
            .collect();
        seen.extend(retained.keys().copied());
        trace.push(json!({
            "stage": "jev",
            "hop": hop,
            "count": retained.len(),
            "evidenceIds": evidence.iter().map(|c| c.candidate.id).collect::<Vec<_>>(),
            "scores": ranked(retained.values().cloned().collect())
                .into_iter()
                .map(|candidate| json!({"id": candidate.candidate.id, "score": candidate.jev_score}))
                .collect::<Vec<_>>(),
        }));
        frontier = ranked(retained.values().cloned().collect())
            .into_iter()
            .filter(|candidate| !expanded.contains(&candidate.candidate.id))
            .take(seed_k)
            .collect();
        for candidate in &frontier {
            expanded.insert(candidate.candidate.id);
        }
    }

    let mut final_hits = ranked(retained.values().cloned().collect());
    final_hits.truncate(limit);
    let hits: Vec<KnowledgeCandidate> = final_hits
        .into_iter()
        .map(|mut candidate| {
            candidate.candidate.score = candidate.jev_score;
            candidate.candidate
        })
        .collect();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(json!({
        "mode": "deep",
        "degraded": null,
        "hits": hits,
        "trace": {
            "engine": "sag2",
            "rounds": rounds,
            "judgments": judgments,
            "elapsedMs": elapsed_ms,
            "model": outcome_model_label(&config),
            "steps": trace,
        },
    }))
}

fn outcome_model_label(config: &DecisionConfig) -> String {
    format!("{} @ {}", config.model, config.url)
}

/// Public search entry used by the async RPC handler.
pub async fn search(db_path: &Path, request: SearchRequest) -> Result<Value, String> {
    let query = request.query.trim().to_string();
    if query.is_empty() {
        return Err("query is required".to_string());
    }
    let settings = read_settings(db_path)?;
    let deep = request.mode.as_deref() == Some("deep");
    let limit = request.limit.clamp(1, 50);
    let mut request = request;
    request.query = query;
    let scope = {
        let conn = open_db(db_path)?;
        resolve_source_scope(&conn, request.session_id.as_deref(), &request.source_ids)
            .map_err(|error| format!("knowledge scope error: {error}"))?
    };
    match scope {
        SourceScope::Restricted(ids) if ids.is_empty() => {
            // A session whose references have no usable source (all disabled
            // or removed, or the caller asked for an unreferenced source) must
            // return nothing rather than silently widening to the whole KB.
            return Ok(json!({
                "mode": if deep { "deep" } else { "fast" },
                "degraded": null,
                "hits": [],
                "trace": {"engine": if deep { "sag2" } else { "bm25" }, "rounds": 0, "judgments": 0},
            }));
        }
        SourceScope::Restricted(ids) => request.source_ids = ids,
        SourceScope::Unrestricted => request.source_ids = Vec::new(),
    }
    if deep {
        deep_search(db_path, &request, &settings).await
    } else {
        fast_response(
            db_path,
            request.query.trim(),
            limit,
            &request.source_ids,
            None,
            None,
        )
    }
}

/// Validate the decision model configuration with one tiny judgement. Used by
/// the settings "test connection" button.
pub async fn test_decision(db_path: &Path, params: &Value) -> Result<Value, String> {
    let settings = read_settings(db_path)?;
    let request = SearchRequest {
        query: "connection test".to_string(),
        original_query: None,
        limit: 1,
        mode: Some("deep".to_string()),
        source_ids: Vec::new(),
        session_id: None,
        max_hops: None,
        candidate_k: None,
        seed_k: None,
        expansion_terms: None,
        decision: params
            .get("decision")
            .filter(|value| !value.is_null())
            .cloned()
            .and_then(|value| serde_json::from_value::<DecisionConfig>(value).ok()),
        api_key: params
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    let config = build_decision_config(&settings, &request);
    config.validate()?;
    let started = Instant::now();
    let outcome = config
        .score(
            &json!({"original_question": "connection test"}),
            &[DecisionQuestion {
                name: "candidate_test".to_string(),
                candidate_title: "Connection test".to_string(),
                candidate_heading: None,
                candidate_passage:
                    "This is a connection test for the knowledge base decision model.".to_string(),
            }],
        )
        .await?;
    Ok(json!({
        "ok": true,
        "model": outcome.model.unwrap_or_else(|| config.model.clone()),
        "score": outcome.scores.get("candidate_test").copied().unwrap_or(0.0),
        "elapsedMs": started.elapsed().as_millis() as u64,
    }))
}

/// One-shot test helper for unit tests and service-level sync calls.
pub fn fast_search_only(
    db_path: &Path,
    query: &str,
    limit: usize,
    source_ids: &[String],
) -> Result<Vec<KnowledgeCandidate>, String> {
    fast_search(db_path, query, limit, source_ids)
}

/// Build a minimal `KnowledgeSettings` from request params (used by service
/// hot paths that must not open the database twice).
pub fn settings_from_value(value: &Value) -> KnowledgeSettings {
    let parsed: KnowledgeSettings = serde_json::from_value(value.clone()).unwrap_or_default();
    parsed.normalized()
}

/// Deterministic path helper for callers that only hold a runtime path.
pub fn db_path_for(runtime_path: &Path) -> PathBuf {
    store::db_path(runtime_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::chunk::chunk_document;
    use crate::knowledge::store;

    fn seed_document(db_path: &Path, title: &str, body: &str) -> String {
        let conn = store::open(db_path).unwrap();
        let source = store::insert_source(
            &conn,
            "text",
            title,
            "",
            &json!({"content": body, "title": title}),
        )
        .unwrap();
        let chunks = chunk_document(body, 400);
        store::replace_document(
            &conn,
            &source.id,
            &format!("text://{}", source.id),
            title,
            Some("text/plain"),
            &format!("hash-{title}"),
            body.len() as i64,
            0,
            &chunks,
        )
        .unwrap();
        source.id
    }

    #[test]
    fn fast_search_finds_chunks_and_scores_by_rank() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        seed_document(&db, "Alpha", "Alpha uses SQLite for local indexing.");
        seed_document(&db, "Beta", "Beta mentions SQLite in a different context.");
        let hits = fast_search_only(&db, "SQLite", 10, &[]).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].score >= hits[1].score);
        assert!(hits.iter().any(|hit| hit.title == "Alpha"));
    }

    #[test]
    fn scope_filter_restricts_hits_to_selected_sources() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let alpha = seed_document(&db, "Alpha", "shared token nebula appears here");
        let beta = seed_document(&db, "Beta", "shared token nebula appears here too");
        let only_alpha = fast_search_only(&db, "nebula", 10, std::slice::from_ref(&alpha)).unwrap();
        assert_eq!(only_alpha.len(), 1);
        assert_eq!(only_alpha[0].source_id, alpha);
        let both = fast_search_only(&db, "nebula", 10, &[]).unwrap();
        assert_eq!(both.len(), 2);
        let _ = beta;
    }

    #[test]
    fn expansion_terms_rank_bridge_terms_above_question_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        seed_document(
            &db,
            "Hop1",
            "Erik Hort was born in Montebello. Montebello is part of Rockland County.",
        );
        let conn = store::open(&db).unwrap();
        let seed_candidate = store::KnowledgeCandidate {
            id: 1,
            document_id: "doc".to_string(),
            source_id: "src".to_string(),
            title: "Hop1".to_string(),
            uri: "".to_string(),
            heading: "".to_string(),
            content: "Erik Hort was born in Montebello. Montebello is part of Rockland County."
                .to_string(),
            start_line: Some(1),
            end_line: Some(1),
            score: 0.9,
            previous_score: None,
            expansion_term: None,
        };
        let seeds = vec![ScoredCandidate {
            candidate: seed_candidate,
            jev_score: 0.9,
            fusion_score: 0.1,
            previous_score: None,
        }];
        let terms = expansion_terms(
            &conn,
            "What county is Erik Hort's birthplace in?",
            &seeds,
            20,
            &HashSet::new(),
            &[],
        )
        .unwrap();
        assert!(terms.iter().any(|term| term.term == "montebello"));
        assert!(!terms.iter().any(|term| term.term == "erik"));
    }

    #[tokio::test]
    async fn deep_search_walks_two_hops_with_a_mock_committee() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        seed_document(&db, "First", "Erik Hort was born in Montebello.");
        seed_document(&db, "Second", "Montebello belongs to Rockland County.");
        seed_document(&db, "Noise", "Unrelated text about gardening.");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = vec![0u8; 65536];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let body_start = request.find("\r\n\r\n").map(|index| index + 4).unwrap_or(0);
                let body = &request[body_start..];
                let payload: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let state: Value = payload
                    .get("state")
                    .and_then(Value::as_str)
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(Value::Null);
                let evidence = state
                    .get("previously_retrieved_evidence")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let questions = payload
                    .get("questions")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut answers = serde_json::Map::new();
                for (name, question) in questions {
                    let passage = question["instructions"]["candidate_passage"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let score = if passage.contains("Montebello belongs") {
                        if evidence.iter().any(|item| {
                            item.get("passage")
                                .and_then(Value::as_str)
                                .map(|text| text.contains("Erik Hort"))
                                .unwrap_or(false)
                        }) {
                            0.95
                        } else {
                            0.05
                        }
                    } else if passage.contains("Erik Hort") {
                        0.9
                    } else {
                        0.01
                    };
                    answers.insert(name, json!({"type": "noul", "noul": score}));
                }
                let response_body = json!({"model": "mock-jev", "answers": answers}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });

        let request = SearchRequest {
            query: "What county is Erik Hort's birthplace in?".to_string(),
            original_query: None,
            limit: 5,
            mode: Some("deep".to_string()),
            source_ids: Vec::new(),
            session_id: None,
            max_hops: Some(2),
            candidate_k: Some(10),
            seed_k: Some(2),
            expansion_terms: Some(10),
            decision: Some(DecisionConfig {
                url: format!("http://{addr}/decisions"),
                model: "mock-jev".to_string(),
                auth_mode: "none".to_string(),
                api_key: None,
                headers: Default::default(),
                timeout_ms: 3000,
            }),
            api_key: None,
        };
        let outcome = search(&db, request).await.unwrap();
        assert_eq!(outcome["mode"], "deep");
        assert!(outcome["degraded"].is_null());
        let hits = outcome["hits"].as_array().unwrap();
        assert!(hits.iter().any(|hit| hit["title"] == "First"));
        assert!(hits.iter().any(|hit| hit["title"] == "Second"));
        server.abort();
    }

    #[test]
    fn stored_auth_mode_none_is_honoured_when_no_decision_block_is_sent() {
        let settings = KnowledgeSettings {
            decision_url: "http://127.0.0.1:9/decisions".to_string(),
            decision_model: "local-model".to_string(),
            decision_auth_mode: "none".to_string(),
            ..Default::default()
        };
        let request = SearchRequest {
            query: "q".to_string(),
            original_query: None,
            limit: 5,
            mode: Some("deep".to_string()),
            source_ids: Vec::new(),
            session_id: None,
            max_hops: None,
            candidate_k: None,
            seed_k: None,
            expansion_terms: None,
            decision: None,
            api_key: None,
        };
        let config = build_decision_config(&settings, &request);
        assert_eq!(config.auth_mode, "none");
        assert_eq!(config.url, "http://127.0.0.1:9/decisions");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn expansion_terms_keep_chinese_bridge_bigrams_from_seed_sentences() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let content =
            "星桥计划 · 人员与组织\n林澈毕业于青岚大学计算机学院，现任星桥计划架构负责人。";
        seed_document(&db, "People", content);
        seed_document(
            &db,
            "Budget",
            "## Sheet1\n知识检索网关\t林澈\t48\t杭州节点部署",
        );
        seed_document(&db, "Minutes", "参会：林澈、周岚、北海数据实验室代表");
        let conn = store::open(&db).unwrap();
        let people_chunk: i64 = conn
            .query_row(
                "SELECT c.id FROM knowledge_chunks c JOIN knowledge_documents d ON d.id = c.document_id WHERE d.title = 'People' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let excluded: HashSet<i64> = [people_chunk].into_iter().collect();
        let seeds = vec![ScoredCandidate {
            candidate: store::KnowledgeCandidate {
                id: people_chunk,
                document_id: "doc".to_string(),
                source_id: "src".to_string(),
                title: "People".to_string(),
                uri: "".to_string(),
                heading: "".to_string(),
                content: content.to_string(),
                start_line: Some(1),
                end_line: Some(1),
                score: 0.97,
                previous_score: None,
                expansion_term: None,
            },
            jev_score: 0.97,
            fusion_score: 0.1,
            previous_score: None,
        }];
        let terms = expansion_terms(
            &conn,
            "星桥计划的架构负责人毕业于哪所大学？",
            &seeds,
            10,
            &excluded,
            &[],
        )
        .unwrap();
        assert!(
            terms.iter().any(|term| term.term == "林 澈"),
            "bridge term missing from usable terms: {terms:?}"
        );
        assert!(
            !terms.iter().any(|term| term.term == "青 岚"),
            "term with no unvisited match should be dropped: {terms:?}"
        );
    }

    #[tokio::test]
    async fn expansion_reaches_a_bridge_only_second_hop_passage() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        seed_document(&db, "First", "Erik Hort was born in Montebello.");
        seed_document(&db, "Second", "Montebello belongs to Rockland.");
        seed_document(&db, "Noise", "Gardening notes for spring bulbs.");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = vec![0u8; 65536];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let body_start = request.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                let payload: Value =
                    serde_json::from_str(&request[body_start..]).unwrap_or(Value::Null);
                let questions = payload
                    .get("questions")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut answers = serde_json::Map::new();
                for (name, question) in questions {
                    let passage = question["instructions"]["candidate_passage"]
                        .as_str()
                        .unwrap_or("");
                    let score = if passage.contains("Rockland") {
                        0.95
                    } else if passage.contains("Erik Hort") {
                        0.85
                    } else {
                        0.01
                    };
                    answers.insert(name, json!({"type": "noul", "noul": score}));
                }
                let body = json!({"model": "mock", "answers": answers}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        let request = SearchRequest {
            query: "Where was Erik Hort born?".to_string(),
            original_query: None,
            limit: 5,
            mode: Some("deep".to_string()),
            source_ids: Vec::new(),
            session_id: None,
            max_hops: Some(2),
            candidate_k: Some(5),
            seed_k: Some(2),
            expansion_terms: Some(10),
            decision: Some(DecisionConfig {
                url: format!("http://{addr}/decisions"),
                model: "mock".to_string(),
                auth_mode: "none".to_string(),
                api_key: None,
                headers: Default::default(),
                timeout_ms: 3000,
            }),
            api_key: None,
        };
        let outcome = search(&db, request).await.unwrap();
        assert_eq!(outcome["mode"], "deep");
        assert!(outcome["degraded"].is_null());
        let steps = outcome["trace"]["steps"].as_array().unwrap();
        assert!(
            steps.iter().any(|step| step["stage"] == "expansion"),
            "no expansion step: {steps:?}"
        );
        let hits = outcome["hits"].as_array().unwrap();
        assert!(
            hits.iter().any(|hit| hit["title"] == "Second"),
            "bridge passage missing: {hits:?}"
        );
        assert_eq!(hits[0]["title"], "Second");
        server.abort();
    }

    #[tokio::test]
    async fn missing_decision_config_degrades_to_fast() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        seed_document(&db, "Alpha", "nebula evidence");
        let request = SearchRequest {
            query: "nebula".to_string(),
            original_query: None,
            limit: 5,
            mode: Some("deep".to_string()),
            source_ids: Vec::new(),
            session_id: None,
            max_hops: None,
            candidate_k: None,
            seed_k: None,
            expansion_terms: None,
            decision: None,
            api_key: None,
        };
        let outcome = search(&db, request).await.unwrap();
        assert_eq!(outcome["mode"], "fast");
        assert!(outcome["degraded"]
            .as_str()
            .unwrap()
            .contains("decision model"));
        assert_eq!(outcome["hits"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn async_search_respects_session_references_and_cannot_widen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let alpha = seed_document(&db, "Alpha", "shared nebula alpha_marker");
        let beta = seed_document(&db, "Beta", "shared nebula beta_marker");
        let gamma = seed_document(&db, "Gamma", "shared nebula gamma_marker");
        {
            let conn = store::open(&db).unwrap();
            store::attach_session_ref(&conn, "sess-async", &alpha, Some("auto")).unwrap();
        }
        let base = |session_id: Option<&str>, source_ids: Vec<String>| SearchRequest {
            query: "shared nebula".to_string(),
            original_query: None,
            limit: 10,
            mode: Some("fast".to_string()),
            source_ids,
            session_id: session_id.map(str::to_owned),
            max_hops: None,
            candidate_k: None,
            seed_k: None,
            expansion_terms: None,
            decision: None,
            api_key: None,
        };
        let scoped = search(&db, base(Some("sess-async"), Vec::new()))
            .await
            .unwrap();
        let hits = scoped["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "expected only alpha: {hits:?}");
        assert_eq!(hits[0]["sourceId"], alpha);

        // Caller-supplied unreferenced source cannot widen the session scope.
        let blocked = search(&db, base(Some("sess-async"), vec![gamma.clone()]))
            .await
            .unwrap();
        assert!(blocked["hits"].as_array().unwrap().is_empty());

        // A session without refs keeps explicit source filtering working.
        let unbound = search(&db, base(Some("other-session"), vec![beta.clone()]))
            .await
            .unwrap();
        let hits = unbound["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["sourceId"], beta);

        // No session + no explicit source list remains global.
        let global = search(&db, base(None, Vec::new())).await.unwrap();
        assert_eq!(global["hits"].as_array().unwrap().len(), 3);
    }
}
