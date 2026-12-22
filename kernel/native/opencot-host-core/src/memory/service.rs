// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! JSON-RPC surface of the memory engine.
//!
//! Two systems live behind the `memory.*` prefix and they are deliberately kept
//! apart by name:
//!
//! - `memory.search` / `memory.recordCandidate` / `memory.stats` — the original
//!   scope-keyed store plugins write into. Unchanged.
//! - `memory.capture` / `memory.candidate.add` / `memory.promote` /
//!   `memory.recall` / `memory.items.*` / `memory.export` / `memory.import` —
//!   the distillation engine: evidence, candidates, promotion, recall.
//!
//! Every engine call takes an optional `namespace` (plus `agentId`, which is
//! sugar for `agent_<id>`), because the same host serves several agents and a
//! memory belonging to one must never surface in another.

use serde_json::{Value, json};

use crate::memory::diary::{MemoryDiary, NewEpisode};
use crate::memory::lifecycle::MemoryLifecycle;
use crate::memory::store::{
    EXPORT_FORMAT_VERSION, EngineStats, ImportReport, MemoryExport, MemoryHit, MemoryStore,
    PromotionOutcome,
};
use crate::memory::validation::reject_external_secret;
use crate::memory::sync::{append_facts, CandidateFact, Doc, Layers};
use crate::HostState;
use rusqlite::params;
use sha2::{Digest, Sha256};

/// The namespace an agent's memory lives in, resolved from the host's own
/// catalog rather than from the caller.
///
/// The caller says *which agent*; the host knows *which repository that agent
/// is in*, because the `agents` table is keyed by `(workspace_id, id)` and the
/// host owns it. Deriving it here rather than in forty call sites means there
/// is one place where "this agent's memory" is defined.
///
/// An id that exists in more than one workspace is **ambiguous** — two
/// repositories may both have a `WS Reviewer` — and the caller has to say which
/// one it means. Refusing is the only answer that cannot quietly merge them.
fn resolve_agent_namespace(
    state: &HostState,
    params: &Value,
) -> Result<Option<String>, Value> {
    let Some(agent_id) = optional_str(params, "agentId") else {
        return Ok(None);
    };
    let workspaces: Vec<String> = {
        let mut statement = state
            .runtime
            .prepare("SELECT workspace_id FROM agents WHERE id = ?1")
            .map_err(storage)?;
        let rows = statement
            .query_map(params![&agent_id], |row| row.get::<_, String>(0))
            .map_err(storage)?
            .filter_map(Result::ok)
            .collect();
        rows
    };

    // A namespace that already names a known workspace is the caller's own
    // `(workspace, agent)` — trust it. The caller had to know the workspace to
    // build it, and this is the one call the host cannot improve on.
    if let Some(namespace) = optional_str(params, "namespace") {
        let scoped = workspaces.iter().any(|workspace| {
            namespace.starts_with(&format!("agent_{workspace}_"))
        });
        if scoped {
            return Ok(None);
        }
    }

    match workspaces.len() {
        // An agent the host does not know (deleted, or a name from another
        // machine). If the caller said which workspace, that is still a
        // complete identity; otherwise its own namespace is the best answer
        // available.
        0 => Ok(optional_str(params, "workspaceId")
            .map(|workspace| agent_namespace(&workspace, &agent_id))),
        1 => Ok(Some(agent_namespace(&workspaces[0], &agent_id))),
        _ => {
            let named = optional_str(params, "workspaceId");
            match named {
                Some(workspace) if workspaces.contains(&workspace) => {
                    Ok(Some(agent_namespace(&workspace, &agent_id)))
                }
                _ => Err(invalid(format!(
                    "agent {agent_id} exists in {} workspaces; name the one you mean",
                    workspaces.len()
                ))),
            }
        }
    }
}

/// Does this router own the method at all?
///
/// Asked *before* any of the work below, because that work is fallible and was
/// being done for every method the host dispatched: a call that merely carried
/// an `agentId` — `tool.catalog`, say — failed here with "agent exists in N
/// workspaces" from a router that was about to answer `None` anyway.
fn owns(method: &str) -> bool {
    method.starts_with("memory.") || method == "plugin.memory.record_external"
}

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    // The recall cache is a minute of work saved, not a source of truth. Any
    // method that is not on the read-only list clears it — including methods
    // this router does not own: the invalidation is cheap and forgetting it
    // means a write path somewhere else serves a stale recall.
    if !is_read_only(method) {
        if let Ok(mut cache) = state.recall_cache.lock() {
            cache.clear();
        }
    }
    // Everything below is fallible and about memory's own params. It used to run
    // for every dispatched method, so a call that merely carried an `agentId` —
    // `tool.catalog`, say — failed here with "agent exists in N workspaces" from
    // a router that was about to answer `None` anyway.
    if !owns(method) {
        return None;
    }
    // The namespace is the agent's *full* identity: `(workspace, id)`. A call
    // that names an agent gets its namespace from the host's own catalog, so
    // two repositories holding the same agent id cannot share one memory set.
    let resolved = resolve_agent_namespace(state, params);
    // The migration runs **once per process**, on the first memory call of any
    // kind: the rows it moves were written before an agent's memory was scoped
    // to `(workspace, agent)`, and nothing writes that shape any more. Running
    // it here rather than only on agent-carrying calls matters — the settings
    // page reaches memory through a namespace and never names the agent, and
    // that call is often the first one after an upgrade.
    migrate_shared_namespace_once(state);
    let patched;
    let params = match resolved {
        Ok(Some(namespace)) => {
            let mut next = params.clone();
            if let Some(object) = next.as_object_mut() {
                object.insert("namespace".into(), Value::String(namespace));
            }
            patched = next;
            &patched
        }
        Ok(None) => params,
        Err(error) => return Some(Err(error)),
    };
    match method {
        "memory.search" => Some(crate::search_memory(state, params)),
        "memory.recordCandidate" => Some(crate::record_memory_candidates(state, params)),
        "memory.delete" => Some(crate::delete_memory(state, params)),
        "memory.stats" => Some(crate::memory_stats(state, params)),
        "memory.cleanup.preview" => Some(crate::cleanup_preview(state, params, "memory")),
        "memory.cleanup.apply" => Some(crate::cleanup_apply(state, params, "memory")),
        "memory.embedding.upsert" => Some(crate::upsert_memory_embedding(state, params)),
        "memory.embedding.get" => Some(crate::get_memory_embedding(state, params)),
        "memory.embedding.search" => Some(crate::search_memory_embedding(state, params)),
        "plugin.memory.record_external" => Some(record_external(state, params)),
        "memory.capture" => Some(capture(state, params)),
    "memory.fold" => Some(fold(state, params)),
    "memory.share" => Some(share(state, params)),
        "memory.candidate.add" => Some(add_candidates(state, params)),
        "memory.promote" => Some(promote(state, params)),
        "memory.candidates.list" => Some(list_candidates(state, params)),
        "memory.candidates.decide" => Some(decide_candidate(state, params)),
        "memory.recall" => Some(recall(state, params)),
        "memory.items.list" => Some(list_items(state, params)),
        "memory.items.forget" => Some(forget_item(state, params)),
        "memory.engine.stats" => Some(engine_stats(state, params)),
        "memory.export" => Some(export(state, params)),
        "memory.import" => Some(import(state, params)),
        "memory.entities.list" => Some(list_entities(state, params)),
        "memory.entity.get" => Some(get_entity(state, params)),
        "memory.pages.dirty" => Some(dirty_pages(state, params)),
        "memory.page.write" => Some(write_page(state, params)),
        "memory.page.fail" => Some(fail_page(state, params)),
        "memory.page.notes.set" => Some(set_page_notes(state, params)),
        "memory.episode.add" => Some(add_episode(state, params)),
        "memory.episode.list" => Some(list_episodes(state, params)),
        "memory.episode.search" => Some(search_episodes(state, params)),
        "memory.digest.write" => Some(write_digest(state, params)),
        "memory.digest.list" => Some(list_digests(state, params)),
        "memory.journal.list" => Some(list_journal(state, params)),
        "memory.maintenance.preview" => Some(preview_maintenance(state, params)),
        "memory.maintenance.run" => Some(run_maintenance(state, params)),
        "memory.maintenance.runs" => Some(list_maintenance_runs(state, params)),
        "memory.archive.list" => Some(list_archives(state, params)),
        "memory.archive.restore" => Some(restore_archive(state, params)),
        "memory.archive.purge" => Some(purge_archives(state, params)),
        "memory.thread.touch" => Some(touch_thread(state, params)),
        "memory.thread.entities" => Some(thread_entities(state, params)),
        "memory.item.add" => Some(add_manual_item(state, params)),
        "memory.items.clear" => Some(clear_items(state, params)),
        "memory.embedding.status" => Some(embedding_status(state, params)),
        "memory.embedding.rebuild" => Some(embedding_rebuild(state, params)),
        "memory.embedding.query" => Some(embedding_query(state, params)),
        "memory.namespaces" => Some(list_namespaces(state, params)),
        "memory.host_files.sync" => Some(sync_host_files(state, params)),
        "memory.host_files.list" => Some(list_host_files(state, params)),
        "memory.host_files.search" => Some(search_host_files(state, params)),
        "memory.nodes.tree" => Some(node_tree(state, params)),
        "memory.nodes.upsert" => Some(upsert_node(state, params)),
        "memory.nodes.rename" => Some(rename_node(state, params)),
        "memory.nodes.delete" => Some(delete_node(state, params)),
        "memory.extract.run.record" => Some(record_extract_run(state, params)),
        "memory.extract.run.list" => Some(list_extract_runs(state, params)),
        "memory.entity.merge" => Some(merge_entities(state, params)),
        "memory.entity.rename" => Some(rename_entity(state, params)),
        "memory.gc.run" => Some(run_gc(state, params)),
        "memory.item.supersede" => Some(supersede_item(state, params)),
        "memory.item.deprecate" => Some(deprecate_item(state, params)),
        "memory.item.replace" => Some(replace_item(state, params)),
        "memory.item.versions" => Some(item_versions(state, params)),
        "memory.episode.capture" => Some(capture_episode(state, params)),
        _ => None,
    }
}

