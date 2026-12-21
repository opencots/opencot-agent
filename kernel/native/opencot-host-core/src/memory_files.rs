// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Core memory: three files that are loaded every turn, plus the on-demand
//! documents beside them.
//!
//! The structured memory store (`memory_items` and friends) is a retrieval
//! index: it is searched when a turn looks related to something, and its size is
//! unbounded. What it cannot do is tell the model, before it reads anything,
//! *who it is* and *what is going on* — that is a fixed, small, always-loaded
//! working set, and in this product it lives as files next to the workspace.
//!
//! ```text
//! <workspace>/.opencot/memory/
//! ├── identity.md              who the agent is          (8 KB, loaded)
//! ├── state.md                 what is in flight now     (6 KB, loaded)
//! ├── references.md            stable pointers/ids       (4 KB, loaded)
//! ├── reference/               durable documents, NOT loaded
//! │   ├── decisions.md         settled choices, with status
//! │   ├── projects.md          work with a lifecycle
//! │   ├── preferences.md       how to work, per context
//! │   └── ideas.md             uncommitted, with lineage
//! ├── users/<id>/profile.md    one person, ~1 KB
//! ├── sessions/current.md      the day's log, append-only
//! └── archive/                 retired facts, never deleted
//! ```
//!
//! ## Why the split is a directory, not a convention
//!
//! `reference/` is on demand and `identity.md` / `state.md` / `references.md`
//! are loaded: the directory name states which side a file is on, so a person
//! adding a file does not have to remember a budget table. Nothing under
//! `reference/` is injected, which is why nothing under it is capped here — a
//! document read on purpose is paid for only when it is read.
//!
//! This layout is deliberately identical to the reference memory system this
//! stack borrows from (`memory/reference/{decisions,projects,preferences,ideas}
//! .md`, `users/<id>/profile.md`, `sessions/current.md`, `archive/`). Matching it
//! is not cosmetic: it is what lets a memory directory be moved between the two
//! without a rewrite.
//!
//! ## One budget, derived
//!
//! Every always-loaded line is a permanent per-session token cost, so the
//! budgets here are ceilings, not suggestions. They are declared **once**:
//! [`IDENTITY_BUDGET`] and friends are the only numbers, [`warn_at`] derives the
//! early warning from the same value, and [`CORE_MEMORY_TOTAL_BUDGET`] is their
//! sum, pinned by a test. A separate "warn threshold" constant per file is how a
//! reporting tool ends up saying `OK` about a file the injector is already
//! truncating.
//!
//! Truncation keeps the head and marks the cut, so the tail of an over-long file
//! is what disappears. That is a real hazard for a file whose most load-bearing
//! section was written last, which is why the `AGENT.md` scaffold
//! (`agents::store`) puts boundaries near the top rather than at the end.
//!
//! Nothing here writes. Reading is the whole contract: a missing file is an
//! empty section, not an error, because every workspace starts without one. A
//! file that exists but **cannot be read** is different, and is rendered as a
//! visible `read error` rather than as silence — "there is no state" and "state
//! is unreadable" are not the same fact, and a model that cannot tell them apart
//! will confidently act on the wrong one.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/* ── the tree, named once ────────────────────────────────────────────────── */

/// Loaded every turn.
pub const IDENTITY: &str = "identity.md";
/// Loaded every turn.
pub const STATE: &str = "state.md";
/// Loaded every turn.
pub const REFERENCES: &str = "references.md";
/// On demand. The name differs from `REFERENCES` by one letter on purpose: it
/// is the same distinction the reference system draws, and renaming it would
/// break the ability to move a directory between them.
pub const REFERENCE_DIR: &str = "reference";
/// `reference/decisions.md` — settled choices, with a status.
pub const DECISIONS: &str = "decisions.md";
/// `reference/projects.md` — work with a start and an end.
pub const PROJECTS: &str = "projects.md";
/// `reference/preferences.md` — how to work, scoped to a context.
pub const PREFERENCES: &str = "preferences.md";
/// `reference/ideas.md` — uncommitted, with lineage.
pub const IDEAS: &str = "ideas.md";
/// One person per subdirectory, `profile.md` inside.
pub const USERS_DIR: &str = "users";
/// The day's log, append-only.
pub const SESSIONS_DIR: &str = "sessions";
/// Retired facts. Nothing here is ever deleted.
pub const ARCHIVE_DIR: &str = "archive";

