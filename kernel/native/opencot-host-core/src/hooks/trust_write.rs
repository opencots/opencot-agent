// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Writing the trust record: the only place a confirmation is created or removed.
//!
//! [`super::trust`] answers "is this confirmed?". This module answers "record it",
//! which is the half that makes the read path useful: without a writer, every
//! repository layer stays `untrusted` forever and the gate is indistinguishable
//! from "hooks do not work".
//!
//! ## The hash is computed here, never taken from the caller
//!
//! [`confirm`] reads the layer's `hooks.json` itself and hashes those bytes. An
//! RPC that accepted a caller-supplied hash would only prove the caller knows a
//! hash — it could name content it never read, or content that is not the file
//! the host will execute. Hashing the bytes the host is about to run is the whole
//! point of the record; a hash from outside is a rubber stamp with extra steps.
//!
//! For the same reason a confirmation is refused when there is nothing to hash:
//! a missing file, an unreadable file, or a file that does not parse. Confirming
//! bytes nobody can run would leave a record whose only effect is to make a
//! later, *different* file look pre-approved for the same target.
//!
//! ## A broken trust file is reported, not repaired
//!
//! If `<home>/trust/workspaces.json` exists but does not parse, [`confirm`] and
//! [`revoke`] both fail with `trust_invalid` and leave the file untouched.
//! Rewriting it would be the convenient choice and the wrong one: the file holds
//! every workspace's confirmation on this machine, the loader deliberately
//! ignores rows it cannot read, and "repair" therefore means *silently deleting
//! confirmations the user never saw* — from a file that may be corrupt because
//! something else is writing it. Reporting the path and asking for a fix keeps
//! the failure visible and loses nothing. `hooks.list` keeps reporting the
//! gated layers as `untrusted` throughout, so the failure is closed, not open.
//!
//! ## One record per `(root, target)`
//!
//! Re-confirming replaces the row instead of appending: two rows for the same
//! key with different hashes is a store where "confirmed" depends on iteration
//! order. Rows for *other* keys are carried over verbatim — including rows this
//! version cannot interpret — because a writer that drops what it does not
//! understand is how someone else's confirmation disappears.
//!
//! ## Writes are atomic
//!
//! `tmp` in the same directory, then `rename`. A half-written trust file would
//! turn every confirmed layer on the machine into "untrusted" until somebody
//! noticed, which is exactly the failure mode a crash during a write used to
//! have before this was a tmp+rename.

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{file, trust};

/// A refused trust write, with the code the RPC layer reports.
#[derive(Debug)]
pub struct TrustWriteError {
    /// `unsupported_target`, `no_home`, `hooks_not_found`, `hooks_unreadable`,
    /// `hooks_invalid`, `trust_unreadable`, `trust_invalid`, `trust_write_failed`.
    pub code: &'static str,
    pub message: String,
}

impl TrustWriteError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// A validated trust target and the layer file it names.
pub struct Target {
    /// The store key: `"workspace"` or `"agent:<dir>"`. Matches what
    /// [`super::list`] compares against, so a record written here is the one the
    /// read path looks for.
    pub key: String,
    /// `<workspaceRoot>/.opencot/hooks.json`
    /// or `<workspaceRoot>/.opencot/agents/<dir>/hooks.json`.
    pub path: PathBuf,
}

/// What [`confirm`] recorded.
#[derive(Debug)]
pub struct Confirmation {
    /// The workspace root as spelled by the caller (for the report).
    pub workspace_root: String,
    pub target: String,
    pub content_hash: String,
    pub confirmed_at_ms: u64,
    /// How many hook declarations the confirmed file holds.
    pub hook_count: usize,
    /// Rows in the store after the write.
    pub confirmations: usize,
}

/// What [`revoke`] did.
#[derive(Debug)]
pub struct Revocation {
    pub workspace_root: String,
    pub target: String,
    /// `false` when there was no such record — a success, not an error.
    pub removed: bool,
    /// Rows in the store after the (possibly skipped) write.
    pub confirmations: usize,
}

