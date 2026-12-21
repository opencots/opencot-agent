// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! JSON-RPC surface of the built-in knowledge base.

use super::indexer;
use super::sag2::{self, SearchRequest};
use super::store::{self, KnowledgeSettings};
use super::version;
use crate::HostState;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn invalid(message: impl Into<String>) -> Value {
    json!({
        "rpcCode": -32602,
        "errorCode": "INVALID_ARGUMENT",
        "message": message.into(),
        "retryable": false,
    })
}

fn storage(error: impl std::fmt::Display) -> Value {
    json!({
        "rpcCode": -32001,
        "errorCode": "STORAGE_ERROR",
        "message": error.to_string(),
        "retryable": false,
    })
}

fn not_found(message: impl Into<String>) -> Value {
    json!({
        "rpcCode": -32004,
        "errorCode": "NOT_FOUND",
        "message": message.into(),
        "retryable": false,
    })
}

fn required_str(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{key} is required")))
}

fn optional_str(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn db_path(state: &HostState) -> PathBuf {
    store::db_path(&state.runtime_path)
}

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    if !method.starts_with("knowledge.") {
        return None;
    }
    Some(handle(state, method, params))
}

fn handle(state: &mut HostState, method: &str, params: &Value) -> Result<Value, Value> {
    let path = db_path(state);
    match method {
        "knowledge.sources.list" => {
            let conn = store::open(&path).map_err(storage)?;
            let sources = store::list_sources(&conn).map_err(storage)?;
            Ok(json!({"sources": sources}))
        }
        "knowledge.sources.add" => add_source(&path, params),
        "knowledge.sources.remove" => {
            let source_id = required_str(params, "sourceId")?;
            let conn = store::open(&path).map_err(storage)?;
            let snapshot = version::snapshot_source(&conn, &source_id).map_err(storage)?;
            let removed = store::delete_source(&conn, &source_id).map_err(storage)?;
            if removed {
                if let Some(snapshot) = snapshot {
                    version::record_removed_source(&conn, &snapshot).map_err(storage)?;
                }
            }
            Ok(json!({"removed": removed}))
        }
        "knowledge.sources.sync" => {
            let source_id = required_str(params, "sourceId")?;
            {
                let conn = store::open(&path).map_err(storage)?;
                let source = store::get_source(&conn, &source_id)
                    .map_err(storage)?
                    .ok_or_else(|| not_found(format!("knowledge source {source_id} not found")))?;
                if !source.enabled {
                    return Err(invalid("knowledge source is disabled"));
                }
            }
            indexer::start_index_with_reason(path, source_id, indexer::IndexReason::Sync)
                .map_err(storage)?;
            Ok(json!({"queued": true}))
        }
        "knowledge.sources.setEnabled" => {
            let source_id = required_str(params, "sourceId")?;
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let conn = store::open(&path).map_err(storage)?;
            store::set_source_enabled(&conn, &source_id, enabled).map_err(storage)?;
            let action = if enabled { "enable" } else { "disable" };
            version::commit_source_change(&conn, &source_id, action, None, None)
                .map_err(storage)?;
            let source = store::get_source(&conn, &source_id).map_err(storage)?;
            Ok(json!({"source": source}))
        }
        "knowledge.documents.list" => {
            let conn = store::open(&path).map_err(storage)?;
            let documents =
                store::list_documents(&conn, optional_str(params, "sourceId").as_deref())
                    .map_err(storage)?;
            Ok(json!({"documents": documents}))
        }
        "knowledge.documents.get" => {
            let document_id = required_str(params, "documentId")?;
            let conn = store::open(&path).map_err(storage)?;
            match store::get_document(&conn, &document_id).map_err(storage)? {
                Some((document, chunks)) => Ok(json!({"document": document, "chunks": chunks})),
                None => Err(not_found(format!(
                    "knowledge document {document_id} not found"
                ))),
            }
        }
        "knowledge.settings.get" => {
            let conn = store::open(&path).map_err(storage)?;
            let settings = store::get_settings(&conn).map_err(storage)?;
            serde_json::to_value(settings).map_err(|error| storage(error.to_string()))
        }
        "knowledge.settings.set" => {
            let value = params
                .get("settings")
                .cloned()
                .unwrap_or_else(|| params.clone());
            let settings: KnowledgeSettings = serde_json::from_value(value)
                .map_err(|error| invalid(format!("invalid knowledge settings: {error}")))?;
            let conn = store::open(&path).map_err(storage)?;
            let before = store::get_settings(&conn).map_err(storage)?;
            let saved = store::set_settings(&conn, settings).map_err(storage)?;
            let changed = settings_changed_keys(&before, &saved);
            version::record_settings_commit(&conn, &changed).map_err(storage)?;
            serde_json::to_value(saved).map_err(|error| storage(error.to_string()))
        }
        "knowledge.decisionKey.set" => {
            // Process-memory only: the desktop pushes its stored credential so
            // agent tool calls can reach the same decision model.
            let key = params
                .get("apiKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            sag2::set_runtime_key(key);
            Ok(json!({"ok": true}))
        }
        "knowledge.sessionRefs.list" => {
            let session_id = required_str(params, "sessionId")?;
            let conn = store::open(&path).map_err(storage)?;
            let refs = store::list_session_refs(&conn, &session_id).map_err(storage)?;
            Ok(json!({"refs": refs}))
        }
        "knowledge.sessionRefs.attach" => {
            let session_id = required_str(params, "sessionId")?;
            let source_id = required_str(params, "sourceId")?;
            let mode = optional_str(params, "mode");
            if let Some(mode) = mode.as_deref() {
                if !store::validate_session_ref_mode(mode) {
                    return Err(invalid(format!(
                        "invalid knowledge reference mode `{mode}`; expected auto, deep or tool"
                    )));
                }
            }
            require_session(state, &session_id)?;
            let conn = store::open(&path).map_err(storage)?;
            match store::attach_session_ref(&conn, &session_id, &source_id, mode.as_deref()) {
                Ok(row) => Ok(json!({"ref": row})),
                Err(error) => {
                    let message = error.to_string();
                    if message.contains("not found") {
                        Err(not_found(message))
                    } else if message.contains("disabled") || message.contains("invalid") {
                        Err(invalid(message))
                    } else {
                        Err(storage(message))
                    }
                }
            }
        }
        "knowledge.sessionRefs.detach" => {
            let session_id = required_str(params, "sessionId")?;
            let source_id = required_str(params, "sourceId")?;
            let conn = store::open(&path).map_err(storage)?;
            let removed =
                store::detach_session_ref(&conn, &session_id, &source_id).map_err(storage)?;
            Ok(json!({"removed": removed}))
        }
        "knowledge.sessionRefs.setMode" => {
            let session_id = required_str(params, "sessionId")?;
            let source_id = required_str(params, "sourceId")?;
            let mode = required_str(params, "mode")?;
            if !store::validate_session_ref_mode(&mode) {
                return Err(invalid(format!(
                    "invalid knowledge reference mode `{mode}`; expected auto, deep or tool"
                )));
            }
            let conn = store::open(&path).map_err(storage)?;
            match store::set_session_ref_mode(&conn, &session_id, &source_id, &mode)
                .map_err(storage)?
            {
                Some(row) => Ok(json!({"ref": row})),
                None => Err(not_found("session knowledge reference not found")),
            }
        }
        "knowledge.versions.list" => {
            let conn = store::open(&path).map_err(storage)?;
            version::ensure_baselines(&conn).map_err(storage)?;
            let source_id = optional_str(params, "sourceId");
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|value| value as usize)
                .unwrap_or(100);
            let commits =
                version::list_commits(&conn, source_id.as_deref(), limit).map_err(storage)?;
            Ok(json!({"commits": commits}))
        }
        "knowledge.versions.get" => {
            let hash = required_str(params, "hash")?;
            let conn = store::open(&path).map_err(storage)?;
            match version::get_commit_detail(&conn, &hash).map_err(storage)? {
                Some((commit, snapshot)) => Ok(json!({"commit": commit, "snapshot": snapshot})),
                None => Err(not_found(format!("knowledge version {hash} not found"))),
            }
        }
        "knowledge.versions.restore" => {
            let hash = required_str(params, "hash")?;
            let conn = store::open(&path).map_err(storage)?;
            match version::restore_commit(&conn, &hash) {
                Ok((commit, source_id)) => {
                    Ok(json!({"commit": commit, "sourceId": source_id}))
                }
                Err(error) => {
                    let message = error.to_string();
                    if message.contains("not found") {
                        Err(not_found(message))
                    } else if message.contains("no content snapshot") {
                        Err(invalid(message))
                    } else {
                        Err(storage(message))
                    }
                }
            }
        }
        "knowledge.search" => search_sync_fast(&path, params),
        _ => Err(json!({
            "rpcCode": -32601,
            "errorCode": "METHOD_NOT_FOUND",
            "message": format!("method not found: {method}"),
            "retryable": false,
        })),
    }
}

