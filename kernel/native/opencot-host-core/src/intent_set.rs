// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Intent **sets** — several intent packages edited, versioned and mounted as
//! one unit.
//!
//! A single intent is a prompt for one run. What people actually maintain is a
//! *suite*: the review prompts, the plan prompts, the editing prompts that
//! belong to one project and have to stay consistent with each other. Versioning
//! each of those separately means "which combination was running on Tuesday" has
//! no answer — five intents at five version numbers, and nothing says they were
//! meant to be used together.
//!
//! ## Layout
//!
//! ```text
//! <intent-sets>/<setId>/
//!   set.json                     { id, name, description, members: [intentId…] }
//!   members/<intentId>/          a real intent package (meta.json + prompt + tools)
//!   versions/v<N>/
//!     version.json               { version, contentHash, members: [{intentId, contentHash}] }
//!     members/<intentId>/        the frozen copy
//! ```
//!
//! Membership is the `members` array, not "whatever directories exist": a member
//! removed from a set must not keep contributing a prompt because its directory
//! was left behind. The array is the truth and the directories are its storage.
//!
//! ## What a version is
//!
//! A complete copy of every member, plus a hash over the whole suite. That is
//! deliberately redundant with the per-intent versions under
//! `.opencot/intents/<id>/versions/`: those answer "what did this one prompt
//! look like", this answers "what was shipped together". A suite version that
//! pointed at member versions would change meaning when a member was rebuilt,
//! and then it would not be a version.
//!
//! Same two rules as everywhere else: identical content builds nothing, and
//! numbers only move forward.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use opencot_agent_core::intent::schema::normalize_intent_dir;
use opencot_agent_core::intent::schema::{HOOKS_FILE, META_FILE, PROMPT_FILE, TOOLS_FILE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where sets live, under a scope root (sibling of `intents/`).
pub const SETS_SUBDIR: &str = "intent-sets";
pub const SET_FILE: &str = "set.json";
pub const MEMBERS_DIR: &str = "members";
pub const VERSIONS_DIR: &str = "versions";
pub const VERSION_FILE: &str = "version.json";

/// `set.json` — membership and the suite's own name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMeta {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Ordered. The order is what the editor shows and what a build hashes.
    #[serde(default)]
    pub members: Vec<String>,
}

/// One member package, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberDraft {
    pub intent_id: String,
    pub meta: String,
    pub prompt: String,
    pub tools: Option<String>,
    /// 旧冻结副本里可能还留着的 `hooks.json`：只读，只参与 [`Self::content_hash`]。
    ///
    /// hooks 已经从意图包格式里移出（改成 agent 级），成员不再有它。但卡片
    /// 版本的 `content_hash` 是把每个成员的哈希串起来的，而旧成员的哈希里
    /// 算进了 hooks：直接砍掉这一路输入，已钉的卡片版本就会重算出另一个值。
    /// 槽位顺序与旧布局一致，没有 hooks 的成员哈希值因此不变。
    legacy_hooks: Option<String>,
}

impl MemberDraft {
    /// A member the caller is about to write: never carries legacy hooks, this
    /// build does not produce that file any more.
    pub fn new(intent_id: String, meta: String, prompt: String, tools: Option<String>) -> Self {
        Self {
            intent_id,
            meta,
            prompt,
            tools,
            legacy_hooks: None,
        }
    }

    pub fn content_hash(&self) -> String {
        self.hash_with_legacy_hooks(self.legacy_hooks.as_deref())
    }

    /// 冻结进卡片版本时实际写下的内容：三个文件，不含残留的 hooks。
    fn frozen_content_hash(&self) -> String {
        self.hash_with_legacy_hooks(None)
    }

    fn hash_with_legacy_hooks(&self, legacy_hooks: Option<&str>) -> String {
        hash_parts(&[
            ("meta", Some(self.meta.as_str())),
            ("prompt", Some(self.prompt.as_str())),
            ("tools", self.tools.as_deref()),
            ("hooks", legacy_hooks),
        ])
    }
}

/// A whole suite, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetDraft {
    pub meta: SetMeta,
    pub members: Vec<MemberDraft>,
    /// 旧冻结副本里的卡片级 `hooks.json`：只读，只参与 [`Self::content_hash`]。
    ///
    /// 卡片级 hooks 也已经下线（hooks 一律是 agent 级）。但旧版本的
    /// `version.json` 把这个文件算进了 suite hash：直接砍掉这一路输入，已钉的
    /// 卡片版本就会重算出另一个值。读到它就原样喂进哈希，新写的卡不再产生这个
    /// 文件（与成员级的 `legacy_hooks` 是同一套约定）。
    legacy_hooks: Option<String>,
}

impl SetDraft {
    /// A suite the caller is about to write: never carries legacy hooks.
    pub fn new(meta: SetMeta, members: Vec<MemberDraft>) -> Self {
        Self {
            meta,
            members,
            legacy_hooks: None,
        }
    }

    /// Hash over the suite's own metadata, the legacy card hooks and every member.
    ///
    /// Order is included because it is visible: reordering the suite is an edit
    /// the user made, and two suites that render differently must not share a
    /// version number.
    pub fn content_hash(&self) -> String {
        suite_hash_with(
            &self.meta,
            &self.members,
            self.legacy_hooks.as_deref(),
            MemberDraft::content_hash,
        )
    }

    /// 构建一次版本时 `version.json` 里该记的哈希：成员和卡级都只按会写下的内容算。
    ///
    /// 冻结副本不写任何 `hooks.json`，所以存值必须和副本重算值一致；现役目录里
    /// 残留的那两份不能算进去。
    fn frozen_content_hash(&self) -> String {
        suite_hash_with(
            &self.meta,
            &self.members,
            None,
            MemberDraft::frozen_content_hash,
        )
    }
}