/// Validate a `target` string and point it at a layer file.
///
/// The accepted spellings are exactly the two the read path can produce. The
/// agent directory is checked for separators and `..`: it arrives over RPC and
/// is joined onto a path, so `agent:../../secrets` would otherwise let a caller
/// confirm (or revoke) a file outside the workspace.
pub fn resolve_target(workspace_root: &Path, target: &str) -> Result<Target, TrustWriteError> {
    let target = target.trim();
    if target == "workspace" {
        return Ok(Target {
            key: "workspace".to_owned(),
            path: workspace_root
                .join(file::WORKSPACE_HOOKS_DIR)
                .join(file::HOOKS_FILE),
        });
    }
    let Some(dir) = target.strip_prefix("agent:") else {
        return Err(TrustWriteError::new(
            "unsupported_target",
            format!(
                "unsupported trust target `{target}`: use `workspace` or `agent:<dir>` \
                 (the user layer is never gated and needs no confirmation)"
            ),
        ));
    };
    let dir = dir.trim();
    if dir.is_empty() || dir == "." || dir == ".." || dir.contains(['/', '\\', ':', '"']) {
        return Err(TrustWriteError::new(
            "unsupported_target",
            format!("`{target}` does not name an agent directory inside this workspace"),
        ));
    }
    Ok(Target {
        key: format!("agent:{dir}"),
        path: workspace_root
            .join(file::AGENTS_DIR)
            .join(dir)
            .join(file::HOOKS_FILE),
    })
}

/// Record a confirmation for `target`, bound to the bytes currently on disk.
pub fn confirm(
    home: &Path,
    workspace_root: &Path,
    target: &str,
) -> Result<Confirmation, TrustWriteError> {
    let target = resolve_target(workspace_root, target)?;

    // The host hashes the bytes it read — see the module docs.
    let (content_hash, hook_count) = match file::read(&target.path) {
        file::HookFile::Read { hash, entries, .. } => (hash, entries.len()),
        file::HookFile::Missing => {
            return Err(TrustWriteError::new(
                "hooks_not_found",
                format!(
                    "no hooks.json at {} — there is nothing to confirm",
                    target.path.display()
                ),
            ))
        }
        file::HookFile::Unreadable { message } => {
            return Err(TrustWriteError::new(
                "hooks_unreadable",
                format!(
                    "cannot read {} — nothing to confirm: {message}",
                    target.path.display()
                ),
            ))
        }
        file::HookFile::Invalid { message, .. } => {
            return Err(TrustWriteError::new(
                "hooks_invalid",
                format!(
                    "{} does not parse, so confirming it would approve content that cannot run: \
                     {message}",
                    target.path.display()
                ),
            ))
        }
    };

    let store_path = trust::trust_path(home);
    let mut rows = load_rows(&store_path)?;
    let root_key = trust::normalize_workspace_root(workspace_root);
    // Replace, don't append: one row per (root, target). See the module docs.
    rows.retain(|row| !same_key(row, &root_key, &target.key));

    let confirmed_at_ms = now_ms();
    rows.push(json!({
        "workspaceRoot": workspace_root.display().to_string(),
        "target": target.key,
        "contentHash": content_hash,
        "confirmedAtMs": confirmed_at_ms,
    }));
    write_rows(&store_path, &rows)?;

    Ok(Confirmation {
        workspace_root: workspace_root.display().to_string(),
        target: target.key,
        content_hash,
        confirmed_at_ms,
        hook_count,
        confirmations: rows.len(),
    })
}

