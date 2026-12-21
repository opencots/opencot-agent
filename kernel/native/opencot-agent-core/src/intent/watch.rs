// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Filesystem watcher for intent contributions.
//!
//! [`IntentWatcher::run`] polls every intent root on a fixed interval
//! (default 500 ms) and compares each sub-directory's `(mtime, meta
//! content hash)` snapshot against the previous tick. The watcher
//! intentionally does **not** depend on `notify` / inotify — it uses
//! `tokio::time::interval` so we keep a single async runtime primitive
//! and stay platform-portable.
//!
//! Each detected change becomes an [`IntentChange`], passed through
//! [`IntentBootstrap::reload`]. The resulting [`BootstrapReport`] is
//! delivered to `on_report` so the host can re-project descriptors onto
//! the L1 `RegistryService`.
//!
//! The watcher terminates when `cancel` fires; the loop uses
//! `tokio::select!` so cancellation is prompt even mid-poll.

use crate::intent::bootstrap::{BootstrapReport, IntentBootstrap, IntentChange};
use crate::intent::registry::IntentRegistry;
use crate::intent::scanner::{IntentRoots, IntentScope};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const POLL_INTERVAL_MS: u64 = 500;

/// Watcher handle. Stateless: construct one per host.
#[derive(Debug, Default, Clone, Copy)]
pub struct IntentWatcher;

impl IntentWatcher {
    pub fn new() -> Self {
        Self
    }

    /// Drive the watch loop until `cancel` fires. The loop ticks every
    /// [`POLL_INTERVAL_MS`] and emits a [`BootstrapReport`] whenever
    /// any root produced changes.
    pub async fn run(
        roots: IntentRoots,
        registry: Arc<IntentRegistry>,
        cancel: CancellationToken,
        on_report: impl Fn(BootstrapReport) + Send + 'static,
    ) {
        let mut interval = tokio::time::interval(Duration::from_millis(POLL_INTERVAL_MS));
        // The first tick fires immediately; skip it so we don't
        // double-report the initial bootstrap.
        interval.tick().await;

        let mut snapshot = RootSnapshot::capture(&roots);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = interval.tick() => {
                    let next = RootSnapshot::capture(&roots);
                    let changes = diff(&snapshot, &next);
                    if changes.is_empty() {
                        snapshot = next;
                        continue;
                    }
                    let mut combined = BootstrapReport::default();
                    for change in changes {
                        match IntentBootstrap::reload(&registry, change).await {
                            Ok(report) => merge_report(&mut combined, report),
                            Err(error) => combined
                                .warnings
                                .push(format!("watch reload error: {error}")),
                        }
                    }
                    snapshot = next;
                    on_report(combined);
                }
            }
        }
    }
}

/// Snapshot of every watched root's sub-directories. The watcher
/// compares snapshots between ticks to decide which `IntentChange`s to
/// emit.
#[derive(Debug, Default, Clone)]
struct RootSnapshot {
    /// `(scope, dir_path, fingerprint)` triples for every sub-dir the
    /// watcher can see across all roots.
    entries: Vec<EntrySnapshot>,
}

#[derive(Debug, Clone)]
struct EntrySnapshot {
    scope: IntentScope,
    path: PathBuf,
    /// Intent id parsed from `meta.json` (`"id"` field). `None` when the
    /// meta file is missing or unreadable — in that case the watcher
    /// falls back to the directory name when emitting `Remove`, accepting
    /// that a rename may misfire.
    id: Option<String>,
    fingerprint: EntryFingerprint,
}

/// Cheap, deterministic fingerprint per sub-directory: the directory's
/// own mtime plus a hash of the meta.json / system-prompt.md contents.
/// Hashing only the two files we actually read keeps the comparison
/// O(read-cost) per tick instead of O(dir-listing-cost).
#[derive(Debug, Clone, PartialEq, Eq)]
struct EntryFingerprint {
    mtime_ms: i64,
    meta_hash: u64,
    prompt_hash: u64,
}

