// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Memory sync: folding a session's un-summarised turns into the core files.
//!
//! [`crate::memory_files`] reads the working set and [`super::store`] owns the
//! retrieval index. This module is the writer between them: it takes a batch of
//! already-extracted facts belonging to a turn range, routes each one to the
//! file the rule names, appends them, and records a checkpoint so the same
//! range is never folded twice.
//!
//! ## The watermark is derived, never a per-row flag
//!
//! `memory_checkpoints` has no `summarized` column and no status column. The
//! start turn of a new checkpoint **is** the previous checkpoint's `end_turn + 1`
//! (or 1 when there is none), so "summarised" and "not yet summarised" are two
//! adjacent intervals rather than a boolean that can drift out of agreement
//! with the rows around it. Three properties follow from that shape:
//!
//! - The caller never supplies a start turn, so it cannot open a hole or an
//!   overlap. The insert re-derives adjacency in its own `WHERE` clause and
//!   writes nothing when the range would not be adjacent to the last one, which
//!   also covers two syncs racing on the same database.
//! - A crashed sync that is retried recomputes a *smaller* range instead of
//!   reprocessing everything.
//! - A checkpoint is written only for a non-empty range. `start_turn <=
//!   end_turn` is what makes the pair an interval; a checkpoint at the current
//!   watermark would be a zero-width interval and would break the definition for
//!   every reader after it.
//!
//! ## Routing is a precedence, not a size limit
//!
//! A fact can look like it belongs in two places at once. [`route`] resolves
//! that by fixed priority:
//!
//! 1. a dated choice **about the agent** â†’ `identity.md`
//! 2. a document the extractor classified â†’ `reference/<that>.md`
//! 3. in flight â†’ `state.md`
//! 4. a pointer â†’ `references.md`
//! 5. searchable â†’ the index
//! 6. anything else â†’ `state.md` (the safe arm)
//!
//! Identity outranks a classification because "we decided I review for
//! correctness" is a trait even when an extractor labels it a decision. A
//! classification outranks `state` because `state` is the file that churns, so a
//! document written there expires with the tasks around it.
//!
//! ## Two layers, one of them bounded
//!
//! `identity.md` / `state.md` / `references.md` are loaded every turn, so each
//! has a ceiling and a fold that would exceed it is refused whole. Everything
//! under `reference/` is read on purpose and therefore **has no ceiling**: it
//! costs nothing until a task asks for it. That is the reason the layout is
//! split by directory instead of by naming rule, and it is why [`Plan`] carries
//! `budget: Option<usize>` rather than a number.
//!
//! The directory names are those of the reference memory system this borrows
//! from, so a memory directory can be moved between the two without a rewrite.
//!
//! A pointer carries no value by construction: [`CandidateFact`] has a `pointer`
//! signal and no value field, so "name the variable, never the secret" is a
//! property of the type rather than of the caller's discipline.
//!
//! ## One writer, and it lets go on every exit path
//!
//! These files are read-modify-write, so two writers would lose one append. The
//! guard is the crate's existing [`crate::storage::lock`] file lock â€” the same
//! one the schema upgrade uses â€” held for the duration of the call. [`Lock`]
//! removes the file on drop, and drop runs on the error path and during an
//! unwind, so a failed or panicking sync does not leave the workspace blocked.
//! A process that dies without unwinding leaves the file behind; the lock's own
//! staleness rule is what recovers that case.
//!
//! ## Budgets are enforced
//!
//! The ceilings live in [`crate::memory_files`] and are imported, not restated.
//! The fold is computed in full before anything is written, and the check and
//! the write are the same string, so there is no second arithmetic to disagree
//! with the first. If any file would pass its ceiling the whole run is refused:
//! nothing is appended, no checkpoint is written, and the report names the file
//! and the byte overage. Refusing the checkpoint is deliberate â€” a range whose
//! facts were dropped must stay retryable once the older entries are archived.
//!
//! ## Nothing is deleted
//!
//! [`archive_fact`] is how a fact leaves a file: the line moves to
//! `archive/<file>-<date>.md` and the source file is rewritten without it. No
//! memory fact is ever `remove_file`d.
//!
//! ## The extraction seam
//!
//! Deciding *which* facts a conversation contains is a model call, and it is
//! out of scope here on purpose. The input is a `Vec<`[`CandidateFact`]`>` that
//! something else produces; the routing, the fold and the checkpoint are the
//! parts that must be testable without a model, and they are.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

use crate::memory_files::{
    memory_dir, ARCHIVE_DIR, DECISIONS, IDEAS, IDENTITY, IDENTITY_BUDGET, PREFERENCES, PROJECTS,
    REFERENCES, REFERENCES_BUDGET, REFERENCE_DIR, STATE, STATE_BUDGET,
};
use crate::storage::lock::{self, Lock};

/// Which layer a file belongs to.
///
/// Two layers, one rule: **the narrow one wins, and only for the files that are
/// about the agent itself**. `identity.md` and `state.md` are the agent's own
/// self-description and current work; a workspace full of peer agents must not
/// share one. `reference/` documents and `references.md` are project facts and
/// belong where the project can see them.
///
/// This is the same precedence the rest of the product uses (skills resolve
/// `workspace > user > plugin > builtin`), and the reader applies the identical
/// rule in `CoreMemory::load_layered`, so what is written and what is injected
/// cannot disagree about which copy is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// `<workspace>/.opencot/agents/<id>/memory`
    Persona,
    /// `<workspace>/.opencot/memory`
    Workspace,
}

/// Where this workspace's memory layers actually are.
///
/// Resolved by the caller because only it knows the workspace root and which
/// agent the session pinned. Holding the directories rather than the roots
/// means `sync` never has to guess a layout it does not own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layers {
    pub workspace: PathBuf,
    /// `None` for a session that pinned no agent: there is then no persona to
    /// be private to, and every file is the workspace's.
    pub persona: Option<PathBuf>,
}

impl Layers {
    /// The workspace layer alone â€” what a profile that predates agents has.
    pub fn workspace_only(workspace_root: &Path) -> Self {
        Self {
            workspace: memory_dir(workspace_root),
            persona: None,
        }
    }

