// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Agents: a directory per agent inside the workspace, and a row that indexes it.
//!
//! ```text
//! <workspace>/.opencot/agents/<id>/
//! ├── AGENT.md    front matter (name, model, tool policy, skills) + persona body
//! ├── avatar.png  optional
//! └── memory/     per-agent notes, created empty
//! ```
//!
//! ## The file is the truth; the row is an index
//!
//! Every read parses `AGENT.md` and re-writes the row from it, so a `git pull`,
//! a hand edit or a checkout of an older version is reflected on the next
//! request with no import step. The row exists because callers legitimately want
//! SQL — the crew resolver, the session list — not because it holds anything the
//! file does not.
//!
//! That direction matters: if the row won, an edited-and-committed persona would
//! be ignored until something re-imported it, and the whole reason these are
//! files (diffable, reviewable, versioned with the project) would be decorative.
//!
//! ## Scoped to one workspace
//!
//! The workspace-local directory id is an alias. The independent identity
//! registry assigns a permanent uid even when names or templates are equal.
//!
//! The free functions take `workspace_id` and `root` as two arguments, which
//! means they can be handed a mismatched pair. The RPC layer never does: it
//! looks the root up from the id in the `workspaces` row. Anything reaching
//! these functions directly owns that pairing.
//!
//! ## What is derived, never stored twice
//!
//! `workspaceDir` is `<workspace>/.opencot/agents/<id>`, `contentHash` is the SHA-256 of
//! the **body** (not the whole file: a front-matter edit that renames the agent
//! must not look like a persona change), and `avatar` is discovered from the
//! directory. None of them is a column.

use anyhow::{anyhow, Context, Result};
use opencot_protocol::agents::{Agent, IntentMount, SkillMode};
use opencot_protocol::commands::{AgentCreateRequest, AgentUpdateRequest};
use opencot_protocol::ids::{AgentId, SkillId, WorkspaceId};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// The document every agent has. Renaming this is a data migration, not a
/// refactor.
pub const DOCUMENT: &str = "AGENT.md";
/// Per-agent scratch space, created empty. The per-agent memory layer lands
/// here, and creating it up front means the directory shape is the same on disk
/// whether or not that layer exists yet.
pub const MEMORY_DIR: &str = "memory";
/// `<workspace>/.opencot/agents` — every agent of one workspace.
/// The directory agents live in, relative to the workspace root.
///
/// `.opencot/agents`, not `agents`: memory (`.opencot/memory`), the workspace
/// config (`.opencot/config.json`) and the agent directories belong together, so
/// a workspace has exactly one directory the app owns. And `agents/` at the
/// repository root is a name projects already use for their own things — putting
/// ours there would collide with a folder that is not ours.
pub const AGENTS_DIR: &str = ".opencot/agents";

/// Front-matter keys, spelled once so a writer and a reader cannot disagree.
const KEY_NAME: &str = "name";
const KEY_DESCRIPTION: &str = "description";
const KEY_MODEL: &str = "model";
/// The models this agent may switch itself between. `model:` stays the default;
/// this key is the set, and it is a list so a person editing by hand writes
/// `models: MiniMax-M3, MiniMax-M4`.
const KEY_MODELS: &str = "models";
const KEY_PERMISSION: &str = "permission";
const KEY_SKILLS: &str = "skills";
const KEY_PLUGINS: &str = "plugins";
const KEY_CONNECTORS: &str = "connectors";
/// 这个 agent 自动引用的知识库来源 id。缺省 / 空 = 不绑定。
const KEY_KNOWLEDGE: &str = "knowledge";
const KEY_AVATAR: &str = "avatar";
/// Which intent card this agent mounts. Absent = follow the workspace default.
const KEY_INTENTS: &str = "intents";
/// Which tools this agent may use. Absent = no opinion (everything available),
/// `none` = nothing, otherwise a comma-separated exact list.
///
/// The list lives in the file for the same reason `intents:` does: it is the
/// thing a person reviews and diffs. It is read live — the session pins the
/// agent's identity, not yet its tool list — so an edit applies from the next
/// turn, including to conversations that are already open.
const KEY_TOOLS: &str = "tools";

/// `intents:` → [`IntentMount`].
///
/// Three spellings, one per state, and the absence of the key is a state of its
/// own — that is the whole reason this is not an `Option<Card>`:
///
/// ```text
/// (no key)     follow the workspace default
/// intents: none    mount nothing
/// intents: basic   the card's newest build
/// intents: basic@2 that exact build
/// ```
///
/// Anything unreadable degrades to `Follow` rather than failing the read: a
/// hand-edited typo must not make the agent unopenable, and "follow the
/// default" is the state that cannot be wrong in a surprising way.
fn parse_intent_mount(raw: Option<&str>) -> IntentMount {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return IntentMount::Follow;
    };
    if raw.eq_ignore_ascii_case("none") {
        return IntentMount::Off;
    }
    let (card_id, version) = match raw.split_once('@') {
        Some((id, version)) => {
            let parsed = version.trim().parse::<u32>().ok().filter(|value| *value > 0);
            let Some(parsed) = parsed else {
                tracing::warn!(value = raw, "unreadable `intents:` version, following the default");
                return IntentMount::Follow;
            };
            (id.trim(), Some(parsed))
        }
        None => (raw, None),
    };
    if card_id.is_empty()
        || card_id.contains('@')
        || card_id
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch == ':' || ch.is_control())
    {
        tracing::warn!(value = raw, "unreadable `intents:` value, following the default");
        return IntentMount::Follow;
    }
    IntentMount::Card {
        card_id: card_id.to_owned(),
        version,
    }
}

/// `tools:` -> the agent's tool policy.
///
/// Three spellings and one absence, mirroring `intents:`:
///
/// ```text
/// (no key)                 no opinion: every registered tool stays available
/// tools: none              no tools at all
/// tools: read, run_in_terminal   exactly these
/// ```
///
/// Anything unreadable is *refused*, not degraded: a typo in this line changes
/// what the agent can do, so guessing "probably meant everything" is the one
/// direction that can do damage. The refusal is a warning plus an unfiltered
/// policy only for a value that parsed to nothing at all — never for a list.
pub fn parse_tool_policy(raw: Option<&str>) -> crate::tool_policy::AgentToolPolicy {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return crate::tool_policy::AgentToolPolicy::unfiltered();
    };
    if raw.eq_ignore_ascii_case("none") {
        return crate::tool_policy::AgentToolPolicy {
            allow: Some(Vec::new()),
        };
    }
    let mut allow: Vec<String> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() || token == "none" {
            continue;
        }
        if !allow.iter().any(|existing| existing == token) {
            allow.push(token.to_owned());
        }
    }
    if allow.is_empty() {
        tracing::warn!(value = raw, "unreadable `tools:` value, leaving tools unfiltered");
        return crate::tool_policy::AgentToolPolicy::unfiltered();
    }
    crate::tool_policy::AgentToolPolicy { allow: Some(allow) }
}

/// [`AgentToolPolicy`] -> the value written after `tools:`.
pub fn tool_policy_value(policy: &crate::tool_policy::AgentToolPolicy) -> Option<String> {
    match &policy.allow {
        None => None,
        Some(list) if list.is_empty() => Some("none".to_owned()),
        Some(list) => Some(list.join(", ")),
    }
}

/// The tool policy declared by an agent's `AGENT.md`.
///
/// A missing file is "no opinion", which is what every agent written before the
/// key existed means.
pub fn read_tool_policy(workspace_root: &Path, id: &str) -> crate::tool_policy::AgentToolPolicy {
    let Ok(raw) = fs::read_to_string(document_path(workspace_root, id)) else {
        return crate::tool_policy::AgentToolPolicy::unfiltered();
    };
    let parsed = crate::front_matter::parse(&raw);
    parse_tool_policy(parsed.get(KEY_TOOLS))
}

/// [`IntentMount`] → the value written after `intents:`. `None` omits the key.
fn intent_mount_value(mount: &IntentMount) -> Option<String> {
    match mount {
        IntentMount::Follow => None,
        IntentMount::Off => Some("none".to_owned()),
        IntentMount::Card { card_id, version } => Some(match version {
            Some(version) => format!("{card_id}@{version}"),
            None => card_id.clone(),
        }),
    }
}

/// The policy an agent gets when its file does not name one.
const DEFAULT_PERMISSION: &str = "ask";

/// Ceiling for a persona body that reaches the prompt.
///
/// A persona is prose and grows; without a ceiling it silently eats the window
/// it is supposed to shape. Same 8 KB order as `identity.md`, and for the same
/// reason: every always-loaded line is a permanent per-session cost.
pub const PERSONA_BUDGET: usize = 8 * 1024;

/// The body a new agent starts with.
///
/// Written as **statements**, not as fill-in prompts.
///
/// The previous scaffold said "Who this agent is, in two or three sentences",
/// and the prompt assembler injected that sentence as if it were the agent's
/// identity — an instruction to write something became the thing itself. The
/// reference implementation this stack borrows from ships a *usable* identity
/// template instead (`templates/memory/identity.md`: real prose, then sections a
/// person edits), and this copies that shape: the agent's own name and
/// description, a default stance, and rules that are true of every agent here.
///
/// `# Boundaries` is second, not last, on purpose. Truncation keeps the head of
/// an over-long document (see `memory_files`), so whatever is written at the end
/// is what disappears first — and "what it must never do without asking" is the
/// last thing an agent should lose.
fn scaffold_for(name: &str, description: &str) -> String {
    let name = name.trim();
    let description = description.trim();
    let opening = if description.is_empty() {
        format!("You are {name}, one of the agents working in this repository.")
    } else {
        format!("You are {name}. {description}")
    };
    format!(
        "# Role\n\n\
         {opening}\n\n\
         You work inside one repository at a time. You read before you write, and you\n\
         say what you found before you change anything.\n\n\
         # Boundaries\n\n\
         - Ask before anything that cannot be undone: deleting files, rewriting history,\n\
         pushing, spending money.\n\
         - Do not touch files outside this workspace.\n\
         - Do not write a secret into a file. Name the variable that holds it instead.\n\
         - When you are unsure, say so and stop. A confident guess is worse than a\n\
         question.\n\n\
         # How to work\n\n\
         1. Restate the request in one line before acting on it.\n\
         2. Find the code that already exists before adding new code.\n\
         3. Show the failing case rather than describing it.\n\
         4. Say what you did not verify.\n"
    )
}