fn settings_changed_keys(before: &KnowledgeSettings, after: &KnowledgeSettings) -> Vec<String> {
    let mut changed = Vec::new();
    if before.decision_url != after.decision_url {
        changed.push("decisionUrl".to_string());
    }
    if before.decision_model != after.decision_model {
        changed.push("decisionModel".to_string());
    }
    if before.decision_auth_mode != after.decision_auth_mode {
        changed.push("decisionAuthMode".to_string());
    }
    if before.max_hops != after.max_hops {
        changed.push("maxHops".to_string());
    }
    if before.candidate_k != after.candidate_k {
        changed.push("candidateK".to_string());
    }
    if before.seed_k != after.seed_k {
        changed.push("seedK".to_string());
    }
    if before.expansion_terms != after.expansion_terms {
        changed.push("expansionTerms".to_string());
    }
    if before.ocr_enabled != after.ocr_enabled {
        changed.push("ocrEnabled".to_string());
    }
    changed
}

fn require_session(state: &HostState, session_id: &str) -> Result<(), Value> {
    let exists: i64 = state
        .runtime
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM logical_sessions WHERE id = ?1)",
            [session_id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if exists == 0 {
        return Err(not_found(format!("session {session_id} not found")));
    }
    Ok(())
}

fn add_source(path: &Path, params: &Value) -> Result<Value, Value> {
    let kind = required_str(params, "kind")?;
    let mut label = optional_str(params, "label");
    let mut location = optional_str(params, "location").unwrap_or_default();
    let mut config = params
        .get("config")
        .cloned()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| json!({}));

    match kind.as_str() {
        "folder" => {
            if location.is_empty() {
                return Err(invalid("location is required for a folder source"));
            }
            let source_path = std::path::PathBuf::from(&location);
            if !source_path.is_dir() {
                return Err(invalid(format!(
                    "folder does not exist: {}",
                    source_path.display()
                )));
            }
            if let Ok(canonical) = std::fs::canonicalize(&source_path) {
                location = canonical.to_string_lossy().to_string();
            }
            if label.is_none() {
                label = source_path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .map(str::to_owned);
            }
        }
        "file" => {
            if location.is_empty() {
                return Err(invalid("location is required for a file source"));
            }
            let source_path = std::path::PathBuf::from(&location);
            if !source_path.is_file() {
                return Err(invalid(format!(
                    "file does not exist: {}",
                    source_path.display()
                )));
            }
            if let Ok(canonical) = std::fs::canonicalize(&source_path) {
                location = canonical.to_string_lossy().to_string();
            }
            if label.is_none() {
                label = source_path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .map(str::to_owned);
            }
        }
        "url" => {
            if !(location.starts_with("http://") || location.starts_with("https://")) {
                return Err(invalid("URL source must start with http:// or https://"));
            }
            if label.is_none() {
                label = Some(location.clone());
            }
            if let Some(title) = optional_str(params, "title") {
                config["title"] = json!(title);
            }
        }
        "text" => {
            let content = params
                .get("content")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| invalid("content is required for a text source"))?;
            let title = optional_str(params, "title").or_else(|| label.clone());
            let title = title.unwrap_or_else(|| "Pasted text".to_string());
            if label.is_none() {
                label = Some(title.clone());
            }
            config["content"] = json!(content);
            config["title"] = json!(title);
            location = String::new();
        }
        other => {
            return Err(invalid(format!(
                "unsupported knowledge source kind: {other}"
            )))
        }
    }

    let conn = store::open(path).map_err(storage)?;
    let source = store::insert_source(
        &conn,
        &kind,
        label.as_deref().unwrap_or(&kind),
        &location,
        &config,
    )
    .map_err(storage)?;
    let source_id = source.id.clone();
    drop(conn);
    indexer::start_index_with_reason(
        path.to_path_buf(),
        source_id.clone(),
        indexer::IndexReason::Import,
    )
    .map_err(storage)?;
    let conn = store::open(path).map_err(storage)?;
    let source = store::get_source(&conn, &source_id)
        .map_err(storage)?
        .ok_or_else(|| storage("source disappeared after creation"))?;
    Ok(json!({"source": source}))
}

