// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The local trust record for repository-provided hooks.
//!
//! A `hooks.json` that lives inside a repository arrives with `git clone`. The
//! host must not run commands from a file the repository wrote about itself —
//! that is an arbitrary-code-execution door with a config file for a handle.
//! So the `workspace` and `agent` layers are gated on a record that only this
//! machine can create:
//!
//! ```text
//! <OPENCOT_HOME>/trust/workspaces.json
//! {
//!   "version": 1,
//!   "confirmations": [
//!     {
//!       "workspaceRoot": "D:\\projects\\demo",
//!       "target": "workspace",              // or "agent:reviewer"
//!       "contentHash": "<sha256 hex of hooks.json bytes>",
//!       "confirmedAtMs": 1765000000000
//!     }
//!   ]
//! }
//! ```
//!
//! Binding is `(workspace root, target, content hash)`. Changing a byte of the
//! file changes the hash, so the old confirmation stops applying and the layer
//! reads back as unconfirmed — "confirm once" never becomes "confirm forever".
//!
//! The record lives under `OPENCOT_HOME`, never in the repository: a repository
//! cannot vouch for itself, and a record checked out with the code would be the
//! same rubber stamp as no gate at all.
//!
//! ## Every degradation is fail-closed
//!
//! Missing file, unreadable file, broken JSON, a row with a missing field: all
//! of them mean **no confirmation**, i.e. the gated layers are reported as
//! untrusted and skipped. None of them means "assume trusted". The only thing
//! that yields `true` from [`TrustStore::confirms`] is a row whose root,
//! target and hash all match.
//!
//! ## Paths are compared, not resolved
//!
//! Roots are compared after normalisation ([`normalize_workspace_root`]): the
//! Windows `\\?\` long-path prefix is stripped, separators become `/`, a
//! trailing separator is dropped, and the result is lowercased on Windows
//! (where the filesystem is case-insensitive). `canonicalize` is deliberately
//! not used: it needs the path to exist and needs a symlink policy this layer
//! should not invent.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// `<OPENCOT_HOME>/trust`.
pub const TRUST_DIR: &str = "trust";

/// The file that holds every workspace confirmation.
pub const TRUST_FILE: &str = "workspaces.json";

/// `<home>/trust/workspaces.json`.
pub fn trust_path(home: &Path) -> PathBuf {
    home.join(TRUST_DIR).join(TRUST_FILE)
}

/// A trust store that is wrong in a way the caller should report. The store is
/// still usable (it is empty), so this never blocks reading the layers.
#[derive(Debug)]
pub struct TrustLoadError {
    pub code: &'static str,
    pub message: String,
}

struct Confirmation {
    workspace_root: String,
    target: String,
    content_hash: String,
}

/// The confirmations this machine has made, for the roots it has made them on.
#[derive(Default)]
pub struct TrustStore {
    confirmations: Vec<Confirmation>,
}

impl TrustStore {
    /// Load the store. A missing file is the normal state (nobody has confirmed
    /// anything yet) and is not an error.
    pub fn load(path: &Path) -> (Self, Option<TrustLoadError>) {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None)
            }
            Err(error) => {
                return (
                    Self::default(),
                    Some(TrustLoadError {
                        code: "trust_unreadable",
                        message: error.to_string(),
                    }),
                )
            }
        };
        let parsed: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                return (
                    Self::default(),
                    Some(TrustLoadError {
                        code: "trust_invalid",
                        message: format!("not valid JSON: {error}"),
                    }),
                )
            }
        };
        let Some(rows) = parsed.get("confirmations").and_then(Value::as_array) else {
            return (
                Self::default(),
                Some(TrustLoadError {
                    code: "trust_invalid",
                    message: "expected a {\"confirmations\": [...]} object".to_owned(),
                }),
            );
        };

        // A malformed row is skipped, never guessed at. Skipping is the safe
        // direction: the layer it would have covered reads back unconfirmed.
        let mut confirmations = Vec::new();
        for row in rows {
            let Some(record) = row.as_object() else {
                continue;
            };
            let root = record.get("workspaceRoot").and_then(Value::as_str);
            let target = record.get("target").and_then(Value::as_str);
            let hash = record.get("contentHash").and_then(Value::as_str);
            let (Some(root), Some(target), Some(hash)) = (root, target, hash) else {
                continue;
            };
            let hash = hash.trim();
            if root.trim().is_empty() || target.trim().is_empty() || hash.is_empty() {
                continue;
            }
            confirmations.push(Confirmation {
                workspace_root: normalize_workspace_root(Path::new(root.trim())),
                target: target.trim().to_owned(),
                content_hash: hash.to_owned(),
            });
        }
        (Self { confirmations }, None)
    }

    /// Is `target` (`"workspace"` or `"agent:<id>"`) at `workspace_root`
    /// confirmed for exactly this content hash?
    pub fn confirms(&self, workspace_root: &Path, target: &str, content_hash: &str) -> bool {
        self.confirms_key(&normalize_workspace_root(workspace_root), target, content_hash)
    }

    /// [`Self::confirms`] for a root already normalised by the caller.
    pub fn confirms_key(&self, workspace_root: &str, target: &str, content_hash: &str) -> bool {
        self.confirmations.iter().any(|confirmation| {
            confirmation.workspace_root == workspace_root
                && confirmation.target == target
                && confirmation.content_hash.eq_ignore_ascii_case(content_hash)
        })
    }

    /// How many usable rows were read. Reported so "no trust record" and "a
    /// record for another workspace" are distinguishable in the diagnostics.
    pub fn len(&self) -> usize {
        self.confirmations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.confirmations.is_empty()
    }
}