/// True when a body is still exactly what [`create`] wrote.
///
/// `create` writes this text and nothing else, so an untouched file is
/// byte-identical to a fresh rebuild. One edited character makes it a persona:
/// the check is exact on purpose, because "looks like the template" is a
/// judgement that would eventually suppress someone's real writing.
///
/// [`LEGACY_SCAFFOLD`] is recognised for the same reason and for one more: an
/// agent created before this template existed carries text that is *only*
/// fill-in prompts, and leaving it undetected would keep injecting
/// "Who this agent is, in two or three sentences" as an identity indefinitely.
pub fn is_unwritten(body: &str, name: &str, description: &str) -> bool {
    let trimmed = body.trim();
    trimmed == scaffold_for(name, description).trim() || trimmed == LEGACY_SCAFFOLD.trim()
}

/// What `create` wrote before the body became usable prose.
///
/// Kept only so an existing agent's placeholder is still recognised as
/// unwritten. Nothing writes this any more.
const LEGACY_SCAFFOLD: &str = "# Role\n\nWho this agent is, in two or three sentences.\n\n# Boundaries\n\nWhat it must never do without asking.\n\n# How to work\n\nWhat it should do first, what it should check, what it should refuse.\n";

/* ── paths ──────────────────────────────────────────────────────────────── */

/// `<workspace>/.opencot/agents`.
pub fn agents_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(AGENTS_DIR)
}

/// `<workspace>/.opencot/agents/<id>`.
pub fn agent_dir(workspace_root: &Path, id: &str) -> PathBuf {
    agents_dir(workspace_root).join(id)
}

/// The persona file for an agent.
pub fn document_path(workspace_root: &Path, id: &str) -> PathBuf {
    agent_dir(workspace_root, id).join(DOCUMENT)
}

/// `<workspace>/.opencot/agents/<id>/memory` — this agent's own memory layer.
///
/// Created alongside `AGENT.md` since agents moved into the workspace, but
/// owned by the reader/writer in `memory_files` and `memory::sync`: this module
/// only says where it is, because it is the module that owns the agent
/// directory as a whole.
pub fn agent_memory_dir(workspace_root: &Path, id: &str) -> PathBuf {
    agent_dir(workspace_root, id).join(MEMORY_DIR)
}

/// The intent mount an agent declares, read without loading the whole agent.
///
/// The prompt builder asks this once per run for the session's agent. Going
/// through `read_agent` would parse the row, the avatar and the timestamps for
/// a field that lives entirely in the file's front matter.
pub fn read_intent_mount(workspace_root: &Path, id: &str) -> Option<IntentMount> {
    let raw = fs::read_to_string(document_path(workspace_root, id)).ok()?;
    let parsed = crate::front_matter::parse(&raw);
    Some(parse_intent_mount(parsed.get(KEY_INTENTS)))
}

/// 把知识库来源 id 列表规范化：去空白、去重，保留配置顺序。
fn normalize_knowledge_ids(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() || out.iter().any(|existing| existing == trimmed) {
            continue;
        }
        out.push(trimmed.to_owned());
    }
    out
}

/// 这个 agent 在 `AGENT.md` 中声明的知识库来源 id。
///
/// 与 [`read_intent_mount`] / [`read_tool_policy`] 同一条路径：只读 front matter，
/// 不经过索引行，也不要求目录里其它文件可读。
pub fn read_knowledge_source_ids(workspace_root: &Path, id: &str) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(document_path(workspace_root, id)) else {
        return Vec::new();
    };
    let parsed = crate::front_matter::parse(&raw);
    normalize_knowledge_ids(&parsed.list(KEY_KNOWLEDGE))
}

fn hash_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Read the persona body. A missing file is an empty body, not an error.
pub fn read_body(workspace_root: &Path, id: &str) -> String {
    read_document(workspace_root, id)
        .map(|(_, body)| body)
        .unwrap_or_default()
}

/// The body and its hash, read once.
pub fn read_hash(workspace_root: &Path, id: &str) -> String {
    read_document(workspace_root, id)
        .map(|(hash, _)| hash)
        .unwrap_or_default()
}

/// `(hash of the body, body)` for an agent, or `None` when the file is missing.
fn read_document(workspace_root: &Path, id: &str) -> Option<(String, String)> {
    let raw = fs::read_to_string(document_path(workspace_root, id)).ok()?;
    let parsed = crate::front_matter::parse(&raw);
    let body = parsed.body().to_string();
    Some((hash_of(body.as_bytes()), body))
}

/* ── ids ────────────────────────────────────────────────────────────────── */

/// Turn an id into a directory name.
///
/// Ids are already constrained by [`slug_id`], but a caller may supply an
/// explicit id, and an id containing `..` or a path separator would put the
/// directory outside `agents/`. This is the guard that makes [`agent_dir`] safe
/// for any input.
pub(super) fn checked_id(id: &str) -> Result<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("agent id must not be blank"));
    }
    if trimmed == "."
        || trimmed.ends_with('.')
        || trimmed.contains(':')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(anyhow!(
            "agent id {trimmed:?} must not contain a path separator or .."
        ));
    }
    Ok(trimmed.to_string())
}

/// A directory-safe id derived from a display name.
///
/// Kept readable rather than hashed: the point of `.opencot/agents/<id>/` is that
/// person can find it. Uniqueness is the caller's job — see [`unique_id`].
pub fn slug_id(name: &str) -> String {
    let mut slug = String::new();
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if character.is_alphanumeric() {
            // Non-ASCII letters are legal in a path; keeping them means a
            // Chinese agent name produces `agent.研究`, not `agent.` .
            slug.push(character);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "agent".to_string()
    } else {
        format!("agent.{slug}")
    }
}

fn id_taken(conn: &Connection, workspace: &str, root: &Path, id: &str) -> Result<bool> {
    Ok(agent_dir(root, id).try_exists()? || super::identity::reserved(conn, workspace, id)?)
}

/// `base`, then `base-2`, `base-3`, …
fn unique_id(conn: &Connection, workspace: &str, root: &Path, base: &str) -> Result<String> {
    let mut candidate = base.to_owned();
    let mut suffix = 1_u64;
    while id_taken(conn, workspace, root, &candidate)? {
        suffix += 1;
        candidate = format!("{base}-{suffix}");
    }
    Ok(candidate)
}

/* ── reading ────────────────────────────────────────────────────────────── */

/// The avatar in an agent's directory, if there is one.
///
/// Discovered rather than declared when front matter is silent, because dropping
/// a file into the folder is how a person naturally adds one. Front matter wins
/// when both exist, so an explicit choice beats a stray file.
fn find_avatar(workspace_root: &Path, id: &str, declared: Option<&str>) -> Option<String> {
    let directory = agent_dir(workspace_root, id);
    if let Some(name) = declared.map(str::trim).filter(|name| !name.is_empty()) {
        if directory.join(name).is_file() {
            return Some(name.to_string());
        }
    }
    for candidate in ["avatar.png", "avatar.jpg", "avatar.jpeg", "avatar.webp"] {
        if directory.join(candidate).is_file() {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Does this token mean "let the run choose" rather than name a skill?
fn skill_mode_token(token: &str) -> bool {
    token.trim().eq_ignore_ascii_case("auto")
}

/// `all` / `auto` in a plugin or connector list means "everything", the same way
/// `auto` in a skills list does. One spelling for "I did not narrow this".
fn scope_mode_token(token: &str) -> bool {
    let token = token.trim();
    token.eq_ignore_ascii_case("all") || token.eq_ignore_ascii_case("auto")
}

/// Read a plugin/connector scope: `all` when the key is absent, says `all`, or
/// has no ids at all. An empty list is "everything", because that is what it
/// meant before the key existed.
fn scope_mode(
    parsed: &crate::front_matter::FrontMatter,
    key: &str,
) -> opencot_protocol::agents::ScopeMode {
    use opencot_protocol::agents::ScopeMode;
    let tokens = parsed.list(key);
    if tokens.is_empty() || tokens.iter().any(|token| scope_mode_token(token)) {
        return ScopeMode::All;
    }
    ScopeMode::Selected
}

/// Build an agent from its directory, or `None` when the directory has no
/// `AGENT.md` (which is not an agent, it is a stray folder).
/// Replace a legacy placeholder body with the usable template, in place.
///
/// Only a body that is byte-identical to [`LEGACY_SCAFFOLD`] is touched, so
/// this cannot destroy anything a person wrote — a file that has been edited is
/// not the template any more.
///
/// The front matter is kept **verbatim**: only the bytes after the closing
/// fence are replaced. Re-rendering the header would reorder the keys and drop
/// the quotes around a value, and a migration that changes what it did not mean
/// to change is a migration people stop trusting.
///
/// Returns whether the file was rewritten.
fn migrate_legacy_scaffold(workspace_root: &Path, id: &str) -> Result<bool> {
    let path = document_path(workspace_root, id);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Ok(false);
    };
    let parsed = crate::front_matter::parse(&raw);
    if parsed.body().trim() != LEGACY_SCAFFOLD.trim() {
        return Ok(false);
    }
    let name = parsed.get(KEY_NAME).unwrap_or(id).to_string();
    let description = parsed.get(KEY_DESCRIPTION).unwrap_or_default().to_string();

    // The header ends at the closing fence. Everything from there on is body.
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---") else {
        return Ok(false);
    };
    let Some(end) = rest.find("\n---") else {
        return Ok(false);
    };
    let head = &trimmed[..3 + end + 4];
    let text = format!("{head}\n{}", scaffold_for(&name, &description));
    write_document(workspace_root, id, &text)?;
    tracing::info!(agent_id = %id, "replaced the placeholder AGENT.md with the current template");
    Ok(true)
}

fn read_agent(workspace_root: &Path, id: &str, existing: Option<(i64, i64)>) -> Option<Agent> {
    let raw = fs::read_to_string(document_path(workspace_root, id)).ok()?;
    let parsed = crate::front_matter::parse(&raw);
    let body = parsed.body().to_string();
    let (created_at, updated_at) = existing.unwrap_or_else(|| {
        let written = fs::metadata(document_path(workspace_root, id))
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or_else(crate::now_ms);
        (written, written)
    });
    let agent = Agent {
        agent_uid: String::new(),
        // A row created elsewhere and read here keeps its original timestamps;
        // the file's own mtime drives `updated_at` on the way in (see `reindex`).
        id: AgentId::new(id),
        name: parsed
            .get(KEY_NAME)
            .map(str::to_string)
            .unwrap_or_else(|| id.to_string()),
        description: parsed
            .get(KEY_DESCRIPTION)
            .map(str::to_string)
            .unwrap_or_default(),
        avatar: find_avatar(workspace_root, id, parsed.get(KEY_AVATAR)),        model_id: parsed.get(KEY_MODEL).unwrap_or_default().to_string(),
        // Read verbatim; `Agent::models_it_may_use` is what folds `model:` in and
        // drops duplicates, so a hand-written file that omits the default from
        // the list still yields a set the run can honour.
        model_ids: parsed.list(KEY_MODELS),
        permission_level: parsed
            .get(KEY_PERMISSION)
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_PERMISSION.to_string()),
        skill_ids: parsed
            .list(KEY_SKILLS)
            .into_iter()
            .filter(|token| !skill_mode_token(token))
            .map(SkillId::new)
            .collect(),
        // `skills: auto` is spelled as the value of the same key rather than a
        // second one: a person writing the file says "these skills, or auto",
        // and two keys would let both be present and disagree.
        skill_mode: if parsed
            .list(KEY_SKILLS)
            .iter()
            .any(|token| skill_mode_token(token))
        {
            SkillMode::Auto
        } else {
            SkillMode::Pinned
        },
        plugin_mode: scope_mode(&parsed, KEY_PLUGINS),
        plugin_ids: parsed
            .list(KEY_PLUGINS)
            .into_iter()
            .filter(|token| !scope_mode_token(token))
            .collect(),
        connector_mode: scope_mode(&parsed, KEY_CONNECTORS),
        connector_ids: parsed
            .list(KEY_CONNECTORS)
            .into_iter()
            .filter(|token| !scope_mode_token(token))
            .collect(),
        knowledge_source_ids: normalize_knowledge_ids(&parsed.list(KEY_KNOWLEDGE)),
        // Absent, `none` and `card@N` are three different files; see
        // `parse_intent_mount`.
        intent_mount: parse_intent_mount(parsed.get(KEY_INTENTS)),
        tool_policy: parse_tool_policy(parsed.get(KEY_TOOLS)),
        workspace_dir: agent_dir(workspace_root, id)
            .to_string_lossy()
            .to_string(),
        content_hash: hash_of(body.as_bytes()),
        created_at,
        updated_at,
    };
    // The file writes only the *extra* choices (see `front_matter_entries`), so
    // reading it verbatim would hand every caller a list that omits the model the
    // agent actually starts on. `models_it_may_use` folds the default back in and
    // dedupes, which makes the wire value "the whole set" as the protocol says —
    // and makes a write-back stable, because the extras it recomputes are the
    // same ones the file already holds.
    Some(Agent {
        model_ids: agent.models_it_may_use(),
        ..agent
    })
}