impl EntryFingerprint {
    fn capture(dir: &Path) -> Self {
        let meta_path = dir.join("meta.json");
        let prompt_path = dir.join("system-prompt.md");
        let meta_hash = file_hash(&meta_path);
        let prompt_hash = file_hash(&prompt_path);
        let mtime_ms = dir_mtime_ms(dir);
        Self {
            mtime_ms,
            meta_hash,
            prompt_hash,
        }
    }
}

impl RootSnapshot {
    fn capture(roots: &IntentRoots) -> Self {
        let mut entries = Vec::new();
        if let Some(root) = roots.workspace.as_ref() {
            collect(root, IntentScope::Workspace, &mut entries);
        }
        if let Some(root) = roots.user.as_ref() {
            collect(root, IntentScope::User, &mut entries);
        }
        for (label, root) in &roots.extra {
            let scope = match label.split_once(':') {
                Some(("skill", rest)) => IntentScope::Skill(rest.to_string()),
                Some(("expert", rest)) => IntentScope::Expert(rest.to_string()),
                _ => IntentScope::Configured(label.clone()),
            };
            collect(root, scope, &mut entries);
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Self { entries }
    }
}

fn collect(root: &Path, scope: IntentScope, out: &mut Vec<EntrySnapshot>) {
    if !root.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        out.push(EntrySnapshot {
            scope: scope.clone(),
            path: path.clone(),
            id: read_meta_id(&path),
            fingerprint: EntryFingerprint::capture(&path),
        });
    }
}