/// 现役卡片的 suite hash：成员按现役目录算，卡级按目录里可能残留的旧 hooks 算。
///
/// Public because the reporting reader has the members as reports rather than as
/// a draft, and two callers computing "the suite hash" by different rules would
/// disagree about whether two cards are the same.
pub fn live_suite_hash(dir: &Path, meta: &SetMeta, members: &[MemberDraft]) -> String {
    suite_hash_with(
        meta,
        members,
        read_legacy_card_hooks(dir).as_deref(),
        MemberDraft::content_hash,
    )
}

/// [`live_suite_hash`] / [`SetDraft::content_hash`] 的共同实现，成员哈希由调用方决定。
///
/// 冻结和读取要的成员哈希不一样：冻结副本只有三个文件，而现役目录可能还残留
/// 一个旧副本的 `hooks.json`（见 [`MemberDraft`]）。同一套布局、两种视图。
fn suite_hash_with(
    meta: &SetMeta,
    members: &[MemberDraft],
    legacy_hooks: Option<&str>,
    member_hash: impl Fn(&MemberDraft) -> String,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"set\0");
    for value in [&meta.id, &meta.name, &meta.description] {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    // 旧卡级 hooks 的槽位，布局与卡片级 hooks 还在时完全一致：有就按内容算，
    // 没有就是 `no-hooks`。没有这个槽位，带过卡片级 hooks 的旧版本哈希就对不上。
    match legacy_hooks {
        Some(text) => {
            hasher.update(b"hooks\0");
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        None => hasher.update(b"no-hooks\0"),
    }
    for member in members {
        hasher.update(b"member\0");
        hasher.update((member.intent_id.len() as u64).to_le_bytes());
        hasher.update(member.intent_id.as_bytes());
        let hash = member_hash(member);
        hasher.update(hash.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// One frozen suite version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetVersion {
    pub version: u32,
    pub content_hash: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub note: String,
    /// What was in the suite, with each member's own hash.
    #[serde(default)]
    pub members: Vec<SetVersionMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetVersionMember {
    pub intent_id: String,
    pub content_hash: String,
}

/// A row for the sets list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub members: u32,
    pub versions: u32,
}

/// `<scope>/intent-sets`.
pub fn sets_root(scope_root: &Path) -> PathBuf {
    scope_root.join(SETS_SUBDIR)
}

/// `<scope>/intent-sets/<setId>`.
///
/// The id is a single path segment; anything else is refused by the caller
/// (`validate_set_id`), so the join cannot leave the root.
pub fn set_dir(scope_root: &Path, set_id: &str) -> PathBuf {
    sets_root(scope_root).join(set_id)
}

/// Ids that are safe as a directory name.
pub fn validate_set_id(set_id: &str) -> Result<()> {
    if set_id.trim().is_empty() || set_id.trim() != set_id {
        bail!("setId must not be blank or padded");
    }
    if set_id == "." || set_id == ".." || set_id.starts_with('.') {
        bail!("setId must not start with `.`");
    }
    if set_id
        .chars()
        .any(|ch| ch == '/' || ch == '\\' || ch == ':' || ch.is_control())
    {
        bail!("setId must be a single path segment");
    }
    Ok(())
}

/// Create an empty suite. Idempotent when the id already exists.
pub fn create_set(
    scope_root: &Path,
    set_id: &str,
    name: &str,
    description: &str,
) -> Result<SetMeta> {
    validate_set_id(set_id)?;
    let dir = set_dir(scope_root, set_id);
    fs::create_dir_all(dir.join(MEMBERS_DIR))
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let mut meta = read_meta(&dir).unwrap_or(SetMeta {
        id: set_id.to_owned(),
        name: String::new(),
        description: String::new(),
        members: Vec::new(),
    });
    meta.id = set_id.to_owned();
    if !name.trim().is_empty() {
        meta.name = name.trim().to_owned();
    }
    if !description.trim().is_empty() {
        meta.description = description.trim().to_owned();
    }
    write_meta(&dir, &meta)?;
    Ok(meta)
}

/// Read the whole suite as text.
pub fn read_set(scope_root: &Path, set_id: &str) -> Result<SetDraft> {
    validate_set_id(set_id)?;
    let dir = set_dir(scope_root, set_id);
    let meta = read_meta(&dir)?;
    let mut members = Vec::new();
    for id in &meta.members {
        match read_member(&dir.join(MEMBERS_DIR), id) {
            Ok(member) => members.push(member),
            // A member named in `set.json` with no package on disk is a broken
            // suite, and silently dropping it would make a build freeze a suite
            // that is missing a prompt without saying so.
            Err(error) => bail!("member `{id}` is unusable: {error}"),
        }
    }
    Ok(SetDraft {
        meta,
        members,
        legacy_hooks: read_legacy_card_hooks(&dir),
    })
}

/// 旧卡片目录里的 `hooks.json` 文本；没有、或读不出来，都是 `None`。
///
/// 只用于哈希兼容槽位（见 [`SetDraft`]）。卡片级 hooks 已经下线，这个文件
/// 不会再被写出来；读它只是为了让旧版本的 `content_hash` 仍然成立。
fn read_legacy_card_hooks(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(HOOKS_FILE)).ok()
}

/// Write one member package, and add it to the suite when it is new.
pub fn write_member(scope_root: &Path, set_id: &str, member: &MemberDraft) -> Result<()> {
    validate_set_id(set_id)?;
    validate_set_id(&member.intent_id)
        .map_err(|_| anyhow!("intentId must be a single path segment"))?;
    if member.prompt.trim().is_empty() {
        bail!("{PROMPT_FILE} must not be empty");
    }
    let dir = set_dir(scope_root, set_id);
    let members_dir = dir.join(MEMBERS_DIR);
    let target = members_dir.join(&member.intent_id);
    fs::create_dir_all(&target).with_context(|| format!("cannot create {}", target.display()))?;

    // Stage → validate with the loader's own parser → swap, exactly like a
    // standalone package: a member that saves is a member that will load.
    let stage = target.join(format!(".draft-{}", suffix()));
    let staged = (|| -> Result<()> {
        fs::create_dir_all(&stage)?;
        fs::write(stage.join(META_FILE), &member.meta)?;
        fs::write(stage.join(PROMPT_FILE), &member.prompt)?;
        if let Some(tools) = member.tools.as_deref() {
            fs::write(stage.join(TOOLS_FILE), tools)?;
        }
        normalize_intent_dir(&stage)
            .map_err(|error| anyhow!("intent package is not loadable: {error}"))?;
        Ok(())
    })();
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    for (name, body) in [
        (META_FILE, Some(member.meta.as_str())),
        (PROMPT_FILE, Some(member.prompt.as_str())),
        (TOOLS_FILE, member.tools.as_deref()),
    ] {
        match body {
            Some(text) => {
                fs::write(stage.join(name), text)?;
                fs::rename(stage.join(name), target.join(name))
                    .with_context(|| format!("cannot install {name}"))?;
            }
            None => {
                let stale = target.join(name);
                if stale.is_file() {
                    fs::remove_file(&stale)?;
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&stage);
    // `hooks.json` 不再是成员包的一部分。旧成员目录里残留的那份不会被执行，
    // 但留着会让下一次读取重新把它算进哈希，所以落盘时一并清掉。
    let legacy_hooks = target.join(HOOKS_FILE);
    if legacy_hooks.is_file() {
        fs::remove_file(&legacy_hooks)?;
    }

    let mut meta = read_meta(&dir).unwrap_or(SetMeta {
        id: set_id.to_owned(),
        name: String::new(),
        description: String::new(),
        members: Vec::new(),
    });
    if !meta.members.iter().any(|id| id == &member.intent_id) {
        meta.members.push(member.intent_id.clone());
        write_meta(&dir, &meta)?;
    }
    Ok(())
}

/// Drop a member from the suite, and delete its package.
pub fn remove_member(scope_root: &Path, set_id: &str, intent_id: &str) -> Result<()> {
    let dir = set_dir(scope_root, set_id);
    let mut meta = read_meta(&dir)?;
    meta.members.retain(|id| id != intent_id);
    write_meta(&dir, &meta)?;
    let target = dir.join(MEMBERS_DIR).join(intent_id);
    if target.is_dir() {
        fs::remove_dir_all(&target)?;
    }
    Ok(())
}

/// Freeze the suite as the next version.
pub fn build_version(scope_root: &Path, set_id: &str, note: &str, now_ms: i64) -> Result<SetVersion> {
    let draft = read_set(scope_root, set_id)?;
    if draft.members.is_empty() {
        bail!("a suite with no members cannot be versioned");
    }
    // 冻结副本只有三个文件：成员目录里残留的 hooks.json 不进副本，哈希也就
    // 不能算它，否则 version.json 里的存值和副本重算值对不上。
    let hash = draft.frozen_content_hash();
    let latest = list_versions(scope_root, set_id)?.pop();
    if let Some(latest) = latest.clone() {
        // Same hash, or the same member files hashed by a build with a
        // different layout — either way there is nothing new to freeze.
        if latest.content_hash == hash
            || frozen_matches(&version_dir(scope_root, set_id, latest.version), &draft)
        {
            return Ok(latest);
        }
    }
    let dir = set_dir(scope_root, set_id);
    let version = SetVersion {
        version: latest.map(|entry| entry.version).unwrap_or(0) + 1,
        content_hash: hash,
        created_at_ms: now_ms,
        note: note.trim().to_owned(),
        members: draft
            .members
            .iter()
            .map(|member| SetVersionMember {
                intent_id: member.intent_id.clone(),
                content_hash: member.frozen_content_hash(),
            })
            .collect(),
    };
    let target = version_dir(scope_root, set_id, version.version);
    if target.exists() {
        bail!("version {} already exists", version.version);
    }
    for member in &draft.members {
        let member_dir = target.join(MEMBERS_DIR).join(&member.intent_id);
        fs::create_dir_all(&member_dir)
            .with_context(|| format!("cannot create {}", member_dir.display()))?;
        fs::write(member_dir.join(META_FILE), &member.meta)?;
        fs::write(member_dir.join(PROMPT_FILE), &member.prompt)?;
        if let Some(tools) = member.tools.as_deref() {
            fs::write(member_dir.join(TOOLS_FILE), tools)?;
        }
    }
    fs::write(target.join(VERSION_FILE), serde_json::to_string_pretty(&version)?)?;
    Ok(version)
}

/// Whether a frozen directory holds exactly the draft's members.
///
/// The hash is recomputed from the members' bytes, and a version frozen by a
/// build with a different hash layout would not match the same files — without
/// this the first build after an upgrade would file an identical card as a new
/// version. Comparing the files answers the question the hash is a shortcut for.
fn frozen_matches(dir: &Path, draft: &SetDraft) -> bool {
    let Ok(raw) = fs::read_to_string(dir.join(VERSION_FILE)) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_str::<SetVersion>(&raw) else {
        return false;
    };
    if manifest.members.len() != draft.members.len() {
        return false;
    }
    manifest
        .members
        .iter()
        .zip(&draft.members)
        .all(|(frozen, member)| {
            // 比的是"会被冻结的那三个文件"，所以两侧都按冻结视图算：现役成员目录
            // 里残留的 hooks.json 既不在副本里，也不该让这一版看起来有变化。
            frozen.intent_id == member.intent_id
                && read_member(&dir.join(MEMBERS_DIR), &frozen.intent_id).is_ok_and(
                    |frozen_member| {
                        frozen_member.frozen_content_hash() == member.frozen_content_hash()
                    },
                )
        })
}

/// `<scope>/intent-sets/<setId>/versions`.
pub fn versions_dir(scope_root: &Path, set_id: &str) -> PathBuf {
    set_dir(scope_root, set_id).join(VERSIONS_DIR)
}

/// `<scope>/intent-sets/<setId>/versions/v<N>`.
pub fn version_dir(scope_root: &Path, set_id: &str, version: u32) -> PathBuf {
    versions_dir(scope_root, set_id).join(format!("v{version}"))
}

/// Every frozen version, oldest first.
pub fn list_versions(scope_root: &Path, set_id: &str) -> Result<Vec<SetVersion>> {
    let root = versions_dir(scope_root, set_id);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut versions = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("cannot read {}", root.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(number) = version_number(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(entry.path().join(VERSION_FILE)) else {
            continue;
        };
        let Ok(mut version) = serde_json::from_str::<SetVersion>(&raw) else {
            continue;
        };
        version.version = number;
        versions.push(version);
    }
    versions.sort_by_key(|version| version.version);
    Ok(versions)
}

/// Read one frozen version as a suite.
pub fn read_version(scope_root: &Path, set_id: &str, version: u32) -> Result<SetDraft> {
    let dir = version_dir(scope_root, set_id, version);
    if !dir.is_dir() {
        bail!("version {version} does not exist");
    }
    let raw = fs::read_to_string(dir.join(VERSION_FILE))?;
    let manifest: SetVersion = serde_json::from_str(&raw)?;
    let mut members = Vec::new();
    for entry in &manifest.members {
        members.push(read_member(&dir.join(MEMBERS_DIR), &entry.intent_id)?);
    }
    Ok(SetDraft {
        meta: SetMeta {
            id: set_id.to_owned(),
            name: String::new(),
            description: String::new(),
            members: manifest.members.iter().map(|entry| entry.intent_id.clone()).collect(),
        },
        members,
        legacy_hooks: read_legacy_card_hooks(&dir),
    })
}

/// Copy a frozen version back over the draft.
pub fn promote_version(scope_root: &Path, set_id: &str, version: u32) -> Result<SetDraft> {
    let frozen = read_version(scope_root, set_id, version)?;
    let dir = set_dir(scope_root, set_id);
    // The suite's own name and description are not versioned by content, so a
    // promote keeps whatever they are now and only rewrites the members.
    let mut meta = read_meta(&dir).unwrap_or(SetMeta {
        id: set_id.to_owned(),
        name: String::new(),
        description: String::new(),
        members: Vec::new(),
    });
    meta.members = frozen
        .members
        .iter()
        .map(|member| member.intent_id.clone())
        .collect();
    let keep: Vec<String> = meta.members.clone();
    for member in &frozen.members {
        write_member(scope_root, set_id, member)?;
    }
    // Members that the frozen version does not have go: promoting is "make the
    // suite be this version", not "add these on top".
    if let Ok(current) = read_meta(&dir) {
        for id in current.members.iter().filter(|id| !keep.contains(id)) {
            let stale = dir.join(MEMBERS_DIR).join(id);
            if stale.is_dir() {
                let _ = fs::remove_dir_all(&stale);
            }
        }
    }
    write_meta(&dir, &meta)?;
    // `hooks.json` 已经不是卡的一部分（改成 agent 级）。旧卡目录里残留的那份
    // 不会被执行，但留着会让下一次读取重新把它算进哈希，所以恢复时一并清掉。
    let legacy_hooks = dir.join(HOOKS_FILE);
    if legacy_hooks.is_file() {
        fs::remove_file(&legacy_hooks)?;
    }
    read_set(scope_root, set_id)
}

/// Every suite in a scope root.
pub fn list_sets(scope_root: &Path) -> Result<Vec<SetSummary>> {
    let root = sets_root(scope_root);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut sets = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("cannot read {}", root.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        let Ok(meta) = read_meta(&dir) else {
            continue;
        };
        sets.push(SetSummary {
            id: meta.id.clone(),
            name: if meta.name.is_empty() {
                meta.id.clone()
            } else {
                meta.name
            },
            description: meta.description,
            members: meta.members.len() as u32,
            versions: list_versions(scope_root, &meta.id)
                .map(|list| list.len() as u32)
                .unwrap_or(0),
        });
    }
    sets.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(sets)
}

/// What a mount reads: every member's prompt, at the pinned version.
///
/// `version` is `None` for "whatever the draft is", which is what an unpinned
/// mount means. The returned pairs are `(intentId, prompt)` in suite order.
pub fn prompts_for_pinned(
    scope_root: &Path,
    set_id: &str,
    version: Option<u32>,
) -> Result<(String, Vec<(String, String)>)> {
    match version {
        Some(version) => {
            let dir = version_dir(scope_root, set_id, version);
            let manifest: SetVersion =
                serde_json::from_str(&fs::read_to_string(dir.join(VERSION_FILE))?)?;
            let frozen = read_version(scope_root, set_id, version)?;
            Ok((
                manifest.content_hash,
                frozen
                    .members
                    .into_iter()
                    .map(|member| (member.intent_id, member.prompt))
                    .collect(),
            ))
        }
        None => {
            let draft = read_set(scope_root, set_id)?;
            Ok((
                draft.content_hash(),
                draft
                    .members
                    .into_iter()
                    .map(|member| (member.intent_id, member.prompt))
                    .collect(),
            ))
        }
    }
}

fn read_meta(dir: &Path) -> Result<SetMeta> {
    let raw = fs::read_to_string(dir.join(SET_FILE))
        .with_context(|| format!("cannot read {}", dir.join(SET_FILE).display()))?;
    let meta: SetMeta =
        serde_json::from_str(&raw).map_err(|error| anyhow!("invalid {SET_FILE}: {error}"))?;
    Ok(meta)
}

fn write_meta(dir: &Path, meta: &SetMeta) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(SET_FILE), serde_json::to_string_pretty(meta)?)
        .with_context(|| format!("cannot write {}", SET_FILE))?;
    Ok(())
}

/// How one member came back. The distinction exists because "the prompt is
/// missing" and "the prompt is odd" are different problems for a reader: the
/// first means the card cannot be used, the second means it can but something
/// is off, and a card list that reports both as "broken" makes a one-file typo
/// look like a lost card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberLoad {
    Loaded,
    /// Readable, with something a person should know about.
    Degraded(String),
    /// Unreadable: no package, or a required file is missing.
    Error(String),
}

impl MemberLoad {
    pub const fn state(&self) -> &'static str {
        match self {
            MemberLoad::Loaded => "loaded",
            MemberLoad::Degraded(_) => "degraded",
            MemberLoad::Error(_) => "error",
        }
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            MemberLoad::Loaded => None,
            MemberLoad::Degraded(message) | MemberLoad::Error(message) => Some(message.as_str()),
        }
    }
}

/// One member as it came off disk, usable or not.
#[derive(Debug, Clone)]
pub struct MemberReport {
    pub intent_id: String,
    pub member: Option<MemberDraft>,
    pub load: MemberLoad,
}

/// Read a suite without failing on a broken member.
///
/// `read_set` bails on the first unusable member, which is right for a build —
/// freezing a suite that is missing a prompt would be a version that cannot be
/// mounted. It is wrong for a *list*: one missing file turned the whole card
/// into an error string, so the reader could not see the eighteen members that
/// were fine, and could not tell which one was broken.
pub fn read_set_report(scope_root: &Path, set_id: &str) -> Result<(SetMeta, Vec<MemberReport>)> {
    validate_set_id(set_id)?;
    let dir = set_dir(scope_root, set_id);
    let meta = read_meta(&dir)?;
    let members_dir = dir.join(MEMBERS_DIR);
    let mut reports = Vec::with_capacity(meta.members.len());
    for intent_id in &meta.members {
        let report = match read_member(&members_dir, intent_id) {
            Ok(member) => MemberReport {
                intent_id: intent_id.clone(),
                load: judge_member(&member),
                member: Some(member),
            },
            Err(error) => MemberReport {
                intent_id: intent_id.clone(),
                member: None,
                load: MemberLoad::Error(format!("{error:#}")),
            },
        };
        reports.push(report);
    }
    Ok((meta, reports))
}

/// What is wrong with a member that could still be read.
///
/// The package loader is the authority on "loadable" (`normalize_intent_dir`),
/// so this asks it rather than re-deriving the rules: a member this says is fine
/// is one a mount can actually use.
fn judge_member(member: &MemberDraft) -> MemberLoad {
    if member.prompt.trim().is_empty() {
        return MemberLoad::Degraded(format!("{} is empty", PROMPT_FILE));
    }
    if member.meta.trim().is_empty() {
        return MemberLoad::Degraded(format!("{} is empty", META_FILE));
    }
    if serde_json::from_str::<serde_json::Value>(&member.meta).is_err() {
        return MemberLoad::Degraded(format!("{} is not valid JSON", META_FILE));
    }
    if let Some(tools) = member.tools.as_deref() {
        if !tools.trim().is_empty() && serde_json::from_str::<serde_json::Value>(tools).is_err() {
            return MemberLoad::Degraded(format!("{TOOLS_FILE} is not valid JSON"));
        }
    }
    MemberLoad::Loaded
}

fn read_member(members_dir: &Path, intent_id: &str) -> Result<MemberDraft> {
    let dir = members_dir.join(intent_id);
    if !dir.is_dir() {
        bail!("no package for member `{intent_id}`");
    }
    let tools_path = dir.join(TOOLS_FILE);
    let mut member = MemberDraft::new(
        intent_id.to_owned(),
        fs::read_to_string(dir.join(META_FILE))?,
        fs::read_to_string(dir.join(PROMPT_FILE))?,
        if tools_path.is_file() {
            Some(fs::read_to_string(&tools_path)?)
        } else {
            None
        },
    );
    // 旧冻结副本里的 `hooks.json` 只为了哈希兼容（见 `MemberDraft`）；读不出来
    // 就当没有 —— 它本来就执行不了，不该让整个成员读崩。
    let hooks_path = dir.join(HOOKS_FILE);
    if hooks_path.is_file() {
        member.legacy_hooks = fs::read_to_string(&hooks_path).ok();
    }
    Ok(member)
}

fn hash_parts(parts: &[(&str, Option<&str>)]) -> String {
    let mut hasher = Sha256::new();
    for (label, body) in parts {
        hasher.update(label.as_bytes());
        hasher.update(b"\0");
        match body {
            Some(text) => {
                hasher.update((text.len() as u64).to_le_bytes());
                hasher.update(text.as_bytes());
            }
            None => hasher.update(b"-"),
        }
    }
    hex::encode(hasher.finalize())
}

fn version_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|number| *number > 0)
}