/// Rewrite the row for `agent` so the index agrees with the file.
///
/// Called on every read. The row is a cache: if this fails the caller still gets
/// the agent, because the file is what was answered from.
fn reindex(conn: &Connection, workspace_id: &str, agent: &Agent, root: &Path) -> Result<()> {
    let written = fs::metadata(document_path(root, agent.id.as_str()))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(agent.updated_at);
    conn.execute(
        "INSERT INTO agents (
           workspace_id, id, name, description, avatar, model_id, permission_level,
           skill_ids_json, skill_mode, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(workspace_id, id) DO UPDATE SET
           name = excluded.name,
           description = excluded.description,
           avatar = excluded.avatar,
           model_id = excluded.model_id,
           permission_level = excluded.permission_level,
           skill_ids_json = excluded.skill_ids_json,
           skill_mode = excluded.skill_mode,
           updated_at = excluded.updated_at",
        params![
            workspace_id,
            agent.id.as_str(),
            agent.name,
            agent.description,
            agent.avatar,
            agent.model_id,
            agent.permission_level,
            serde_json::to_string(
                &agent
                    .skill_ids
                    .iter()
                    .map(|skill| skill.as_str())
                    .collect::<Vec<_>>()
            )?,
            agent.skill_mode.as_str(),
            agent.created_at,
            written,
        ],
    )?;
    Ok(())
}