    pub fn with_persona(workspace_root: &Path, persona: PathBuf) -> Self {
        Self {
            workspace: memory_dir(workspace_root),
            persona: Some(persona),
        }
    }

    /// The directory a file in this layer lives in.
    pub fn dir(&self, layer: Layer) -> &Path {
        match layer {
            Layer::Persona => self.persona.as_deref().unwrap_or(&self.workspace),
            Layer::Workspace => &self.workspace,
        }
    }

    /// The one-writer guard, inside the workspace layer's directory.
    pub fn lock_path(&self) -> PathBuf {
        self.workspace.join(".sync.lock")
    }
}

/// A fold target the caller can read against `CoreMemory::load`.
///
/// Only the loaded files are here. A `reference/` document is not a fold target
/// with a budget â€” it is a place a fact is filed, which is what [`Doc`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreFile {
    Identity,
    State,
    References,
}

impl CoreFile {
    pub const ALL: [CoreFile; 3] = [CoreFile::Identity, CoreFile::State, CoreFile::References];

    /// Which layer this file is written into.
    ///
    /// All three are personal: identity and state are *about* this agent, and
    /// `references.md` is the short pointer list an agent keeps beside them
    /// (the long-lived project pointers live in `reference/`).
    pub fn layer(self) -> Layer {
        Layer::Persona
    }

    pub fn name(self) -> &'static str {
        match self {
            CoreFile::Identity => IDENTITY,
            CoreFile::State => STATE,
            CoreFile::References => REFERENCES,
        }
    }

    /// The file's ceiling, taken from `memory_files` so there is exactly one set
    /// of numbers in the crate.
    pub fn budget(self) -> usize {
        match self {
            CoreFile::Identity => IDENTITY_BUDGET,
            CoreFile::State => STATE_BUDGET,
            CoreFile::References => REFERENCES_BUDGET,
        }
    }

    /// `identity.md` â†’ `identity`, for archive filenames.
    pub fn stem(self) -> &'static str {
        match self {
            CoreFile::Identity => "identity",
            CoreFile::State => "state",
            CoreFile::References => "references",
        }
    }
}

/// A durable document under `reference/`.
///
/// No budget: nothing here is loaded, so a long document costs nothing until a
/// task reads it. That is the whole reason this layer exists apart from the
/// loaded files â€” the reference implementation makes the same split, and the
/// directory is what tells a person which side a file is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doc {
    /// A settled choice. Carries its date and a status, because a decision that
    /// was overturned is worth more than one that is missing.
    Decisions,
    /// Work with a start and an end.
    Projects,
    /// How to work, scoped to a context.
    Preferences,
    /// Uncommitted, with lineage.
    Ideas,
}

impl Doc {
    pub const ALL: [Doc; 4] = [Doc::Decisions, Doc::Projects, Doc::Preferences, Doc::Ideas];

    /// Which layer this document is written into.
    ///
    /// Always the workspace: a decision, a project, a working preference or an
    /// idea is a fact about the work, and the point of filing it is that the
    /// next agent in this repository can read it.
    pub fn layer(self) -> Layer {
        Layer::Workspace
    }

    pub fn name(self) -> &'static str {
        match self {
            Doc::Decisions => DECISIONS,
            Doc::Projects => PROJECTS,
            Doc::Preferences => PREFERENCES,
            Doc::Ideas => IDEAS,
        }
    }

    pub fn stem(self) -> &'static str {
        match self {
            Doc::Decisions => "decisions",
            Doc::Projects => "projects",
            Doc::Preferences => "preferences",
            Doc::Ideas => "ideas",
        }
    }
}

/// What a fact gets filed as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// One of the three loaded files.
    Loaded(CoreFile),
    /// A durable document under `reference/`.
    Reference(Doc),
    /// Belongs in the retrieval index, never in a file.
    IndexOnly,
}

/// One fact proposed for the working set, with the signals the routing rule
/// reads.
///
/// These are signals rather than a classification: more than one can be true,
/// and [`route`] is the thing that resolves the conflict. A fact with none of
/// them is genuinely unclassified, which is a state the rule has an answer for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidateFact {
    pub text: String,
    /// A choice that was made, with the date it was made. `Some` is what
    /// "committed" means here â€” a decision with no date is an opinion.
    pub committed_on: Option<String>,
    /// The fact is about who the agent is, not about the work in front of it.
    pub about_agent: bool,
    /// In flight, pending, or just finished.
    pub in_flight: bool,
    /// A pointer: a path, an env key name, an account name, an id.
    pub pointer: bool,
    /// Worth searching, not worth loading on every turn.
    pub searchable: bool,
    /// The durable document this fact belongs in, when the extractor knows one.
    ///
    /// One optional field rather than three booleans: the four document kinds
    /// are mutually exclusive by definition, and a `project && idea` fact would
    /// be a contradiction the router would then have to arbitrate.
    pub document: Option<Doc>,
}

impl CandidateFact {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn committed_on(mut self, date: impl Into<String>) -> Self {
        self.committed_on = Some(date.into());
        self
    }

    pub fn about_agent(mut self) -> Self {
        self.about_agent = true;
        self
    }

    pub fn in_flight(mut self) -> Self {
        self.in_flight = true;
        self
    }

    pub fn pointer(mut self) -> Self {
        self.pointer = true;
        self
    }

    pub fn searchable(mut self) -> Self {
        self.searchable = true;
        self
    }

    /// File this fact in a durable `reference/` document.
    pub fn document(mut self, doc: Doc) -> Self {
        self.document = Some(doc);
        self
    }
}

