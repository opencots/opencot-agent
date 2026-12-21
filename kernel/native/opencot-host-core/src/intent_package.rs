// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Editable intent packages, and the frozen versions built from them.
//!
//! An intent is already a directory of files — `meta.json`,
//! `system-prompt.md` and an optional `tools.json` (see
//! `opencot_agent_core::intent::schema`) — but it has always been read-only
//! from the product's side: the panel could show you what `/edit` tells the
//! model, and the only way to change it was to drop a directory into
//! `.opencot/intents/` yourself. This module adds the two halves that make an
//! intent an actual artifact rather than a constant:
//!
//!   * the **draft** is those three files, read and written as text;
//!   * a **version** is an immutable copy of them under `versions/v<N>/`.
//!
//! ## Why files and not a table
//!
//! A version's whole value is that its bytes never change. A row holding a copy
//! of those bytes would be a second truth that can disagree with the first, and
//! a row holding only a hash would be unusable without the files anyway. The
//! directory *is* the version: deleting it is the only way to lose it, and it
//! diffs like any other file in the workspace.
//!
//! ## What "build" means
//!
//! Freeze whatever is in the draft right now as the next number. Two rules keep
//! that honest:
//!
//!   1. **Same content builds nothing.** Pressing the button twice must not
//!      produce a second identical version and a history full of noise, so a
//!      build whose hash matches the newest version returns that version.
//!   2. **Numbers only move forward.** `N = newest + 1`, never a reuse, so a
//!      mount that pinned `v3` cannot silently become different content because
//!      `v3` was overwritten.
//!
//! `promote` is the way back: it copies a frozen version over the draft, which
//! is a normal edit as far as the rest of the system is concerned. Rolling back
//! by *editing* rather than by deleting keeps the history linear — the version
//! the user rejected is still there to compare against.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use opencot_agent_core::intent::schema::normalize_intent_dir;
use opencot_agent_core::intent::schema::{HOOKS_FILE, META_FILE, PROMPT_FILE, TOOLS_FILE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The sub-directory of an intent that holds its frozen versions.
pub const VERSIONS_DIR: &str = "versions";
/// The manifest written beside each frozen copy.
pub const VERSION_FILE: &str = "version.json";

/// The files of an intent, as text.
///
/// Text rather than bytes because every writer is an editor: a `String` here
/// means the round trip through the panel cannot produce invalid UTF-8, and a
/// package that is not UTF-8 is refused at read time instead of failing later
/// inside the model prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentDraft {
    pub meta: String,
    pub prompt: String,
    pub tools: Option<String>,
    /// 旧冻结副本里可能还留着的 `hooks.json`：只读，只参与 [`Self::content_hash`]。
    ///
    /// hooks 已经不是意图包的一部分（改成 agent 级，见 `HOOKS_FILE` 的注释），
    /// 新写入的包不再产生这个文件。但 `versions/v<N>/version.json` 里存下的
    /// `content_hash` 当年把它算进去了：直接砍掉这一路输入，重算旧副本会得到
    /// 另一个哈希，所有已钉版本的卡片都会被当成"内容变了"。
    ///
    /// 所以保留这个只读槽位 —— 旧副本里有 `hooks.json` 就原样喂进哈希。槽位
    /// 顺序与旧布局完全一致（`meta` / `prompt` / `tools` / `hooks`），没有 hooks
    /// 的包哈希值因此一个字节都不变；保存时会顺手清掉残留文件，让包回到"没有
    /// hooks"的形态。
    legacy_hooks: Option<String>,
}

impl IntentDraft {
    /// A draft the caller is about to write. Always starts with no legacy hooks:
    /// this build never produces one, that slot only exists for reading.
    pub fn new(meta: String, prompt: String, tools: Option<String>) -> Self {
        Self {
            meta,
            prompt,
            tools,
            legacy_hooks: None,
        }
    }

    /// A hash of the package's files, stable across platforms and key order.
    ///
    /// Each field is length-prefixed before it is hashed: without that, moving
    /// a character from the end of `meta` to the start of `prompt` would hash
    /// the same and a real edit would look untouched.
    ///
    /// The fourth slot is the legacy `hooks.json` described on the field. It is
    /// hashed with the same label and layout it always had, so a frozen copy
    /// that still carries one recomputes to the value its `version.json` holds.
    pub fn content_hash(&self) -> String {
        self.hash_with_legacy_hooks(self.legacy_hooks.as_deref())
    }