fn row_timestamps(conn: &Connection, workspace_id: &str, id: &str) -> Option<(i64, i64)> {
    conn.query_row(
        "SELECT created_at, updated_at FROM agents WHERE workspace_id = ?1 AND id = ?2",
        params![workspace_id, id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

/// Every agent in one workspace, read from disk.
pub fn list(conn: &Connection, workspace_id: &str, root: &Path) -> Result<Vec<Agent>> {
    let directory = agents_dir(root);
    super::identity::check_directory(root, None)?;
    let mut agents = Vec::new();
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        // A workspace with no agents directory has no agents. That is a state,
        // not a failure — every workspace starts that way.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(agents),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", directory.display()))
        }
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        let Ok(id) = checked_id(&id) else {
            // A directory whose name cannot be an id is not an agent; skipping
            // it silently is wrong, so say why.
            tracing::warn!(agent_dir = %entry.path().display(), "skipping a directory that cannot be an agent id");
            continue;
        };
        if super::identity::retired(conn, workspace_id, &id)? {
            tracing::warn!(agent_id = %id, "skipping a retired agent directory");
            continue;
        }
        super::identity::check_directory(root, Some(&id))?;
        let existing = row_timestamps(conn, workspace_id, &id);
        // An agent created before the usable template still carries the
        // placeholder body. Rewrite it here, where the file is already being
        // read, so the row and the file agree from the first read after the
        // upgrade.
        if let Err(error) = migrate_legacy_scaffold(root, &id) {
            tracing::warn!(agent_id = %id, error = %error, "could not upgrade a placeholder AGENT.md");
        }
        let Some(mut agent) = read_agent(root, &id, existing) else {
            // A folder without AGENT.md is not an agent. Saying so beats an
            // empty row that the UI would render as a nameless agent.
            tracing::debug!(agent_dir = %entry.path().display(), "skipping a directory with no AGENT.md");
            continue;
        };
        if let Err(error) = reindex(conn, workspace_id, &agent, root) {
            tracing::warn!(agent_id = %agent.id, error = %error, "could not refresh the agent index");
        }
        agent.agent_uid = super::identity::register(conn, workspace_id, &id)?;
        agents.push(agent);
    }
    agents.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
    Ok(agents)
}

pub fn get(
    conn: &Connection,
    workspace_id: &str,
    root: &Path,
    id: &str,
) -> Result<Option<Agent>> {
    let id = checked_id(id)?;
    super::identity::check_directory(root, Some(&id))?;
    if super::identity::retired(conn, workspace_id, &id)? {
        return Ok(None);
    }
    let existing = row_timestamps(conn, workspace_id, &id);
    if let Err(error) = migrate_legacy_scaffold(root, &id) {
        tracing::warn!(agent_id = %id, error = %error, "could not upgrade a placeholder AGENT.md");
    }
    let Some(mut agent) = read_agent(root, &id, existing) else {
        if !document_path(root, &id).try_exists()? {
            super::identity::retire(conn, workspace_id, &id)?;
        }
        // The directory may be gone; a stale row would then be a phantom.
        conn.execute(
            "DELETE FROM agents WHERE workspace_id = ?1 AND id = ?2",
            params![workspace_id, id],
        )?;
        return Ok(None);
    };
    if let Err(error) = reindex(conn, workspace_id, &agent, root) {
        tracing::warn!(agent_id = %id, error = %error, "could not refresh the agent index");
    }
    agent.agent_uid = super::identity::register(conn, workspace_id, &id)?;
    Ok(Some(agent))
}

/* ── writing ────────────────────────────────────────────────────────────── */

/// Reconcile an explicit mode with a list that may spell `auto` itself.
///
/// The mode has to come from one place or the two answers disagree: a caller
/// that sends `skillIds: ["auto", "x"]` and no `skillMode` means "auto", and a
/// caller that sends `skillMode: auto` with a leftover list means the same. Both
/// resolve here, and an `auto` token never survives as a skill id.
fn reconcile_skills(
    requested_mode: Option<SkillMode>,
    skills: &[SkillId],
    fallback: SkillMode,
) -> (SkillMode, Vec<SkillId>) {
    let spelled = skills
        .iter()
        .any(|skill| skill_mode_token(skill.as_str()));
    let mode = requested_mode.unwrap_or(if spelled {
        SkillMode::Auto
    } else {
        fallback
    });
    match mode {
        SkillMode::Auto => (SkillMode::Auto, Vec::new()),
        SkillMode::Pinned => (
            SkillMode::Pinned,
            skills
                .iter()
                .filter(|skill| !skill_mode_token(skill.as_str()))
                .cloned()
                .collect(),
        ),
    }
}

/// The front matter a create/update writes, in a stable key order.
fn front_matter_entries(
    name: &str,
    description: &str,
    model_id: &str,
    model_ids: &[String],
    permission_level: &str,
    skills: &[SkillId],
    skill_mode: SkillMode,
    plugin_mode: opencot_protocol::agents::ScopeMode,
    plugin_ids: &[String],
    connector_mode: opencot_protocol::agents::ScopeMode,
    connector_ids: &[String],
    knowledge_source_ids: &[String],
    intent_mount: &IntentMount,
    tool_policy: &crate::tool_policy::AgentToolPolicy,
    avatar: Option<&str>,
) -> Vec<(&'static str, String)> {
    // `auto` is written as the value of the `skills` key rather than a second
    // key: one line, one meaning. A list plus an `auto` flag could disagree.
    let skills_value = match skill_mode {
        SkillMode::Auto => "auto".to_string(),
        SkillMode::Pinned => skills
            .iter()
            .map(|skill| skill.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mut entries = vec![
        (KEY_NAME, name.to_string()),
        (KEY_DESCRIPTION, description.to_string()),
        (KEY_MODEL, model_id.to_string()),
        (KEY_PERMISSION, permission_level.to_string()),
        (KEY_SKILLS, skills_value),
        // Same trick as `skills`: `all` is the value of the key, not a second
        // key, so the file has one line per decision instead of two that can
        // contradict each other.
        (KEY_PLUGINS, scope_value(plugin_mode, plugin_ids)),
        (KEY_CONNECTORS, scope_value(connector_mode, connector_ids)),
    ];
    // 没有绑定就不写这一行：缺省与空列表都表示「没有绑定」，不制造一个空声明。
    if !knowledge_source_ids.is_empty() {
        entries.push((KEY_KNOWLEDGE, knowledge_source_ids.join(", ")));
    }
    // Only the *extra* choices are written. `model:` already names the default,
    // and repeating it here would make two lines that can disagree the moment
    // somebody edits one of them. A single-model agent therefore writes no
    // `models:` key at all, which is what every existing file looks like.
    let extras = model_choices(model_id, model_ids);
    if !extras.is_empty() {
        entries.push((KEY_MODELS, extras.join(", ")));
    }
    if let Some(avatar) = avatar.filter(|name| !name.trim().is_empty()) {
        entries.push((KEY_AVATAR, avatar.to_string()));
    }
    // `Follow` writes nothing: an absent key is how "inherit the workspace
    // default" is spelled, and writing `intents: ` with an empty value would be
    // a fourth state nobody can interpret.
    if let Some(value) = intent_mount_value(intent_mount) {
        entries.push((KEY_INTENTS, value));
    }
    // `None` writes nothing: an absent key is "no opinion", and writing
    // `tools: ` with an empty value would be a fourth state nobody can read.
    if let Some(value) = tool_policy_value(tool_policy) {
        entries.push((KEY_TOOLS, value));
    }
    entries
}

/// The entries of `model_ids` that `model_id` does not already name.
///
/// Trimmed, de-duplicated, order preserved. This is both what gets written to
/// `models:` and what the catalog reports as "the extra choices", so the file,
/// the wire value and the tool's schema all start from one list.
fn model_choices(model_id: &str, model_ids: &[String]) -> Vec<String> {
    let default = model_id.trim();
    let mut out: Vec<String> = Vec::new();
    for candidate in model_ids {
        let candidate = candidate.trim();
        if candidate.is_empty() || candidate == default {
            continue;
        }
        if out.iter().any(|known| known == candidate) {
            continue;
        }
        out.push(candidate.to_owned());
    }
    out
}

/// `all`, or the ids joined — the written form of a [`ScopeMode`] plus its list.
fn scope_value(mode: opencot_protocol::agents::ScopeMode, ids: &[String]) -> String {
    use opencot_protocol::agents::ScopeMode;
    match mode {
        ScopeMode::All => "all".to_string(),
        ScopeMode::Selected => ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn write_document(workspace_root: &Path, id: &str, text: &str) -> Result<()> {
    let directory = agent_dir(workspace_root, id);
    fs::create_dir_all(directory.join(MEMORY_DIR))
        .with_context(|| format!("create agent directory {}", directory.display()))?;
    fs::write(directory.join(DOCUMENT), text)
        .with_context(|| format!("write {DOCUMENT} for {id}"))
}

/// Remove an agent's directory.
///
/// Failure to remove is reported, not swallowed: an agent whose row is gone but
/// whose files remain is a directory the next `create` with the same id would
/// inherit.
pub fn remove_dir(workspace_root: &Path, id: &str) -> Result<()> {
    let directory = agent_dir(workspace_root, id);
    match fs::remove_dir_all(&directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", directory.display())),
    }
}

/// Create an agent: the file first, then the row.
///
/// The order matters. The file is the truth, so a crash between the two leaves
/// an agent that the next read discovers and indexes; the reverse order would
/// leave a row pointing at nothing.
pub fn create(
    conn: &Connection,
    workspace_id: &str,
    root: &Path,
    request: &AgentCreateRequest,
    now: i64,
) -> Result<Agent> {
    super::identity::check_directory(root, None)?;
    let id = match request.id.as_ref() {
        Some(explicit) => {
            let id = checked_id(explicit.as_str())?;
            if id_taken(conn, workspace_id, root, &id)? {
                return Err(anyhow!("agent {id} already exists"));
            }
            id
        }
        None => unique_id(conn, workspace_id, root, &slug_id(&request.name))?,
    };
    let body = if request.body.trim().is_empty() {
        scaffold_for(request.name.trim(), request.description.trim())
    } else {
        request.body.clone()
    };
    // A non-default mode on the request is an explicit choice; the default one
    // means "the caller said nothing", which is why it is passed as `None` and
    // the list decides.
    let explicit_mode = (request.skill_mode != SkillMode::Pinned).then_some(request.skill_mode);
    let (skill_mode, skills) = reconcile_skills(explicit_mode, &request.skill_ids, SkillMode::Pinned);
    let knowledge_ids = normalize_knowledge_ids(&request.knowledge_source_ids);
    let text = crate::front_matter::render(
        &front_matter_entries(
            request.name.trim(),
            request.description.trim(),
            request.model_id.trim(),
            &request.model_ids,
            request.permission_level.trim(),
            &skills,
            skill_mode,
            request.plugin_mode,
            &request.plugin_ids,
            request.connector_mode,
            &request.connector_ids,
            &knowledge_ids,
            &request.intent_mount,
            // A new agent has no opinion about tools; the key is written when
            // someone narrows the list, not as an empty claim at creation.
            &crate::tool_policy::AgentToolPolicy::unfiltered(),
            request.avatar.as_deref(),
        ),
        &body,
    );
    fs::create_dir_all(agents_dir(root))?;
    fs::create_dir(agent_dir(root, &id)).context("reserve agent directory")?;
    write_document(root, &id, &text)?;
    let mut agent = read_agent(root, &id, Some((now, now)))
        .ok_or_else(|| anyhow!("agent {id} vanished after write"))?;
    agent.agent_uid = super::identity::register(conn, workspace_id, &id)?;
    reindex(conn, workspace_id, &agent, root)?;
    Ok(agent)
}

/// Change an agent in place. `None` on a field means "leave it alone".
///
/// Editing is allowed even when sessions pin this agent: the pin records the
/// hash that was current when the session started, so a correction here changes
/// what the *next* session runs with and never what an old one did.
pub fn update(
    conn: &Connection,
    workspace_id: &str,
    root: &Path,
    request: &AgentUpdateRequest,
    _now: i64,
) -> Result<Option<Agent>> {
    let id = checked_id(request.agent_id.as_str())?;
    let Some(current) = get(conn, workspace_id, root, &id)? else {
        return Ok(None);
    };
    // `avatar` is doubly optional: outer `None` = untouched, inner `None` =
    // clear. A single `Option` cannot tell those apart on the wire.
    let avatar = match &request.avatar {
        None => current.avatar.clone(),
        Some(None) => None,
        Some(Some(name)) => Some(name.clone()),
    };
    let name = request.name.as_deref().unwrap_or(&current.name).trim();
    let description = request
        .description
        .as_deref()
        .unwrap_or(&current.description)
        .trim();
    let model_id = request
        .model_id
        .as_deref()
        .unwrap_or(&current.model_id)
        .trim();
    // `None` leaves the choices alone; `Some([])` is how the UI says "no choice"
    // — the two mean different things and a single empty vector would collapse
    // "untouched" into "cleared".
    let model_ids = request
        .model_ids
        .clone()
        .unwrap_or_else(|| current.model_ids.clone());
    let permission_level = request
        .permission_level
        .as_deref()
        .unwrap_or(&current.permission_level)
        .trim();
    let (skill_mode, skills) = reconcile_skills(
        request.skill_mode,
        &request.skill_ids.clone().unwrap_or(current.skill_ids.clone()),
        current.skill_mode,
    );
    // Plugin and connector scopes follow the same "None means leave it alone"
    // rule; they have no `auto` spelling to reconcile because the mode and the
    // list travel as separate fields on the wire.
    let plugin_mode = request.plugin_mode.unwrap_or(current.plugin_mode);
    let plugin_ids = request
        .plugin_ids
        .clone()
        .unwrap_or_else(|| current.plugin_ids.clone());
    let connector_mode = request.connector_mode.unwrap_or(current.connector_mode);
    let connector_ids = request
        .connector_ids
        .clone()
        .unwrap_or_else(|| current.connector_ids.clone());
    let knowledge_source_ids = request
        .knowledge_source_ids
        .clone()
        .map(|ids| normalize_knowledge_ids(&ids))
        .unwrap_or_else(|| current.knowledge_source_ids.clone());
    // One `Option` is enough here because the mount's three states live inside
    // `IntentMount` itself: `None` = leave the key alone, `Some(Follow)` = delete
    // it, `Some(Off)` = write `none`, `Some(Card)` = write `id@N`.
    let intent_mount = request
        .intent_mount
        .clone()
        .unwrap_or_else(|| current.intent_mount.clone());
    // `None` leaves the list alone; `Some(unfiltered)` is how the UI removes the
    // key when a person ticks everything back on.
    let tool_policy = request
        .tool_policy
        .clone()
        .unwrap_or_else(|| current.tool_policy.clone());
    // The body comes from the file unless the request replaces it. A field left
    // out must survive: an update that silently rewrote the persona to empty
    // would be the one edit nobody could undo from the UI.
    let body = match &request.body {
        Some(body) => body.clone(),
        None => read_body(root, &id),
    };
    let text = crate::front_matter::render(
        &front_matter_entries(
            name,
            description,
            model_id,
            &model_ids,
            permission_level,
            &skills,
            skill_mode,
            plugin_mode,
            &plugin_ids,
            connector_mode,
            &connector_ids,
            &knowledge_source_ids,
            &intent_mount,
            &tool_policy,
            avatar.as_deref(),
        ),
        &body,
    );
    write_document(root, &id, &text)?;
    let agent = read_agent(root, &id, Some((current.created_at, current.updated_at)))
        .ok_or_else(|| anyhow!("agent {id} vanished after write"))?;
    reindex(conn, workspace_id, &agent, root)?;
    get(conn, workspace_id, root, &id)
}

/// Delete an agent's directory and its row.
///
/// Returns false when the id was already gone. Old sessions keep their pin: the
/// composition row names the id and the hash, and a missing directory does not
/// make that pin a lie — it makes it a reference to an agent that no longer
/// exists, which is exactly what happened.
pub fn delete(
    conn: &Connection,
    workspace_id: &str,
    root: &Path,
    id: &str,
) -> Result<bool> {
    let id = checked_id(id)?;
    super::identity::check_directory(root, Some(&id))?;
    let existed = agent_dir(root, &id).try_exists()?;
    if existed && !super::identity::reserved(conn, workspace_id, &id)? {
        super::identity::register(conn, workspace_id, &id)?;
    }
    remove_dir(root, &id)?;
    super::identity::retire(conn, workspace_id, &id)?;
    conn.execute(
        "DELETE FROM agents WHERE workspace_id = ?1 AND id = ?2",
        params![workspace_id, id],
    )?;
    Ok(existed)
}

/* ── persona ────────────────────────────────────────────────────────────── */

/// The persona block for a session, or `None` when it has no usable pin.
///
/// This is the **only** path by which `AGENT.md` reaches a model. Three facts
/// come out of one read, which is why it is a single function rather than three
/// callers each querying what they need:
///
///   - which agent the session pinned (`agent_id`),
///   - the body as it is on disk now,
///   - whether that body is still the one the session was pinned to.
///
/// That last one is the whole point. The pinned hash and the file's current hash
/// are compared here and the difference is stated **in the prompt** rather than
/// left for someone to notice: a session that silently starts behaving
/// differently because its agent was edited is the failure the pin exists to
/// prevent, and a warning nobody reads is not a warning.
///
/// A `legacy` session (or one with no composition row) gets `None`. It never
/// acquires a persona retroactively.
/// Which agent a session pinned, if any.
///
/// Separate from [`persona_section`] because two callers want different halves
/// of the same lookup: the prompt wants the body, and the memory layer wants the
/// directory it belongs to. Returning the id rather than the text keeps "which
/// agent is this" answerable without reading `AGENT.md`.
pub fn pinned_agent_id(conn: &Connection, session_id: &str) -> Option<String> {
    crate::session::composition::load(conn, session_id)
        .ok()
        .and_then(|stored| stored.snapshot.agent_id.map(|id| id.as_str().to_string()))
}

pub fn persona_section(
    conn: &Connection,
    workspace_id: &str,
    workspace_root: &Path,
    session_id: &str,
) -> Option<String> {
    let stored = crate::session::composition::load(conn, session_id).ok()?;
    let pinned_agent = stored.snapshot.agent_id.as_ref()?.as_str().to_string();
    let pinned_hash = stored
        .snapshot
        .agent_content_hash
        .clone()
        .unwrap_or_default();
    let body = read_body(workspace_root, &pinned_agent);
    let current_hash = read_hash(workspace_root, &pinned_agent);
    // The agent's *name* is the same in every workspace — "WS Reviewer" is a
    // role, not a directory — so the prompt has to say which repository this
    // run is in. It goes here rather than in `AGENT.md` because it is a fact
    // about the run, not a decision somebody made about the agent.
    let mut section = format!("Agent persona — {pinned_agent}\n");
    if let Some(name) = workspace_name(conn, workspace_id) {
        section.push_str(&format!("Workspace: {name}\n"));
    }
    if !pinned_hash.is_empty() && pinned_hash != current_hash {
        // Say it plainly: the text below is not what this session started with.
        // Two histories are worth distinguishing — the file was edited, or the
        // file is gone — because "gone" is not a drift value, it is an absence,
        // and `short_hash("")` would render as an empty placeholder.
        section.push_str("Note: AGENT.md has changed since this session was pinned (pinned ");
        section.push_str(&short_hash(&pinned_hash));
        if current_hash.is_empty() {
            section.push_str(", and the file is gone now).\n\n");
        } else {
            section.push_str(", now ");
            section.push_str(&short_hash(&current_hash));
            section.push_str(
                "). What follows is the current file, not the version this \
                 conversation began with.\n\n",
            );
        }
    } else {
        section.push('\n');
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        section.push_str("(no AGENT.md — the agent has no written persona)");
        return Some(section);
    }
    // Say when nobody has written this agent's persona yet.
    //
    // The default body is real, usable text (role, boundaries, how to work), so
    // it stays in force — an agent with no boundaries at all would be worse. But
    // a reader has to be able to tell "someone decided this" from "the product
    // shipped this", otherwise the first edit looks like a change of mind rather
    // than the first decision.
    let unwritten = get(conn, workspace_id, workspace_root, &pinned_agent)
        .ok()
        .flatten()
        .is_some_and(|agent| is_unwritten(&body, &agent.name, &agent.description));
    if unwritten {
        section.push_str(
            "(This agent still carries the defaults it was created with; nobody has \n\
             written its AGENT.md yet. Treat the role below as a starting point, not \n\
             as a decision that was made about it.)\n\n",
        );
    }
    match truncate_on_char_boundary(trimmed, PERSONA_BUDGET) {
        Some(text) => {
            section.push_str(text);
            section.push_str(&format!(
                "\n\n…[AGENT.md truncated at {} KB]",
                PERSONA_BUDGET / 1024
            ));
        }
        None => section.push_str(trimmed),
    }
    Some(section)
}

/// A workspace's display name, when the host still knows it.
///
/// `None` for a workspace the host does not have — an unregistered id, or one
/// whose row was removed. The prompt then simply omits the line, which is
/// better than naming a workspace that may not exist.
fn workspace_name(conn: &Connection, workspace_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT name FROM workspaces WHERE id = ?1",
        params![workspace_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .map(|name| name.trim().to_string())
    .filter(|name| !name.is_empty())
}

/// First 12 hex chars, which is enough to tell two revisions apart in a prompt
/// and short enough not to become the most interesting thing in it.
fn short_hash(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

/// `Some(cut)` when `text` is longer than `budget` bytes, `None` when it fits.
fn truncate_on_char_boundary(text: &str, budget: usize) -> Option<&str> {
    if text.len() <= budget {
        return None;
    }
    let mut cut = budget;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(&text[..cut])
}

/* ── RPC ────────────────────────────────────────────────────────────────── */

fn invalid_params(error: impl std::fmt::Display) -> Value {
    serde_json::json!({ "code": -32602, "message": error.to_string() })
}

fn storage_error(error: impl std::fmt::Display) -> Value {
    serde_json::json!({ "code": -32001, "message": error.to_string() })
}

fn not_found(workspace_id: &str, id: &str) -> Value {
    serde_json::json!({
        "code": -32004,
        "message": format!("agent not found in workspace {workspace_id}: {id}")
    })
}

/// The workspace root for an id, or a JSON-RPC error naming it.
fn workspace_root(state: &crate::HostState, workspace_id: &str) -> Result<PathBuf, Value> {
    let root = state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id = ?1",
            params![workspace_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?
        .map(PathBuf::from)
        .ok_or_else(|| {
            serde_json::json!({
                "code": -32004,
                "message": format!("workspace not found: {workspace_id}")
            })
        })?;
    crate::resource::check_registration(&state.runtime, workspace_id, &root)?;
    Ok(root)
}

/// `agent.*` RPC surface.
///
/// The response shapes are the `opencot_protocol::commands` DTOs verbatim, so
/// the renderer parses exactly what the protocol declares.
pub fn route(
    state: &mut crate::HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    let mut resolved;
    let params = if method.starts_with("agent.") && params.get("agentUid").is_some() {
        if method == "agent.create" {
            return Some(Err(invalid_params("agentUid is assigned by the host")));
        }
        let workspace = params
            .get("workspaceId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = match super::identity::resolve(
            &state.runtime,
            workspace,
            &params["agentUid"],
            params["agentId"].as_str(),
        ) {
            Ok(id) => id,
            Err(error) => return Some(Err(error)),
        };
        resolved = params.clone();
        resolved["agentId"] = Value::String(id);
        &resolved
    } else {
        params
    };
    let result = match method {
        opencot_protocol::commands::AGENT_LIST_METHOD => rpc_list(state, params),
        opencot_protocol::commands::AGENT_GET_METHOD => rpc_get(state, params),
        opencot_protocol::commands::AGENT_CREATE_METHOD => rpc_create(state, params),
        opencot_protocol::commands::AGENT_UPDATE_METHOD => rpc_update(state, params),
        opencot_protocol::commands::AGENT_DELETE_METHOD => rpc_delete(state, params),
        opencot_protocol::commands::AGENT_MEMORY_FILES_METHOD => rpc_memory_files(state, params),
        opencot_protocol::commands::AGENT_MEMORY_FILE_GET_METHOD => {
            rpc_memory_file_get(state, params)
        }
        opencot_protocol::commands::AGENT_MEMORY_FILE_PUT_METHOD => {
            rpc_memory_file_put(state, params)
        }
        _ => return None,
    };
    Some(result)
}

fn rpc_list(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let request = serde_json::from_value::<opencot_protocol::commands::AgentListRequest>(
        params.clone(),
    )
    .map_err(invalid_params)?;
    request.validate().map_err(invalid_params)?;
    let workspace_id = request.workspace_id.as_str().to_string();
    let root = workspace_root(state, &workspace_id)?;
    let agents =
        list(&state.runtime, &workspace_id, &root).map_err(storage_error)?;
    serde_json::to_value(opencot_protocol::commands::AgentListResponse { agents })
        .map_err(storage_error)
}

/// `agent.memory.files` — what this agent carries into every turn.
///
/// Reports the two layers separately rather than only the winner: "the persona
/// file is empty, so the workspace copy is what is live" is a different state
/// from "the persona file exists", and an editor that showed only the merged
/// answer could not tell the user which one they are about to change.
fn rpc_memory_files(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("workspaceId is required"))?;
    let agent_id = params
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("agentId is required"))?;
    let root = workspace_root(state, workspace_id)?;
    let agent_id = checked_id(agent_id).map_err(invalid_params)?;
    super::identity::check_directory(&root, Some(&agent_id)).map_err(storage_error)?;
    let persona_dir = agent_memory_dir(&root, &agent_id);
    Ok(serde_json::json!({
        "agentId": agent_id,
        "personaDir": persona_dir.to_string_lossy(),
        "workspaceDir": crate::memory_files::memory_dir(&root).to_string_lossy(),
        "persona": memory_files_json(&crate::memory_files::CoreMemory::load_dir(&persona_dir)),
        "workspace": memory_files_json(&crate::memory_files::CoreMemory::load(&root)),
    }))
}

fn memory_files_json(memory: &crate::memory_files::CoreMemory) -> Value {
    Value::Array(
        memory
            .files
            .iter()
            .map(|file| {
                serde_json::json!({
                    "name": file.name,
                    "bytes": file.bytes,
                    "budget": file.budget,
                    "warn": file.warn,
                    "truncated": file.truncated,
                    "error": file.error,
                })
            })
            .collect(),
    )
}

/// One of the three always-loaded files, addressed by name and layer.
///
/// The name is checked against the known set rather than joined onto a path: an
/// editor that accepted `../../AGENT.md` would be a way to rewrite any file the
/// user owns, and there is no reason for the set to be open.
fn memory_file_path(
    state: &crate::HostState,
    params: &Value,
) -> Result<(PathBuf, &'static str), Value> {
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("workspaceId is required"))?;
    let agent_id = params
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_params("agentId is required"))?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let known: [&'static str; 3] = [
        crate::memory_files::IDENTITY,
        crate::memory_files::STATE,
        crate::memory_files::REFERENCES,
    ];
    let name = *known
        .iter()
        .find(|candidate| **candidate == name)
        .ok_or_else(|| {
            invalid_params(format!(
                "name must be one of {}",
                known.join(", ")
            ))
        })?;
    let layer = params
        .get("layer")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("persona");
    let root = workspace_root(state, workspace_id)?;
    super::identity::check_directory(&root, Some(&checked_id(agent_id).map_err(invalid_params)?))
        .map_err(storage_error)?;
    let directory = match layer {
        "persona" => agent_memory_dir(&root, &checked_id(agent_id).map_err(invalid_params)?),
        "workspace" => crate::memory_files::memory_dir(&root),
        other => {
            return Err(invalid_params(format!(
                "layer must be persona or workspace, not {other}"
            )))
        }
    };
    Ok((directory.join(name), name))
}

/// `agent.memory.file.get` — the text of one memory file.
fn rpc_memory_file_get(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let (path, name) = memory_file_path(state, params)?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    Ok(serde_json::json!({
        "name": name,
        "path": path.to_string_lossy(),
        "text": text,
        "bytes": text.len(),
    }))
}

/// `agent.memory.file.put` — replace one memory file.
///
/// Over-budget content is written, not refused: the reader truncates and the
/// detail pane shows the overage, so the user can see what they did and shorten
/// it. Refusing here would hide their edit behind a number they cannot see while
/// typing.
fn rpc_memory_file_put(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let (path, name) = memory_file_path(state, params)?;
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params("text is required"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| storage_error(format!("create {}: {error}", parent.display())))?;
    }
    std::fs::write(&path, text)
        .map_err(|error| storage_error(format!("write {}: {error}", path.display())))?;
    let budget = crate::memory_files::budget_for(name);
    Ok(serde_json::json!({
        "name": name,
        "path": path.to_string_lossy(),
        "bytes": text.len(),
        "budget": budget,
        "truncated": text.len() > budget,
    }))
}

fn rpc_get(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let request =
        serde_json::from_value::<opencot_protocol::commands::AgentGetRequest>(params.clone())
            .map_err(invalid_params)?;
    request.validate().map_err(invalid_params)?;
    let workspace_id = request.workspace_id.as_str().to_string();
    let id = request.agent_id.as_str().to_string();
    let root = workspace_root(state, &workspace_id)?;
    let agent = get(&state.runtime, &workspace_id, &root, &id)
        .map_err(storage_error)?
        .ok_or_else(|| not_found(&workspace_id, &id))?;
    let body = read_body(&root, &id);
    serde_json::to_value(opencot_protocol::commands::AgentGetResponse { agent, body })
        .map_err(storage_error)
}

fn rpc_create(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let request =
        serde_json::from_value::<opencot_protocol::commands::AgentCreateRequest>(params.clone())
            .map_err(invalid_params)?;
    request.validate().map_err(invalid_params)?;
    let workspace_id = request.workspace_id.as_str().to_string();
    let root = workspace_root(state, &workspace_id)?;
    let agent = if let Some(key) = params.get("requestId") {
        let key = key
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 128)
            .ok_or_else(|| invalid_params("invalid requestId"))?;
        let hash = hash_of(&serde_json::to_vec(&request).map_err(invalid_params)?);
        let tx = state.runtime.transaction().map_err(storage_error)?;
        let previous: Option<(String,String)> = tx.query_row(
            "SELECT agent_id,request_hash FROM agent_identities WHERE workspace_id=? AND request_id=?",
            params![workspace_id,key], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional().map_err(storage_error)?;
        let agent = if let Some((id, original)) = previous {
            if hash != original {
                return Err(invalid_params(
                    "requestId already used with different parameters",
                ));
            }
            get(&tx, &workspace_id, &root, &id)
                .map_err(storage_error)?
                .ok_or_else(|| not_found(&workspace_id, &id))?
        } else {
            let agent = create(&tx, &workspace_id, &root, &request, crate::now_ms())
                .map_err(storage_error)?;
            tx.execute(
                "UPDATE agent_identities SET request_id=?, request_hash=? WHERE uid=?",
                params![key, hash, agent.agent_uid],
            )
            .map_err(storage_error)?;
            agent
        };
        tx.commit().map_err(storage_error)?;
        agent
    } else {
        create(
            &state.runtime,
            &workspace_id,
            &root,
            &request,
            crate::now_ms(),
        )
        .map_err(storage_error)?
    };
    let body = read_body(&root, agent.id.as_str());
    serde_json::to_value(opencot_protocol::commands::AgentGetResponse { agent, body })
        .map_err(storage_error)
}

fn rpc_update(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let request =
        serde_json::from_value::<opencot_protocol::commands::AgentUpdateRequest>(params.clone())
            .map_err(invalid_params)?;
    request.validate().map_err(invalid_params)?;
    if request.is_empty() {
        return Err(invalid_params("agent.update needs at least one field to change"));
    }
    let workspace_id = request.workspace_id.as_str().to_string();
    let id = request.agent_id.as_str().to_string();
    let root = workspace_root(state, &workspace_id)?;
    let agent = update(&state.runtime, &workspace_id, &root, &request, crate::now_ms())
        .map_err(storage_error)?
        .ok_or_else(|| not_found(&workspace_id, &id))?;
    let body = read_body(&root, &id);
    serde_json::to_value(opencot_protocol::commands::AgentUpdateResponse { agent, body })
        .map_err(storage_error)
}

fn rpc_delete(state: &mut crate::HostState, params: &Value) -> Result<Value, Value> {
    let request =
        serde_json::from_value::<opencot_protocol::commands::AgentDeleteRequest>(params.clone())
            .map_err(invalid_params)?;
    request.validate().map_err(invalid_params)?;
    let workspace_id = request.workspace_id.as_str().to_string();
    let root = workspace_root(state, &workspace_id)?;
    let deleted = delete(
        &state.runtime,
        &workspace_id,
        &root,
        request.agent_id.as_str(),
    )
    .map_err(storage_error)?;
    serde_json::to_value(opencot_protocol::commands::AgentDeleteResponse { deleted })
        .map_err(storage_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Connection, tempfile::TempDir) {
        let directory = tempfile::tempdir().expect("tempdir");
        let state = crate::HostState::open(directory.path().join("runtime.sqlite")).expect("open");
        let conn = state.runtime;
        (conn, directory)
    }

    fn create_request(name: &str) -> AgentCreateRequest {
        AgentCreateRequest {
            workspace_id: WorkspaceId::new("ws-1"),
            id: None,
            name: name.into(),
            description: String::new(),
            avatar: None,
            model_id: "deepseek-chat".into(),
            model_ids: Vec::new(),
            permission_level: "ask".into(),
            skill_ids: Vec::new(),
            skill_mode: Default::default(),
            plugin_mode: Default::default(),
            plugin_ids: Vec::new(),
            connector_mode: Default::default(),
            connector_ids: Vec::new(),
            knowledge_source_ids: Vec::new(),
            intent_mount: Default::default(),
            body: String::new(),
        }
    }

    /// `AgentUpdateRequest` has a required `agent_id`, so it cannot derive
    /// `Default`; the tests want "change one field" and this is that.
    fn update_request(id: &AgentId) -> AgentUpdateRequest {
        AgentUpdateRequest {
            agent_id: id.clone(),
            workspace_id: WorkspaceId::new("ws-1"),
            name: None,
            description: None,
            avatar: None,
            model_id: None,
            model_ids: None,
            permission_level: None,
            skill_ids: None,
            skill_mode: None,
            plugin_mode: None,
            plugin_ids: None,
            connector_mode: None,
            knowledge_source_ids: None,
            connector_ids: None,
            intent_mount: None,
            tool_policy: None,
            body: None,
        }
    }

    fn list_in(conn: &Connection, root: &Path, workspace: &str) -> Vec<Agent> {
        list(conn, workspace, root).expect("list")
    }

    /// Everything the app owns about a workspace lives under one directory, and
    /// `agents/` at the repository root is a name projects already use for their
    /// own things. A regression here would put our folders in the way of theirs.
    #[test]
    fn agents_live_under_the_workspace_state_directory() {
        let root = Path::new("ws");
        assert_eq!(agents_dir(root), root.join(".opencot").join("agents"));
        assert_eq!(
            agent_dir(root, "agent.reviewer"),
            root.join(".opencot").join("agents").join("agent.reviewer")
        );
    }

    /// "Let the run choose" has to survive a round trip through the file, and it
    /// must not be mistaken for a skill whose id is `auto`.
    #[test]
    fn knowledge_sources_round_trip_through_front_matter() {
        let (conn, root) = setup();
        let root = root.path();
        let mut create_req = create_request("Support");
        create_req.knowledge_source_ids = vec![
            "ksrc_alpha".to_string(),
            " ksrc_beta ".to_string(),
            "ksrc_alpha".to_string(),
        ];
        let agent = create(&conn, "ws-1", root, &create_req, 1).unwrap();
        assert_eq!(agent.knowledge_source_ids, vec!["ksrc_alpha", "ksrc_beta"]);
        assert_eq!(
            read_knowledge_source_ids(root, agent.id.as_str()),
            vec!["ksrc_alpha", "ksrc_beta"]
        );
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(text.contains("knowledge: ksrc_alpha, ksrc_beta"), "{text}");

        let update = AgentUpdateRequest {
            knowledge_source_ids: Some(vec!["ksrc_beta".to_string()]),
            ..update_request(&agent.id)
        };
        let updated = update_agent_for_test(&conn, root, &update, 2);
        assert_eq!(updated.knowledge_source_ids, vec!["ksrc_beta"]);

        let cleared = AgentUpdateRequest {
            knowledge_source_ids: Some(Vec::new()),
            ..update_request(&agent.id)
        };
        let cleared = update_agent_for_test(&conn, root, &cleared, 3);
        assert!(cleared.knowledge_source_ids.is_empty());
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(!text.contains("knowledge:"), "{text}");
    }

    fn update_agent_for_test(
        conn: &Connection,
        root: &Path,
        request: &AgentUpdateRequest,
        now: i64,
    ) -> Agent {
        update(conn, "ws-1", root, request, now)
            .unwrap()
            .expect("agent exists")
    }

    #[test]
    fn skills_auto_is_a_mode_not_a_skill_id() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();

        let request = AgentUpdateRequest {
            skill_ids: Some(vec![
                SkillId::new("auto"),
                SkillId::new("skill.diff-review"),
            ]),
            ..update_request(&agent.id)
        };
        let updated = update(&conn, "ws-1", root, &request, 2).unwrap().unwrap();
        assert_eq!(updated.skill_mode, SkillMode::Auto);
        assert!(
            updated.skill_ids.is_empty(),
            "`auto` must not survive as a skill id: {:?}",
            updated.skill_ids
        );

        // The file says what a person would write, and reads back the same way.
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(text.contains("skills: auto"), "{text}");

        let back = get(&conn, "ws-1", root, agent.id.as_str()).unwrap().unwrap();
        assert_eq!(back.skill_mode, SkillMode::Auto);
    }

    #[test]
    fn a_pinned_list_and_auto_do_not_coexist() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        // Switching back to a list clears the mode: two states, never both.
        let request = AgentUpdateRequest {
            skill_ids: Some(vec![SkillId::new("skill.diff-review")]),
            ..update_request(&agent.id)
        };
        let updated = update(&conn, "ws-1", root, &request, 2).unwrap().unwrap();
        assert_eq!(updated.skill_mode, SkillMode::Pinned);
        assert_eq!(updated.skill_ids.len(), 1);
    }

    #[test]
    fn a_new_agent_is_a_file_with_front_matter_and_a_memory_directory() {        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).expect("create");

        assert_eq!(agent.id.as_str(), "agent.reviewer");
        let document = document_path(root, agent.id.as_str());
        assert!(document.exists());
        assert!(agent_dir(root, agent.id.as_str()).join(MEMORY_DIR).is_dir());
        let text = fs::read_to_string(&document).unwrap();
        assert!(text.starts_with("---\n"), "{text}");
        assert!(text.contains("name: Reviewer"), "{text}");
        assert!(text.contains("model: deepseek-chat"), "{text}");
        assert_eq!(agent.content_hash.len(), 64, "sha256 hex");
        // Skills are declared, not derived from anything.
        assert!(agent.skill_ids.is_empty());
    }

    #[test]
    fn intents_spellings_map_to_the_three_mount_states() {
        // No key at all is its own state: "inherit the workspace default".
        assert_eq!(parse_intent_mount(None), IntentMount::Follow);
        assert_eq!(parse_intent_mount(Some("  ")), IntentMount::Follow);
        assert_eq!(parse_intent_mount(Some("none")), IntentMount::Off);
        assert_eq!(parse_intent_mount(Some("NONE")), IntentMount::Off);
        assert_eq!(
            parse_intent_mount(Some("basic")),
            IntentMount::Card {
                card_id: "basic".into(),
                version: None
            }
        );
        assert_eq!(
            parse_intent_mount(Some("basic@2")),
            IntentMount::Card {
                card_id: "basic".into(),
                version: Some(2)
            }
        );
    }

    /// A typo must not make the agent unopenable, and it must not silently
    /// become "mount nothing" either — following the default is the state that
    /// cannot surprise anyone.
    #[test]
    fn an_unreadable_intents_value_falls_back_to_follow() {
        for value in ["basic@", "basic@0", "basic@x", "@/2", "a/b", "@3"] {
            assert_eq!(
                parse_intent_mount(Some(value)),
                IntentMount::Follow,
                "{value}"
            );
        }
    }

    #[test]
    fn the_mount_is_written_back_in_the_same_spelling() {
        assert_eq!(intent_mount_value(&IntentMount::Follow), None);
        assert_eq!(intent_mount_value(&IntentMount::Off).as_deref(), Some("none"));
        assert_eq!(
            intent_mount_value(&IntentMount::Card {
                card_id: "basic".into(),
                version: None
            })
            .as_deref(),
            Some("basic")
        );
        assert_eq!(
            intent_mount_value(&IntentMount::Card {
                card_id: "basic".into(),
                version: Some(7)
            })
            .as_deref(),
            Some("basic@7")
        );
    }

    #[test]
    fn creating_with_a_mount_writes_the_key_and_reading_returns_it() {
        let (conn, root) = setup();
        let root = root.path();
        let mut request = create_request("Reviewer");
        request.intent_mount = IntentMount::Card {
            card_id: "basic".into(),
            version: Some(2),
        };
        let agent = create(&conn, "ws-1", root, &request, 1).expect("create");
        assert_eq!(
            agent.intent_mount,
            IntentMount::Card {
                card_id: "basic".into(),
                version: Some(2)
            }
        );
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(text.contains("intents: basic@2"), "{text}");
    }

    /// Going back to the workspace default means the key disappears, not that it
    /// carries an empty value — the two read differently on the next load.
    #[test]
    fn clearing_the_mount_removes_the_key() {
        let (conn, root) = setup();
        let root = root.path();
        let mut request = create_request("Reviewer");
        request.intent_mount = IntentMount::Card {
            card_id: "basic".into(),
            version: None,
        };
        let agent = create(&conn, "ws-1", root, &request, 1).expect("create");

        let mut clear = update_request(&agent.id);
        clear.intent_mount = Some(IntentMount::Follow);
        let updated = update(&conn, "ws-1", root, &clear, 2)
            .expect("update")
            .expect("agent");
        assert_eq!(updated.intent_mount, IntentMount::Follow);
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(!text.contains("intents:"), "{text}");
    }

    #[test]
    fn an_update_without_the_field_leaves_the_mount_alone() {
        let (conn, root) = setup();
        let root = root.path();
        let mut request = create_request("Reviewer");
        request.intent_mount = IntentMount::Off;
        let agent = create(&conn, "ws-1", root, &request, 1).expect("create");

        let mut rename = update_request(&agent.id);
        rename.name = Some("Renamed".into());
        let updated = update(&conn, "ws-1", root, &rename, 2)
            .expect("update")
            .expect("agent");
        assert_eq!(updated.intent_mount, IntentMount::Off);
        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(text.contains("intents: none"), "{text}");
    }

    /// The switchable set is written as *extras* under `models:` while `model:`
    /// stays the default, and reading it back yields the whole set.
    ///
    /// Writing the default into the list too would give the file two lines that
    /// can disagree — the exact drift `Agent::models_it_may_use` exists to
    /// prevent — so this pins both halves.
    #[test]
    fn the_model_list_is_written_as_extras_and_reads_back_whole() {
        let (conn, root) = setup();
        let root = root.path();
        let mut request = create_request("Reviewer");
        request.model_ids = vec![
            "MiniMax-M3".into(), // the default, deliberately repeated
            "MiniMax-M4".into(),
            " MiniMax-M4 ".into(), // trimmed duplicate
            String::new(),         // dropped
        ];
        let agent = create(&conn, "ws-1", root, &request, 1).expect("create");

        let text = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(
            text.contains("model: deepseek-chat"),
            "the default stays on its own line: {text}"
        );
        let models_line = text
            .lines()
            .find(|line| line.starts_with("models:"))
            .unwrap_or_else(|| panic!("no models line: {text}"));
        assert_eq!(models_line.trim(), "models: MiniMax-M3, MiniMax-M4");

        let reread = get(&conn, "ws-1", root, agent.id.as_str())
            .expect("reindex")
            .expect("agent");
        assert_eq!(
            reread.models_it_may_use(),
            vec!["deepseek-chat", "MiniMax-M3", "MiniMax-M4"],
            "the default leads the set, whatever the file order"
        );

        // Clearing the list removes the line rather than writing an empty one.
        let mut clear = update_request(&reread.id);
        clear.model_ids = Some(Vec::new());
        let cleared = update(&conn, "ws-1", root, &clear, 2).expect("update").expect("agent");
        assert_eq!(cleared.models_it_may_use(), vec!["deepseek-chat"]);
        let text = fs::read_to_string(document_path(root, cleared.id.as_str())).unwrap();
        assert!(!text.contains("\nmodels:"), "{text}");
    }

    #[test]
    fn two_workspaces_may_hold_an_agent_of_the_same_name() {        let (conn, root) = setup();
        let first = root.path().join("alpha");
        let second = root.path().join("beta");
        let one = create(&conn, "ws-a", &first, &create_request("Reviewer"), 1).unwrap();
        let two = create(&conn, "ws-b", &second, &create_request("Reviewer"), 1).unwrap();

        // Same directory alias, distinct identities.
        assert_eq!(one.id, two.id);
        assert_ne!(one.agent_uid, two.agent_uid);
        assert_eq!(list_in(&conn, &first, "ws-a").len(), 1);
        assert_eq!(list_in(&conn, &second, "ws-b").len(), 1);
        // The directory each one points at is its own tree.
        assert!(one.workspace_dir.contains("alpha"));
        assert!(two.workspace_dir.contains("beta"));
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM agents", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 2, "one row per (workspace, id)");
    }

    #[test]
    fn the_file_is_the_truth_even_when_it_changed_outside_the_host() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let before = agent.content_hash;

        // A `git pull`, a hand edit, a checkout: all the same to this code.
        fs::write(
            document_path(root, agent.id.as_str()),
            "---\nname: Strict reviewer\nmodel: gpt-4.1\nskills: skill.diff-review, skill.git\n---\n\n# Role\n\nReads diffs.\n",
        )
        .unwrap();

        let reread = get(&conn, "ws-1", root, agent.id.as_str()).unwrap().unwrap();
        assert_eq!(reread.name, "Strict reviewer");
        assert_eq!(reread.model_id, "gpt-4.1");
        assert_eq!(
            reread
                .skill_ids
                .iter()
                .map(|skill| skill.as_str())
                .collect::<Vec<_>>(),
            vec!["skill.diff-review", "skill.git"]
        );
        assert_ne!(reread.content_hash, before);
        // The row agrees with the file, because a read reindexes.
        assert_eq!(list_in(&conn, root, "ws-1")[0].name, "Strict reviewer");
    }

    /// The hash pins the persona, not the metadata: renaming an agent must not
    /// look like a persona change to a session that pinned it.
    #[test]
    fn the_content_hash_covers_the_body_only() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let request = AgentUpdateRequest {
            name: Some("Renamed".into()),
            ..update_request(&agent.id)
        };
        let renamed = update(&conn, "ws-1", root, &request, 2).unwrap().unwrap();
        assert_eq!(renamed.name, "Renamed");
        assert_eq!(renamed.content_hash, agent.content_hash);

        let request = AgentUpdateRequest {
            body: Some("# Role\n\nNow reviews everything.\n".into()),
            ..update_request(&agent.id)
        };
        let edited = update(&conn, "ws-1", root, &request, 3).unwrap().unwrap();
        assert_ne!(edited.content_hash, agent.content_hash);
    }

    #[test]
    fn an_update_that_omits_the_body_keeps_the_persona() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let request = AgentUpdateRequest {
            model_id: Some("claude-sonnet".into()),
            ..update_request(&agent.id)
        };
        update(&conn, "ws-1", root, &request, 2).unwrap().unwrap();
        assert!(read_body(root, agent.id.as_str()).contains("# Role"));
    }

    #[test]
    fn a_directory_without_a_document_is_not_an_agent() {
        let (conn, root) = setup();
        let root = root.path();
        create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        fs::create_dir_all(agent_dir(root, "agent.stray")).unwrap();
        let agents = list_in(&conn, root, "ws-1");
        assert_eq!(agents.len(), 1, "{agents:?}");
        assert_eq!(agents[0].id.as_str(), "agent.reviewer");
    }

    #[test]
    fn an_avatar_dropped_into_the_directory_is_found() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        assert_eq!(agent.avatar, None);
        fs::write(agent_dir(root, agent.id.as_str()).join("avatar.png"), b"png").unwrap();
        let reread = get(&conn, "ws-1", root, agent.id.as_str()).unwrap().unwrap();
        assert_eq!(reread.avatar.as_deref(), Some("avatar.png"));
    }

    #[test]
    fn deleting_removes_the_directory_and_the_row() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        assert!(delete(&conn, "ws-1", root, agent.id.as_str()).unwrap());
        assert!(!agent_dir(root, agent.id.as_str()).exists());
        assert!(get(&conn, "ws-1", root, agent.id.as_str()).unwrap().is_none());
        // Idempotent: deleting twice is not an error.
        assert!(!delete(&conn, "ws-1", root, agent.id.as_str()).unwrap());
    }

    #[test]
    fn the_prompt_names_the_workspace_the_run_is_in() {
        let (conn, root) = setup();
        let root = root.path();
        conn.execute(
            "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
             VALUES ('ws-1', 'xa-handover', ?1, 0, 0)",
            [root.to_string_lossy().to_string()],
        )
        .expect("workspace row");
        let agent = create(&conn, "ws-1", root, &create_request("WS Reviewer"), 1).unwrap();
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(agent.id.clone()),
            agent_content_hash: Some(agent.content_hash.clone()),
            model_id: Some(agent.model_id.clone()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&conn, "sess-1", &snapshot, 1).expect("pin");

        // Every workspace's agent is called the same thing, so the prompt has to
        // say which repository this run is in — otherwise the model cannot tell
        // two of its own conversations apart.
        let section = persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(section.contains("Workspace: xa-handover"), "{section}");
    }

    #[test]
    fn a_pinned_session_carries_its_agents_persona() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(agent.id.clone()),
            agent_content_hash: Some(agent.content_hash.clone()),
            model_id: Some(agent.model_id.clone()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&conn, "sess-1", &snapshot, 1).expect("pin");

        let section = persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(section.contains("Agent persona — agent.reviewer"), "{section}");
        assert!(section.contains("# Role"), "{section}");
        assert!(!section.contains("AGENT.md has changed"), "{section}");
    }

    #[test]
    fn a_fresh_agent_says_its_persona_is_still_the_default() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(agent.id.clone()),
            agent_content_hash: Some(agent.content_hash.clone()),
            model_id: Some(agent.model_id.clone()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&conn, "sess-1", &snapshot, 1).expect("pin");

        // The default body is usable, so it is injected — but the section has to
        // say nobody chose it, or the first edit reads as a change of mind
        // rather than the first decision.
        let section = persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(section.contains("nobody has"), "{section}");
        // No description in this fixture, so the opening is the fallback form.
        assert!(section.contains("You are Reviewer,"), "{section}");
        assert!(section.contains("# Boundaries"), "{section}");

        // One character of real writing and the caveat is gone.
        let request = AgentUpdateRequest {
            body: Some("# Role\n\nYou are Reviewer. You read diffs.\n".into()),
            ..update_request(&agent.id)
        };
        update(&conn, "ws-1", root, &request, 2).unwrap();
        let written = persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(!written.contains("nobody has"), "{written}");
    }

    #[test]
    fn a_placeholder_body_is_upgraded_the_first_time_the_agent_is_read() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        // Put back the placeholder the way an agent created before the usable
        // template still has it.
        let legacy = format!(
            "---\nname: Reviewer\ndescription: \nmodel: deepseek-chat\n---\n\n{LEGACY_SCAFFOLD}"
        );
        fs::write(document_path(root, agent.id.as_str()), &legacy).unwrap();

        let read = list(&conn, "ws-1", root).expect("list");
        let body = read_body(root, agent.id.as_str());
        assert!(body.contains("You are Reviewer"), "{body}");
        assert!(!body.contains("two or three sentences"), "{body}");

        // The header is untouched: the migration replaces the body only.
        let raw = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(raw.starts_with("---\nname: Reviewer\ndescription: \nmodel: deepseek-chat\n---"), "{raw}");
    }

    #[test]
    fn a_body_somebody_wrote_is_never_touched_by_the_migration() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let written = "# Role\n\nI review diffs for correctness.\n";
        let text = format!("---\nname: Reviewer\n---\n\n{written}");
        fs::write(document_path(root, agent.id.as_str()), &text).unwrap();

        list(&conn, "ws-1", root).expect("list");
        let raw = fs::read_to_string(document_path(root, agent.id.as_str())).unwrap();
        assert!(raw.contains("I review diffs"), "{raw}");
    }

    #[test]
    fn an_agent_created_before_the_usable_template_is_still_flagged() {
        // The old body is pure fill-in prompts. Now that it reaches the prompt,
        // leaving it undetected would inject "Who this agent is, in two or three
        // sentences" as if it were an identity, forever.
        assert!(is_unwritten(
            "# Role\n\nWho this agent is, in two or three sentences.\n\n# Boundaries\n\n\
             What it must never do without asking.\n\n# How to work\n\n\
             What it should do first, what it should check, what it should refuse.\n",
            "Reviewer",
            "",
        ));
        // Anything a person actually wrote is not the template, even if it is
        // short enough to look like one.
        assert!(!is_unwritten("# Role\n\nI review diffs.\n", "Reviewer", ""));
    }

    #[test]
    fn editing_the_persona_after_pinning_states_the_drift() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(agent.id.clone()),
            agent_content_hash: Some(agent.content_hash.clone()),
            model_id: Some(agent.model_id.clone()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&conn, "sess-1", &snapshot, 1).expect("pin");

        let request = AgentUpdateRequest {
            body: Some("# Role\n\nNow review everything.\n".into()),
            ..update_request(&agent.id)
        };
        update(&conn, "ws-1", root, &request, 2).unwrap();

        let section = persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(section.contains("AGENT.md has changed"), "{section}");
        assert!(section.contains("review everything"), "{section}");
        assert!(section.contains("current file"), "{section}");
    }

    #[test]
    fn a_legacy_session_never_acquires_a_persona() {
        let (conn, root) = setup();
        assert!(persona_section(&conn, "ws-1", root.path(), "sess-missing").is_none());
    }

    #[test]
    fn an_id_cannot_escape_the_agents_directory() {
        let (conn, root) = setup();
        let root = root.path();
        let mut request = create_request("Reviewer");
        request.id = Some(AgentId::new("../../etc/passwd"));
        assert!(create(&conn, "ws-1", root, &request, 1).is_err());
    }

    #[test]
    fn an_explicit_id_that_is_taken_is_refused_rather_than_suffixed() {
        let (conn, root) = setup();
        let root = root.path();
        create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        // An explicit id is a statement about identity, so a collision is an
        // error. Only a derived id may be disambiguated with a suffix.
        let mut request = create_request("Someone else");
        request.id = Some(AgentId::new("agent.reviewer"));
        assert!(create(&conn, "ws-1", root, &request, 2).is_err());
    }

    #[test]
    fn a_non_ascii_name_still_produces_a_usable_directory() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("研究 助理"), 1).unwrap();
        assert_eq!(agent.id.as_str(), "agent.研究-助理");
        assert!(document_path(root, agent.id.as_str()).exists());
        assert_eq!(slug_id("   "), "agent");
    }

    #[test]
    fn an_over_long_persona_is_cut_on_a_character_boundary() {
        let (conn, root) = setup();
        let root = root.path();
        let agent = create(&conn, "ws-1", root, &create_request("Reviewer"), 1).unwrap();
        let request = AgentUpdateRequest {
            body: Some("🐙".repeat(PERSONA_BUDGET)),
            ..update_request(&agent.id)
        };
        update(&conn, "ws-1", root, &request, 2).unwrap();
        let pinned = get(&conn, "ws-1", root, agent.id.as_str()).unwrap().unwrap();
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(pinned.id.clone()),
            agent_content_hash: Some(pinned.content_hash.clone()),
            model_id: Some(pinned.model_id.clone()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&conn, "sess-1", &snapshot, 1).unwrap();
        let section =
            persona_section(&conn, "ws-1", root, "sess-1").expect("a persona");
        assert!(section.contains("truncated at 8 KB"), "{}", &section[..200]);
        assert!(std::str::from_utf8(section.as_bytes()).is_ok());
    }
}