fn diff(prev: &RootSnapshot, next: &RootSnapshot) -> Vec<IntentChange> {
    use std::collections::HashMap;
    let mut prev_map: HashMap<&Path, &EntrySnapshot> =
        prev.entries.iter().map(|e| (e.path.as_path(), e)).collect();
    let mut changes = Vec::new();

    for next_entry in &next.entries {
        match prev_map.remove(next_entry.path.as_path()) {
            Some(prev_entry) if prev_entry.fingerprint != next_entry.fingerprint => {
                changes.push(IntentChange::Upsert {
                    scope: next_entry.scope.clone(),
                    dir: next_entry.path.clone(),
                });
            }
            None => {
                changes.push(IntentChange::Upsert {
                    scope: next_entry.scope.clone(),
                    dir: next_entry.path.clone(),
                });
            }
            _ => {}
        }
    }

    // Anything remaining in `prev_map` is gone from `next` — emit
    // `Remove { id }` so the registry drops its contribution. The id
    // comes from the previous tick's snapshot (parsed from meta at the
    // time we last saw the directory). When the previous snapshot
    // couldn't read meta, fall back to the directory name — this may
    // misfire on rename, but a sub-directory whose meta is unreadable
    // is already broken so a stale entry is no worse than a stale one.
    for prev_entry in prev_map.values() {
        let id = match prev_entry.id.as_deref() {
            Some(id) => id.to_owned(),
            None => prev_entry
                .path
                .file_name()
                .map(|os| os.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        if id.is_empty() {
            // No id available at all — skip rather than emit a Remove
            // that targets the empty string. The L1 projection still
            // gets cleaned by `registry.descriptors()` re-projection on
            // the next bootstrap-style pass; we just won't actively
            // unregister this round.
            continue;
        }
        let source = match &prev_entry.scope {
            IntentScope::Workspace | IntentScope::User | IntentScope::Configured(_) => {
                opencot_protocol::intents::IntentSource::Filesystem
            }
            IntentScope::Skill(_) => opencot_protocol::intents::IntentSource::Skill,
            IntentScope::Expert(_) => opencot_protocol::intents::IntentSource::Expert,
        };
        changes.push(IntentChange::Remove {
            id,
            scope: prev_entry.scope.clone(),
            source,
            origin: prev_entry.path.clone(),
            generation: 1,
        });
    }

    changes
}

fn merge_report(combined: &mut BootstrapReport, report: BootstrapReport) {
    combined.registered.extend(report.registered);
    combined.skipped.extend(report.skipped);
    combined.warnings.extend(report.warnings);
}

/// Best-effort reader for the `"id"` field in `meta.json`. Returns
/// `None` when the file is missing, unreadable, malformed JSON, or
/// lacks the `id` key. We deliberately do NOT use
/// [`crate::intent::schema::normalize_intent_dir`] here — the watcher
/// already fingerprints the directory's files separately and only
/// needs the id, so a light parse keeps the per-tick cost down.
fn read_meta_id(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join("meta.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned())
}

/// Hash a file's contents with a non-cryptographic hasher. Missing
/// files hash to 0; this matters because a freshly created sub-dir
/// without `meta.json` must produce a different fingerprint from the
/// pre-creation state (path-absent vs path-with-files).
fn file_hash(path: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;
    let Ok(bytes) = std::fs::read(path) else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    hasher.write_u8(1);
    hasher.write(&bytes);
    hasher.finish()
}

/// Best-effort directory mtime in milliseconds since the unix epoch.
/// Returns 0 when the stat call fails (the fingerprint still differs
/// from the missing-path case via the meta/prompt hashes).
fn dir_mtime_ms(dir: &Path) -> i64 {
    let Ok(meta) = std::fs::metadata(dir) else {
        return 0;
    };
    let Ok(modified) = meta.modified() else {
        return 0;
    };
    let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) else {
        return 0;
    };
    duration.as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::filesystem::FileSystemIntent;
    use serde_json::json;
    use std::sync::Mutex;
    use tempfile::tempdir;

    fn write_intent(dir: &Path, id: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            serde_json::to_string(&json!({"id": id})).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("system-prompt.md"), "prompt\n").unwrap();
    }

    #[tokio::test]
    async fn run_emits_report_on_meta_change_and_terminates_on_cancel() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let intent_dir = ws.join("hello");
        write_intent(&intent_dir, "hello");
        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };

        let registry = Arc::new(IntentRegistry::new());
        let cancel = CancellationToken::new();
        let reports: Arc<Mutex<Vec<BootstrapReport>>> = Arc::new(Mutex::new(Vec::new()));

        let cancel_for_task = cancel.clone();
        let reports_clone = reports.clone();
        let registry_clone = registry.clone();
        let roots_clone = roots.clone();
        let watcher_task = tokio::spawn(async move {
            IntentWatcher::run(
                roots_clone,
                registry_clone,
                cancel_for_task,
                move |report| {
                    reports_clone.lock().unwrap().push(report);
                },
            )
            .await;
        });

        // Sleep > one tick interval so the watcher reaches its second
        // tick — the first tick is dropped on purpose (see `run`).
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS + 200)).await;

        // Mutate the meta file; the watcher should pick it up on the
        // next tick and emit a report.
        std::fs::write(
            intent_dir.join("meta.json"),
            serde_json::to_string(&json!({"id": "hello", "loopKind": "agent"})).unwrap(),
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS * 4)).await;

        cancel.cancel();
        watcher_task.await.unwrap();

        let reports = reports.lock().unwrap().clone();
        assert!(
            !reports.is_empty(),
            "watcher must have emitted at least one report after the meta change"
        );
        let merged: Vec<String> = reports
            .iter()
            .flat_map(|r| r.registered.iter().cloned())
            .collect();
        assert!(
            merged.contains(&"hello".to_string()),
            "expected `hello` in registered list, got {merged:?}"
        );
        assert!(registry.resolve("hello").is_some());
    }

    #[tokio::test]
    async fn run_is_quiet_when_nothing_changes() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let intent_dir = ws.join("static");
        write_intent(&intent_dir, "static");
        let roots = IntentRoots {
            workspace: Some(ws),
            user: None,
            extra: Vec::new(),
        };
        let registry = Arc::new(IntentRegistry::new());
        let cancel = CancellationToken::new();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let cancel_for_task = cancel.clone();
        let reports_clone = reports.clone();
        let registry_clone = registry.clone();
        let task = tokio::spawn(async move {
            IntentWatcher::run(roots, registry_clone, cancel_for_task, move |r| {
                reports_clone.lock().unwrap().push(r);
            })
            .await;
        });
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS * 6)).await;
        cancel.cancel();
        task.await.unwrap();
        assert!(
            reports.lock().unwrap().is_empty(),
            "watcher must not emit reports when nothing changed"
        );
    }

    #[test]
    fn file_hash_distinguishes_missing_from_empty() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("does-not-exist");
        assert_eq!(file_hash(&path), 0);
        std::fs::write(&path, b"abc").unwrap();
        assert_ne!(file_hash(&path), 0);
    }

    #[test]
    fn fingerprint_changes_when_meta_changes() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("intent");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            serde_json::to_string(&json!({"id": "x"})).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("system-prompt.md"), "p\n").unwrap();
        let a = EntryFingerprint::capture(&dir);
        std::fs::write(
            dir.join("meta.json"),
            serde_json::to_string(&json!({"id": "x", "loopKind": "agent"})).unwrap(),
        )
        .unwrap();
        let b = EntryFingerprint::capture(&dir);
        assert_ne!(a, b);
    }

    #[test]
    fn diff_emits_upsert_for_new_and_changed() {
        let tmp = tempdir().unwrap();
        let prev_dir = tmp.path().join("old");
        std::fs::create_dir(&prev_dir).unwrap();
        std::fs::write(prev_dir.join("meta.json"), r#"{"id":"old"}"#).unwrap();
        let prev = RootSnapshot {
            entries: vec![EntrySnapshot {
                scope: IntentScope::Workspace,
                path: prev_dir.clone(),
                id: read_meta_id(&prev_dir),
                fingerprint: EntryFingerprint::capture(&prev_dir),
            }],
        };
        let new_dir = tmp.path().join("new");
        std::fs::create_dir(&new_dir).unwrap();
        std::fs::write(new_dir.join("meta.json"), r#"{"id":"new"}"#).unwrap();
        let next = RootSnapshot {
            entries: vec![EntrySnapshot {
                scope: IntentScope::Workspace,
                path: new_dir.clone(),
                id: read_meta_id(&new_dir),
                fingerprint: EntryFingerprint::capture(&new_dir),
            }],
        };
        let changes = diff(&prev, &next);
        assert_eq!(changes.len(), 2);
        // The vanished `old` dir must surface as Remove { id } — that's
        // the bug Task 3 review flagged and this fix addresses.
        assert!(changes
            .iter()
            .any(|c| matches!(c, IntentChange::Remove { id, scope: IntentScope::Workspace, .. } if id == "old")));
    }

    #[test]
    fn file_system_intent_load_after_watcher_is_idempotent() {
        // Sanity: the watcher's reload path goes through
        // normalize_intent_dir / FileSystemIntent::load_from_dir. Make
        // sure we can round-trip a watcher-emitted Upsert through
        // bootstrap.reload without altering the registry beyond the
        // change itself.
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("a");
        write_intent(&dir, "a");
        let registry = IntentRegistry::new();
        let report = futures_executor_block_on(async {
            IntentBootstrap::reload(
                &registry,
                IntentChange::Upsert {
                    scope: IntentScope::Workspace,
                    dir: dir.clone(),
                },
            )
            .await
        });
        assert!(report.is_ok());
        assert!(registry.resolve("a").is_some());
        let intent = FileSystemIntent::load_from_dir(&dir).unwrap();
        assert_eq!(intent.id, "a");
    }

    fn futures_executor_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// Reproduces the Task 3 review finding: when a watched sub-directory
    /// disappears, the watcher must emit `IntentChange::Remove { id }`
    /// (so `registry.unregister` runs) rather than `Upsert` against the
    /// missing path (which only records a warning).
    #[tokio::test]
    async fn run_emits_remove_when_subdirectory_disappears() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let intent_dir = ws.join("doomed");
        write_intent(&intent_dir, "doomed");
        let roots = IntentRoots {
            workspace: Some(ws.clone()),
            user: None,
            extra: Vec::new(),
        };

        let registry = Arc::new(IntentRegistry::new());
        let cancel = CancellationToken::new();
        let reports: Arc<Mutex<Vec<BootstrapReport>>> = Arc::new(Mutex::new(Vec::new()));

        let cancel_for_task = cancel.clone();
        let reports_clone = reports.clone();
        let registry_clone = registry.clone();
        let roots_clone = roots.clone();
        let watcher_task = tokio::spawn(async move {
            IntentWatcher::run(roots_clone, registry_clone, cancel_for_task, move |r| {
                reports_clone.lock().unwrap().push(r);
            })
            .await;
        });

        // Yield so the watcher captures its initial `prev` snapshot
        // (which must still see `doomed`) before we mutate the tree.
        // `IntentBootstrap::reload` is effectively synchronous (only
        // async-by-signature) so it would never yield to the spawned
        // task on a `current_thread` runtime — without this explicit
        // yield the test's mutation races ahead of the watcher's first
        // poll and the diff has nothing to compare against.
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        // First tick: discover `doomed` and register it. The watcher
        // skips its very first interval tick (see `IntentWatcher::run`),
        // then on the next tick it compares the snapshot taken *after*
        // `run` started against the initial `snapshot` and sees no
        // change — so we must prime the registry ourselves. Easiest:
        // call `IntentBootstrap::reload` directly with the Upsert.
        // (Mirrors what the watcher's diff would emit on the *next*
        // tick after meta-content change.)
        IntentBootstrap::reload(
            &registry,
            IntentChange::Upsert {
                scope: IntentScope::Workspace,
                dir: intent_dir.clone(),
            },
        )
        .await
        .unwrap();
        assert!(
            registry.resolve("doomed").is_some(),
            "precondition: registry must hold `doomed` before deletion"
        );

        // Drop the sub-directory entirely.
        std::fs::remove_dir_all(&intent_dir).unwrap();

        // Sleep enough ticks so the watcher observes the disappearance
        // and emits a Remove.
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS * 6)).await;
        cancel.cancel();
        watcher_task.await.unwrap();

        // Core assertion: the registry no longer exposes `doomed`.
        assert!(
            registry.resolve("doomed").is_none(),
            "registry must drop `doomed` after the watcher sees the dir go away"
        );

        // And the watcher must have reported a Remove event for it.
        let reports = reports.lock().unwrap();
        let removed: Vec<&str> = reports
            .iter()
            .flat_map(|r| r.registered.iter().map(|s| s.as_str()))
            .collect();
        assert!(
            removed.contains(&"doomed"),
            "expected `doomed` in watcher reports after deletion, got {removed:?}"
        );
    }

    /// Defensive: `reload(Remove { id })` for an unknown id must be a
    /// quiet no-op. The watcher can emit Remove for ids it never saw
    /// registered (e.g. legacy state) and must not crash the loop.
    #[tokio::test]
    async fn reload_remove_unknown_id_is_a_noop() {
        let registry = Arc::new(IntentRegistry::new());
        let report = IntentBootstrap::reload(
            &registry,
            IntentChange::Remove {
                id: "ghost".to_string(),
                scope: IntentScope::Workspace,
                source: opencot_protocol::intents::IntentSource::Filesystem,
                origin: std::path::PathBuf::from("ghost"),
                generation: 1,
            },
        )
        .await
        .expect("Remove of unknown id must return Ok");
        assert!(report.registered.is_empty());
        assert!(report.warnings.is_empty());
        assert!(registry.resolve("ghost").is_none());
    }
}