/// Remove the confirmation for `target`.
///
/// Absent record → success with `removed: false` and **no write at all**: an
/// idempotent revoke must not be able to touch anybody else's row, and the way
/// to guarantee that is to leave the file alone.
pub fn revoke(
    home: &Path,
    workspace_root: &Path,
    target: &str,
) -> Result<Revocation, TrustWriteError> {
    let target = resolve_target(workspace_root, target)?;
    let store_path = trust::trust_path(home);

    if !store_path.exists() {
        // Nobody confirmed anything here, so there is nothing to revoke and
        // nothing worth creating.
        return Ok(Revocation {
            workspace_root: workspace_root.display().to_string(),
            target: target.key,
            removed: false,
            confirmations: 0,
        });
    }

    let rows = load_rows(&store_path)?;
    let root_key = trust::normalize_workspace_root(workspace_root);
    let before = rows.len();
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        if same_key(&row, &root_key, &target.key) {
            continue;
        }
        kept.push(row);
    }
    let removed = kept.len() != before;
    let confirmations = kept.len();
    if removed {
        write_rows(&store_path, &kept)?;
    }
    Ok(Revocation {
        workspace_root: workspace_root.display().to_string(),
        target: target.key,
        removed,
        confirmations,
    })
}

/// Read the existing rows, or refuse when the file cannot be understood.
///
/// A missing file is the normal first-confirm state and yields no rows. Every
/// other failure is reported: see the module docs on why "repair" is not one of
/// the options here.
fn load_rows(path: &Path) -> Result<Vec<Value>, TrustWriteError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(TrustWriteError::new(
                "trust_unreadable",
                format!("cannot read {}: {error}", path.display()),
            ))
        }
    };
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|error| {
        TrustWriteError::new(
            "trust_invalid",
            format!(
                "{} is not valid JSON ({error}); refusing to rewrite a trust store that cannot be \
                 read, because that would silently drop every other workspace's confirmation. \
                 Fix or delete the file, then confirm again",
                path.display()
            ),
        )
    })?;
    let Some(rows) = parsed.get("confirmations").and_then(Value::as_array) else {
        return Err(TrustWriteError::new(
            "trust_invalid",
            format!(
                "{} is not a {{\"confirmations\": [...]}} object; refusing to rewrite it. \
                 Fix or delete the file, then confirm again",
                path.display()
            ),
        ));
    };
    Ok(rows.clone())
}

/// Is this row the record for `(root_key, target)`? Malformed rows are not.
fn same_key(row: &Value, root_key: &str, target: &str) -> bool {
    let Some(record) = row.as_object() else {
        return false;
    };
    let root = record.get("workspaceRoot").and_then(Value::as_str);
    let stored_target = record.get("target").and_then(Value::as_str);
    let (Some(root), Some(stored_target)) = (root, stored_target) else {
        return false;
    };
    stored_target.trim() == target
        && trust::normalize_workspace_root(Path::new(root.trim())) == root_key
}