    /// 构建一次版本时实际会写进去的内容：三个文件，不含残留的 hooks。
    ///
    /// 冻结副本里没有 `hooks.json`，所以 `version.json` 存下的哈希必须按"没有
    /// hooks"算；否则旧目录里残留的那份会让存值和副本重算值不一致。
    fn frozen_content_hash(&self) -> String {
        self.hash_with_legacy_hooks(None)
    }

    fn hash_with_legacy_hooks(&self, legacy_hooks: Option<&str>) -> String {
        let mut hasher = Sha256::new();
        for (label, body) in [
            ("meta", Some(self.meta.as_str())),
            ("prompt", Some(self.prompt.as_str())),
            ("tools", self.tools.as_deref()),
            ("hooks", legacy_hooks),
        ] {
            hasher.update(label.as_bytes());
            hasher.update(b"\0");
            match body {
                Some(text) => {
                    hasher.update((text.len() as u64).to_le_bytes());
                    hasher.update(text.as_bytes());
                }
                // Absent and empty must not hash alike: "no tools.json" and
                // "a tools.json with nothing in it" are different packages, and
                // only one of them survives a round trip through the editor.
                None => hasher.update(b"-"),
            }
        }
        hex::encode(hasher.finalize())
    }
}

/// One frozen version: the number, what it was built from, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentVersion {
    pub version: u32,
    pub content_hash: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub note: String,
}

/// `<intent dir>/versions`.
pub fn versions_dir(intent_dir: &Path) -> PathBuf {
    intent_dir.join(VERSIONS_DIR)
}

/// `<intent dir>/versions/v<N>`.
pub fn version_dir(intent_dir: &Path, version: u32) -> PathBuf {
    versions_dir(intent_dir).join(format!("v{version}"))
}

/// Read the editable package.
///
/// A missing `tools.json` is `None`, not an empty string — see
/// [`IntentDraft::content_hash`] for why the difference is load-bearing.
pub fn read_draft(intent_dir: &Path) -> Result<IntentDraft> {
    let meta_path = intent_dir.join(META_FILE);
    let prompt_path = intent_dir.join(PROMPT_FILE);
    if !meta_path.is_file() {
        bail!("{} is missing in {}", META_FILE, intent_dir.display());
    }
    if !prompt_path.is_file() {
        bail!("{} is missing in {}", PROMPT_FILE, intent_dir.display());
    }
    let tools_path = intent_dir.join(TOOLS_FILE);
    let tools = if tools_path.is_file() {
        Some(read_text(&tools_path)?)
    } else {
        None
    };
    let mut draft = IntentDraft::new(read_text(&meta_path)?, read_text(&prompt_path)?, tools);
    // 旧目录里可能还留着 `hooks.json`。它不再属于意图包，但旧哈希把它算进去了，
    // 所以读进来只为了 `content_hash`；写回时不会再生出这个文件。
    draft.legacy_hooks = read_legacy_hooks(intent_dir);
    Ok(draft)
}

/// 旧副本里的 `hooks.json` 文本；没有、或读不出来，都是 `None`。
///
/// 只用于 [`IntentDraft::content_hash`] 的兼容槽位。读失败当成"没有"：一份
/// 读不出来的 hooks 文件本来也不可能被执行，让它把整个包读崩没有意义。
fn read_legacy_hooks(dir: &Path) -> Option<String> {
    let path = dir.join(HOOKS_FILE);
    if !path.is_file() {
        return None;
    }
    read_text(&path).ok()
}

/// Write a draft's files into an (existing) directory.
///
/// Shared with `intent_edit`, which stages a package in the temp directory and
/// hands that directory to `install`. There used to be two writers, and they
/// drifted: the staging one wrote a different set of files than the editor did,
/// so a save through the editor silently dropped the overlay. One writer, one
/// list.
pub(crate) fn write_files(dir: &Path, draft: &IntentDraft) -> Result<()> {
    for (name, body) in staged_files(draft) {
        if let Some(text) = body {
            fs::write(dir.join(name), text).with_context(|| format!("cannot write {name}"))?;
        }
    }
    Ok(())
}

