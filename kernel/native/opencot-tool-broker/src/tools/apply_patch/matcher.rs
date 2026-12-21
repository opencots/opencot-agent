// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Match a single `Hunk` against the original file content.
//!
//! For each hunk we want to find a unique byte offset where the
//! `old_lines` slice appears (as consecutive lines) in the document.
//! The M2 [`find_unique_match`] helper already implements the
//! four-layer fallback (exact → line-normalised → trimmed → fuzzy),
//! so we just project each hunk into an `(old, new)` pair and feed
//! it in.
//!
//! Note: apply_patch's "old" is a multi-line block (a `Vec<String>`),
//! while `find_unique_match` operates on a single `&str`. We join the
//! old lines with `\n` and rely on layer 2 (line normalisation) to
//! tolerate CRLF files. The `joined` text we emit for the match
//! span uses the same separator so the edit is unambiguous.

use super::parser::Hunk;
use crate::error::ToolError;
use crate::tools::matching::{find_unique_match, MatchResult};

/// Where a hunk matched in the original file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkMatch {
    pub start: usize,
    pub length: usize,
}

/// Outcome categories — surfaced so the applier can report a
/// structured failure (`MismatchedContext` with line numbers, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchError {
    NoMatch {
        hunk_index: usize,
        old_preview: String,
    },
    Ambiguous {
        hunk_index: usize,
        occurrences: usize,
    },
    EmptyHunk {
        hunk_index: usize,
    },
}

/// Find the unique location of `hunk.old_lines` in `doc`. Returns
/// `(start, length)` so the caller can splice in `hunk.new_lines`.
pub fn find_hunk_position(
    hunk_index: usize,
    hunk: &Hunk,
    doc: &str,
) -> Result<HunkMatch, MatchError> {
    if hunk.old_lines.is_empty() {
        return Err(MatchError::EmptyHunk { hunk_index });
    }
    let old_joined = hunk.old_lines.join("\n");
    let new_joined = hunk.new_lines.join("\n");
    match find_unique_match(doc, &old_joined, &new_joined) {
        MatchResult::Edit { matched, .. } => Ok(HunkMatch {
            start: matched.start,
            length: matched.length,
        }),
        MatchResult::NoMatch { .. } => {
            let preview: String = hunk
                .old_lines
                .iter()
                .take(2)
                .map(|line| line.chars().take(80).collect::<String>())
                .collect::<Vec<_>>()
                .join("\\n");
            Err(MatchError::NoMatch {
                hunk_index,
                old_preview: preview,
            })
        }
        MatchResult::Ambiguous { occurrences } => Err(MatchError::Ambiguous {
            hunk_index,
            occurrences,
        }),
    }
}

/// Convert a [`MatchError`] into the public-facing [`ToolError`]
/// surface. The caller decides whether to attach path / line-number
/// context.
pub fn into_tool_error(error: MatchError, file_path: &str) -> ToolError {
    match error {
        MatchError::NoMatch { hunk_index, old_preview } => ToolError::InvalidArguments(format!(
            "apply_patch: hunk #{hunk_index} of `{file_path}` did not match (`{old_preview}`); the file has changed since the patch was authored"
        )),
        MatchError::Ambiguous {
            hunk_index,
            occurrences,
        } => ToolError::InvalidArguments(format!(
            "apply_patch: hunk #{hunk_index} of `{file_path}` matches {occurrences} locations; add more context to disambiguate"
        )),
        MatchError::EmptyHunk { hunk_index } => ToolError::InvalidArguments(format!(
            "apply_patch: hunk #{hunk_index} of `{file_path}` has no old lines to anchor on"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(old: Vec<&str>, new: Vec<&str>) -> Hunk {
        Hunk {
            header: None,
            old_lines: old.into_iter().map(String::from).collect(),
            new_lines: new.into_iter().map(String::from).collect(),
        }
    }

    #[test]
    fn finds_exact_line_window() {
        let doc = "alpha\nbeta\ngamma\ndelta\n";
        let h = hunk(vec!["beta", "gamma"], vec!["BETA", "GAMMA"]);
        let m = find_hunk_position(0, &h, doc).unwrap();
        // Layer 2 strips trailing EOLs so the match span is the
        // content only.
        assert_eq!(m.start, "alpha\n".len());
        assert_eq!(m.length, "beta\ngamma".len());
    }

    #[test]
    fn no_match_returns_no_match_error() {
        let doc = "alpha\nbeta\n";
        let h = hunk(vec!["missing"], vec!["x"]);
        let err = find_hunk_position(2, &h, doc).unwrap_err();
        assert!(matches!(err, MatchError::NoMatch { hunk_index: 2, .. }));
    }

    #[test]
    fn ambiguous_match_returns_ambiguous_error() {
        let doc = "x\nx\n";
        let h = hunk(vec!["x"], vec!["y"]);
        let err = find_hunk_position(0, &h, doc).unwrap_err();
        assert!(matches!(err, MatchError::Ambiguous { occurrences: 2, .. }));
    }

    #[test]
    fn empty_hunk_is_rejected_upfront() {
        let h = hunk(vec![], vec![]);
        let err = find_hunk_position(0, &h, "anything").unwrap_err();
        assert!(matches!(err, MatchError::EmptyHunk { .. }));
    }

    #[test]
    fn fuzzy_layer_handles_typo_in_hunk() {
        let doc = "alpha\nbeta\ngamma\n";
        let h = hunk(vec!["betz"], vec!["BETA"]);
        let m = find_hunk_position(0, &h, doc).unwrap();
        assert_eq!(m.start, "alpha\n".len());
    }
}