/// Every on-demand document, in the order the injected hint names them.
pub const REFERENCE_DOCS: [&str; 4] = [DECISIONS, PROJECTS, PREFERENCES, IDEAS];

/// Ceiling for `identity.md`.
pub const IDENTITY_BUDGET: usize = 8 * 1024;
/// Ceiling for `state.md`.
pub const STATE_BUDGET: usize = 6 * 1024;
/// Ceiling for `references.md`, which should never hold prose.
pub const REFERENCES_BUDGET: usize = 4 * 1024;
/// The loaded files together. Pinned by `the_per_file_budgets_sum_to_the_total`
/// so raising one file's ceiling cannot quietly raise the standing block.
///
/// Nothing under `reference/` is in this number: those documents are read on
/// purpose, so they cost nothing until they are.
pub const CORE_MEMORY_TOTAL_BUDGET: usize = IDENTITY_BUDGET + STATE_BUDGET + REFERENCES_BUDGET;

/// Early warning at 80% of the file's own ceiling.
///
/// Derived rather than declared per file: a warn threshold that is a second
/// hard-coded number is a threshold that can disagree with the ceiling above it.
const WARN_NUMERATOR: usize = 4;
const WARN_DENOMINATOR: usize = 5;

const fn warn_at(budget: usize) -> usize {
    budget / WARN_DENOMINATOR * WARN_NUMERATOR
}

/// One core-memory file, as loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryFile {
    pub name: &'static str,
    /// The text as read, or empty when the file does not exist.
    pub text: String,
    pub bytes: usize,
    pub truncated: bool,
    /// Past the warn threshold but inside the ceiling.
    pub warn: bool,
    /// Why the file could not be read, when it exists but is unreadable.
    pub error: Option<String>,
    /// This file's ceiling, carried so a report never has to look it up.
    pub budget: usize,
}

/// The three files, in the order they are injected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreMemory {
    pub files: Vec<MemoryFile>,
}

/// `<workspace>/.opencot/memory` — the same `.opencot` directory the browser
/// profiles and temporary files already use, so a workspace has one place for
/// host state.
pub fn memory_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".opencot").join("memory")
}

/// `<workspace>/.opencot/memory/reference` — the on-demand documents.
pub fn reference_dir(workspace_root: &Path) -> PathBuf {
    memory_dir(workspace_root).join(REFERENCE_DIR)
}

/// The ceiling for one loaded file, by name.
///
/// A lookup rather than three `match` arms at every caller: the editor and the
/// injector have to agree about what "full" means, and the only way to guarantee
/// that is for both to read the same number.
pub fn budget_for(name: &str) -> usize {
    match name {
        IDENTITY => IDENTITY_BUDGET,
        STATE => STATE_BUDGET,
        REFERENCES => REFERENCES_BUDGET,
        // A `reference/` document has no ceiling: it is not loaded, so it costs
        // nothing until a task reads it.
        _ => usize::MAX,
    }
}

/// `<workspace>/.opencot/memory/archive` — where a retired fact goes.
pub fn archive_dir(workspace_root: &Path) -> PathBuf {
    memory_dir(workspace_root).join(ARCHIVE_DIR)
}