/// Everything a draft has to be before a single byte is written.
///
/// Both writers call this, so "the editor accepted it" and "the loader will
/// accept it" cannot diverge.
pub(crate) fn validate_draft(draft: &IntentDraft) -> Result<()> {
    if draft.prompt.trim().is_empty() {
        bail!("{PROMPT_FILE} must not be empty");
    }
    if draft.meta.trim().is_empty() {
        bail!("{META_FILE} must not be empty");
    }
    Ok(())
}

/// Replace the editable package.
///
/// The draft is validated **before** a single byte of the real files is
/// touched: `normalize_intent_dir` is the same parser the registry uses, so a
/// package that saves successfully is one that will load. Validating with a
/// second, weaker check here is how an editor starts accepting files the loader
/// then refuses at the next restart.
pub fn write_draft(intent_dir: &Path, draft: &IntentDraft) -> Result<()> {
    validate_draft(draft)?;
    fs::create_dir_all(intent_dir)
        .with_context(|| format!("cannot create {}", intent_dir.display()))?;

    // Stage, validate, then swap. Staging in the intent's own directory keeps
    // the rename on one volume, so the swap cannot half-copy.
    let stage = intent_dir.join(format!(".draft-{}", unique_suffix()));
    let outcome = stage_and_validate(&stage, draft);
    if let Err(error) = outcome {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }

    let result = (|| {
        for (name, body) in staged_files(draft) {
            let target = intent_dir.join(name);
            match body {
                Some(text) => {
                    // Files written before validation moved, so the only window
                    // is a crash between two renames; a retry repairs it.
                    fs::write(stage.join(name), text)
                        .with_context(|| format!("cannot write staged {name}"))?;
                    fs::rename(stage.join(name), &target)
                        .with_context(|| format!("cannot install {name}"))?;
                }
                None => {
                    // The draft used to have a `tools.json` and no longer does.
                    // Leaving the old one behind would keep applying an overlay
                    // the user just deleted.
                    let stale = intent_dir.join(name);
                    if stale.is_file() {
                        fs::remove_file(&stale)
                            .with_context(|| format!("cannot remove stale {name}"))?;
                    }
                }
            }
        }
        // `hooks.json` 不再是意图包的一部分。旧目录里残留的那份不会被执行，
        // 但留着会让下一次读取重新把它算进哈希，所以保存时一并清掉。
        let legacy_hooks = intent_dir.join(HOOKS_FILE);
        if legacy_hooks.is_file() {
            fs::remove_file(&legacy_hooks)
                .with_context(|| format!("cannot remove legacy {HOOKS_FILE}"))?;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

fn stage_and_validate(stage: &Path, draft: &IntentDraft) -> Result<()> {
    fs::create_dir_all(stage).with_context(|| format!("cannot create {}", stage.display()))?;
    write_files(stage, draft)?;
    normalize_intent_dir(stage)
        .map_err(|error| anyhow!("intent package is not loadable: {error}"))?;
    Ok(())
}

fn staged_files(draft: &IntentDraft) -> [(&'static str, Option<&str>); 3] {
    [
        (META_FILE, Some(draft.meta.as_str())),
        (PROMPT_FILE, Some(draft.prompt.as_str())),
        (TOOLS_FILE, draft.tools.as_deref()),
    ]
}

/// Whether a frozen directory holds exactly the draft's bytes.
///
/// The hash alone is not enough: a version frozen by an older build may have
/// been hashed over a different set of files, so its stored hash would not match
/// the same bytes. Without this check the first build after an upgrade would
/// file an identical package as a brand-new version, and "same content builds
/// nothing" would only hold for versions this build wrote. Comparing the files
/// answers the question the hash is a shortcut for.
fn same_files(dir: &Path, draft: &IntentDraft) -> bool {
    staged_files(draft).iter().all(|(name, body)| {
        let on_disk = fs::read_to_string(dir.join(name)).ok();
        match body {
            Some(text) => on_disk.as_deref() == Some(*text),
            None => on_disk.is_none(),
        }
    })
}

/// Every frozen version, oldest first.
///
/// A directory whose `version.json` is unreadable is skipped rather than
/// failing the list: one damaged version must not hide the other nine, and the
/// caller has no repair action for a file it cannot parse anyway.
pub fn list_versions(intent_dir: &Path) -> Result<Vec<IntentVersion>> {
    let root = versions_dir(intent_dir);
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
        let manifest = entry.path().join(VERSION_FILE);
        let Ok(raw) = fs::read_to_string(&manifest) else {
            continue;
        };
        let Ok(mut version) = serde_json::from_str::<IntentVersion>(&raw) else {
            continue;
        };
        // The directory name wins over the manifest's copy: the name is what
        // `read_version` opens, so a mismatch would make the list describe one
        // thing and the reader return another.
        version.version = number;
        versions.push(version);
    }
    versions.sort_by_key(|version| version.version);
    Ok(versions)
}

/// The newest frozen version, if there is one.
pub fn latest_version(intent_dir: &Path) -> Result<Option<IntentVersion>> {
    Ok(list_versions(intent_dir)?.pop())
}

/// Freeze the current draft as the next version.
///
/// Returns the newest version when the draft matches it, so a repeated build is
/// a no-op instead of a duplicate.
pub fn build_version(intent_dir: &Path, note: &str, now_ms: i64) -> Result<IntentVersion> {
    let draft = read_draft(intent_dir)?;
    // 版本里只冻结三个文件：旧目录残留的 hooks.json 不进副本，哈希也就不能算它，
    // 否则存下的值和副本重算出来的对不上。
    let hash = draft.frozen_content_hash();
    let latest = latest_version(intent_dir)?;
    if let Some(latest) = latest.clone() {
        // Same hash, or the same bytes under an older hash scheme — either way
        // there is nothing new to freeze.
        if latest.content_hash == hash || same_files(&version_dir(intent_dir, latest.version), &draft)
        {
            return Ok(latest);
        }
    }
    let version = IntentVersion {
        version: latest.map(|entry| entry.version).unwrap_or(0) + 1,
        content_hash: hash,
        created_at_ms: now_ms,
        note: note.trim().to_owned(),
    };
    let dir = version_dir(intent_dir, version.version);
    if dir.exists() {
        // Only reachable by a concurrent build. Refusing beats overwriting a
        // frozen copy, which is the one thing a version may never do.
        bail!(
            "version {} already exists in {}",
            version.version,
            intent_dir.display()
        );
    }
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    for (name, body) in staged_files(&draft) {
        if let Some(text) = body {
            fs::write(dir.join(name), text)
                .with_context(|| format!("cannot write frozen {name}"))?;
        }
    }
    let manifest = serde_json::to_string_pretty(&version)?;
    fs::write(dir.join(VERSION_FILE), manifest)
        .with_context(|| format!("cannot write {}", VERSION_FILE))?;
    Ok(version)
}

/// Read a frozen version's files.
///
/// 旧副本里可能还带着 `hooks.json`，读进 `legacy_hooks` 只为了让重算的哈希和
/// `version.json` 里存下的那个一致；返回的草稿本身没有 hooks 这个概念。
pub fn read_version(intent_dir: &Path, version: u32) -> Result<IntentDraft> {
    let dir = version_dir(intent_dir, version);
    if !dir.is_dir() {
        bail!(
            "version {version} does not exist in {}",
            intent_dir.display()
        );
    }
    let tools_path = dir.join(TOOLS_FILE);
    let tools = if tools_path.is_file() {
        Some(read_text(&tools_path)?)
    } else {
        None
    };
    let mut draft = IntentDraft::new(
        read_text(&dir.join(META_FILE))?,
        read_text(&dir.join(PROMPT_FILE))?,
        tools,
    );
    // 已固化的副本是只读的：这里只读不写，哈希才对得上旧值。
    draft.legacy_hooks = read_legacy_hooks(&dir);
    Ok(draft)
}

/// Copy a frozen version back over the draft.
///
/// The freeze itself is not touched: rolling back is an edit, so the version
/// that was rejected stays available for comparison.
pub fn promote_version(intent_dir: &Path, version: u32) -> Result<IntentDraft> {
    let mut frozen = read_version(intent_dir, version)?;
    // 提升是"让现役包等于这一版"：旧副本里的 hooks.json 不再属于包，写回时不带它。
    frozen.legacy_hooks = None;
    write_draft(intent_dir, &frozen)?;
    Ok(frozen)
}

fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

/// One package on disk, as the editor lists it.
///
/// Deliberately shallow: the editor needs a row to draw, not the prompt body.
/// Reading every body to render a list is what makes a panel slow enough that
/// people stop opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    /// How many frozen versions exist. Zero means "never built".
    pub versions: u32,
}

/// Every intent package directly under `root`.
///
/// A directory without a readable `meta.json` is skipped rather than reported:
/// it is not a package, and a row that cannot be opened is worse than no row.
pub fn list_packages(root: &Path) -> Result<Vec<PackageSummary>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut packages = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("cannot read {}", root.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('.') {
            continue;
        }
        let Ok(raw) = fs::read_to_string(dir.join(META_FILE)) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let text = |key: &str| -> String {
            meta.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned()
        };
        let declared_id = text("id");
        let declared_name = text("name");
        packages.push(PackageSummary {
            id: if declared_id.is_empty() { dir_name.clone() } else { declared_id },
            name: if declared_name.is_empty() { dir_name } else { declared_name },
            description: text("description"),
            versions: list_versions(&dir).map(|list| list.len() as u32).unwrap_or(0),
        });
    }
    packages.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(packages)
}

/// `v7` → `7`. Anything else is not a version directory.
fn version_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|number| *number > 0)
}