fn search_sync_fast(path: &Path, params: &Value) -> Result<Value, Value> {
    let request: SearchRequest = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid knowledge search params: {error}")))?;
    let query = request.query.trim().to_string();
    if query.is_empty() {
        return Err(invalid("query is required"));
    }
    let limit = request.limit.clamp(1, 50);
    let effective_sources = {
        let conn = store::open(path).map_err(storage)?;
        sag2::resolve_source_scope(&conn, request.session_id.as_deref(), &request.source_ids)
            .map_err(storage)?
    };
    let hits = match effective_sources {
        sag2::SourceScope::Restricted(ids) if ids.is_empty() => Vec::new(),
        sag2::SourceScope::Restricted(ids) => {
            sag2::fast_search_only(path, &query, limit, &ids).map_err(storage)?
        }
        sag2::SourceScope::Unrestricted => {
            sag2::fast_search_only(path, &query, limit, &[]).map_err(storage)?
        }
    };
    let deep_requested = request.mode.as_deref() == Some("deep");
    Ok(json!({
        "mode": "fast",
        "degraded": if deep_requested {
            Some("deep search requires the async host runtime".to_string())
        } else {
            None
        },
        "hits": hits,
        "trace": {"engine": "bm25", "rounds": 0},
    }))
}

/// Async search entry called from the stdio runtime for both fast and deep
/// modes. Kept here so the RPC layer and tests share one parse path.
pub async fn search_async(db_path: PathBuf, params: &Value) -> Result<Value, Value> {
    let request: SearchRequest = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid knowledge search params: {error}")))?;
    sag2::search(&db_path, request).await.map_err(|message| {
        json!({
            "rpcCode": -32000,
            "errorCode": "KNOWLEDGE_SEARCH_FAILED",
            "message": message,
            "retryable": true,
        })
    })
}