fn read_one(directory: &Path, name: &'static str, budget: usize) -> MemoryFile {
    let path = directory.join(name);
    // A missing file is "not written yet"; anything else is a problem the reader
    // has to see. Collapsing both into an empty string is how a permission error
    // reads to the model as "you have no state".
    let (raw, error) = match fs::read_to_string(path) {
        Ok(text) => (text, None),
        Err(error) if error.kind() == ErrorKind::NotFound => (String::new(), None),
        Err(error) => (String::new(), Some(error.to_string())),
    };
    let original = raw.len();
    let (text, truncated) = if original > budget {
        // Cut on a char boundary: a budget that splits a UTF-8 sequence would
        // turn the whole injected block into replacement characters.
        let mut cut = budget;
        while cut > 0 && !raw.is_char_boundary(cut) {
            cut -= 1;
        }
        (raw[..cut].to_string(), true)
    } else {
        (raw, false)
    };
    MemoryFile {
        name,
        text,
        bytes: original,
        truncated,
        warn: original > warn_at(budget) && original <= budget,
        error,
        budget,
    }
}

impl CoreMemory {
    /// Read the three files. Never fails: a workspace without memory simply has
    /// no core memory yet.
    pub fn load(workspace_root: &Path) -> Self {
        Self::load_dir(&memory_dir(workspace_root))
    }

    /// Read the three files out of one explicit directory.
    ///
    /// Split out from [`CoreMemory::load`] because a memory directory is no
    /// longer always `<workspace>/.opencot/memory`: an agent's own layer lives
    /// under its agent directory, and only the caller knows which directory is
    /// the right one to read.
    pub fn load_dir(directory: &Path) -> Self {
        Self {
            files: vec![
                read_one(directory, IDENTITY, IDENTITY_BUDGET),
                read_one(directory, STATE, STATE_BUDGET),
                read_one(directory, REFERENCES, REFERENCES_BUDGET),
            ],
        }
    }

    /// Read the persona layer over the workspace layer, file by file.
    ///
    /// Same filenames, two directories, and the narrow one wins **whole file**.
    /// That rule is deliberate:
    ///
    /// - a line-level merge would leave "which clause came from where" as a
    ///   question nobody can answer from the rendered block, and the writer is
    ///   read-modify-write on a single file, so it could not maintain a merged
    ///   view either;
    /// - whole-file override is the same precedence the rest of the product
    ///   uses (`workspace > user > plugin > builtin` for skills), so there is
    ///   one rule to learn rather than one per subsystem.
    ///
    /// A persona file that is absent — or present but empty — is not an
    /// override: the workspace copy is what that section falls back to. That is
    /// what makes this backward compatible with a profile that has only ever
    /// written the workspace layer, without moving a single byte.
    ///
    /// An unreadable persona file **is** an override. Falling back would render
    /// the workspace copy as if it were this agent's, which is the one outcome
    /// worse than saying the file cannot be read.
    pub fn load_layered(workspace_root: &Path, persona: Option<&Path>) -> Self {
        let workspace = Self::load_dir(&memory_dir(workspace_root));
        let Some(directory) = persona else {
            return workspace;
        };
        let personal = Self::load_dir(directory);
        Self {
            files: personal
                .files
                .into_iter()
                .zip(workspace.files)
                .map(|(narrow, wide)| {
                    let overrides = !narrow.text.trim().is_empty() || narrow.error.is_some();
                    if overrides {
                        narrow
                    } else {
                        wide
                    }
                })
                .collect(),
        }
    }

    /// True when none of the files has anything in it.
    pub fn is_empty(&self) -> bool {
        self.files.iter().all(|file| file.text.trim().is_empty())
    }