/// Resolve a fact to one destination.
///
/// The arms are in priority order and the order is the rule, not an accident of
/// writing:
///
/// 1. a dated choice **about the agent** â†’ `identity.md`
/// 2. a document the extractor classified â†’ `reference/<that>.md`
/// 3. in flight â†’ `state.md`
/// 4. a pointer â†’ `references.md`
/// 5. searchable â†’ the index
/// 6. anything else â†’ `state.md`
///
/// Identity outranks a classification because "we decided I review for
/// correctness" is a trait even when an extractor calls it a decision.
/// Classification outranks `state` because `state` is the file that is meant to
/// churn, and a document written there expires with the tasks around it.
/// Reordering changes where facts land, which is why each arm has a test
/// against a fact that also satisfies a later arm.
pub fn route(fact: &CandidateFact) -> Destination {
    if fact.about_agent && fact.committed_on.is_some() {
        Destination::Loaded(CoreFile::Identity)
    } else if let Some(doc) = fact.document {
        Destination::Reference(doc)
    } else if fact.committed_on.is_some() {
        // Dated and about the work, but the extractor did not say which
        // document. A decision is the only one that is defined by having a date,
        // so that is what it is â€” not a silent fall through to `state`.
        Destination::Reference(Doc::Decisions)
    } else if fact.in_flight {
        Destination::Loaded(CoreFile::State)
    } else if fact.pointer {
        Destination::Loaded(CoreFile::References)
    } else if fact.searchable {
        Destination::IndexOnly
    } else {
        // Unclassified. `memory_files` tells the model the same thing: unsure
        // goes to state, which is the file that is expected to churn.
        Destination::Loaded(CoreFile::State)
    }
}

/// The `(status, applies-to)` tail a document line carries, or `None` for the
/// files that need no such field.
///
/// These are the field sets the reference implementation uses. They are here
/// rather than left to the extractor because a line without its status is a
/// line nobody can retire later: "we chose X" is unfalsifiable, "we chose X,
/// status: active" is a claim that can be marked superseded.
fn doc_fields(doc: Doc, date: &str) -> Option<String> {
    let date = date.trim();
    let stamp = if date.is_empty() {
        "undated".to_string()
    } else {
        date.to_string()
    };
    match doc {
        Doc::Decisions => Some(format!("decided {stamp}, status: active")),
        Doc::Projects => Some(format!("status: active, started {stamp}")),
        Doc::Preferences => Some(format!("observed {stamp}, applies to: all")),
        Doc::Ideas => Some(format!("status: raw, {stamp}")),
    }
}

/// The line a fact contributes to its file.
///
/// The date rides on the line for identity and for every document, because a
/// standing commitment without the date it was made is indistinguishable from a
/// passing one. `decided` rather than `committed` on a decision line reads as
/// what it is â€” a choice about the work, not a trait of the agent.
fn line_for(fact: &CandidateFact) -> String {
    let text = fact.text.trim();
    let date = fact.committed_on.as_deref().unwrap_or_default();
    match route(fact) {
        Destination::Loaded(CoreFile::Identity) => {
            format!("- {text} (committed {})", date.trim())
        }
        Destination::Reference(doc) => match doc_fields(doc, date) {
            Some(fields) => format!("- {text} ({fields})"),
            None => format!("- {text}"),
        },
        _ => format!("- {text}"),
    }
}

/// A sync request.
#[derive(Debug, Clone)]
pub struct SyncRequest {
    /// The last turn this batch accounts for. The start is derived, never given.
    pub end_turn: i64,
    /// Facts extracted from turns `(watermark, end_turn]`.
    pub facts: Vec<CandidateFact>,
    /// What the fold was, in one line, for the checkpoint row.
    pub summary: Option<String>,
    /// Clock, passed in so a test can pin the archive date.
    pub now_ms: i64,
}

impl SyncRequest {
    pub fn new(end_turn: i64, facts: Vec<CandidateFact>) -> Self {
        Self {
            end_turn,
            facts,
            summary: None,
            now_ms: crate::now_ms_public(),
        }
    }
}

/// What one run did, and what it refused to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// The turn the run started from. On a refused or empty run this is the
    /// *next* un-summarised turn, so it sits after `end_turn`.
    pub start_turn: i64,
    pub end_turn: i64,
    /// `Some` only when a checkpoint row was actually written. `None` means the
    /// range is still un-summarised and the whole run should be retried.
    pub checkpoint: Option<i64>,
    /// Facts appended to a file.
    pub written: usize,
    /// Facts already present in their file, so not appended twice.
    pub duplicates: usize,
    /// Positions in the request that belong in the retrieval index.
    pub index_only: Vec<usize>,
    /// Files the fold would have pushed past their ceiling. Non-empty means
    /// nothing was written and no checkpoint was recorded.
    pub overruns: Vec<Overrun>,
}

/// A file that would have gone over its ceiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overrun {
    pub file: &'static str,
    pub budget: usize,
    /// What the file would have been, in bytes.
    pub prospective: usize,
    /// `prospective - budget`.
    pub by: usize,
}

/// The last turn accounted for, or `None` on a workspace that never synced.
pub fn watermark(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT MAX(end_turn) FROM memory_checkpoints",
        [],
        |row| row.get::<_, Option<i64>>(0),
    )?)
}

/// The first turn a new checkpoint would cover: the previous end plus one.
pub fn next_start(conn: &Connection) -> Result<i64> {
    Ok(watermark(conn)?.map_or(1, |end| end + 1))
}

/// `<workspace>/.opencot/memory/.sync.lock` â€” the one-writer guard.
///
/// One lock for the whole workspace rather than one per layer: a single call
/// writes both layers, so two locks could interleave a persona write and a
/// workspace write from different runs and leave the pair inconsistent.
pub fn sync_lock_path(workspace_root: &Path) -> PathBuf {
    memory_dir(workspace_root).join(".sync.lock")
}

/// What a fold did, without the turn bookkeeping.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FoldReport {
    pub written: usize,
    pub duplicates: usize,
    pub overruns: Vec<Overrun>,
}

/// The result of staging facts against the files, before anything is written.
struct Folded {
    plans: Vec<Plan>,
    index_only: Vec<usize>,
    duplicates: usize,
    overruns: Vec<Overrun>,
}