/// A short suffix for staging directories, without pulling in a random crate.
fn unique_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!("{:x}-{}", std::process::id(), nanos)
}

/// The same suffix, for callers staging a package outside this module.
///
/// `intent_edit` stages a save in the temp directory and hands it to the
/// installer, and two saves in the same process must not collide on a name.
pub fn staging_suffix() -> String {
    unique_suffix()
}

/// The prompt of one frozen version, or the draft when the intent has none.
///
/// This is what a mount resolves against: a pinned `id@version` must read the
/// frozen copy, never whatever the editor happens to hold today.
pub fn prompt_for_pinned(intent_dir: &Path, version: Option<u32>) -> Result<(String, String)> {
    match version {
        Some(version) => {
            let frozen = read_version(intent_dir, version)?;
            Ok((frozen.content_hash(), frozen.prompt))
        }
        None => {
            let draft = read_draft(intent_dir)?;
            Ok((draft.content_hash(), draft.prompt))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(prompt: &str) -> IntentDraft {
        // The description is derived, never the raw prompt: a newline inside a
        // JSON string is invalid, and a fixture that cannot be parsed would test
        // the parser's error path instead of the writer's.
        let description = prompt.trim().replace('\n', " ");
        IntentDraft::new(
            format!(
                "{{\"id\":\"sample\",\"name\":\"Sample\",\"description\":\"{description}\"}}"
            ),
            prompt.to_owned(),
            None,
        )
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opencot-intent-pkg-{}", unique_suffix()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_draft_round_trips_and_reports_the_same_hash() {
        let dir = temp_dir();
        let written = draft("Review the diff.\n");
        write_draft(&dir, &written).unwrap();
        assert_eq!(read_draft(&dir).unwrap(), written);
        assert_eq!(
            read_draft(&dir).unwrap().content_hash(),
            written.content_hash()
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_dropped_tools_file_is_deleted_rather_than_left_applying() {
        let dir = temp_dir();
        let mut with_tools = draft("go\n");
        with_tools.tools = Some("{\"required_tools\":[]}".to_owned());
        write_draft(&dir, &with_tools).unwrap();
        assert!(dir.join(TOOLS_FILE).is_file());

        write_draft(&dir, &draft("go\n")).unwrap();
        assert!(!dir.join(TOOLS_FILE).exists());
        assert_eq!(read_draft(&dir).unwrap().tools, None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn absent_and_empty_tools_hash_differently() {
        let mut empty = draft("go\n");
        empty.tools = Some(String::new());
        let absent = draft("go\n");
        assert_ne!(empty.content_hash(), absent.content_hash());
    }

    #[test]
    fn building_twice_does_not_make_a_second_version() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        let first = build_version(&dir, "first", 1).unwrap();
        let again = build_version(&dir, "again", 2).unwrap();
        assert_eq!(first.version, 1);
        assert_eq!(again.version, 1);
        assert_eq!(list_versions(&dir).unwrap().len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_version_is_frozen_against_later_edits() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        build_version(&dir, "", 1).unwrap();

        write_draft(&dir, &draft("two\n")).unwrap();
        let second = build_version(&dir, "second", 2).unwrap();
        assert_eq!(second.version, 2);
        assert_eq!(read_version(&dir, 1).unwrap().prompt, "one\n");
        assert_eq!(read_version(&dir, 2).unwrap().prompt, "two\n");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn promote_copies_a_version_back_without_touching_it() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        build_version(&dir, "", 1).unwrap();
        write_draft(&dir, &draft("two\n")).unwrap();
        build_version(&dir, "", 2).unwrap();

        promote_version(&dir, 1).unwrap();
        assert_eq!(read_draft(&dir).unwrap().prompt, "one\n");
        assert_eq!(read_version(&dir, 2).unwrap().prompt, "two\n");

        // Back at v1's content: building again is a no-op against v2's hash?
        // No — v2 has different content, so this is a real new version.
        assert_eq!(build_version(&dir, "back to one", 3).unwrap().version, 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unloadable_draft_is_refused_before_it_replaces_the_good_one() {
        let dir = temp_dir();
        write_draft(&dir, &draft("good\n")).unwrap();
        let broken = IntentDraft::new("not json".to_owned(), "bad\n".to_owned(), None);
        let error = write_draft(&dir, &broken).unwrap_err().to_string();
        assert!(error.contains("not loadable"), "{error}");
        // The previous package is untouched and still loads.
        assert_eq!(read_draft(&dir).unwrap().prompt, "good\n");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_prompt_is_refused() {
        let dir = temp_dir();
        let error = write_draft(&dir, &draft("   ")).unwrap_err().to_string();
        assert!(error.contains(PROMPT_FILE), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_damaged_version_is_skipped_and_the_rest_still_list() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        build_version(&dir, "", 1).unwrap();
        write_draft(&dir, &draft("two\n")).unwrap();
        build_version(&dir, "", 2).unwrap();

        fs::write(version_dir(&dir, 1).join(VERSION_FILE), "{").unwrap();
        let versions = list_versions(&dir).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pinned_prompt_reads_the_frozen_copy() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        let frozen = build_version(&dir, "", 1).unwrap();
        write_draft(&dir, &draft("edited later\n")).unwrap();

        let (hash, prompt) = prompt_for_pinned(&dir, Some(1)).unwrap();
        assert_eq!(prompt, "one\n");
        assert_eq!(hash, frozen.content_hash);
        // No pin means the draft, which is what a plain intent always used.
        let (_, draft_prompt) = prompt_for_pinned(&dir, None).unwrap();
        assert_eq!(draft_prompt, "edited later\n");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn listing_packages_skips_what_is_not_a_package() {
        let dir = temp_dir();
        write_draft(&dir.join("alpha"), &draft("a\n")).unwrap();
        build_version(&dir.join("alpha"), "", 1).unwrap();
        // Not a package: no meta.json.
        fs::create_dir_all(dir.join("notes")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();

        let packages = list_packages(&dir).unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].id, "sample");
        assert_eq!(packages[0].versions, 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn version_directories_are_named_not_parsed_loosely() {
        assert_eq!(version_number("v7"), Some(7));
        assert_eq!(version_number("v0"), None);
        assert_eq!(version_number("v"), None);
        assert_eq!(version_number("7"), None);
        assert_eq!(version_number("v7b"), None);
        assert_eq!(version_number("versions"), None);
    }

    /// 旧实现（`content_hash` 的第四个槽位取自结构体里的 `hooks` 字段）对下面
    /// 那四个文件算出来的值。写死在这里当回归基线：改动前后的值必须一致，
    /// 否则所有在 hooks 还属于意图包时钉下的版本都会在升级后被判成"内容变了"。
    const LEGACY_HASH: &str = "79e33189131d0284a0094809204588a2fa62e1478152d808edc47b406018bda9";
    const LEGACY_META: &str = r#"{"id":"sample","name":"Sample","description":"legacy"}"#;
    const LEGACY_PROMPT: &str = "Review the diff.\n";
    const LEGACY_HOOKS: &str = r#"{"hooks":[{"event":"Stop","command":"node done.mjs"}]}"#;

    #[test]
    fn a_frozen_copy_that_still_has_hooks_json_keeps_its_old_hash() {
        let dir = temp_dir();
        // 现役包：与旧副本同一份 meta / prompt，hooks 已经不是它的文件了。
        fs::write(dir.join(META_FILE), LEGACY_META).unwrap();
        fs::write(dir.join(PROMPT_FILE), LEGACY_PROMPT).unwrap();

        // 旧版本冻结下来的目录：多一份 hooks.json，以及当年写下的哈希。
        let frozen_dir = version_dir(&dir, 1);
        fs::create_dir_all(&frozen_dir).unwrap();
        fs::write(frozen_dir.join(META_FILE), LEGACY_META).unwrap();
        fs::write(frozen_dir.join(PROMPT_FILE), LEGACY_PROMPT).unwrap();
        fs::write(frozen_dir.join(HOOKS_FILE), LEGACY_HOOKS).unwrap();
        let manifest = IntentVersion {
            version: 1,
            content_hash: LEGACY_HASH.to_owned(),
            created_at_ms: 1,
            note: String::new(),
        };
        fs::write(
            frozen_dir.join(VERSION_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        // 重算旧副本：读出来再哈希，仍然是 version.json 里那个值。
        assert_eq!(read_version(&dir, 1).unwrap().content_hash(), LEGACY_HASH);
        // 钉版本的读取路径回报的也是旧值，不是重算失败后的另一个数。
        assert_eq!(prompt_for_pinned(&dir, Some(1)).unwrap().0, LEGACY_HASH);
        // 而同一个包再"构建"一次不会凭空多出一个版本。
        assert_eq!(build_version(&dir, "again", 2).unwrap().version, 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn saving_clears_a_leftover_hooks_file_the_package_no_longer_owns() {
        let dir = temp_dir();
        let plain = draft("go\n");
        write_draft(&dir, &plain).unwrap();
        // 旧目录里残留的 hooks.json：读的时候算进哈希，但它不属于这个包了。
        fs::write(dir.join(HOOKS_FILE), LEGACY_HOOKS).unwrap();
        assert_ne!(read_draft(&dir).unwrap().content_hash(), plain.content_hash());

        write_draft(&dir, &plain).unwrap();
        assert!(!dir.join(HOOKS_FILE).exists());
        assert_eq!(read_draft(&dir).unwrap().content_hash(), plain.content_hash());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_build_with_a_leftover_hooks_file_hashes_only_what_it_froze() {
        let dir = temp_dir();
        fs::write(dir.join(META_FILE), LEGACY_META).unwrap();
        fs::write(dir.join(PROMPT_FILE), LEGACY_PROMPT).unwrap();
        // 升级后还没来得及保存的目录：hooks.json 还躺着，但它不进版本。
        fs::write(dir.join(HOOKS_FILE), LEGACY_HOOKS).unwrap();

        let built = build_version(&dir, "", 1).unwrap();
        assert!(!version_dir(&dir, 1).join(HOOKS_FILE).exists());
        // 所以存下的哈希必须就是冻结副本重算出来的那个值。
        assert_eq!(
            read_version(&dir, 1).unwrap().content_hash(),
            built.content_hash
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_version_frozen_before_hooks_existed_is_not_duplicated() {
        let dir = temp_dir();
        write_draft(&dir, &draft("one\n")).unwrap();
        let frozen = build_version(&dir, "", 1).unwrap();
        // What an older build left behind: the same files, hashed over a
        // different set of inputs than this one uses.
        let manifest = IntentVersion {
            version: 1,
            content_hash: "0".repeat(64),
            created_at_ms: frozen.created_at_ms,
            note: String::new(),
        };
        fs::write(
            version_dir(&dir, 1).join(VERSION_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let again = build_version(&dir, "again", 2).unwrap();
        assert_eq!(again.version, 1, "same bytes must not become v2");
        assert_eq!(list_versions(&dir).unwrap().len(), 1);
        fs::remove_dir_all(&dir).ok();
    }
}