pub async fn test_decision_async(db_path: &Path, params: &Value) -> Result<Value, Value> {
    sag2::test_decision(db_path, params)
        .await
        .map_err(|message| {
            json!({
                "rpcCode": -32000,
                "errorCode": "DECISION_TEST_FAILED",
                "message": message,
                "retryable": false,
            })
        })
}

#[cfg(test)]
mod tests {
    use crate::{dispatch, HostState};
    use serde_json::{json, Value};
    use tempfile::tempdir;

    fn request(method: &str, params: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        })
    }

    #[test]
    fn rpc_adds_a_text_source_indexes_it_and_searches_fast() {
        let dir = tempdir().unwrap();
        let mut state = HostState::open(dir.path().join("runtime.sqlite")).unwrap();
        let created = dispatch(
            &mut state,
            request(
                "knowledge.sources.add",
                json!({
                    "kind": "text",
                    "title": "RPC Note",
                    "content": "nebula bridge evidence for the knowledge base",
                }),
            ),
        )
        .unwrap();
        assert!(created.get("error").is_none(), "create failed: {created}");
        let source_id = created["result"]["source"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let mut ready = false;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let listed =
                dispatch(&mut state, request("knowledge.sources.list", json!({}))).unwrap();
            let source = listed["result"]["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|source| source["id"] == source_id.as_str())
                .cloned()
                .unwrap();
            if source["status"] == "ready" {
                assert!(source["documentCount"].as_i64().unwrap_or(0) >= 1);
                ready = true;
                break;
            }
            assert_ne!(source["status"], "error", "index failed: {source}");
        }
        assert!(ready, "source did not finish indexing in time");

        let found = dispatch(
            &mut state,
            request(
                "knowledge.search",
                json!({"query": "nebula", "mode": "fast"}),
            ),
        )
        .unwrap();
        let hits = found["result"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["title"], "RPC Note");
        assert!(found["result"]["degraded"].is_null());
    }

    #[test]
    fn settings_round_trip_and_normalize_hops() {
        let dir = tempdir().unwrap();
        let mut state = HostState::open(dir.path().join("runtime.sqlite")).unwrap();
        let defaults = dispatch(&mut state, request("knowledge.settings.get", json!({}))).unwrap();
        assert_eq!(
            defaults["result"]["decisionUrl"],
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(defaults["result"]["ocrEnabled"], true);
        let saved = dispatch(
            &mut state,
            request(
                "knowledge.settings.set",
                json!({"settings": {
                    "decisionUrl": "http://127.0.0.1:8000/v1",
                    "decisionModel": "local-model",
                    "decisionAuthMode": "none",
                    "maxHops": 9,
                    "ocrEnabled": false
                }}),
            ),
        )
        .unwrap();
        assert_eq!(saved["result"]["maxHops"], 2);
        assert_eq!(saved["result"]["decisionAuthMode"], "none");
        assert_eq!(saved["result"]["ocrEnabled"], false);
        let loaded = dispatch(&mut state, request("knowledge.settings.get", json!({}))).unwrap();
        assert_eq!(loaded["result"]["decisionModel"], "local-model");
        assert_eq!(loaded["result"]["ocrEnabled"], false);
    }

    #[test]
    fn version_rpc_lists_gets_restores_and_records_settings() {
        let dir = tempdir().unwrap();
        let mut state = HostState::open(dir.path().join("runtime.sqlite")).unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        let alpha = docs.join("alpha.md");
        std::fs::write(&alpha, "# Alpha\nalphaone version marker\n").unwrap();
        let created = dispatch(
            &mut state,
            request(
                "knowledge.sources.add",
                json!({"kind": "folder", "label": "Docs", "location": docs.to_string_lossy()}),
            ),
        )
        .unwrap();
        assert!(created.get("error").is_none(), "create failed: {created}");
        let source_id = created["result"]["source"]["id"].as_str().unwrap().to_string();

        let mut first_hash = None;
        for _ in 0..120 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let listed =
                dispatch(&mut state, request("knowledge.sources.list", json!({}))).unwrap();
            let source = listed["result"]["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|source| source["id"] == source_id.as_str())
                .cloned()
                .unwrap();
            if source["status"] == "ready" {
                let versions = dispatch(
                    &mut state,
                    request("knowledge.versions.list", json!({"sourceId": source_id})),
                )
                .unwrap();
                first_hash = versions["result"]["commits"]
                    .as_array()
                    .unwrap()
                    .first()
                    .map(|commit| commit["hash"].as_str().unwrap().to_string());
                if first_hash.is_some() {
                    break;
                }
            }
            assert_ne!(source["status"], "error", "index failed: {source}");
        }
        let first_hash = first_hash.expect("import commit not recorded in time");
        let listed = dispatch(
            &mut state,
            request("knowledge.versions.list", json!({"sourceId": source_id})),
        )
        .unwrap();
        let commit = &listed["result"]["commits"][0];
        assert_eq!(commit["action"], "import");
        assert_eq!(commit["snapshotAvailable"], true);
        assert_eq!(commit["summary"]["added"], 1);

        let detail = dispatch(
            &mut state,
            request("knowledge.versions.get", json!({"hash": first_hash})),
        )
        .unwrap();
        assert_eq!(
            detail["result"]["snapshot"]["documents"][0]["chunks"][0]["content"]
                .as_str()
                .unwrap()
                .contains("alphaone"),
            true
        );

        std::fs::write(&alpha, "# Alpha\nalphatwo version marker\n").unwrap();
        dispatch(
            &mut state,
            request("knowledge.sources.sync", json!({"sourceId": source_id})),
        )
        .unwrap();
        let mut synced_hash = None;
        for _ in 0..120 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let listed = dispatch(
                &mut state,
                request("knowledge.versions.list", json!({"sourceId": source_id})),
            )
            .unwrap();
            let commits = listed["result"]["commits"].as_array().unwrap();
            if commits.len() >= 2 {
                assert_eq!(commits[0]["action"], "sync");
                assert_eq!(commits[0]["summary"]["modified"], 1);
                synced_hash = Some(commits[0]["hash"].as_str().unwrap().to_string());
                break;
            }
        }
        assert!(synced_hash.is_some(), "sync commit not recorded in time");

        let current = dispatch(
            &mut state,
            request("knowledge.search", json!({"query": "alphatwo", "mode": "fast"})),
        )
        .unwrap();
        assert!(!current["result"]["hits"].as_array().unwrap().is_empty());

        let restored = dispatch(
            &mut state,
            request("knowledge.versions.restore", json!({"hash": first_hash})),
        )
        .unwrap();
        assert!(restored.get("error").is_none(), "restore failed: {restored}");
        assert_eq!(restored["result"]["commit"]["action"], "restore");
        let old_hits = dispatch(
            &mut state,
            request("knowledge.search", json!({"query": "alphaone", "mode": "fast"})),
        )
        .unwrap();
        assert!(!old_hits["result"]["hits"].as_array().unwrap().is_empty());
        let new_hits = dispatch(
            &mut state,
            request("knowledge.search", json!({"query": "alphatwo", "mode": "fast"})),
        )
        .unwrap();
        assert!(new_hits["result"]["hits"].as_array().unwrap().is_empty());

        // Settings changes are metadata-only commits and cannot be restored as content.
        dispatch(
            &mut state,
            request(
                "knowledge.settings.set",
                json!({"settings": {
                    "decisionUrl": "https://openrouter.ai/api/alpha/decisions",
                    "decisionModel": "typesafe/jev-1.13",
                    "decisionAuthMode": "bearer",
                    "maxHops": 2,
                    "ocrEnabled": false
                }}),
            ),
        )
        .unwrap();
        let all = dispatch(&mut state, request("knowledge.versions.list", json!({}))).unwrap();
        let first_all = &all["result"]["commits"][0];
        assert_eq!(first_all["action"], "settings.update");
        assert_eq!(first_all["snapshotAvailable"], false);
        assert_eq!(first_all["summary"]["changedKeys"][0], "ocrEnabled");
        let settings_hash = first_all["hash"].as_str().unwrap();
        let rejected = dispatch(
            &mut state,
            request("knowledge.versions.restore", json!({"hash": settings_hash})),
        )
        .unwrap();
        assert!(rejected.get("error").is_some());
    }

    fn seed_source(state: &HostState, title: &str, body: &str) -> String {
        let path = super::store::db_path(&state.runtime_path);
        let conn = super::store::open(&path).unwrap();
        let source = super::store::insert_source(
            &conn,
            "text",
            title,
            "",
            &json!({"content": body, "title": title}),
        )
        .unwrap();
        let chunks = crate::knowledge::chunk::chunk_document(body, 400);
        super::store::replace_document(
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
    fn session_refs_rpc_manages_bindings_and_restricts_search_scope() {
        let dir = tempdir().unwrap();
        let mut state = HostState::open(dir.path().join("runtime.sqlite")).unwrap();
        let alpha = seed_source(&state, "Alpha", "shared nebula alpha_only_marker");
        let beta = seed_source(&state, "Beta", "shared nebula beta_only_marker");
        let gamma = seed_source(&state, "Gamma", "shared nebula gamma_only_marker");
        for session in ["sess-1", "sess-2"] {
            let created = dispatch(
                &mut state,
                request(
                    "session.create",
                    json!({"sessionId": session, "runtime": "opencot"}),
                ),
            )
            .unwrap();
            assert!(
                created.get("error").is_none(),
                "session.create failed: {created}"
            );
        }

        // Unknown session / source / invalid mode are rejected.
        assert!(dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "missing", "sourceId": alpha}),
            ),
        )
        .unwrap()
        .get("error")
        .is_some());
        assert!(dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-1", "sourceId": "ksrc_missing"}),
            ),
        )
        .unwrap()
        .get("error")
        .is_some());
        assert!(dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-1", "sourceId": alpha, "mode": "bogus"}),
            ),
        )
        .unwrap()
        .get("error")
        .is_some());

        // Attach is idempotent; omitting mode keeps the existing mode.
        let attached = dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-1", "sourceId": alpha, "mode": "deep"}),
            ),
        )
        .unwrap();
        assert_eq!(attached["result"]["ref"]["sourceId"], alpha);
        assert_eq!(attached["result"]["ref"]["mode"], "deep");
        assert_eq!(attached["result"]["ref"]["source"]["documentCount"], 1);
        let again = dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-1", "sourceId": alpha}),
            ),
        )
        .unwrap();
        assert_eq!(again["result"]["ref"]["mode"], "deep");
        dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-1", "sourceId": beta}),
            ),
        )
        .unwrap();
        let listed = dispatch(
            &mut state,
            request("knowledge.sessionRefs.list", json!({"sessionId": "sess-1"})),
        )
        .unwrap();
        assert_eq!(listed["result"]["refs"].as_array().unwrap().len(), 2);

        // Search with a session is narrowed to its references. A caller's
        // sourceIds can only narrow further; it cannot widen to gamma.
        let scoped = dispatch(
            &mut state,
            request(
                "knowledge.search",
                json!({"query": "shared nebula", "mode": "fast", "sessionId": "sess-1"}),
            ),
        )
        .unwrap();
        let hits = scoped["result"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 2, "expected alpha + beta only: {hits:?}");
        assert!(hits.iter().all(|hit| hit["sourceId"] != gamma.as_str()));
        let narrowed = dispatch(
            &mut state,
            request(
                "knowledge.search",
                json!({"query": "shared nebula", "mode": "fast", "sessionId": "sess-1", "sourceIds": [gamma]}),
            ),
        )
        .unwrap();
        assert!(narrowed["result"]["hits"].as_array().unwrap().is_empty());
        // No session = existing global behavior.
        let global = dispatch(
            &mut state,
            request(
                "knowledge.search",
                json!({"query": "shared nebula", "mode": "fast"}),
            ),
        )
        .unwrap();
        assert_eq!(global["result"]["hits"].as_array().unwrap().len(), 3);

        // Mode update and error paths.
        let updated = dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.setMode",
                json!({"sessionId": "sess-1", "sourceId": alpha, "mode": "tool"}),
            ),
        )
        .unwrap();
        assert_eq!(updated["result"]["ref"]["mode"], "tool");
        assert!(dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.setMode",
                json!({"sessionId": "sess-1", "sourceId": gamma, "mode": "tool"}),
            ),
        )
        .unwrap()
        .get("error")
        .is_some());
        assert!(dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.setMode",
                json!({"sessionId": "sess-1", "sourceId": alpha, "mode": "bogus"}),
            ),
        )
        .unwrap()
        .get("error")
        .is_some());

        // Detach removes one reference.
        let detached = dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.detach",
                json!({"sessionId": "sess-1", "sourceId": beta}),
            ),
        )
        .unwrap();
        assert_eq!(detached["result"]["removed"], true);

        // Deleting a source cascades its session references.
        {
            let conn = super::store::open(&super::store::db_path(&state.runtime_path)).unwrap();
            super::store::delete_source(&conn, &alpha).unwrap();
        }
        let after_source_delete = dispatch(
            &mut state,
            request("knowledge.sessionRefs.list", json!({"sessionId": "sess-1"})),
        )
        .unwrap();
        assert!(after_source_delete["result"]["refs"]
            .as_array()
            .unwrap()
            .is_empty());

        // Deleting a session cleans its references.
        dispatch(
            &mut state,
            request(
                "knowledge.sessionRefs.attach",
                json!({"sessionId": "sess-2", "sourceId": beta}),
            ),
        )
        .unwrap();
        dispatch(
            &mut state,
            request("session.delete", json!({"sessionId": "sess-2"})),
        )
        .unwrap();
        let conn = super::store::open(&super::store::db_path(&state.runtime_path)).unwrap();
        assert!(super::store::list_session_refs(&conn, "sess-2")
            .unwrap()
            .is_empty());
    }
}