/// Serialise `{"version":1,"confirmations":[…]}`, then tmp+rename it into place.
fn write_rows(path: &Path, rows: &[Value]) -> Result<(), TrustWriteError> {
    let store = json!({"version": 1, "confirmations": rows});
    let bytes = serde_json::to_vec_pretty(&store).map_err(|error| {
        TrustWriteError::new(
            "trust_write_failed",
            format!("cannot encode trust store: {error}"),
        )
    })?;

    let parent = path.parent().ok_or_else(|| {
        TrustWriteError::new(
            "trust_write_failed",
            format!("{} has no parent directory", path.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        TrustWriteError::new(
            "trust_write_failed",
            format!("cannot create {}: {error}", parent.display()),
        )
    })?;

    // A per-call suffix: two confirms for different agents can overlap, and a
    // shared tmp name would have them write each other's bytes.
    let tmp = parent.join(format!(
        ".workspaces.json.{}.{}.tmp",
        std::process::id(),
        now_ms()
    ));
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        // Flush to disk before the rename so a crash leaves either the old or
        // the new file, never a rename onto unflushed content.
        file.sync_all()
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(TrustWriteError::new(
            "trust_write_failed",
            format!("cannot write {}: {error}", tmp.display()),
        ));
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(TrustWriteError::new(
            "trust_write_failed",
            format!("cannot replace {}: {error}", path.display()),
        ));
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{list, HookPaths};
    use std::fs;
    use tempfile::TempDir;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    struct Fixture {
        home: TempDir,
        workspace: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
                workspace: tempfile::tempdir().unwrap(),
            }
        }

        fn paths(&self) -> HookPaths {
            HookPaths::new(
                Some(self.home.path().to_path_buf()),
                self.workspace.path().to_path_buf(),
            )
        }

        fn workspace_file(&self) -> PathBuf {
            self.workspace
                .path()
                .join(file::WORKSPACE_HOOKS_DIR)
                .join(file::HOOKS_FILE)
        }

        fn agent_file(&self, id: &str) -> PathBuf {
            self.workspace
                .path()
                .join(file::AGENTS_DIR)
                .join(id)
                .join(file::HOOKS_FILE)
        }

        fn store(&self) -> PathBuf {
            trust::trust_path(self.home.path())
        }

        fn store_text(&self) -> String {
            fs::read_to_string(self.store()).unwrap_or_default()
        }

        /// The trust verdict the read path reports for `(scope, id)`.
        fn verdict(&self, scope: &str, id: &str) -> &'static str {
            let report = list(&self.paths());
            report
                .sources
                .iter()
                .find(|source| source.scope == scope && source.id == id)
                .unwrap_or_else(|| panic!("no {scope} source with id {id}"))
                .trust
        }

        fn rows(&self) -> Vec<Value> {
            let text = self.store_text();
            serde_json::from_str::<Value>(&text)
                .expect("trust store is valid JSON")
                .get("confirmations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        }
    }

    fn fill_workspace_layer(fixture: &Fixture) {
        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"Stop","command":"echo workspace"}]}"#,
        );
    }

    /// The read path's verdict for the workspace layer of `paths`.
    fn workspace_verdict(paths: &HookPaths) -> &'static str {
        list(paths)
            .sources
            .iter()
            .find(|source| source.scope == "workspace")
            .expect("workspace layer is always reported")
            .trust
    }

    // ---------------------------------------------------------------------
    // The seven fail-closed cases.
    // ---------------------------------------------------------------------

    /// 1) No trust file: the layer reads `untrusted`, `confirm` creates the
    /// record, and the same layer then reads `confirmed`.
    #[test]
    fn missing_trust_file_is_untrusted_until_confirm_creates_the_record() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);

        assert_eq!(fixture.verdict("workspace", "workspace"), "unconfirmed");
        assert!(!fixture.store().exists());

        let confirmation = confirm(fixture.home.path(), fixture.workspace.path(), "workspace")
            .expect("confirm creates the store");
        assert_eq!(confirmation.target, "workspace");
        assert_eq!(confirmation.hook_count, 1);
        assert_eq!(confirmation.confirmations, 1);
        assert_eq!(confirmation.content_hash.len(), 64);
        assert!(fixture.store().exists());

        assert_eq!(fixture.verdict("workspace", "workspace"), "confirmed");
    }

    /// 2) A trust file that is bad JSON keeps every gated layer `untrusted`, and
    /// `confirm` refuses rather than repairing the file (see module docs).
    #[test]
    fn a_broken_trust_file_is_untrusted_and_confirm_refuses_to_rewrite_it() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        write(&fixture.store(), "{ this is not json");

        let report = list(&fixture.paths());
        let workspace = report
            .sources
            .iter()
            .find(|source| source.scope == "workspace")
            .unwrap();
        assert_eq!(workspace.trust, "unconfirmed");
        assert!(report
            .diagnostics
            .iter()
            .any(|entry| entry.scope == "trust" && entry.code == "trust_invalid"));

        let error = confirm(fixture.home.path(), fixture.workspace.path(), "workspace")
            .expect_err("a store that cannot be read must not be rewritten");
        assert_eq!(error.code, "trust_invalid");
        // The bytes are untouched: no repair, no silent loss of other rows.
        assert_eq!(fixture.store_text(), "{ this is not json");
    }

    /// 3) One changed byte after confirming invalidates the record.
    #[test]
    fn changing_one_byte_after_confirm_invalidates_the_record() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();
        assert_eq!(fixture.verdict("workspace", "workspace"), "confirmed");

        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"Stop","command":"echo workspacf"}]}"#,
        );

        assert_eq!(fixture.verdict("workspace", "workspace"), "unconfirmed");
    }

    /// 4) Different spellings of one root are one workspace: the confirmation
    /// made for the plain path still applies to the `\\?\` prefixed, trailing
    /// separator, differently cased spelling.
    #[test]
    fn differing_path_spellings_of_the_same_root_share_one_confirmation() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();

        let plain = fixture.workspace.path().display().to_string();
        // `\\?\` prefix (the form `agent.get` returns), a trailing separator, and
        // a differently cased spelling on a case-insensitive filesystem.
        let spellings = [
            PathBuf::from(format!(r"\\?\{plain}")),
            PathBuf::from(format!("{plain}\\")),
            PathBuf::from(plain.to_lowercase()),
        ];

        for spelling in spellings {
            let verdict = workspace_verdict(&HookPaths::new(
                Some(fixture.home.path().to_path_buf()),
                spelling.clone(),
            ));
            assert_eq!(verdict, "confirmed", "spelling {}", spelling.display());
        }
    }

    /// 5) The same target name in a different workspace is a different record:
    /// confirming here never confirms there.
    #[test]
    fn the_same_target_name_in_another_workspace_is_not_confirmed() {
        // One home, two workspaces — the strictest form of the test.
        let home = tempfile::tempdir().unwrap();
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let one_file = one
            .path()
            .join(file::WORKSPACE_HOOKS_DIR)
            .join(file::HOOKS_FILE);
        let two_file = two
            .path()
            .join(file::WORKSPACE_HOOKS_DIR)
            .join(file::HOOKS_FILE);
        // Identical content in both, so only the root can tell them apart.
        let body = r#"{"hooks":[{"event":"Stop","command":"echo workspace"}]}"#;
        write(&one_file, body);
        write(&two_file, body);

        let paths = |root: &Path| {
            HookPaths::new(Some(home.path().to_path_buf()), root.to_path_buf())
        };

        confirm(home.path(), one.path(), "workspace").unwrap();
        assert_eq!(workspace_verdict(&paths(one.path())), "confirmed");
        assert_eq!(workspace_verdict(&paths(two.path())), "unconfirmed");

        // Confirming the second workspace adds a second, independent row.
        confirm(home.path(), two.path(), "workspace").unwrap();
        let rows = serde_json::from_str::<Value>(
            &fs::read_to_string(trust::trust_path(home.path())).unwrap(),
        )
        .unwrap()["confirmations"]
            .as_array()
            .cloned()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(workspace_verdict(&paths(one.path())), "confirmed");
        assert_eq!(workspace_verdict(&paths(two.path())), "confirmed");
    }

    /// 6) Confirming when there is no `hooks.json` is an error, and nothing is
    /// written to the store.
    #[test]
    fn confirming_a_missing_hooks_file_is_an_error_and_writes_nothing() {
        let fixture = Fixture::new();

        let error = confirm(fixture.home.path(), fixture.workspace.path(), "workspace")
            .expect_err("nothing to confirm");
        assert_eq!(error.code, "hooks_not_found");
        assert!(error.message.contains("nothing to confirm"));
        assert!(!fixture.store().exists());

        // An unparsable file is refused the same way: its bytes exist, but the
        // content being approved could never run.
        write(&fixture.workspace_file(), "{ nope");
        let error = confirm(fixture.home.path(), fixture.workspace.path(), "workspace")
            .expect_err("unparsable content is not confirmable");
        assert_eq!(error.code, "hooks_invalid");
        assert!(!fixture.store().exists());
    }

    /// 7) Revoking a record that is not there is a success, and touches nothing.
    #[test]
    fn revoking_an_absent_record_is_an_idempotent_success() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        write(
            &fixture.agent_file("reviewer"),
            r#"{"hooks":[{"event":"Stop","command":"echo agent"}]}"#,
        );
        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();
        confirm(
            fixture.home.path(),
            fixture.workspace.path(),
            "agent:reviewer",
        )
        .unwrap();
        let before = fixture.store_text();
        assert_eq!(fixture.rows().len(), 2);

        // No such target: success, `removed: false`, file byte-identical.
        let revocation = revoke(
            fixture.home.path(),
            fixture.workspace.path(),
            "agent:absent",
        )
        .unwrap();
        assert!(!revocation.removed);
        assert_eq!(revocation.confirmations, 2);
        assert_eq!(fixture.store_text(), before);

        // And the same call twice is still a success.
        assert!(
            !revoke(
                fixture.home.path(),
                fixture.workspace.path(),
                "agent:absent"
            )
            .unwrap()
            .removed
        );

        // Revoking a real record removes only that row.
        let revocation = revoke(
            fixture.home.path(),
            fixture.workspace.path(),
            "agent:reviewer",
        )
        .unwrap();
        assert!(revocation.removed);
        assert_eq!(revocation.confirmations, 1);
        assert_eq!(fixture.verdict("agent", "reviewer"), "unconfirmed");
        assert_eq!(fixture.verdict("workspace", "workspace"), "confirmed");

        // Revoking it again is still idempotent.
        assert!(
            !revoke(
                fixture.home.path(),
                fixture.workspace.path(),
                "agent:reviewer"
            )
            .unwrap()
            .removed
        );
    }

    // ---------------------------------------------------------------------
    // The rest of the writer's contract.
    // ---------------------------------------------------------------------

    /// Re-confirming replaces the row: never two hashes for one key.
    #[test]
    fn re_confirming_replaces_the_row_instead_of_appending() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();

        write(
            &fixture.workspace_file(),
            r#"{"hooks":[{"event":"Stop","command":"echo changed"}]}"#,
        );
        assert_eq!(fixture.verdict("workspace", "workspace"), "unconfirmed");

        let confirmation =
            confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();
        assert_eq!(confirmation.confirmations, 1);
        assert_eq!(fixture.rows().len(), 1);
        assert_eq!(fixture.verdict("workspace", "workspace"), "confirmed");
    }

    /// The agent layer is its own target: confirming the workspace does not
    /// confirm any agent.
    #[test]
    fn confirming_the_workspace_does_not_confirm_an_agent() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        write(
            &fixture.agent_file("reviewer"),
            r#"{"hooks":[{"event":"Stop","command":"echo agent"}]}"#,
        );

        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();
        assert_eq!(fixture.verdict("agent", "reviewer"), "unconfirmed");

        confirm(
            fixture.home.path(),
            fixture.workspace.path(),
            "agent:reviewer",
        )
        .unwrap();
        assert_eq!(fixture.verdict("agent", "reviewer"), "confirmed");
    }

    /// A target that is not one of the two spellings — and an agent directory
    /// that tries to escape the workspace — is rejected before any file is read.
    #[test]
    fn a_target_outside_the_two_layers_is_rejected() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);

        for target in [
            "user",
            "",
            "agent:",
            "agent:..",
            "agent:../other",
            "agent:a/b",
        ] {
            let error = confirm(fixture.home.path(), fixture.workspace.path(), target)
                .expect_err("rejected");
            assert_eq!(error.code, "unsupported_target", "target {target:?}");
        }
        assert!(!fixture.store().exists());
    }

    /// A row this version cannot interpret survives a write: rewriting the store
    /// must not delete somebody else's confirmation.
    #[test]
    fn unreadable_rows_are_carried_over_verbatim() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        write(
            &fixture.store(),
            r#"{"version":1,"confirmations":[{"workspaceRoot":"D:/elsewhere","target":"workspace"},7]}"#,
        );

        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();
        let rows = fixture.rows();
        assert_eq!(rows.len(), 3, "two unreadable rows kept + the new one");
        assert!(rows.contains(&json!(
            {"workspaceRoot":"D:/elsewhere","target":"workspace"}
        )));
        assert!(rows.contains(&json!(7)));
    }

    /// The store is rewritten atomically: no tmp file is left behind.
    #[test]
    fn writing_leaves_no_temporary_file_behind() {
        let fixture = Fixture::new();
        fill_workspace_layer(&fixture);
        confirm(fixture.home.path(), fixture.workspace.path(), "workspace").unwrap();

        let leftovers: Vec<String> = fs::read_dir(fixture.store().parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }
}