/* -------------------------------------------------------------------------- */
/* Errors and parameters                                                       */
/* -------------------------------------------------------------------------- */

fn invalid(message: impl Into<String>) -> Value {
    json!({
        "rpcCode": -32602,
        "errorCode": "INVALID_ARGUMENT",
        "message": message.into(),
        "retryable": false
    })
}

fn storage(error: impl std::fmt::Display) -> Value {
    json!({
        "rpcCode": -32001,
        "errorCode": "STORAGE_ERROR",
        "message": error.to_string(),
        "retryable": false
    })
}

fn required(params: &Value, key: &str) -> Result<String, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

/// Methods that cannot change what recall would return.
///
/// Everything else is treated as a write and clears the cache. Being wrong in
/// the safe direction (clearing too often) costs a recomputed query; being wrong
/// the other way serves a memory that no longer exists.
fn is_read_only(method: &str) -> bool {
    matches!(
        method,
        "memory.recall"
            | "memory.search"
            | "memory.stats"
            | "memory.engine.stats"
            | "memory.items.list"
            | "memory.candidates.list"
            | "memory.entities.list"
            | "memory.entity.get"
            | "memory.pages.dirty"
            | "memory.export"
            | "memory.episode.list"
            | "memory.episode.search"
            | "memory.digest.list"
            | "memory.journal.list"
            | "memory.maintenance.preview"
            | "memory.maintenance.runs"
            | "memory.archive.list"
            | "memory.thread.entities"
            | "memory.host_files.list"
            | "memory.host_files.search"
            | "memory.nodes.tree"
            | "memory.extract.run.list"
            | "memory.embedding.status"
            | "memory.embedding.get"
            | "memory.embedding.search"
            | "memory.namespaces"
    )
}

/// The namespace an agent's memory lives in.
///
/// **The agent's identity is `(workspace, id)`, so its namespace is too.**
///
/// This used to be `agent_<agentId>` alone, which was correct while every
/// agent id was unique on the machine and stopped being correct the moment two
/// workspaces could hold the same id — and they can: every workspace's first
/// agent is called `WS Reviewer`, so its id is `agent.ws-reviewer` everywhere.
/// The two agents then shared one namespace, and an agent-scoped fact learned
/// in one repository ("this workspace's reviewer is WS Reviewer") was recalled
/// in the other.
///
/// A fact's reach is decided by its scope (`agent` = this agent, `workspace` =
/// this repository), so the scope of "this agent" has to include the
/// repository it is in.
pub const MEMORY_NAMESPACE_PREFIX: &str = "agent_";

/// `agent_<workspaceId>_<agentId>`.
pub fn agent_namespace(workspace_id: &str, agent_id: &str) -> String {
    format!("{MEMORY_NAMESPACE_PREFIX}{workspace_id}_{agent_id}")
}

/// The namespace for a call.
///
/// Read from the params, which [`route`] has already rewritten: the namespace
/// of an agent is decided **once**, in `route`, from the host's own catalog.
/// Deriving it again here would give two places to disagree about which
/// repository a memory belongs to — which is the bug this whole shape exists
/// to prevent.
fn namespace_of(params: &Value) -> String {
    if let Some(namespace) = optional_str(params, "namespace") {
        return namespace;
    }
    if let Some(agent) = optional_str(params, "agentId") {
        return format!("{MEMORY_NAMESPACE_PREFIX}{agent}");
    }
    "default".to_owned()
}

/// Move anything written under the old shared namespace into the workspace it
/// belongs to.
///
/// Runs on the first memory call that resolves an agent's namespace. It is
/// cheap afterwards: a legacy namespace that has been emptied holds no rows,
/// and the check is one indexed scan per table.
/// Move anything written under the old shared namespace into the workspace it
/// belongs to.
///
/// Once per process. It is a migration, not a per-call job: the rows it moves
/// were written before an agent's memory was scoped to `(workspace, agent)`, and
/// nothing writes that shape any more.
fn migrate_shared_namespace_once(state: &HostState) {
    if state
        .memory_namespace_migrated
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let runtime = &state.runtime;
    let memory = &state.memory;
    match crate::memory::namespace_migration::migrate_agent_namespaces(runtime, memory) {
        Ok(report) if report.moved > 0 => {
            tracing::info!(
                moved = report.moved,
                unattributed = report.unattributed,
                namespaces = ?report.namespaces,
                "moved memories out of the shared agent namespace"
            );
        }
        Ok(_) => {}
        Err(error) => {
            // The flag stays set, so a failure is not retried on every call. It
            // is reported instead: the rows stay in the old namespace, where
            // nothing reads them, rather than being guessed into the wrong
            // repository.
            tracing::warn!(error = %error, "could not migrate the shared agent namespace");
        }
    }
}

fn optional_str(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn limit_of(params: &Value, default: usize) -> usize {
    params
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(default)
        .clamp(1, 500)
}

fn string_array(params: &Value, key: &str) -> Vec<String> {
    params
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/* -------------------------------------------------------------------------- */
/* Capture                                                                     */
/* -------------------------------------------------------------------------- */

/// Write the turn's messages into the evidence table.
fn capture(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let session_id = optional_str(params, "sessionId");
    let turn_id = optional_str(params, "turnId");
    let messages = params
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages must be an array"))?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        // Only the two voices a memory can be about. Tool calls are procedure,
        // not fact, and capturing them drowns the signal.
        if role != "user" && role != "assistant" {
            continue;
        }
        if content.is_empty() {
            continue;
        }
        if reject_external_secret(content).is_err() {
            continue;
        }
        pairs.push((role.to_owned(), content.to_owned()));
    }
    let store = MemoryStore::new(&state.memory, &namespace);
    let captured = store
        .record_events(session_id.as_deref(), turn_id.as_deref(), &pairs)
        .map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "captured": captured,
        "considered": pairs.len(),
    }))
}