/// Stage every fact into the file it routes to.
///
/// Reads through the files rather than around them: a file that exists but
/// cannot be read is a file we must not overwrite.
fn fold_facts(layers: &Layers, facts: &[CandidateFact]) -> Result<Folded> {
    let documents = layers.workspace.join(REFERENCE_DIR);
    let mut plans: Vec<Plan> = Vec::with_capacity(CoreFile::ALL.len() + Doc::ALL.len());
    for file in CoreFile::ALL {
        let path = layers.dir(file.layer()).join(file.name());
        plans.push(Plan {
            content: read_or_empty(&path)?,
            path,
            budget: Some(file.budget()),
            label: file.name(),
            added: 0,
        });
    }
    for doc in Doc::ALL {
        let path = documents.join(doc.name());
        plans.push(Plan {
            content: read_or_empty(&path)?,
            path,
            budget: None,
            label: doc.name(),
            added: 0,
        });
    }

    let mut index_only = Vec::new();
    let mut duplicates = 0usize;
    for (position, fact) in facts.iter().enumerate() {
        if fact.text.trim().is_empty() {
            // An empty bullet is noise that would then have to be archived.
            continue;
        }
        let destination = route(fact);
        let target = match destination {
            Destination::Loaded(file) => layers.dir(file.layer()).join(file.name()),
            Destination::Reference(doc) => documents.join(doc.name()),
            Destination::IndexOnly => {
                index_only.push(position);
                continue;
            }
        };
        let plan = plans
            .iter_mut()
            .find(|plan| plan.path == target)
            .with_context(|| format!("no plan for {}", target.display()))?;
        let line = line_for(fact);
        if holds_line(&plan.content, &line) {
            // A retry after a crash, or the same fact stated twice. Appending
            // again would grow the file by a fact it already has.
            duplicates += 1;
            continue;
        }
        plan.content = fold(&plan.content, &[line]);
        plan.added += 1;
    }

    // The ceiling check and the write below use the same string, so there is no
    // second size arithmetic that could disagree with the bytes on disk. Only
    // the loaded files have a ceiling; see `Plan::budget`.
    let mut overruns = Vec::new();
    for plan in &plans {
        let Some(budget) = plan.budget else {
            continue;
        };
        let prospective = plan.content.len();
        if prospective > budget {
            overruns.push(Overrun {
                file: plan.label,
                budget,
                prospective,
                by: prospective - budget,
            });
        }
    }

    Ok(Folded {
        plans,
        index_only,
        duplicates,
        overruns,
    })
}

/// Write the staged files. Each plan's own parent is created, so a fact filed
/// into the persona layer creates that layer's directory and a workspace fact
/// does not.
fn commit(folded: &Folded) -> Result<()> {
    for plan in &folded.plans {
        if plan.added == 0 {
            continue;
        }
        if let Some(parent) = plan.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        fs::write(&plan.path, &plan.content)
            .with_context(|| format!("write {}", plan.path.display()))?;
    }
    Ok(())
}

/// Fold `request`'s facts into the core files and record the checkpoint.
///
/// Fails when another writer holds the workspace, when a file that exists
/// cannot be read (writing over it would destroy what we could not see), or on
/// an I/O error. A budget overrun is not a failure: it is reported, and nothing
/// is committed.
pub fn sync(conn: &Connection, layers: &Layers, request: SyncRequest) -> Result<SyncReport> {
    // Held for the whole call. `what` is what the refusal message names.
    let _guard: Lock = lock::acquire(&layers.lock_path(), "a memory sync")?;

    let start_turn = next_start(conn)?;
    if request.end_turn < start_turn {
        // Nothing un-summarised: the caller re-sent a range that is already
        // behind the watermark. Writing a checkpoint here would be a
        // zero-width interval, so nothing at all happens.
        return Ok(SyncReport {
            start_turn,
            end_turn: request.end_turn,
            ..SyncReport::default()
        });
    }

    let folded = fold_facts(layers, &request.facts)?;
    if !folded.overruns.is_empty() {
        // All or nothing. A partial fold that also refused the checkpoint would
        // duplicate the written half on the retry, because the retry recomputes
        // the whole range.
        return Ok(SyncReport {
            start_turn,
            end_turn: request.end_turn,
            checkpoint: None,
            written: 0,
            duplicates: folded.duplicates,
            index_only: folded.index_only,
            overruns: folded.overruns,
        });
    }

    commit(&folded)?;
    let written: usize = folded.plans.iter().map(|plan| plan.added).sum();

    // Adjacency is re-derived here, inside the statement, so the row cannot
    // describe a range that is not adjacent to the last one even if the
    // `next_start` above went stale. Zero rows updated means exactly that.
    let inserted = conn
        .execute(
            "INSERT INTO memory_checkpoints (summary, start_turn, end_turn, created_at)
             SELECT ?1, ?4, ?2, ?3
             WHERE ?4 = (SELECT COALESCE(MAX(end_turn), 0) + 1 FROM memory_checkpoints)",
            params![request.summary, request.end_turn, request.now_ms, start_turn],
        )
        .context("record the memory checkpoint")?;
    let checkpoint = (inserted == 1).then(|| conn.last_insert_rowid());

    Ok(SyncReport {
        start_turn,
        end_turn: request.end_turn,
        checkpoint,
        written,
        duplicates: folded.duplicates,
        index_only: folded.index_only,
        overruns: folded.overruns,
    })
}

/// Fold facts into the files **without** a checkpoint.
///
/// This is the arm the promotion path uses. `sync`'s watermark exists to stop a
/// turn range being folded twice; a promoted fact needs no such guard, because
/// its own row already flipped out of `pending` and will not be promoted again.
/// Re-sending it is still harmless: an identical line is detected and skipped
/// (`duplicates`), so a retry after a crash converges instead of doubling a
/// fact.
///
/// Budget overruns refuse the whole batch, exactly as `sync` does — a half
/// write here has no checkpoint to retry against, so partial success would be
/// the only unrecoverable outcome.
pub fn append_facts(layers: &Layers, facts: &[CandidateFact]) -> Result<FoldReport> {
    let _guard: Lock = lock::acquire(&layers.lock_path(), "a memory fold")?;
    let folded = fold_facts(layers, facts)?;
    if !folded.overruns.is_empty() {
        return Ok(FoldReport {
            written: 0,
            duplicates: folded.duplicates,
            overruns: folded.overruns,
        });
    }
    commit(&folded)?;
    Ok(FoldReport {
        written: folded.plans.iter().map(|plan| plan.added).sum(),
        duplicates: folded.duplicates,
        overruns: Vec::new(),
    })
}