    /// The block handed to the system prompt, or `None` when there is nothing.
    ///
    /// Missing files are skipped rather than rendered as empty headings: a
    /// section titled `state.md` with nothing under it reads to a model as "the
    /// state is empty" instead of "there is no state file". Unreadable files are
    /// the exception — they are rendered, because silence would be a lie.
    pub fn render(&self) -> Option<String> {
        let mut body = String::new();
        for file in &self.files {
            let text = file.text.trim();
            if text.is_empty() && file.error.is_none() {
                continue;
            }
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&format!("## {}\n", file.name));
            if let Some(error) = &file.error {
                body.push_str(&format!("(read error: {error})"));
                continue;
            }
            body.push_str(text);
            if file.truncated {
                body.push_str(&format!(
                    "\n\n…[{} truncated at {} KB; move older entries out]",
                    file.name,
                    file.budget / 1024
                ));
            }
        }
        if body.is_empty() {
            return None;
        }
        let mut out = String::from(
            "Core memory — three files under .opencot/memory/, loaded every turn.\n\n\
             Where a fact belongs:\n\
             - stable identity, principles, tone → identity.md\n\
             - what is in flight, pending, just finished → state.md \
             (a one-off task does not belong in references.md)\n\
             - pointers only — paths, env key names, account names, ids → references.md; \
             never copy a secret value, name the variable instead\n\
             - anything that should be *searched* rather than read every turn → \
             the memory store, not these files\n\
             - unsure → state.md\n\n\
             These three are the only files loaded here. The durable documents live under \
             .opencot/memory/reference/ and are NOT loaded — read them with your file tools \
             when a task needs them:\n\
             - reference/decisions.md — a choice that was made and dated\n\
             - reference/projects.md — work with a start and an end\n\
             - reference/preferences.md — how to work, scoped to a context\n\
             - reference/ideas.md — uncommitted, with lineage\n\
             A choice about who you are is identity.md instead. A choice with no date is an \
             opinion, not a decision.\n\n\
             What each entry must carry, so the file stays readable later:\n\
             - state.md: a pending item names who asked and when; a finished item earns \
             at most one line, not the story of how it finished\n\
             - reference/decisions.md: the date, who made it, what was decided, and what it \
             replaced. When a decision is overturned, append a line marking the old one \
             superseded and naming its successor — do not delete or rewrite it. A file that \
             says `we chose X, later Y` is worth more than one that only says Y\n\
             - reference/projects.md: current status and the date it last changed; a status \
             change that does not update the date is indistinguishable from no change\n\
             - reference/ideas.md: uncommitted by definition; name what it came from\n\
             - references.md: the pointer, never the value\n\
             - identity.md: what stays true across sessions; never a task\n\n\
             Per-person notes live in .opencot/memory/users/<id>/profile.md (~1 KB each), the \
             day's log in .opencot/memory/sessions/current.md (append-only — never rewrite an \
             earlier entry). These files are bounded: when one is full, move the oldest or least \
             important entry to .opencot/memory/archive/ with the date in the filename — never \
             delete it.\n\n",
        );
        out.push_str(&body);
        Some(out)
    }

    /// Files over their warn threshold, for the status line and for tests.
    pub fn warnings(&self) -> Vec<(&'static str, usize, usize)> {
        self.files
            .iter()
            .filter(|file| file.warn)
            .map(|file| (file.name, file.bytes, file.budget))
            .collect()
    }

    /// Files that exist but could not be read. Never empty in a healthy run.
    pub fn read_errors(&self) -> Vec<(&'static str, &str)> {
        self.files
            .iter()
            .filter_map(|file| {
                file.error
                    .as_deref()
                    .map(|error| (file.name, error))
            })
            .collect()
    }

    /// Total bytes read, against [`CORE_MEMORY_TOTAL_BUDGET`].
    pub fn total_bytes(&self) -> usize {
        self.files.iter().map(|file| file.bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn write(root: &Path, name: &str, body: &str) {
        let directory = memory_dir(root);
        fs::create_dir_all(&directory).expect("memory dir");
        fs::write(directory.join(name), body).expect("write");
    }

    #[test]
    fn a_workspace_without_memory_injects_nothing() {
        let root = workspace();
        let memory = CoreMemory::load(root.path());
        assert!(memory.is_empty());
        assert_eq!(memory.render(), None);
        assert!(memory.read_errors().is_empty());
    }

    #[test]
    fn the_three_files_render_in_order_and_skip_the_missing_ones() {
        let root = workspace();
        write(root.path(), "state.md", "waiting on the migration to land");
        write(root.path(), "identity.md", "You are a careful reviewer.");
        let memory = CoreMemory::load(root.path());
        let rendered = memory.render().expect("a block");
        let identity_at = rendered.find("## identity.md").expect("identity");
        let state_at = rendered.find("## state.md").expect("state");
        assert!(identity_at < state_at, "{rendered}");
        assert!(
            !rendered.contains("## references.md"),
            "a missing file must not appear as an empty heading: {rendered}"
        );
        assert!(
            !rendered.contains("## decisions.md"),
            "a missing file must not appear as an empty heading: {rendered}"
        );
    }

    /// `reference/` documents are on demand: a decisions file must not appear in
    /// the injected block even when it exists and is full of content.
    #[test]
    fn reference_documents_are_named_but_never_injected() {
        let root = workspace();
        write(root.path(), "identity.md", "You are a reviewer.");
        let reference = reference_dir(root.path());
        fs::create_dir_all(&reference).expect("reference dir");
        fs::write(
            reference.join(DECISIONS),
            "- one SQLite file per profile (decided 2026-11-06)",
        )
        .expect("write decisions");

        let rendered = CoreMemory::load(root.path()).render().expect("a block");
        assert!(
            !rendered.contains("## decisions.md"),
            "an on-demand document must not be rendered as a loaded section: {rendered}"
        );
        assert!(
            !rendered.contains("one SQLite file"),
            "its content must not be injected either: {rendered}"
        );
        // It still has to be discoverable, or nobody would know it is there.
        assert!(rendered.contains("reference/decisions.md"), "{rendered}");
    }

    #[test]
    fn a_file_over_its_ceiling_is_cut_and_says_so() {
        let root = workspace();
        let body = "x".repeat(STATE_BUDGET + 512);
        write(root.path(), "state.md", &body);
        let memory = CoreMemory::load(root.path());
        let file = memory.files.iter().find(|f| f.name == "state.md").unwrap();
        assert!(file.truncated);
        assert_eq!(file.text.len(), STATE_BUDGET);
        assert_eq!(file.bytes, STATE_BUDGET + 512);
        let rendered = memory.render().expect("a block");
        assert!(rendered.contains("truncated at 6 KB"), "{rendered}");
    }

    #[test]
    fn the_cut_never_splits_a_multibyte_character() {
        let root = workspace();
        // 4-byte characters: a cut at a multiple of 3 would split one.
        let body = "🐙".repeat(STATE_BUDGET);
        write(root.path(), "state.md", &body);
        let memory = CoreMemory::load(root.path());
        let file = memory.files.iter().find(|f| f.name == "state.md").unwrap();
        assert!(file.truncated);
        assert!(
            std::str::from_utf8(file.text.as_bytes()).is_ok(),
            "the truncated text must still be valid UTF-8"
        );
    }

    #[test]
    fn warn_is_derived_from_the_same_ceiling_it_belongs_to() {
        let root = workspace();
        // Nothing to warn about on a file with no ceiling of its own: all three
        // files now have one, so this checks the ratio rather than a constant.
        write(root.path(), "references.md", &"y".repeat(REFERENCES_BUDGET));
        let memory = CoreMemory::load(root.path());
        let file = memory.files.iter().find(|f| f.name == "references.md").unwrap();
        assert!(!file.truncated, "at the ceiling is not over it");
        assert!(file.warn, "the ceiling itself is past the 80% warning");
        assert_eq!(file.budget, REFERENCES_BUDGET);

        write(root.path(), "references.md", &"y".repeat(warn_at(REFERENCES_BUDGET)));
        let memory = CoreMemory::load(root.path());
        let file = memory.files.iter().find(|f| f.name == "references.md").unwrap();
        assert!(!file.warn, "exactly at the threshold is not a warning");

        write(root.path(), "references.md", &"y".repeat(warn_at(REFERENCES_BUDGET) + 1));
        let memory = CoreMemory::load(root.path());
        assert_eq!(memory.warnings().len(), 1);
        assert_eq!(memory.warnings()[0].0, "references.md");
    }

    /// `identity.md` used to carry `usize::MAX` as its warn threshold, i.e. no
    /// warning at all — the one file whose loss is most expensive was the only
    /// one nobody was told about.
    #[test]
    fn identity_has_a_real_warning_threshold() {
        let root = workspace();
        write(root.path(), "identity.md", &"z".repeat(warn_at(IDENTITY_BUDGET) + 1));
        let memory = CoreMemory::load(root.path());
        let warnings = memory.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].0, "identity.md");
        assert!(warnings[0].2 == IDENTITY_BUDGET);
    }

    /// The per-file ceilings and the total are one number split three ways.
    /// Raising a file without looking at the standing block must fail here.
    #[test]
    fn the_per_file_budgets_sum_to_the_total() {
        assert_eq!(
            CORE_MEMORY_TOTAL_BUDGET,
            IDENTITY_BUDGET + STATE_BUDGET + REFERENCES_BUDGET
        );
        let root = workspace();
        for (name, size) in [
            (IDENTITY, IDENTITY_BUDGET),
            (STATE, STATE_BUDGET),
            (REFERENCES, REFERENCES_BUDGET),
        ] {
            write(root.path(), name, &"q".repeat(size));
        }
        let memory = CoreMemory::load(root.path());
        assert_eq!(memory.total_bytes(), CORE_MEMORY_TOTAL_BUDGET);
    }

    #[test]
    fn an_unreadable_file_is_rendered_rather_than_silently_empty() {
        let root = workspace();
        let directory = memory_dir(root.path());
        fs::create_dir_all(directory.join("state.md")).expect("make a directory where a file belongs");
        let memory = CoreMemory::load(root.path());
        let errors = memory.read_errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].0, "state.md");
        let rendered = memory.render().expect("a block, because the failure is a fact");
        assert!(rendered.contains("## state.md"), "{rendered}");
        assert!(rendered.contains("read error:"), "{rendered}");
    }

    #[test]
    fn the_block_states_where_each_kind_of_fact_belongs() {
        let root = workspace();
        write(root.path(), "state.md", "waiting on the schema bump");
        let rendered = CoreMemory::load(root.path()).render().expect("a block");
        // A length limit is a consequence; the routing rule is the cause. The
        // injected text has to say where a fact goes, not just how short to be.
        for rule in ["identity.md", "state.md", "references.md", "unsure"] {
            assert!(rendered.contains(rule), "{rule} missing from {rendered}");
        }
    }

    /// Routing says *where*; these say *what an entry must carry*. Without the
    /// second half `state.md` fills with vague wishes and `decisions.md` becomes
    /// a list of conclusions with no way to tell which one still holds.
    #[test]
    fn the_block_states_what_each_entry_must_carry() {
        let root = workspace();
        write(root.path(), "state.md", "waiting on the schema bump");
        let rendered = CoreMemory::load(root.path()).render().expect("a block");
        for requirement in [
            "who asked and when",
            "who made it",
            "superseded",
            "never the value",
            "archive/",
        ] {
            assert!(
                rendered.contains(requirement),
                "{requirement} missing from {rendered}"
            );
        }
    }

    /// The layout is a contract with the reference implementation: a memory
    /// directory has to be movable between them without a rewrite.
    #[test]
    fn the_tree_matches_the_reference_layout() {
        assert_eq!(
            REFERENCE_DOCS,
            [DECISIONS, PROJECTS, PREFERENCES, IDEAS]
        );
        assert_eq!(memory_dir(Path::new("ws")), Path::new("ws/.opencot/memory"));
        assert_eq!(
            reference_dir(Path::new("ws")),
            Path::new("ws/.opencot/memory/reference")
        );
        assert_eq!(
            archive_dir(Path::new("ws")),
            Path::new("ws/.opencot/memory/archive")
        );
    }
}