/* -------------------------------------------------------------------------- */
/* Folding into the files                                                      */
/* -------------------------------------------------------------------------- */

/// `memory.fold` — write this agent's promoted facts into its memory files.
///
/// Params: `{ workspaceId, agentId?, namespace?, limit? }`.
///
/// ## Why it reads the table instead of taking facts
///
/// Promotion is where "this is a fact" is decided. A caller that supplied its
/// own list would be a second, disagreeing opinion about what was learned —
/// which is exactly the failure the candidate table exists to prevent.
///
/// ## Why it is safe to call on every turn
///
/// There is no "already folded" flag: the candidate's own status is the
/// watermark. A promoted row cannot be promoted again, and a fact that somehow
/// reaches the files twice is detected as a duplicate line and skipped. So the
/// worst case of calling this repeatedly is a no-op, and a crash between
/// promotion and folding is repaired by the next turn.
fn fold(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    // The standalone host owns a transactional, private Markdown projection.
    // Use the same routing and byte ceilings without writing owner data to a
    // project checkout. No caller-supplied path or note is accepted here.
    if params.get("planOnly").and_then(Value::as_bool) == Some(true) {
        use crate::memory::sync::{route, Destination};
        let mut routes = serde_json::Map::new();
        for (kind, signal) in [
            ("identity", CandidateFact::new("").about_agent().committed_on("owner")),
            ("state", CandidateFact::new("").in_flight()),
            ("reference", CandidateFact::new("").pointer()),
            ("decision", CandidateFact::new("").document(Doc::Decisions)),
            ("project", CandidateFact::new("").document(Doc::Projects)),
            ("preference", CandidateFact::new("").document(Doc::Preferences)),
            ("idea", CandidateFact::new("").document(Doc::Ideas)),
        ] {
            let entry = match route(&signal) {
                Destination::Loaded(file) => json!({"path": file.name(), "budget": file.budget()}),
                Destination::Reference(doc) => json!({"path": format!("reference/{}", doc.name())}),
                Destination::IndexOnly => return Err(invalid("invalid file route".to_owned())),
            };
            routes.insert(kind.to_owned(), entry);
        }
        routes.insert("profile".into(), json!({"path": "users/owner/profile.md", "budget": 1024}));
        return Ok(json!({"routes": routes}));
    }
    let namespace = namespace_of(params);
    let workspace_id = required(params, "workspaceId")?;
    let agent_id = optional_str(params, "agentId");
    let limit = limit_of(params, 200);

    // Same lookup the system prompt uses: the host owns the workspace table, so
    // the caller sends an id and never a path it guessed.
    let root: String = state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id=?1",
            [&workspace_id],
            |row| row.get(0),
        )
        .map_err(|error| {
            invalid(format!(
                "workspace {workspace_id} has no known root: {error}"
            ))
        })?;
    let root = std::path::PathBuf::from(root);

    let store = MemoryStore::new(&state.memory, &namespace);
    let rows = store
        .list_candidates(Some("promoted"), limit)
        .map_err(storage)?;
    let facts: Vec<CandidateFact> = rows.iter().filter_map(fact_from_candidate).collect();
    let considered = facts.len();

    let layers = match &agent_id {
        // A session that pinned an agent gets a persona layer; one that did not
        // falls back to the workspace layer, which is what a pre-agent profile
        // has always had.
        Some(id) => Layers::with_persona(&root, crate::agents::agent_memory_dir(&root, id)),
        None => Layers::workspace_only(&root),
    };
    let report = append_facts(&layers, &facts).map_err(storage)?;

    Ok(json!({
        "namespace": namespace,
        "agentId": agent_id,
        "considered": considered,
        "written": report.written,
        "duplicates": report.duplicates,
        "overruns": report.overruns.iter().map(|overrun| json!({
            "file": overrun.file,
            "budget": overrun.budget,
            "prospective": overrun.prospective,
            "by": overrun.by,
        })).collect::<Vec<_>>(),
    }))
}

/// One promoted candidate as a fact the file router understands.
///
/// The mapping is the only place the extractor's vocabulary
/// (`identity`/`decision`/`project`/`preference`/`constraint`) meets the
/// document set, so it is stated once here rather than inferred at each caller.
///
/// `constraint` files as a preference on purpose: both are "how to work here",
/// and both are scoped to the workspace — a constraint that vanished into
/// `state.md` would be archived as soon as the task around it ended.
fn fact_from_candidate(row: &crate::memory::store::CandidateRow) -> Option<CandidateFact> {
    let text = row.assertion.trim();
    if text.is_empty() {
        return None;
    }
    let fact = CandidateFact::new(text);
    let dated = crate::memory::sync::iso_date(row.created_at);
    Some(match row.candidate_type.trim() {
        "identity" => fact.about_agent().committed_on(dated),
        "decision" => fact.document(Doc::Decisions),
        "project" => fact.document(Doc::Projects),
        "preference" | "constraint" => fact.document(Doc::Preferences),
        _ => fact,
    })
}

/// `memory.share` — copy one remembered fact into the workspace's shared files.
///
/// Params: `{ workspaceId, id, namespace? | agentId? }`.
///
/// This is the answer to "another agent should know this too". The retrieval
/// index is per agent (namespace), so a fact learned by one agent is invisible to
/// its peers by construction; the shared layer is the files, so sharing means
/// writing a line into `<workspace>/.opencot/memory/reference/<doc>.md`.
///
/// It copies rather than moves: the learning agent keeps its own copy, because
/// deleting from the index would make the fact disappear from the place it was
/// recalled from. Re-sharing the same fact is a no-op — the writer detects the
/// identical line.
fn share(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let workspace_id = required(params, "workspaceId")?;

    let store = MemoryStore::new(&state.memory, &namespace);
    let Some((content, memory_type)) = store.item_summary(&id).map_err(storage)? else {
        return Err(invalid(format!(
            "no active memory {id} in namespace {namespace}"
        )));
    };

    let root: String = state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id=?1",
            [&workspace_id],
            |row| row.get(0),
        )
        .map_err(|error| {
            invalid(format!("workspace {workspace_id} has no known root: {error}"))
        })?;
    let root = std::path::PathBuf::from(root);

    let doc = shared_doc_for(&memory_type);
    let fact = CandidateFact::new(content).document(doc);
    let layers = Layers::workspace_only(&root);
    let report = append_facts(&layers, &[fact]).map_err(storage)?;

    Ok(json!({
        "shared": report.written > 0,
        "duplicates": report.duplicates,
        "document": doc.name(),
        "path": crate::memory_files::reference_dir(&root).join(doc.name()).to_string_lossy(),
        "overruns": report.overruns.iter().map(|overrun| json!({
            "file": overrun.file,
            "budget": overrun.budget,
            "by": overrun.by,
        })).collect::<Vec<_>>(),
    }))
}

/// Which shared document a remembered fact belongs in.
///
/// Matched on the same vocabulary the extractor emits, so a decision lands with
/// the decisions instead of in whichever file the UI happened to hard-code. The
/// fallback is `decisions`: a fact someone deliberately shared is a settled
/// choice about the work more often than it is anything else.
fn shared_doc_for(memory_type: &str) -> Doc {
    match memory_type.trim() {
        "project" => Doc::Projects,
        "preference" | "constraint" | "identity" => Doc::Preferences,
        _ => Doc::Decisions,
    }
}