/// Move one line out of a core file and into `archive/<file>-<date>.md`.
///
/// `text` is the line as it appears in the file, with or without its leading
/// `- `. The archive is written *before* the source is rewritten: a crash
/// between the two leaves the fact in both places, which is a duplicate, while
/// the other order would leave it in neither.
/// One file a fact can be retired from.
///
/// Archiving is one operation over two layers: a loaded file is the bounded one
/// that *forces* retirement, but a document is where a fact often lives
/// longest, so an archive that only understood the loaded layer would leave the
/// durable documents with no supported way to shed an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Loaded(CoreFile),
    Document(Doc),
}

impl Target {
    /// The file itself.
    pub fn path(self, layers: &Layers) -> PathBuf {
        match self {
            Target::Loaded(file) => layers.dir(file.layer()).join(file.name()),
            Target::Document(doc) => layers.workspace.join(REFERENCE_DIR).join(doc.name()),
        }
    }

    /// Which layer this target lives in â€” what the archive beside it must use.
    pub fn layer(self) -> Layer {
        match self {
            Target::Loaded(file) => file.layer(),
            Target::Document(doc) => doc.layer(),
        }
    }

    /// For the report and for the archive filename.
    pub fn label(self) -> &'static str {
        match self {
            Target::Loaded(file) => file.name(),
            Target::Document(doc) => doc.name(),
        }
    }

    pub fn stem(self) -> &'static str {
        match self {
            Target::Loaded(file) => file.stem(),
            Target::Document(doc) => doc.stem(),
        }
    }
}

pub fn archive_fact(
    layers: &Layers,
    target: Target,
    text: &str,
    now_ms: i64,
) -> Result<PathBuf> {
    let _guard: Lock = lock::acquire(&layers.lock_path(), "a memory archive")?;

    let needle = text.trim();
    if needle.is_empty() {
        bail!("refusing to archive an empty fact");
    }
    let path = target.path(layers);
    let existing = read_or_empty(&path)?;

    let mut kept = String::with_capacity(existing.len());
    let mut found: Option<String> = None;
    for line in existing.split_inclusive('\n') {
        if found.is_none() && matches_line(line, needle) {
            found = Some(line.trim().to_string());
            continue;
        }
        kept.push_str(line);
    }
    let Some(archived_line) = found else {
        bail!("{needle:?} is not in {}; nothing to archive", target.label());
    };

    // The archive follows the file it retires from: a persona identity line
    // belongs to that agent's archive, not to the shared one.
    let archive = layers
        .dir(target.layer())
        .join(ARCHIVE_DIR)
        .join(format!("{}-{}.md", target.stem(), iso_date(now_ms)));
    if let Some(parent) = archive.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create archive directory {}", parent.display()))?;
    }
    let body = fold(&read_or_empty(&archive)?, &[archived_line]);
    fs::write(&archive, body).with_context(|| format!("write {}", archive.display()))?;

    // Rewrite, never remove: a file that lost its last fact is empty, not gone.
    fs::write(&path, kept).with_context(|| format!("write {}", path.display()))?;
    Ok(archive)
}

/// One file mid-fold: what it holds now, and what this run added to it.
struct Plan {
    /// The file this plan writes. A path rather than an enum because the two
    /// layers live in different directories and the write is the same.
    path: PathBuf,
    /// Its ceiling, or `None` for an on-demand document.
    ///
    /// Nothing under `reference/` is loaded, so nothing there is capped: a
    /// document read on purpose costs nothing until it is read, which is the
    /// whole reason the split exists.
    budget: Option<usize>,
    /// For the report. `&'static str` because every name is a constant.
    label: &'static str,
    content: String,
    added: usize,
}