/// The comparison key for a workspace root. See the module docs.
pub fn normalize_workspace_root(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut text = raw.as_ref();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        text = stripped;
    }
    let mut normalized = text.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if cfg!(windows) {
        normalized = normalized.to_lowercase();
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write_trust(home: &Path, body: &str) -> PathBuf {
        let path = trust_path(home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn a_missing_store_confirms_nothing_and_is_not_an_error() {
        let home = tempdir().unwrap();
        let (store, error) = TrustStore::load(&trust_path(home.path()));
        assert!(error.is_none());
        assert!(store.is_empty());
        assert!(!store.confirms(Path::new("D:/demo"), "workspace", "abc"));
    }

    #[test]
    fn broken_json_confirms_nothing() {
        let home = tempdir().unwrap();
        let path = write_trust(home.path(), "{ nope");
        let (store, error) = TrustStore::load(&path);
        assert_eq!(error.map(|error| error.code), Some("trust_invalid"));
        assert!(store.is_empty());
    }

    #[test]
    fn a_row_confirms_only_its_own_root_target_and_hash() {
        let home = tempdir().unwrap();
        let path = write_trust(
            home.path(),
            r#"{"version":1,"confirmations":[
                {"workspaceRoot":"D:/demo","target":"workspace","contentHash":"ABC123"},
                {"workspaceRoot":"D:/demo","target":"agent:reviewer","contentHash":"DEF456"}
            ]}"#,
        );
        let (store, error) = TrustStore::load(&path);
        assert!(error.is_none());
        assert_eq!(store.len(), 2);

        assert!(store.confirms(Path::new("D:/demo"), "workspace", "abc123"));
        assert!(!store.confirms(Path::new("D:/demo"), "workspace", "abc124"));
        assert!(!store.confirms(Path::new("D:/other"), "workspace", "abc123"));
        assert!(!store.confirms(Path::new("D:/demo"), "agent:other", "def456"));
    }

    #[test]
    fn malformed_rows_are_skipped_not_trusted() {
        let home = tempdir().unwrap();
        let path = write_trust(
            home.path(),
            r#"{"confirmations":[
                {"workspaceRoot":"D:/demo"},
                {"target":"workspace","contentHash":"x"},
                {"workspaceRoot":"  ","target":"workspace","contentHash":"x"},
                7,
                {"workspaceRoot":"D:/demo","target":"workspace","contentHash":"good"}
            ]}"#,
        );
        let (store, _) = TrustStore::load(&path);
        assert_eq!(store.len(), 1);
        assert!(store.confirms(Path::new("D:/demo"), "workspace", "good"));
    }

    #[test]
    fn roots_are_normalised_before_comparison() {
        // Same spelling modulo prefix, separators and a trailing separator.
        assert_eq!(
            normalize_workspace_root(Path::new(r"\\?\D:\Demo\sub\")),
            normalize_workspace_root(Path::new("D:/Demo/sub"))
        );
        assert_ne!(
            normalize_workspace_root(Path::new("D:/demo")),
            normalize_workspace_root(Path::new("D:/demo/sub"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_roots_compare_case_insensitively() {
        assert_eq!(
            normalize_workspace_root(Path::new(r"D:\Demo")),
            normalize_workspace_root(Path::new("d:/demo"))
        );
    }
}