/* -------------------------------------------------------------------------- */
/* Candidates                                                                  */
/* -------------------------------------------------------------------------- */fn add_candidates(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let session_id = optional_str(params, "sessionId");
    let turn_id = optional_str(params, "turnId");
    let event_id = optional_str(params, "eventId");
    // Which workspace the conversation happened in. It is not part of the
    // namespace (memories are per agent), but it decides how far the resulting
    // fact reaches: a project fact must not surface in another repository.
    let workspace_id = optional_str(params, "workspaceId");
    let extractor = optional_str(params, "extractorVersion").unwrap_or_else(|| "builtin-1".into());
    let candidates = params
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("candidates must be an array"))?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let mut added = 0i64;
    let mut rejected = 0i64;
    for candidate in candidates {
        let assertion = candidate
            .get("assertion")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if assertion.is_empty() {
            rejected += 1;
            continue;
        }
        if assertion.chars().count() > crate::memory::validation::MAX_MEMORY_CONTENT_CHARS {
            rejected += 1;
            continue;
        }
        if reject_external_secret(assertion).is_err() {
            rejected += 1;
            continue;
        }
        let quote = candidate
            .get("verbatimQuote")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        // Other spellings of the subject, if the extractor offered any. Kept
        // short and clean: an alias list is for surfacing the same entity under
        // two names, not a bag of keywords.
        let aliases: Vec<String> = candidate
            .get("aliases")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && value.chars().count() <= 24)
                    .take(4)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        store
            .add_candidate(
                session_id.as_deref(),
                turn_id.as_deref(),
                event_id.as_deref(),
                candidate
                    .get("candidateType")
                    .and_then(Value::as_str)
                    .unwrap_or("fact"),
                assertion,
                quote,
                optional_str(candidate, "subject").as_deref(),
                &aliases,
                candidate
                    .get("confidence")
                    .and_then(Value::as_str)
                    .unwrap_or("medium"),
                candidate
                    .get("importance")
                    .and_then(Value::as_str)
                    .unwrap_or("medium"),
                candidate
                    .get("promotionReason")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &extractor,
                workspace_id.as_deref(),
            )
            .map_err(storage)?;
        added += 1;
    }
    Ok(json!({
        "namespace": store.namespace(),
        "added": added,
        "rejected": rejected,
        "pending": store.candidate_counts().map_err(storage)?.pending,
    }))
}

fn promote(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 200);
    let store = MemoryStore::new(&state.memory, &namespace);
    let tally = store.promote_pending(limit).map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "promoted": tally.promoted,
        "merged": tally.merged,
        "dropped": tally.dropped,
        "needsReview": tally.needs_review,
        "counts": store.candidate_counts().map_err(storage)?,
    }))
}

fn list_candidates(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let status = optional_str(params, "status");
    let limit = limit_of(params, 100);
    let store = MemoryStore::new(&state.memory, &namespace);
    let rows = store
        .list_candidates(status.as_deref(), limit)
        .map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "counts": store.candidate_counts().map_err(storage)?,
        "candidates": rows,
    }))
}

fn decide_candidate(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let decision = required(params, "decision")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    match decision.as_str() {
        "promote" => {
            // A person clicking 采信 outranks the rules. Running them again here
            // would re-park a conflicting candidate in `needs_review` forever,
            // which makes the button look broken.
            let outcome = store.force_promote(&id).map_err(storage)?;
            Ok(json!({
                "namespace": store.namespace(),
                "outcome": outcome.status(),
                "changed": outcome != PromotionOutcome::Dropped,
            }))
        }
        "reject" => {
            let changed = store.reject(&id).map_err(storage)?;
            Ok(json!({ "namespace": store.namespace(), "outcome": "rejected", "changed": changed }))
        }
        other => Err(invalid(format!(
            "decision must be promote or reject, not {other}"
        ))),
    }
}

/* -------------------------------------------------------------------------- */
/* Recall                                                                      */
/* -------------------------------------------------------------------------- */

fn hits_json(hits: &[MemoryHit]) -> Value {
    Value::Array(
        hits.iter()
            .map(|hit| {
                json!({
                    "id": hit.id,
                    "content": hit.content,
                    "verbatimQuote": hit.verbatim_quote,
                    "confidence": hit.confidence,
                    "importance": hit.importance,
                    "score": hit.score,
                })
            })
            .collect(),
    )
}

/// The vector for this query, if one can be had.
///
/// Three ways in, in order: the caller supplies a vector, the caller asks the
/// host to embed (`embed: true`), or nothing — and "nothing" means FTS-only
/// rather than an error. Recall sits on the send path; a missing model must cost
/// semantic precision, never the turn.

/// Render a recall outcome as the RPC response.
///
/// Shared by the live path and the cache hit so the two can never disagree about
/// the shape — a cached response with a different key set is a bug that only
/// shows up under load.
fn recall_json(
    store: &MemoryStore<'_>,
    outcome: &crate::memory::recall::RecallOutcome,
    cached: bool,
    degraded: &[String],
) -> Value {
    let fact_block = store.render(&outcome.hits);
    let page_block = store.render_pages(&outcome.pages);
    let text = match (fact_block.is_empty(), page_block.is_empty()) {
        (true, true) => String::new(),
        (false, true) => fact_block,
        (true, false) => page_block,
        (false, false) => format!("{page_block}\n{fact_block}"),
    };
    json!({
        "namespace": store.namespace(),
        "text": text,
        "hits": hits_json(&outcome.hits),
        "pages": outcome.pages.iter().map(|page| json!({
            "entityId": page.entity_id,
            "canonicalName": page.canonical_name,
            "headline": page.headline,
            "summaryMarkdown": page.summary_markdown,
            "score": page.score,
        })).collect::<Vec<_>>(),
        "route": outcome.route.as_str(),
        "parsed": {
            "entityHints": outcome.parsed.entity_hints,
            "hasTimeWindow": outcome.parsed.time_window.is_some(),
            "coreference": outcome.parsed.coreference,
        },
        "retrieval": {
            "fts": outcome.sources.fts,
            "vector": outcome.sources.vector,
            "entity": outcome.sources.entity,
            "time": outcome.sources.time,
            "threadAnchor": outcome.sources.thread,
            "external": outcome.sources.external,
            // Providers that could not answer. An empty hit list and a
            // broken provider look identical in the results, and only one
            // of them means "nothing was ever stored there".
            "degraded": degraded,
            "charges": outcome.charges,
            "cached": cached,
        },
    })
}

fn embed_query_vector(state: &HostState, params: &Value, query: &str) -> Option<Vec<f32>> {
    if let Some(values) = params.get("embedding").and_then(Value::as_array) {
        return Some(
            values
                .iter()
                .filter_map(Value::as_f64)
                .map(|value| value as f32)
                .collect(),
        );
    }
    if !params.get("embed").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let dir = embedding_dir(params)?;
    with_embedder(state, &dir, |embedder| {
        embedder.embed_query(query).map_err(|error| {
            json!({
                "rpcCode": -32006,
                "errorCode": "EMBEDDING_FAILED",
                "message": error.to_string(),
                "retryable": true
            })
        })
    })
    .ok()
}