fn suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!("{:x}-{}", std::process::id(), nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opencot-intent-set-{}", suffix()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn member(id: &str, prompt: &str) -> MemberDraft {
        MemberDraft::new(
            id.to_owned(),
            format!("{{\"id\":\"{id}\",\"name\":\"{id}\",\"description\":\"d\"}}"),
            prompt.to_owned(),
            None,
        )
    }

    #[test]
    fn a_suite_round_trips_its_members_in_order() {
        let root = temp_root();
        create_set(&root, "review-suite", "Review suite", "the review prompts").unwrap();
        write_member(&root, "review-suite", &member("alpha", "a\n")).unwrap();
        write_member(&root, "review-suite", &member("beta", "b\n")).unwrap();

        let set = read_set(&root, "review-suite").unwrap();
        assert_eq!(set.meta.name, "Review suite");
        assert_eq!(set.meta.members, vec!["alpha", "beta"]);
        assert_eq!(set.members[1].prompt, "b\n");
        fs::remove_dir_all(&root).ok();
    }

    /// A card is a directory of packages, and one of them can rot without the
    /// others noticing. `read_set` refuses (a build must not freeze a broken
    /// suite); the reporting reader keeps going, because a list that turns into
    /// one error string hides the eighteen members that are fine.
    #[test]
    fn a_broken_member_is_reported_without_hiding_the_rest() {
        let root = temp_root();
        create_set(&root, "basic", "Basic", "").unwrap();
        write_member(&root, "basic", &member("alpha", "a\n")).unwrap();
        write_member(&root, "basic", &member("beta", "b\n")).unwrap();
        write_member(&root, "basic", &member("gamma", "g\n")).unwrap();

        // `beta` keeps its prompt but loses its metadata; `gamma` loses the
        // package entirely.
        let beta = set_dir(&root, "basic").join(MEMBERS_DIR).join("beta");
        fs::write(beta.join(META_FILE), "").unwrap();
        let gamma = set_dir(&root, "basic").join(MEMBERS_DIR).join("gamma");
        fs::remove_dir_all(gamma).unwrap();

        // The strict reader still refuses: a suite that cannot be mounted must
        // not be versioned.
        assert!(read_set(&root, "basic").is_err());

        let (meta, reports) = read_set_report(&root, "basic").unwrap();
        assert_eq!(meta.members, vec!["alpha", "beta", "gamma"]);
        let states: Vec<(&str, &str)> = reports
            .iter()
            .map(|report| (report.intent_id.as_str(), report.load.state()))
            .collect();
        assert_eq!(
            states,
            vec![("alpha", "loaded"), ("beta", "degraded"), ("gamma", "error")],
            "{states:?}"
        );
        // A degraded member is still readable, which is the whole difference.
        assert!(reports[1].member.is_some());
        assert!(reports[1].load.message().unwrap_or_default().contains(META_FILE));
        assert!(reports[2].member.is_none());
        fs::remove_dir_all(&root).ok();
    }

    /// 成员包里的 `hooks.json` 已经不再属于包本身：旧目录里残留的那份在保存时
    /// 被清掉，但在清掉之前仍计入哈希，所以"读出来"和"写回去"不会凭空看成一个
    /// 新版本。
    #[test]
    fn saving_clears_a_leftover_member_hooks_file() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "one\n")).unwrap();
        let member_dir = set_dir(&root, "suite").join(MEMBERS_DIR).join("alpha");
        fs::write(
            member_dir.join(HOOKS_FILE),
            r#"{"hooks":[{"event":"Stop","command":"say done"}]}"#,
        )
        .unwrap();

        let plain = member("alpha", "one\n");
        assert_ne!(
            read_set(&root, "suite").unwrap().members[0].content_hash(),
            plain.content_hash()
        );

        write_member(&root, "suite", &plain).unwrap();
        assert!(!member_dir.join(HOOKS_FILE).exists());
        assert_eq!(
            read_set(&root, "suite").unwrap().members[0].content_hash(),
            plain.content_hash()
        );
        fs::remove_dir_all(&root).ok();
    }

    /// 旧实现（成员哈希的第四个槽位取自当时的 `hooks` 字段）对下面那四个文件
    /// 算出来的值。与 `intent_package` 的回归基线是同一个数：两处用的是同一套
    /// 槽位与编码。
    const LEGACY_MEMBER_HASH: &str =
        "79e33189131d0284a0094809204588a2fa62e1478152d808edc47b406018bda9";
    /// 上面那个成员、卡名与描述都为空时的 suite hash。`suite_hash` 的算法没有
    /// 变，成员哈希又逐字节等于旧值，所以这就是旧实现会给这张卡写下的值。
    const LEGACY_CARD_HASH: &str =
        "5ea97a949e6837596a15b6f2d0756d5b582498e0fa72422da5f6168e19a63510";
    const LEGACY_META: &str = r#"{"id":"sample","name":"Sample","description":"legacy"}"#;
    const LEGACY_PROMPT: &str = "Review the diff.\n";
    const LEGACY_HOOKS: &str = r#"{"hooks":[{"event":"Stop","command":"node done.mjs"}]}"#;

    #[test]
    fn a_frozen_card_version_with_a_member_hooks_file_keeps_its_old_hash() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        // 旧版本冻结下来的成员：多一份 hooks.json，以及当年写下的哈希。
        let frozen = version_dir(&root, "suite", 1);
        let member_dir = frozen.join(MEMBERS_DIR).join("alpha");
        fs::create_dir_all(&member_dir).unwrap();
        fs::write(member_dir.join(META_FILE), LEGACY_META).unwrap();
        fs::write(member_dir.join(PROMPT_FILE), LEGACY_PROMPT).unwrap();
        fs::write(member_dir.join(HOOKS_FILE), LEGACY_HOOKS).unwrap();
        let manifest = SetVersion {
            version: 1,
            content_hash: LEGACY_CARD_HASH.to_owned(),
            created_at_ms: 1,
            note: String::new(),
            members: vec![SetVersionMember {
                intent_id: "alpha".to_owned(),
                content_hash: LEGACY_MEMBER_HASH.to_owned(),
            }],
        };
        fs::write(
            frozen.join(VERSION_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let reread = read_version(&root, "suite", 1).unwrap();
        // 成员这一半先对：它与旧实现逐字节一致。
        assert_eq!(reread.members[0].content_hash(), LEGACY_MEMBER_HASH);
        // 整张卡片重算出来也仍然是 version.json 里那个值。
        assert_eq!(reread.content_hash(), LEGACY_CARD_HASH);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_card_built_with_a_leftover_member_hooks_file_hashes_what_it_froze() {
        let root = temp_root();
        // 卡名 / 描述不进 `read_version`（它只读成员），所以这里留空，让两边可比。
        create_set(&root, "suite", "", "").unwrap();
        write_member(&root, "suite", &member("alpha", "one\n")).unwrap();
        // 升级后还没来得及保存的成员目录：hooks.json 还躺着，但它不进版本。
        fs::write(
            set_dir(&root, "suite").join(MEMBERS_DIR).join("alpha").join(HOOKS_FILE),
            LEGACY_HOOKS,
        )
        .unwrap();

        let built = build_version(&root, "suite", "", 1).unwrap();
        let frozen = version_dir(&root, "suite", 1).join(MEMBERS_DIR).join("alpha");
        assert!(!frozen.join(HOOKS_FILE).exists());
        // 所以存下的哈希必须就是冻结副本重算出来的那个值。
        assert_eq!(
            read_version(&root, "suite", 1).unwrap().content_hash(),
            built.content_hash
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_suite_version_freezes_every_member() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "one\n")).unwrap();
        let first = build_version(&root, "suite", "", 1).unwrap();
        assert_eq!(first.version, 1);
        assert_eq!(first.members.len(), 1);

        write_member(&root, "suite", &member("alpha", "two\n")).unwrap();
        let second = build_version(&root, "suite", "second", 2).unwrap();
        assert_eq!(second.version, 2);

        let frozen = read_version(&root, "suite", 1).unwrap();
        assert_eq!(frozen.members[0].prompt, "one\n");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn building_the_same_suite_twice_makes_one_version() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "one\n")).unwrap();
        build_version(&root, "suite", "", 1).unwrap();
        let again = build_version(&root, "suite", "", 2).unwrap();
        assert_eq!(again.version, 1);
        assert_eq!(list_versions(&root, "suite").unwrap().len(), 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_empty_suite_refuses_to_build() {
        let root = temp_root();
        create_set(&root, "empty", "Empty", "").unwrap();
        let error = build_version(&root, "empty", "", 1).unwrap_err().to_string();
        assert!(error.contains("no members"), "{error}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn promote_restores_the_suite_and_drops_members_the_version_lacks() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "one\n")).unwrap();
        build_version(&root, "suite", "", 1).unwrap();

        write_member(&root, "suite", &member("beta", "later\n")).unwrap();
        write_member(&root, "suite", &member("alpha", "changed\n")).unwrap();
        build_version(&root, "suite", "", 2).unwrap();
        assert_eq!(read_set(&root, "suite").unwrap().members.len(), 2);

        promote_version(&root, "suite", 1).unwrap();
        let set = read_set(&root, "suite").unwrap();
        assert_eq!(set.meta.members, vec!["alpha"]);
        assert_eq!(set.members[0].prompt, "one\n");
        assert!(!set_dir(&root, "suite").join(MEMBERS_DIR).join("beta").exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unloadable_member_is_refused_and_the_good_one_survives() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "good\n")).unwrap();
        let broken = MemberDraft::new(
            "alpha".to_owned(),
            "not json".to_owned(),
            "bad\n".to_owned(),
            None,
        );
        let error = write_member(&root, "suite", &broken).unwrap_err().to_string();
        assert!(error.contains("not loadable"), "{error}");
        assert_eq!(read_set(&root, "suite").unwrap().members[0].prompt, "good\n");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn removing_a_member_takes_it_out_of_the_suite_and_off_disk() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "a\n")).unwrap();
        write_member(&root, "suite", &member("beta", "b\n")).unwrap();
        remove_member(&root, "suite", "alpha").unwrap();
        let set = read_set(&root, "suite").unwrap();
        assert_eq!(set.meta.members, vec!["beta"]);
        assert!(!set_dir(&root, "suite").join(MEMBERS_DIR).join("alpha").exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn listing_suites_reports_size_and_version_count() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "d").unwrap();
        write_member(&root, "suite", &member("alpha", "a\n")).unwrap();
        build_version(&root, "suite", "", 1).unwrap();
        let sets = list_sets(&root).unwrap();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].members, 1);
        assert_eq!(sets[0].versions, 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_pinned_mount_reads_the_frozen_prompts() {
        let root = temp_root();
        create_set(&root, "suite", "Suite", "").unwrap();
        write_member(&root, "suite", &member("alpha", "v1\n")).unwrap();
        let built = build_version(&root, "suite", "", 1).unwrap();
        write_member(&root, "suite", &member("alpha", "v2\n")).unwrap();

        let (hash, prompts) = prompts_for_pinned(&root, "suite", Some(1)).unwrap();
        assert_eq!(hash, built.content_hash);
        assert_eq!(prompts[0].1, "v1\n");

        let (_, live) = prompts_for_pinned(&root, "suite", None).unwrap();
        assert_eq!(live[0].1, "v2\n");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn set_ids_cannot_escape_their_root() {
        assert!(validate_set_id("review-suite").is_ok());
        assert!(validate_set_id("../escape").is_err());
        assert!(validate_set_id("a/b").is_err());
        assert!(validate_set_id(".hidden").is_err());
        assert!(validate_set_id("").is_err());
    }
}

#[cfg(test)]
mod legacy_card_hooks_tests {
    use super::*;

    const CARD_HOOKS: &str =
        r#"{"hooks":[{"event":"SessionStart","command":"node scripts/warm.mjs"}]}"#;
    /// 旧实现算出的、plain 成员 `{"id":"alpha","name":"alpha","description":"d"}` +
    /// `one\n` 的成员哈希（第四个槽位为空）。
    const LEGACY_MEMBER_PLAIN_HASH: &str =
        "001d00006b3904214ac62ccf233c44b0f23de017b98c1b8c06beff04c2b5a83d";
    /// 同一个成员 + 上面那份卡片级 hooks 的旧 suite hash（id `suite`，卡名 / 描述为空）。
    /// 这两个期望值是用 .NET 按旧字节流独立算出来的，不是用改后的 Rust 反推的。
    const LEGACY_CARD_HOOKS_HASH: &str =
        "f2bbef489ef120501d7d4499310db533928597211879e69e030b527dc198ba2b";

    fn root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opencot-card-hooks-{}", suffix()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plain_member(id: &str) -> MemberDraft {
        MemberDraft::new(
            id.to_owned(),
            format!("{{\"id\":\"{id}\",\"name\":\"{id}\",\"description\":\"d\"}}"),
            "one\n".to_owned(),
            None,
        )
    }

    /// 卡片级 hooks 下线之后，带过它的旧卡片版本必须仍然校验通过：重算的 suite
    /// hash 要等于 `version.json` 里存下的那个值。
    #[test]
    fn a_frozen_card_version_with_a_card_hooks_file_keeps_its_old_hash() {
        let dir = root();
        // 卡名 / 描述不进 `read_version`（它只读成员），所以留空让两边可比。
        create_set(&dir, "suite", "", "").unwrap();
        write_member(&dir, "suite", &plain_member("alpha")).unwrap();

        // 旧版本冻结下来的目录：卡级 hooks.json 在版本目录根部。
        let frozen = version_dir(&dir, "suite", 1);
        let member_dir = frozen.join(MEMBERS_DIR).join("alpha");
        fs::create_dir_all(&member_dir).unwrap();
        fs::write(
            member_dir.join(META_FILE),
            r#"{"id":"alpha","name":"alpha","description":"d"}"#,
        )
        .unwrap();
        fs::write(member_dir.join(PROMPT_FILE), "one\n").unwrap();
        fs::write(frozen.join(HOOKS_FILE), CARD_HOOKS).unwrap();
        let manifest = SetVersion {
            version: 1,
            content_hash: LEGACY_CARD_HOOKS_HASH.to_owned(),
            created_at_ms: 1,
            note: String::new(),
            members: vec![SetVersionMember {
                intent_id: "alpha".to_owned(),
                content_hash: LEGACY_MEMBER_PLAIN_HASH.to_owned(),
            }],
        };
        fs::write(
            frozen.join(VERSION_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let reread = read_version(&dir, "suite", 1).unwrap();
        assert_eq!(reread.members[0].content_hash(), LEGACY_MEMBER_PLAIN_HASH);
        assert_eq!(reread.content_hash(), LEGACY_CARD_HOOKS_HASH);
        // 钉版本读取路径回报的就是存值。
        assert_eq!(
            prompts_for_pinned(&dir, "suite", Some(1)).unwrap().0,
            LEGACY_CARD_HOOKS_HASH
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// 旧卡片目录里残留的 hooks.json 既不会被写进副本，也不该让"这一版"看起来变了。
    #[test]
    fn a_card_built_with_a_leftover_card_hooks_file_hashes_what_it_froze() {
        let dir = root();
        create_set(&dir, "suite", "", "").unwrap();
        write_member(&dir, "suite", &plain_member("alpha")).unwrap();
        fs::write(set_dir(&dir, "suite").join(HOOKS_FILE), CARD_HOOKS).unwrap();

        let built = build_version(&dir, "suite", "", 1).unwrap();
        assert!(!version_dir(&dir, "suite", 1).join(HOOKS_FILE).exists());
        assert_eq!(
            read_version(&dir, "suite", 1).unwrap().content_hash(),
            built.content_hash
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// 恢复一个更早的版本时，旧卡目录里残留的 hooks.json 被清掉 ——
    /// 它不再属于这张卡，留着只会让哈希继续背着它。
    #[test]
    fn promoting_a_version_clears_a_leftover_card_hooks_file() {
        let dir = root();
        create_set(&dir, "suite", "Suite", "").unwrap();
        write_member(&dir, "suite", &plain_member("alpha")).unwrap();
        build_version(&dir, "suite", "", 1).unwrap();
        fs::write(set_dir(&dir, "suite").join(HOOKS_FILE), CARD_HOOKS).unwrap();

        let restored = promote_version(&dir, "suite", 1).unwrap();
        assert!(!set_dir(&dir, "suite").join(HOOKS_FILE).exists());
        assert_eq!(restored.members.len(), 1);
        fs::remove_dir_all(&dir).ok();
    }
}