fn read_or_empty(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        // A missing file is an unwritten file, which every workspace starts
        // with. Anything else is a real failure and has to stop the write.
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// Append lines, keeping the file's final newline and never doubling a blank
/// line. The fold and the byte count in [`sync`] are this function, so they
/// cannot drift.
fn fold(existing: &str, lines: &[String]) -> String {
    let mut out = String::from(existing);
    for line in lines {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn holds_line(content: &str, line: &str) -> bool {
    content
        .lines()
        .any(|existing| matches_line(existing, line.trim()))
}

fn matches_line(line: &str, needle: &str) -> bool {
    let line = line.trim();
    line == needle || line.strip_prefix("- ") == Some(needle)
}

/// `YYYY-MM-DD` in UTC, for an archive filename.
///
/// Hand-rolled because the crate has no date library and this is the only place
/// that needs one. Howard Hinnant's `civil_from_days`, which is exact for any
/// timestamp a clock can produce, including dates before 1970.
pub(crate) fn iso_date(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::{apply_runtime_migrations, RUNTIME_SCHEMA_VERSION};

    /// 2025-10-09T08:53:20Z â€” a fixed clock so archive filenames are assertable.
    const NOW: i64 = 1_760_000_000_000;

    struct Fixture {
        dir: tempfile::TempDir,
        conn: Connection,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = Connection::open(dir.path().join("runtime.sqlite")).unwrap();
            apply_runtime_migrations(&conn).unwrap();
            Self { dir, conn }
        }

        fn workspace(&self) -> &Path {
            self.dir.path()
        }

        fn layers(&self) -> Layers {
            Layers::workspace_only(self.workspace())
        }

        fn sync(&self, end_turn: i64, facts: Vec<CandidateFact>) -> SyncReport {
            let request = SyncRequest {
                end_turn,
                facts,
                summary: None,
                now_ms: NOW,
            };
            sync(&self.conn, &self.layers(), request).unwrap()
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(memory_dir(self.workspace()).join(name)).unwrap_or_default()
        }

        fn body(&self, file: CoreFile) -> String {
            self.read(file.name())
        }

        /// One of the on-demand documents. Separate from `body` because it
        /// lives in a different directory and has no budget â€” a reader that
        /// confused the two would silently look in the wrong place.
        fn doc(&self, doc: Doc) -> String {
            fs::read_to_string(self.layers().workspace.join(REFERENCE_DIR).join(doc.name())).unwrap_or_default()
        }

        fn checkpoints(&self) -> Vec<(i64, i64)> {
            self.conn
                .prepare("SELECT start_turn, end_turn FROM memory_checkpoints ORDER BY id")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        }
    }

    /* â”€â”€ the watermark â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn a_first_checkpoint_starts_at_turn_one() {
        let fixture = Fixture::new();
        let report = fixture.sync(4, vec![CandidateFact::new("waiting on review").in_flight()]);
        assert_eq!(report.start_turn, 1);
        assert!(report.checkpoint.is_some());
        assert_eq!(fixture.checkpoints(), vec![(1, 4)]);
    }

    #[test]
    fn the_start_of_a_checkpoint_is_the_previous_end_plus_one() {
        let fixture = Fixture::new();
        fixture.sync(3, vec![CandidateFact::new("first").in_flight()]);
        fixture.sync(7, vec![CandidateFact::new("second").in_flight()]);
        // Adjacent, no hole: 1..=3 then 4..=7. The caller never named 4.
        assert_eq!(fixture.checkpoints(), vec![(1, 3), (4, 7)]);
        assert_eq!(next_start(&fixture.conn).unwrap(), 8);
        assert_eq!(watermark(&fixture.conn).unwrap(), Some(7));
    }

    #[test]
    fn an_empty_range_writes_no_checkpoint() {
        let fixture = Fixture::new();
        let report = fixture.sync(0, vec![CandidateFact::new("nothing yet").in_flight()]);
        assert_eq!(report.checkpoint, None);
        assert_eq!(report.written, 0);
        assert!(fixture.checkpoints().is_empty());
        assert_eq!(fixture.read("state.md"), "");

        fixture.sync(2, vec![CandidateFact::new("landed").in_flight()]);
        // end_turn below the derived start: the same refusal, on a non-empty db.
        let report = fixture.sync(1, vec![CandidateFact::new("late arrival").in_flight()]);
        assert_eq!(report.checkpoint, None);
        assert_eq!(fixture.checkpoints(), vec![(1, 2)]);
        assert!(!fixture.read("state.md").contains("late arrival"));
    }

    #[test]
    fn a_second_sync_over_the_same_range_processes_nothing() {
        let fixture = Fixture::new();
        fixture.sync(2, vec![CandidateFact::new("closed the ticket").in_flight()]);
        let before = fixture.body(CoreFile::State);

        let report = fixture.sync(2, vec![CandidateFact::new("a different fact").in_flight()]);
        assert_eq!(report.written, 0);
        assert_eq!(report.checkpoint, None);
        assert_eq!(fixture.body(CoreFile::State), before);
        assert_eq!(fixture.checkpoints(), vec![(1, 2)]);
    }

    /* â”€â”€ routing, one test per arm â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn a_committed_choice_about_the_agent_goes_to_identity() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("review for correctness before speed")
                .about_agent()
                .committed_on("2026-11-06")],
        );
        let body = fixture.body(CoreFile::Identity);
        assert!(body.contains("(committed 2026-11-06)"), "{body}");
        assert_eq!(fixture.body(CoreFile::State), "");
    }

    #[test]
    fn a_committed_choice_about_the_work_goes_to_decisions() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("use one SQLite file per profile")
                .committed_on("2026-11-06")],
        );
        assert_eq!(fixture.body(CoreFile::Identity), "");
        let body = fixture.doc(Doc::Decisions);
        assert!(body.contains("one SQLite file"), "{body}");
        assert!(body.contains("decided 2026-11-06"), "{body}");
        assert!(body.contains("status: active"), "{body}");
        // A decision outranks state on purpose: state churns, and a settled
        // choice written there would expire with the tasks around it.
        assert_eq!(fixture.body(CoreFile::State), "");
    }

    /// The precedence probe: this fact satisfies a document, the state arm and
    /// the pointer arm at once, and must land in exactly one place.
    #[test]
    fn a_document_outranks_state_and_references() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("ship the v21 migration before v22")
                .committed_on("2026-11-06")
                .in_flight()
                .pointer()],
        );
        assert!(fixture.doc(Doc::Decisions).contains("v21 migration"));
        assert_eq!(fixture.body(CoreFile::State), "");
        assert_eq!(fixture.body(CoreFile::References), "");
    }

    /// `about_agent` is what promotes a dated choice past decisions into
    /// identity, so the reverse direction has to be checked too.
    #[test]
    fn identity_outranks_a_document() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("review for correctness before speed")
                .committed_on("2026-11-06")
                .about_agent()],
        );
        assert!(fixture.body(CoreFile::Identity).contains("correctness before speed"));
        assert_eq!(fixture.doc(Doc::Decisions), "");
    }

    /// Each document carries the field set that makes its lines retirable
    /// later. Without a status, "we chose X" is a claim nobody can supersede.
    #[test]
    fn every_document_carries_its_own_fields() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![
                CandidateFact::new("use one SQLite file per profile")
                    .document(Doc::Decisions)
                    .committed_on("2026-11-01"),
                CandidateFact::new("the memory layout migration")
                    .document(Doc::Projects)
                    .committed_on("2026-11-02"),
                CandidateFact::new("answer in Chinese")
                    .document(Doc::Preferences)
                    .committed_on("2026-11-03"),
                CandidateFact::new("a second memory backend")
                    .document(Doc::Ideas)
                    .committed_on("2026-11-04"),
            ],
        );
        let decisions = fixture.doc(Doc::Decisions);
        assert!(decisions.contains("decided 2026-11-01, status: active"), "{decisions}");
        let projects = fixture.doc(Doc::Projects);
        assert!(projects.contains("status: active, started 2026-11-02"), "{projects}");
        let preferences = fixture.doc(Doc::Preferences);
        assert!(preferences.contains("observed 2026-11-03, applies to: all"), "{preferences}");
        let ideas = fixture.doc(Doc::Ideas);
        assert!(ideas.contains("status: raw, 2026-11-04"), "{ideas}");
        // Documents are not loaded, so nothing leaked into the standing files.
        for file in CoreFile::ALL {
            assert_eq!(fixture.body(file), "", "{} should be empty", file.name());
        }
    }

    /// The reason `reference/` exists: a long document costs nothing until a
    /// task reads it. If it were budgeted like a loaded file, folding three
    /// facts into it would be refused.
    #[test]
    fn a_reference_document_has_no_ceiling() {
        let fixture = Fixture::new();
        let facts: Vec<CandidateFact> = (0..400)
            .map(|index| {
                CandidateFact::new(format!("decision number {index} about the schema"))
                    .document(Doc::Decisions)
                    .committed_on("2026-11-06")
            })
            .collect();
        let report = fixture.sync(1, facts);
        assert!(report.overruns.is_empty(), "{:?}", report.overruns);
        assert!(report.checkpoint.is_some(), "the fold must commit");
        let body = fixture.doc(Doc::Decisions);
        assert!(body.len() > 6 * 1024, "{} bytes", body.len());
        assert!(
            body.len() > crate::memory_files::CORE_MEMORY_TOTAL_BUDGET,
            "{} bytes",
            body.len()
        );
    }

    #[test]
    fn something_in_flight_goes_to_state() {
        let fixture = Fixture::new();
        fixture.sync(1, vec![CandidateFact::new("migration v21 is half applied").in_flight()]);
        assert!(fixture.body(CoreFile::State).contains("half applied"));
        assert_eq!(fixture.body(CoreFile::References), "");
    }

    #[test]
    fn a_pointer_goes_to_references_and_carries_no_value() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("OPENAI_API_KEY lives in the profile env").pointer()],
        );
        let body = fixture.body(CoreFile::References);
        assert!(body.contains("OPENAI_API_KEY"), "{body}");
        assert_eq!(fixture.body(CoreFile::State), "");
        assert_eq!(fixture.body(CoreFile::Identity), "");
    }

    #[test]
    fn a_searchable_fact_goes_to_the_index_and_not_the_files() {
        let fixture = Fixture::new();
        let report = fixture.sync(
            1,
            vec![
                CandidateFact::new("the 2019 incident was caused by a stale index").searchable(),
                CandidateFact::new("still wiring the handler").in_flight(),
            ],
        );
        assert_eq!(report.index_only, vec![0]);
        assert_eq!(report.written, 1);
        let all = format!(
            "{}{}{}",
            fixture.body(CoreFile::Identity),
            fixture.body(CoreFile::State),
            fixture.body(CoreFile::References)
        );
        assert!(!all.contains("2019 incident"), "{all}");
    }

    #[test]
    fn an_unclassifiable_fact_falls_back_to_state() {
        let fixture = Fixture::new();
        fixture.sync(1, vec![CandidateFact::new("something odd happened")]);
        assert!(fixture.body(CoreFile::State).contains("something odd happened"));
    }

    /* â”€â”€ precedence between arms â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn identity_beats_state_when_a_fact_is_both() {
        let fixture = Fixture::new();
        let fact = CandidateFact::new("keep replies terse")
            .about_agent()
            .committed_on("2026-11-06")
            .in_flight();
        fixture.sync(1, vec![fact]);
        assert!(fixture.body(CoreFile::Identity).contains("keep replies terse"));
        assert_eq!(fixture.body(CoreFile::State), "");
    }

    #[test]
    fn identity_goes_to_the_persona_layer_and_decisions_to_the_workspace() {
        let fixture = Fixture::new();
        let persona = fixture.workspace().join(".opencot/agents/agent.reviewer/memory");
        let layers = Layers::with_persona(fixture.workspace(), persona.clone());

        let request = SyncRequest {
            end_turn: 1,
            facts: vec![
                CandidateFact::new("I review migrations before anything else")
                    .about_agent()
                    .committed_on("2026-11-06"),
                CandidateFact::new("We chose WAL for the runtime database")
                    .document(Doc::Decisions),
            ],
            summary: None,
            now_ms: NOW,
        };
        let report = sync(&fixture.conn, &layers, request).unwrap();
        assert_eq!(report.written, 2, "{report:?}");

        // The trait is this agent's: it lands in its own directory, and the
        // workspace copy must not exist — two agents in one repository must not
        // share a self-description.
        let identity = fs::read_to_string(persona.join(IDENTITY)).unwrap();
        assert!(identity.contains("I review migrations"), "{identity}");
        assert!(!memory_dir(fixture.workspace()).join(IDENTITY).exists());

        // A settled choice is a project fact: every agent in this repository is
        // supposed to read it.
        let decisions = fs::read_to_string(layers.workspace.join(REFERENCE_DIR).join(DECISIONS)).unwrap();
        assert!(decisions.contains("We chose WAL"), "{decisions}");
        assert!(!persona.join(REFERENCE_DIR).exists());
    }

    #[test]
    fn a_session_without_a_persona_layer_writes_everything_to_the_workspace() {
        // The backward-compatible arm: a profile that predates agents keeps
        // working with exactly the paths it had.
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("keep replies terse")
                .about_agent()
                .committed_on("2026-11-06")],
        );
        assert!(fixture.body(CoreFile::Identity).contains("keep replies terse"));
        assert!(memory_dir(fixture.workspace()).join(IDENTITY).exists());
    }

    #[test]
    fn state_beats_references_when_a_fact_is_both() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![CandidateFact::new("editing the config at ~/.opencot/config.json")
                .in_flight()
                .pointer()],
        );
        assert!(fixture.body(CoreFile::State).contains("config.json"));
        assert_eq!(fixture.body(CoreFile::References), "");
    }

    /* â”€â”€ the single-writer guard â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn a_second_sync_is_refused_while_one_is_in_flight() {
        let fixture = Fixture::new();
        let held = lock::acquire(&sync_lock_path(fixture.workspace()), "a memory sync").unwrap();

        let error = sync(
            &fixture.conn,
            &fixture.layers(),
            SyncRequest {
                end_turn: 1,
                facts: vec![CandidateFact::new("should not land").in_flight()],
                summary: None,
                now_ms: NOW,
            },
        )
        .unwrap_err();
        assert!(format!("{error}").contains("already running"), "{error}");
        assert_eq!(fixture.body(CoreFile::State), "");

        drop(held);
        fixture.sync(1, vec![CandidateFact::new("now it lands").in_flight()]);
        assert!(fixture.body(CoreFile::State).contains("now it lands"));
    }

    #[test]
    fn the_guard_is_released_after_a_failure_and_after_success() {
        let fixture = Fixture::new();
        let directory = memory_dir(fixture.workspace());
        fs::create_dir_all(directory.join("state.md")).unwrap();

        // Read fails: a directory cannot be read as a file, and writing over
        // what we could not read is the one thing a merge must not do.
        let error = sync(
            &fixture.conn,
            &fixture.layers(),
            SyncRequest {
                end_turn: 1,
                facts: vec![CandidateFact::new("doomed").in_flight()],
                summary: None,
                now_ms: NOW,
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("state.md"), "{error:#}");
        assert!(
            !sync_lock_path(fixture.workspace()).exists(),
            "the guard has to be gone after a failed run"
        );

        fs::remove_dir(directory.join("state.md")).unwrap();
        fixture.sync(1, vec![CandidateFact::new("fine now").in_flight()]);
        assert!(fixture.body(CoreFile::State).contains("fine now"));
        assert!(
            !sync_lock_path(fixture.workspace()).exists(),
            "the guard has to be gone after a successful run"
        );
    }

    /* â”€â”€ budgets â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn a_fact_that_would_overrun_a_file_is_reported_and_not_written() {
        let fixture = Fixture::new();
        let directory = memory_dir(fixture.workspace());
        fs::create_dir_all(&directory).unwrap();
        let full = "x".repeat(STATE_BUDGET - 2);
        fs::write(directory.join("state.md"), &full).unwrap();

        let report = fixture.sync(
            1,
            vec![CandidateFact::new("this does not fit at all").in_flight()],
        );

        assert_eq!(report.written, 0);
        assert_eq!(report.checkpoint, None, "an unwritten fact must stay retryable");
        assert_eq!(report.overruns.len(), 1, "{report:?}");
        let overrun = &report.overruns[0];
        assert_eq!(overrun.file, "state.md");
        assert_eq!(overrun.budget, STATE_BUDGET);
        assert!(overrun.by > 0);
        assert_eq!(overrun.prospective, overrun.budget + overrun.by);
        // Nothing written, nothing truncated: the file is exactly as it was.
        assert_eq!(fixture.body(CoreFile::State), full);
        assert!(fixture.checkpoints().is_empty());
    }

    #[test]
    fn a_duplicate_line_is_not_appended_twice() {
        let fixture = Fixture::new();
        fixture.sync(1, vec![CandidateFact::new("same fact").in_flight()]);
        let report = fixture.sync(2, vec![CandidateFact::new("same fact").in_flight()]);
        assert_eq!(report.written, 0);
        assert_eq!(report.duplicates, 1);
        assert_eq!(fixture.body(CoreFile::State).matches("same fact").count(), 1);
    }

    /* â”€â”€ archive instead of delete â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn an_archived_fact_moves_out_of_the_file_and_is_kept() {
        let fixture = Fixture::new();
        fixture.sync(
            1,
            vec![
                CandidateFact::new("old item to retire").in_flight(),
                CandidateFact::new("still current").in_flight(),
            ],
        );
        let before = fixture.body(CoreFile::State);
        assert!(before.contains("old item to retire"));

        let archive = archive_fact(
            &fixture.layers(),
            Target::Loaded(CoreFile::State),
            "- old item to retire",
            NOW,
        )
        .unwrap();

        assert_eq!(archive.file_name().unwrap(), "state-2025-10-09.md");
        let kept = fixture.body(CoreFile::State);
        assert!(!kept.contains("old item to retire"), "{kept}");
        assert!(kept.contains("still current"), "the other fact must survive");
        // Moved, not deleted: the fact is on disk, one directory over.
        let archived = fs::read_to_string(&archive).unwrap();
        assert!(archived.contains("old item to retire"), "{archived}");
        assert!(archive.exists());
    }

    #[test]
    fn archiving_a_fact_that_is_not_there_refuses() {
        let fixture = Fixture::new();
        fixture.sync(1, vec![CandidateFact::new("present").in_flight()]);
        let error = archive_fact(&fixture.layers(), Target::Loaded(CoreFile::State), "- absent", NOW).unwrap_err();
        assert!(format!("{error}").contains("nothing to archive"), "{error}");
        assert!(fixture.body(CoreFile::State).contains("present"));
    }

    /* â”€â”€ the migration and the filename helper â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€ */

    #[test]
    fn the_v21_migration_adds_the_checkpoint_table() {
        // The ledger keeps moving; what this pins is that the table exists and
        // the schema is at least the version that introduced it.
        assert!(RUNTIME_SCHEMA_VERSION >= 21);
        let fixture = Fixture::new();
        let columns: Vec<String> = fixture
            .conn
            .prepare("PRAGMA table_info(memory_checkpoints)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            columns,
            vec!["id", "summary", "start_turn", "end_turn", "created_at"]
        );
        // Additive: re-running the migration must not disturb a checkpoint.
        fixture.sync(2, vec![CandidateFact::new("kept").in_flight()]);
        apply_runtime_migrations(&fixture.conn).unwrap();
        assert_eq!(fixture.checkpoints(), vec![(1, 2)]);
    }

    #[test]
    fn the_archive_date_is_utc_and_has_no_clock_component() {
        assert_eq!(iso_date(0), "1970-01-01");
        assert_eq!(iso_date(86_400_000), "1970-01-02");
        assert_eq!(iso_date(NOW), "2025-10-09");
        // A timestamp before the epoch still lands on a real date.
        assert_eq!(iso_date(-86_400_000), "1969-12-31");
    }

    #[test]
    fn a_fact_with_no_text_writes_nothing() {
        let fixture = Fixture::new();
        let report = fixture.sync(1, vec![CandidateFact::new("   ")]);
        assert_eq!(report.written, 0);
        assert_eq!(
            fixture.body(CoreFile::State),
            "",
            "an empty bullet is noise, not a fact"
        );
    }
}