fn recall(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let query = required(params, "query")?;
    let limit = limit_of(params, 5);
    let workspace_id = optional_str(params, "workspaceId");
    let thread_id = optional_str(params, "threadId");
    let min_score = params
        .get("minScore")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let query_vector = embed_query_vector(state, params, &query);

    let store = MemoryStore::new(&state.memory, &namespace);
    // The same question twice in a row is common (a retry, a double-send). The
    // cache is keyed by everything that changes the answer, so a different
    // workspace or thread is a different entry.
    let cache_key = crate::memory::recall::RecallCache::key(
        store.namespace(),
        workspace_id.as_deref(),
        thread_id.as_deref(),
        &query,
        limit,
        min_score,
    );
    let now = crate::now_ms();
    if let Ok(mut cache) = state.recall_cache.lock() {
        if let Some(cached) = cache.get(&cache_key, now) {
            return Ok(recall_json(&store, &cached, true, &[]));
        }
    }
    // Vector candidates are gathered here because the model lives on the host;
    // the pipeline itself never loads one.
    let mut vector_scores: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
    if let Some(vector) = query_vector.as_deref() {
        if let Ok(hits) = state.embedding_store.search(
            crate::embedding::ResourceKind::Memory,
            vector,
            limit * 3,
            Some(("agent", store.namespace())),
        ) {
            for hit in hits {
                if crate::memory::recall::vector_relevance(hit.score) >= min_score {
                    vector_scores.insert(hit.id, hit.score);
                }
            }
        }
    }

    let input = crate::memory::recall::RecallInput {
        text: &query,
        workspace_id: workspace_id.as_deref(),
        thread_id: thread_id.as_deref(),
        query_vector: query_vector.as_deref(),
        limit,
        min_score,
        budget: crate::memory::recall::DEFAULT_CHARGE_BUDGET,
    };
    // External providers answered before this synchronous path was entered;
    // the entry is keyed by the question so a stale one cannot be spliced into
    // a different recall.
    let mut degraded: Vec<String> = Vec::new();
    let external: Vec<crate::memory::store::MemoryHit> =
        match state.pending_external_recall.take() {
            Some(pending)
                if pending.query == query && pending.workspace_id == workspace_id =>
            {
                degraded = pending.degraded;
                pending.hits
            }
            Some(_) => Vec::new(),
            None => Vec::new(),
        };
    let outcome = crate::memory::recall::recall(&store, &input, now, &vector_scores, &external)
        .map_err(storage)?;
    if let Ok(mut cache) = state.recall_cache.lock() {
        cache.put(cache_key, outcome.clone(), now);
    }

    // Remember what this thread is about, so the next "that one" resolves.
    if let Some(thread) = thread_id.as_deref() {
        let lifecycle = MemoryLifecycle::new(&state.memory, store.namespace());
        let mut touched: Vec<String> = Vec::new();
        for hit in &outcome.hits {
            if let Ok(Some(entity_id)) = store.entity_of_memory(&hit.id) {
                if !touched.contains(&entity_id) {
                    touched.push(entity_id);
                }
            }
        }
        let _ = lifecycle.touch_thread(thread, &touched);
    }

    // The block is rendered inside `recall_json` so the cached path and the live
    // path cannot disagree about the text; only the usage bookkeeping is left.
    if !outcome.hits.is_empty() {
        let ids: Vec<String> = outcome.hits.iter().map(|hit| hit.id.clone()).collect();
        let _ = store.mark_used(&ids);
    }
    Ok(recall_json(&store, &outcome, false, &degraded))
}

/// Blend FTS rank and cosine similarity into one ordering.
///
/// `min_score` is deliberately **not** applied here. It means "how similar must a
/// vector hit be", and the caller already filtered the vector side with it. The
/// composite score is a different quantity — a lexical match with no vector
/// behind it scores ~0.4 by construction, so filtering it by a similarity
/// threshold would silently drop exact keyword hits the moment someone asked for
/// stricter *semantic* matching.

/* -------------------------------------------------------------------------- */
/* Items                                                                       */
/* -------------------------------------------------------------------------- */

fn list_items(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let query = optional_str(params, "query");
    let limit = limit_of(params, 100);
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    // `all` is the explicit opt-in to see forgotten rows; everything else
    // defaults to active, so 「忘记」 actually makes a memory go away.
    let status = match optional_str(params, "status").as_deref() {
        Some("all") => None,
        Some(other) => Some(other.to_owned()),
        None => Some("active".to_owned()),
    };
    let store = MemoryStore::new(&state.memory, &namespace);
    let items = store
        .list_memories(query.as_deref(), status.as_deref(), limit, offset)
        .map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "items": items,
        "stats": store.stats().map_err(storage)?,
    }))
}

fn forget_item(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let changed = store.forget(&id).map_err(storage)?;
    Ok(json!({ "namespace": store.namespace(), "forgotten": changed }))
}

fn engine_stats(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let store = MemoryStore::new(&state.memory, &namespace);
    let stats: EngineStats = store.stats().map_err(storage)?;
    Ok(json!({ "namespace": store.namespace(), "stats": stats }))
}

/* -------------------------------------------------------------------------- */
/* Interchange                                                                 */
/* -------------------------------------------------------------------------- */

fn export(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let store = MemoryStore::new(&state.memory, &namespace);
    let export = store.export().map_err(storage)?;
    Ok(json!({
        "formatVersion": EXPORT_FORMAT_VERSION,
        "export": export,
    }))
}

fn import(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let payload = params
        .get("export")
        .or_else(|| params.get("payload"))
        .ok_or_else(|| invalid("export must be an object"))?;
    // Lenient on the way in, strict on the way out: a file that predates a
    // field gets a default instead of an error, but a file from a *newer*
    // format is refused rather than half-understood.
    let mut object = payload.clone();
    if !object.is_object() {
        return Err(invalid("export must be an object"));
    }
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .unwrap_or(EXPORT_FORMAT_VERSION as u64);
    if version > EXPORT_FORMAT_VERSION as u64 {
        return Err(json!({
            "rpcCode": -32602,
            "errorCode": "UNSUPPORTED_FORMAT",
            "message": format!("export version {version} is newer than {EXPORT_FORMAT_VERSION}"),
            "retryable": false
        }));
    }
    {
        let map = object.as_object_mut().expect("checked above");
        map.entry("version".to_owned())
            .or_insert(json!(EXPORT_FORMAT_VERSION));
        map.entry("namespace".to_owned()).or_insert(json!(namespace));
        map.entry("exportedAt".to_owned()).or_insert(json!(crate::now_ms()));
        map.entry("memories".to_owned()).or_insert(json!([]));
    }
    let parsed: MemoryExport =
        serde_json::from_value(object).map_err(|error| invalid(format!("malformed export: {error}")))?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let report: ImportReport = store.import(&parsed).map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "inserted": report.inserted,
        "skipped": report.skipped,
        "rejected": report.rejected,
    }))
}

/* -------------------------------------------------------------------------- */
/* Entities and pages                                                          */
/* -------------------------------------------------------------------------- */

fn list_entities(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 100);
    let store = MemoryStore::new(&state.memory, &namespace);
    // Cheap once done (one count query), and it is the only place that can make
    // pre-upgrade memories show up under their subject.
    store.backfill_entities().map_err(storage)?;
    let entities = store.list_entities(limit).map_err(storage)?;
    Ok(json!({ "namespace": store.namespace(), "entities": entities }))
}

fn get_entity(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let limit = limit_of(params, 50);
    let store = MemoryStore::new(&state.memory, &namespace);
    let page = store.entity_page(&id).map_err(storage)?;
    // An unknown entity is an error, not an empty page: the caller asked about
    // one specific thing, and "nothing" would read as "it has no facts".
    let Some(page) = page else {
        return Err(json!({
            "rpcCode": -32004,
            "errorCode": "NOT_FOUND",
            "message": format!("entity {id} not found in {}", store.namespace()),
            "retryable": false
        }));
    };
    let atoms = store.entity_atoms(&id, limit).map_err(storage)?;
    Ok(json!({
        "namespace": store.namespace(),
        "page": page,
        "atoms": atoms,
    }))
}

fn dirty_pages(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 5);
    let store = MemoryStore::new(&state.memory, &namespace);
    let pages = store.dirty_pages(limit).map_err(storage)?;
    Ok(json!({ "namespace": store.namespace(), "pages": pages }))
}

fn write_page(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let entity_id = required(params, "entityId")?;
    // Both fields are allowed to be empty: an entity whose only atoms were just
    // forgotten has nothing to summarise, and refusing that write would leave
    // the page dirty forever.
    let headline = params
        .get("headline")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let summary = params
        .get("summaryMarkdown")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let topics: Vec<String> = params
        .get("topics")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .take(5)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let store = MemoryStore::new(&state.memory, &namespace);
    let written = store
        .write_page(&entity_id, headline, summary, &topics)
        .map_err(storage)?;
    Ok(json!({ "namespace": store.namespace(), "written": written }))
}

fn fail_page(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let entity_id = required(params, "entityId")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    store.fail_page(&entity_id).map_err(storage)?;
    let attempts = store
        .entity_page(&entity_id)
        .map_err(storage)?
        .map(|page| page.regen_attempt_count)
        .unwrap_or(0);
    Ok(json!({
        "namespace": store.namespace(),
        "regenAttemptCount": attempts,
        "retryable": attempts < crate::memory::store::MAX_PAGE_REGEN_ATTEMPTS,
    }))
}

