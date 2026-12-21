// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
use crate::error::ToolError;
use std::path::{Path, PathBuf};
pub fn canonical_root(root: impl AsRef<Path>) -> Result<PathBuf, ToolError> {
    Ok(root.as_ref().canonicalize()?)
}

/// Resolve `candidate` against `root` and verify the result stays under
/// the canonical root. Walks up the candidate's ancestors until one
/// exists, canonicalizes that, and re-attaches the suffix — so write
/// tools that target a not-yet-existing path don't get rejected.
///
/// Returns `PathDenied` when:
/// - the path escapes `root`
/// - no ancestor of the path exists on disk
/// - canonicalization itself fails (permissions, etc.)
pub fn secure_path(root: &Path, candidate: impl AsRef<Path>) -> Result<PathBuf, ToolError> {
    let p = candidate.as_ref();
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let canonical = canonicalize_allow_missing(&joined)?;
    if canonical.starts_with(root) {
        Ok(canonical)
    } else {
        Err(ToolError::PathDenied {
            path: p.display().to_string(),
        })
    }
}

/// Walk up `candidate` until we find an ancestor that exists,
/// canonicalize it, then re-attach the missing suffix. This is what
/// lets `secure_path` accept a path that doesn't exist yet (the
/// create tools need this; read-style tools work either way).
pub(crate) fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf, ToolError> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }
    let mut current = path.to_path_buf();
    let mut suffix: Vec<PathBuf> = Vec::new();
    loop {
        if current.exists() {
            break;
        }
        let parent = current.parent().ok_or_else(|| ToolError::PathDenied {
            path: path.display().to_string(),
        })?;
        let name = current
            .strip_prefix(parent)
            .map_err(|_| ToolError::PathDenied {
                path: path.display().to_string(),
            })?
            .to_path_buf();
        suffix.push(name);
        current = parent.to_path_buf();
        if current == Path::new("") {
            return Err(ToolError::PathDenied {
                path: path.display().to_string(),
            });
        }
    }
    let mut canonical = current.canonicalize().map_err(|_| ToolError::PathDenied {
        path: path.display().to_string(),
    })?;
    while let Some(name) = suffix.pop() {
        canonical = canonical.join(name);
    }
    Ok(canonical)
}