/* -------------------------------------------------------------------------- */
/* Diary: episodes, digests, journal                                           */
/* -------------------------------------------------------------------------- */

fn add_episode(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let summary = required(params, "summary")?;
    reject_external_secret(&summary)
        .map_err(|message| json!({"rpcCode":-32602,"errorCode":"SECRET_REJECTED","message":message,"retryable":false}))?;
    let people: Vec<String> = string_array(params, "people");
    let topics: Vec<String> = string_array(params, "topics");
    let episode = NewEpisode {
        session_id: optional_str(params, "sessionId"),
        occurred_at: params.get("occurredAt").and_then(Value::as_i64),
        summary,
        verbatim_quote: params
            .get("verbatimQuote")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        people,
        topics,
        emotion: optional_str(params, "emotion"),
    };
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let id = diary.add_episode(&episode).map_err(storage)?;
    let _ = diary.append("episode_add", "auto", Some("episode"), Some(&id), "");
    Ok(json!({ "namespace": diary.namespace(), "id": id }))
}

fn list_episodes(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 50);
    let after = params.get("after").and_then(Value::as_i64);
    let before = params.get("before").and_then(Value::as_i64);
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let episodes = diary
        .list_episodes(limit, after, before)
        .map_err(storage)?;
    Ok(json!({ "namespace": diary.namespace(), "episodes": episodes }))
}

fn search_episodes(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let query = required(params, "query")?;
    let limit = limit_of(params, 20);
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let episodes = diary.search_episodes(&query, limit).map_err(storage)?;
    Ok(json!({ "namespace": diary.namespace(), "episodes": episodes }))
}

fn write_digest(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let period = required(params, "period")?;
    let summary = required(params, "summary")?;
    let start_at = params
        .get("startAt")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("startAt is required"))?;
    let end_at = params
        .get("endAt")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("endAt is required"))?;
    let stats = params.get("stats").cloned().unwrap_or_else(|| json!({}));
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let id = diary
        .write_digest(&period, start_at, end_at, &summary, &stats)
        .map_err(storage)?;
    Ok(json!({ "namespace": diary.namespace(), "id": id }))
}

fn list_digests(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 20);
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let digests = diary.list_digests(limit).map_err(storage)?;
    Ok(json!({ "namespace": diary.namespace(), "digests": digests }))
}

fn list_journal(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 50);
    let action = optional_str(params, "action");
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let entries = diary
        .list_journal(limit, action.as_deref())
        .map_err(storage)?;
    Ok(json!({ "namespace": diary.namespace(), "entries": entries }))
}

/* -------------------------------------------------------------------------- */
/* Lifespan: maintenance, archives, thread anchors                             */
/* -------------------------------------------------------------------------- */

fn days_param(params: &Value, key: &str, fallback: i64) -> i64 {
    params
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(fallback)
        .clamp(0, 3650)
}

fn preview_maintenance(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let ttl_days = days_param(params, "ttlDays", 30);
    let keep_days = days_param(params, "keepDays", 30);
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let preview = lifecycle.preview(ttl_days, keep_days).map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "preview": preview }))
}

fn run_maintenance(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let ttl_days = days_param(params, "ttlDays", 30);
    let keep_days = days_param(params, "keepDays", 30);
    let trigger = optional_str(params, "trigger").unwrap_or_else(|| "manual".to_string());
    // Pairs the caller decided on (a model's verdict on the grey zone). This
    // layer records the decision; it does not make it.
    let merge_pairs: Vec<(String, String)> = params
        .get("mergePairs")
        .and_then(Value::as_array)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|pair| {
                    let keeper = pair.get("keeper")?.as_str()?.to_owned();
                    let duplicate = pair.get("duplicate")?.as_str()?.to_owned();
                    Some((keeper, duplicate))
                })
                .collect()
        })
        .unwrap_or_default();
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let report = lifecycle
        .run(&trigger, ttl_days, keep_days, &merge_pairs)
        .map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "report": report }))
}

fn list_maintenance_runs(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 10);
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let runs = lifecycle.list_runs(limit).map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "runs": runs }))
}

fn list_archives(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 100);
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let archives = lifecycle.list_archives(limit).map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "archives": archives }))
}

fn restore_archive(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let restored = lifecycle.restore(&id).map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "restored": restored }))
}

fn purge_archives(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    // `all: true` ignores the window — that is what "clear everything" means,
    // and it still leaves the journal entry behind.
    let keep_days = if params.get("all").and_then(Value::as_bool).unwrap_or(false) {
        0
    } else {
        days_param(params, "keepDays", 30)
    };
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let purged = lifecycle.purge_archives(keep_days).map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "purged": purged }))
}

fn touch_thread(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let thread_id = required(params, "threadId")?;
    let entity_ids = string_array(params, "entityIds");
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    lifecycle
        .touch_thread(&thread_id, &entity_ids)
        .map_err(storage)?;
    Ok(json!({ "namespace": lifecycle.namespace(), "ok": true }))
}

fn thread_entities(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let thread_id = required(params, "threadId")?;
    let limit = limit_of(params, 5);
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let entity_ids = lifecycle
        .thread_entities(&thread_id, limit)
        .map_err(storage)?;
    Ok(json!({
        "namespace": lifecycle.namespace(),
        "entityIds": entity_ids,
    }))
}

/* -------------------------------------------------------------------------- */
/* Manual memories and user notes                                              */
/* -------------------------------------------------------------------------- */

fn add_manual_item(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let content = required(params, "content")?;
    reject_external_secret(&content)
        .map_err(|message| json!({"rpcCode":-32602,"errorCode":"SECRET_REJECTED","message":message,"retryable":false}))?;
    if content.chars().count() > crate::memory::validation::MAX_MEMORY_CONTENT_CHARS {
        return Err(invalid("content is too long"));
    }
    let subject = optional_str(params, "subject");
    let importance = params.get("importance").and_then(Value::as_i64).unwrap_or(4);
    let store = MemoryStore::new(&state.memory, &namespace);
    let id = store
        .add_manual_item(&content, subject.as_deref(), importance)
        .map_err(storage)?;
    let _ = MemoryDiary::new(&state.memory, &namespace).append(
        "manual_add",
        "user",
        Some("item"),
        Some(&id),
        "",
    );
    Ok(json!({ "namespace": store.namespace(), "id": id }))
}

fn set_page_notes(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let entity_id = required(params, "entityId")?;
    let notes = params
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let store = MemoryStore::new(&state.memory, &namespace);
    let saved = store.set_user_notes(&entity_id, notes).map_err(storage)?;
    if saved {
        let _ = MemoryDiary::new(&state.memory, &namespace).append(
            "note_edit",
            "user",
            Some("entity"),
            Some(&entity_id),
            "",
        );
    }
    Ok(json!({ "namespace": store.namespace(), "saved": saved }))
}

/// Archive every active memory. Nothing is destroyed: the rows land in the
/// archive with their payload, and the retention window is the only thing that
/// can remove them.
fn clear_items(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let keep_days = days_param(params, "keepDays", 30);
    let ids: Vec<String> = {
        let store = MemoryStore::new(&state.memory, &namespace);
        store
            .list_memories(None, Some("active"), 500, 0)
            .map_err(storage)?
            .into_iter()
            .map(|item| item.id)
            .collect()
    };
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let mut archived = 0i64;
    for id in &ids {
        if lifecycle
            .archive_item(id, "manual_clear", keep_days)
            .map_err(storage)?
        {
            archived += 1;
        }
    }
    let _ = MemoryDiary::new(&state.memory, &namespace).append(
        "clear",
        "user",
        Some("namespace"),
        None,
        &format!("archived {archived} memories"),
    );
    Ok(json!({ "namespace": lifecycle.namespace(), "archived": archived }))
}

/* -------------------------------------------------------------------------- */
/* Local embeddings                                                            */
/* -------------------------------------------------------------------------- */

/// Where the model lives: the caller's choice first, then the environment.
fn embedding_dir(params: &Value) -> Option<String> {
    optional_str(params, "modelDir")
        .or_else(|| std::env::var("OPENCOT_EMBED_MODEL_DIR").ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The model key used in `memory_embeddings.model`. Namespaced with `local:` so
/// a vector from a local model can never be compared against one from a remote
/// provider that happens to share a name.
fn embedding_model_name(dir: &str) -> String {
    let name = std::path::Path::new(dir)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("model");
    format!("local:{name}")
}

/// Run `body` with the model loaded, reloading only when the directory changed.
///
/// The lock is held for the duration: inference is CPU-bound and sharing one
/// session is exactly what makes a batch cheap.
fn with_embedder<T>(
    state: &HostState,
    dir: &str,
    body: impl FnOnce(&opencot_embed::Embedder) -> Result<T, Value>,
) -> Result<T, Value> {
    let mut guard = state
        .embedder
        .lock()
        .map_err(|_| storage("embedding model lock is poisoned"))?;
    let needs_load = match guard.as_ref() {
        Some(loaded) => loaded.dir != dir,
        None => true,
    };
    if needs_load {
        let model_name = embedding_model_name(dir);
        let embedder = opencot_embed::Embedder::load(dir).map_err(|error| {
            json!({
                "rpcCode": -32005,
                "errorCode": "EMBEDDING_MODEL_UNAVAILABLE",
                "message": error.to_string(),
                "retryable": false
            })
        })?;
        *guard = Some(crate::LoadedEmbedder {
            dir: dir.to_owned(),
            model: model_name,
            embedder,
        });
    }
    let loaded = guard.as_ref().expect("just ensured");
    body(&loaded.embedder)
}

fn embedding_status(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let dir = embedding_dir(params);
    let model = dir.as_deref().map(embedding_model_name);
    let store = MemoryStore::new(&state.memory, &namespace);
    let (embedded, pending) = match model.as_deref() {
        Some(model) => (
            store.count_embedded(model).map_err(storage)?,
            store
                .embedding_tasks(model, 500)
                .map_err(storage)?
                .len() as i64,
        ),
        None => (0, 0),
    };
    let loaded = state
        .embedder
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|loaded| loaded.dir.clone()));
    Ok(json!({
        "namespace": store.namespace(),
        "modelDir": dir,
        "model": model,
        "loadedDir": loaded,
        "embedded": embedded,
        "pending": pending,
    }))
}

fn embedding_rebuild(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let Some(dir) = embedding_dir(params) else {
        return Err(json!({
            "rpcCode": -32602,
            "errorCode": "EMBEDDING_MODEL_MISSING",
            "message": "modelDir is required (or set OPENCOT_EMBED_MODEL_DIR)",
            "retryable": false
        }));
    };
    let limit = limit_of(params, 64);
    let model = embedding_model_name(&dir);
    let store = MemoryStore::new(&state.memory, &namespace);
    let tasks = store.embedding_tasks(&model, limit).map_err(storage)?;
    if tasks.is_empty() {
        return Ok(json!({
            "namespace": store.namespace(),
            "model": model,
            "embedded": 0,
            "remaining": 0,
        }));
    }
    let mut embedded = 0i64;
    let dims = with_embedder(state, &dir, |embedder| {
        let mut dims = embedder.dimensions();
        for task in &tasks {
            match embedder.embed_passage(&task.content) {
                Ok(vector) => {
                    dims = vector.len();
                    if state
                        .embedding_store
                        .upsert(
                            crate::embedding::ResourceKind::Memory,
                            &task.id,
                            &model,
                            &task.content_hash,
                            &vector,
                        )
                        .is_ok()
                    {
                        embedded += 1;
                    }
                }
                // One bad text must not abandon the rest of the batch.
                Err(_) => continue,
            }
        }
        Ok(dims)
    })?;
    let remaining = store
        .embedding_tasks(&model, 500)
        .map_err(storage)?
        .len() as i64;
    Ok(json!({
        "namespace": store.namespace(),
        "model": model,
        "dimensions": dims,
        "embedded": embedded,
        "remaining": remaining,
    }))
}

fn embedding_query(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let Some(dir) = embedding_dir(params) else {
        return Err(json!({
            "rpcCode": -32602,
            "errorCode": "EMBEDDING_MODEL_MISSING",
            "message": "modelDir is required (or set OPENCOT_EMBED_MODEL_DIR)",
            "retryable": false
        }));
    };
    let text = required(params, "text")?;
    let vector = with_embedder(state, &dir, |embedder| {
        embedder.embed_query(&text).map_err(|error| {
            json!({
                "rpcCode": -32006,
                "errorCode": "EMBEDDING_FAILED",
                "message": error.to_string(),
                "retryable": true
            })
        })
    })?;
    Ok(json!({ "dimensions": vector.len(), "vector": vector }))
}

/// Every namespace that holds memories.
///
/// The nightly pass is not scoped to one agent: memories are per agent, but the
/// *policy* (TTL, retention) is global, and a pass that only cleaned the
/// namespace the user happened to be looking at would never reach the others.
fn list_namespaces(state: &mut HostState, _params: &Value) -> Result<Value, Value> {
    let mut statement = state
        .memory
        .prepare(
            "SELECT namespace, count(*) FROM memory_items
             WHERE status = 'active'
             GROUP BY namespace
             ORDER BY count(*) DESC",
        )
        .map_err(storage)?;
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "namespace": row.get::<_, String>(0)?,
                "memories": row.get::<_, i64>(1)?,
            }))
        })
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)?;
    Ok(json!({ "namespaces": rows }))
}

/* -------------------------------------------------------------------------- */
/* Host files, tree, extraction runs, entity admin                              */
/* -------------------------------------------------------------------------- */

fn sync_host_files(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let workspace_id = optional_str(params, "workspaceId");
    let files: Vec<crate::memory::host_files::HostFileInput> = params
        .get("files")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| serde_json::from_value(value.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    let store = crate::memory::host_files::MemoryHostFiles::new(
        &state.memory,
        &namespace,
        workspace_id.as_deref(),
    );
    let report = store.sync(&files).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "report": report }))
}

fn list_host_files(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let store = crate::memory::host_files::MemoryHostFiles::new(&state.memory, &namespace, None);
    let files = store.list().map_err(storage)?;
    Ok(json!({ "namespace": namespace, "files": files }))
}

fn search_host_files(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let query = required(params, "query")?;
    let limit = limit_of(params, 5);
    let store = crate::memory::host_files::MemoryHostFiles::new(&state.memory, &namespace, None);
    let hits = store.search(&query, limit).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "hits": hits }))
}

fn node_tree(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let nodes = crate::memory::nodes::MemoryNodes::new(&state.memory, &namespace)
        .tree()
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "nodes": nodes }))
}

fn upsert_node(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let name = required(params, "name")?;
    let level = optional_str(params, "level").unwrap_or_else(|| "branch".into());
    let parent = optional_str(params, "parentId");
    let atom = optional_str(params, "atomId");
    let id = crate::memory::nodes::MemoryNodes::new(&state.memory, &namespace)
        .upsert(parent.as_deref(), &name, &level, atom.as_deref())
        .map_err(|error| invalid(error.to_string()))?;
    Ok(json!({ "namespace": namespace, "id": id }))
}

fn rename_node(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let name = required(params, "name")?;
    let renamed = crate::memory::nodes::MemoryNodes::new(&state.memory, &namespace)
        .rename(&id, &name)
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "renamed": renamed }))
}

fn delete_node(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let removed = crate::memory::nodes::MemoryNodes::new(&state.memory, &namespace)
        .delete(&id)
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "removed": removed }))
}

fn record_extract_run(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = format!(
        "xr-{}",
        &hex::encode(sha2::Sha256::digest(
            format!("{}|{}", namespace, crate::now_ms()).as_bytes()
        ))[..24]
    );
    state
        .memory
        .execute(
            "INSERT INTO memory_extract_runs
               (id, namespace, session_id, model, candidates, promoted, merged, dropped,
                needs_review, duration_ms, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                namespace,
                optional_str(params, "sessionId"),
                optional_str(params, "model").unwrap_or_default(),
                params.get("candidates").and_then(Value::as_i64).unwrap_or(0),
                params.get("promoted").and_then(Value::as_i64).unwrap_or(0),
                params.get("merged").and_then(Value::as_i64).unwrap_or(0),
                params.get("dropped").and_then(Value::as_i64).unwrap_or(0),
                params.get("needsReview").and_then(Value::as_i64).unwrap_or(0),
                params.get("durationMs").and_then(Value::as_i64).unwrap_or(0),
                optional_str(params, "note").unwrap_or_default(),
                crate::now_ms()
            ],
        )
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "id": id }))
}

fn list_extract_runs(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let limit = limit_of(params, 20);
    let mut statement = state
        .memory
        .prepare(
            "SELECT id, session_id, model, candidates, promoted, merged, dropped,
                    needs_review, duration_ms, note, created_at
             FROM memory_extract_runs WHERE namespace = ?1
             ORDER BY created_at DESC LIMIT ?2",
        )
        .map_err(storage)?;
    let runs = statement
        .query_map(params![namespace, limit as i64], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "sessionId": row.get::<_, Option<String>>(1)?,
                "model": row.get::<_, String>(2)?,
                "candidates": row.get::<_, i64>(3)?,
                "promoted": row.get::<_, i64>(4)?,
                "merged": row.get::<_, i64>(5)?,
                "dropped": row.get::<_, i64>(6)?,
                "needsReview": row.get::<_, i64>(7)?,
                "durationMs": row.get::<_, i64>(8)?,
                "note": row.get::<_, String>(9)?,
                "createdAt": row.get::<_, i64>(10)?,
            }))
        })
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "runs": runs }))
}

fn merge_entities(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let keep = required(params, "keepId")?;
    let merge_ids: Vec<String> = string_array(params, "mergeIds");
    let store = MemoryStore::new(&state.memory, &namespace);
    let merged = store
        .merge_entities(&keep, &merge_ids)
        .map_err(storage)?;
    Ok(json!({ "namespace": namespace, "merged": merged }))
}

fn rename_entity(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let name = required(params, "name")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let renamed = store.rename_entity(&id, &name).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "renamed": renamed }))
}

/// Tiered retention. Rules that operate on *process* data expire; rules that
/// record a *decision* never do.
fn run_gc(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let lifecycle = MemoryLifecycle::new(&state.memory, &namespace);
    let report = lifecycle.run_gc().map_err(storage)?;
    Ok(json!({ "namespace": namespace, "report": report }))
}

/* -------------------------------------------------------------------------- */
/* Version chain                                                              */
/* -------------------------------------------------------------------------- */

fn supersede_item(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let old_id = required(params, "oldId")?;
    let new_id = required(params, "newId")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let done = store
        .supersede(&old_id, &new_id)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(json!({ "namespace": namespace, "superseded": done }))
}

fn deprecate_item(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let reason = optional_str(params, "reason").unwrap_or_default();
    let store = MemoryStore::new(&state.memory, &namespace);
    let done = store.deprecate(&id, &reason).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "deprecated": done }))
}

fn replace_item(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let content = required(params, "content")?;
    reject_external_secret(&content)
        .map_err(|message| json!({"rpcCode":-32602,"errorCode":"SECRET_REJECTED","message":message,"retryable":false}))?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let done = store
        .replace_content(&id, &content)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(json!({ "namespace": namespace, "replaced": done }))
}

fn item_versions(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let id = required(params, "id")?;
    let store = MemoryStore::new(&state.memory, &namespace);
    let versions = store.versions(&id).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "versions": versions }))
}

/// Write one diary entry from a finished turn.
///
/// Rule-based on purpose: an episode is "what happened", and the extractor
/// already spent a model call on the facts. A second call per turn to summarise
/// the same messages would double the cost of remembering for a line of text
/// that a person could read from the transcript anyway.
fn capture_episode(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let namespace = namespace_of(params);
    let summary = required(params, "summary")?;
    let episode = NewEpisode {
        session_id: optional_str(params, "sessionId"),
        occurred_at: params.get("occurredAt").and_then(Value::as_i64),
        summary,
        verbatim_quote: params
            .get("verbatimQuote")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        people: string_array(params, "people"),
        topics: string_array(params, "topics"),
        emotion: optional_str(params, "emotion"),
    };
    let diary = MemoryDiary::new(&state.memory, &namespace);
    let id = diary.add_episode(&episode).map_err(storage)?;
    Ok(json!({ "namespace": namespace, "id": id }))
}

/* -------------------------------------------------------------------------- */
/* External provider bridge                                                    */
/* -------------------------------------------------------------------------- */

fn record_external(state: &mut HostState, params: &Value) -> Result<Value, Value> {    let provider = required(params, "provider")?;
    let source_uri = required(params, "sourceUri")?;
    let content = required(params, "content")?;
    reject_external_secret(&content).map_err(|message| json!({"rpcCode":-32602,"errorCode":"SECRET_REJECTED","message":message,"retryable":false}))?;
    let scope_type = params
        .get("scopeType")
        .and_then(Value::as_str)
        .unwrap_or("global")
        .trim()
        .to_owned();
    if scope_type.is_empty() {
        return Err(invalid("scopeType must not be empty"));
    }
    let scope_id = params
        .get("scopeId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let sensitivity = params
        .get("sensitivity")
        .and_then(Value::as_str)
        .unwrap_or("normal")
        .to_owned();
    let provenance = params
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let content_hash = hex::encode(Sha256::digest(content.as_bytes()));
    let ref_id = params
        .get("refId")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("external-{}", &content_hash[..24]));
    let now = crate::now_ms();
    state.runtime.execute(
        "INSERT INTO external_memory_refs (ref_id,provider,source_uri,scope_type,scope_id,content_hash,sensitivity,provenance_json,content,context_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11) ON CONFLICT(ref_id) DO UPDATE SET provider=excluded.provider,source_uri=excluded.source_uri,scope_type=excluded.scope_type,scope_id=excluded.scope_id,content_hash=excluded.content_hash,sensitivity=excluded.sensitivity,provenance_json=excluded.provenance_json,content=excluded.content,updated_at=excluded.updated_at",
        params![ref_id, provider, source_uri, scope_type, scope_id, content_hash, sensitivity, provenance.to_string(), content, params.get("contextId").and_then(Value::as_str), now],
    ).map_err(storage)?;
    Ok(
        json!({"refId":ref_id,"provider":provider,"sourceUri":source_uri,"scopeType":scope_type,"scopeId":scope_id,"contentHash":content_hash,"sensitivity":sensitivity}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_cosine_is_calibrated_so_the_threshold_means_something() {
        // Measured on multilingual-e5-small: unrelated Chinese sentences still
        // score ~0.82, a related pair ~0.91. Without calibration a "10%"
        // threshold keeps everything and the slider does nothing.
        assert_eq!(crate::memory::recall::vector_relevance(0.80), 0.0);
        assert_eq!(crate::memory::recall::vector_relevance(0.60), 0.0);
        assert!(crate::memory::recall::vector_relevance(0.91) > 0.5, "a related pair must clear 50%");
        assert!(crate::memory::recall::vector_relevance(0.83) < 0.2, "an unrelated pair must not");

        // Monotone and bounded.
        assert!(
            crate::memory::recall::vector_relevance(0.95)
                > crate::memory::recall::vector_relevance(0.90)
        );
        assert!(crate::memory::recall::vector_relevance(1.0) <= 1.0);
    }

    #[test]
    fn the_namespace_falls_back_to_agent_then_default() {
        // Must match Rust's own resolver: an empty agent id and a missing one
        // have to land on the same namespace, or the same conversation gets two.
        let empty = json!({});
        assert_eq!(namespace_of(&empty), "default");
        assert_eq!(namespace_of(&json!({"agentId": "dh.x"})), "agent_dh.x");
        assert_eq!(
            namespace_of(&json!({"agentId": "dh.x", "namespace": "explicit"})),
            "explicit"
        );
    }
}
