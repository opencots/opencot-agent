// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Text-match helpers shared by `replace_string_in_file`,
//! `multi_replace_string_in_file`, and (M3) `apply_patch`.
//!
//! The four-layer fallback mirrors VS Code's
//! [`findReplaceMatch.ts`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/findReplaceMatch.ts):
//!
//! 1. **Exact byte match** — fastest, no transformation.
//! 2. **CRLF / LF normalisation** — when the user wrote the
//!    replacement on Linux but the file on disk is CRLF, byte equality
//!    fails; we split into lines and compare with line endings
//!    normalised.
//! 3. **Fuzzy match** — for `old` of ≤5 lines, use [`similar`] to find
//!    the closest block above a similarity threshold. A 5-line cap
//!    keeps the search bounded; longer matches must be tightened by
//!    the caller.
//! 4. **Trim trailing whitespace** — last-resort for hand-edited
//!    files where the model left a trailing newline.

use crate::error::ToolError;
use serde_json::json;

/// A successful match — describes what to replace and what to put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMatch {
    /// Byte offset in the document where the match starts.
    pub start: usize,
    /// Number of bytes the matched region occupies in the document.
    pub length: usize,
    /// The literal text that was matched (used for conflict detection
    /// in `multi_replace_string_in_file`).
    pub matched_text: String,
}

/// Outcome categories — mirrors the four layers above so telemetry can
/// record which fallback won.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchLayer {
    Exact,
    LineNormalised,
    Fuzzy { similarity: u32 },
    Trimmed,
}

impl MatchLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::LineNormalised => "line_normalised",
            Self::Fuzzy { .. } => "fuzzy",
            Self::Trimmed => "trimmed",
        }
    }
}

/// Result of a unique-match attempt. `Edit` carries the range plus the
/// layer so callers can log telemetry; `NoMatch` carries an
/// LLM-friendly error description.
#[derive(Debug, Clone)]
pub enum MatchResult {
    Edit {
        matched: TextMatch,
        layer: MatchLayer,
    },
    NoMatch {
        reason: &'static str,
    },
    Ambiguous {
        occurrences: usize,
    },
}

impl MatchResult {
    pub fn into_edit(self) -> Result<(TextMatch, MatchLayer), ToolError> {
        match self {
            Self::Edit { matched, layer } => Ok((matched, layer)),
            Self::NoMatch { reason } => Err(ToolError::InvalidArguments(reason.to_owned())),
            Self::Ambiguous { occurrences } => Err(ToolError::InvalidArguments(format!(
                "oldString matches {occurrences} locations; provide more context to make it unique"
            ))),
        }
    }

    /// Telemetry-friendly JSON for the structured counter.
    pub fn layer_name(&self) -> &'static str {
        match self {
            Self::Edit { layer, .. } => layer.as_str(),
            Self::NoMatch { .. } => "no_match",
            Self::Ambiguous { .. } => "ambiguous",
        }
    }
}

/// Public entry point. Runs layers in order; the first one that
/// produces a unique match wins. The order mirrors Copilot's
/// [`findReplaceMatch.ts`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/findReplaceMatch.ts):
/// exact → line-normalised → trimmed → fuzzy. Trimming sits before
/// fuzzy because trailing whitespace is almost always the
/// hand-edit drift that fuzzy should not be paying for.
pub fn find_unique_match(doc: &str, old: &str, new: &str) -> MatchResult {
    if old.is_empty() {
        return MatchResult::NoMatch {
            reason: "oldString must not be empty",
        };
    }
    if old == new {
        return MatchResult::NoMatch {
            reason: "oldString equals newString; refusing no-op edit",
        };
    }

    // Layer 1: exact byte match.
    match count_occurrences(doc, old) {
        1 => {
            let start = doc.find(old).expect("single match");
            return MatchResult::Edit {
                matched: TextMatch {
                    start,
                    length: old.len(),
                    matched_text: old.to_owned(),
                },
                layer: MatchLayer::Exact,
            };
        }
        n if n > 1 => {
            return MatchResult::Ambiguous { occurrences: n };
        }
        _ => {}
    }

    // Layer 2: CRLF / LF normalisation.
    if let Some(result) = match_lines_normalised(doc, old) {
        return result;
    }

    // Layer 3: trim trailing whitespace on each line.
    if let Some(result) = match_trimmed(doc, old) {
        return result;
    }

    // Layer 4: fuzzy match (≤5 lines only).
    let old_lines: Vec<&str> = split_keep_eol(old).collect();
    if !old_lines.is_empty() && old_lines.len() <= 5 {
        if let Some(result) = match_fuzzy(doc, old, &old_lines) {
            return result;
        }
    }

    let _ = new;
    MatchResult::NoMatch {
        reason: "oldString did not match any location in the file",
    }
}

/// Count non-overlapping occurrences. O(n*m) — fine for the byte
/// lengths we see in practice (≤ MB).
pub fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        count += 1;
        start += pos + needle.len();
    }
    count
}

fn split_keep_eol(text: &str) -> impl Iterator<Item = &str> {
    // We split on `\n` and re-attach the newline to each line so that
    // CRLF files still produce identical-looking fragments when
    // compared. Lines without a trailing newline are still yielded.
    let mut start = 0usize;
    let mut lines: Vec<&str> = Vec::new();
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            lines.push(&text[start..=idx]);
            start = idx + 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines.into_iter()
}

fn match_lines_normalised(doc: &str, old: &str) -> Option<MatchResult> {
    let doc_lines: Vec<&str> = split_keep_eol(doc).collect();
    let old_lines: Vec<&str> = split_keep_eol(old).collect();
    if old_lines.is_empty() || old_lines.len() > doc_lines.len() {
        return None;
    }
    let mut hits: Vec<(usize, usize)> = Vec::new();
    for start in 0..=(doc_lines.len() - old_lines.len()) {
        let window = &doc_lines[start..start + old_lines.len()];
        if window
            .iter()
            .zip(old_lines.iter())
            .all(|(a, b)| normalise_eol(a) == normalise_eol(b))
        {
            hits.push((start, start + old_lines.len()));
            if hits.len() > 1 {
                return Some(MatchResult::Ambiguous {
                    occurrences: hits.len(),
                });
            }
        }
    }
    if hits.is_empty() {
        return None;
    }
    let (start_line, end_line) = hits[0];
    let raw_matched: String = doc_lines[start_line..end_line].concat();
    // Strip the trailing line ending so the LLM doesn't have to
    // track EOLs across CRLF / LF files. The original line ending
    // stays in place; we only replace the content.
    let matched_text: String = raw_matched.trim_end_matches(&['\r', '\n'][..]).to_owned();
    let start = offset_of_line(&doc_lines, start_line);
    let length = matched_text.len();
    Some(MatchResult::Edit {
        matched: TextMatch {
            start,
            length,
            matched_text,
        },
        layer: MatchLayer::LineNormalised,
    })
}

fn normalise_eol(line: &str) -> String {
    // Strip both '\r' and '\n' from the trailing edge so lines with
    // different line endings compare equal. `trim_end_matches('\r')`
    // alone misses the common CRLF case (the trailing byte is '\n',
    // not '\r').
    line.trim_end_matches(&['\r', '\n'][..]).to_owned()
}

fn offset_of_line(lines: &[&str], idx: usize) -> usize {
    lines.iter().take(idx).map(|l| l.len()).sum()
}

fn match_fuzzy(doc: &str, old: &str, old_lines: &[&str]) -> Option<MatchResult> {
    let doc_lines: Vec<&str> = split_keep_eol(doc).collect();
    if old_lines.len() > doc_lines.len() {
        return None;
    }
    // Character-level similarity within the window. Compare content
    // without trailing EOL on each side so CRLF vs LF files and
    // EOL-less `old` arguments can still meet — matches the line-
    // normalised layer's behaviour.
    const SIMILARITY_THRESHOLD: f32 = 0.5;
    let mut best: Option<(usize, usize, f32)> = None;
    for start in 0..=(doc_lines.len() - old_lines.len()) {
        let raw_window: String = doc_lines[start..start + old_lines.len()].concat();
        let window = raw_window.trim_end_matches(&['\r', '\n'][..]);
        let score = similar::TextDiff::from_chars(old, window).ratio();
        if score >= SIMILARITY_THRESHOLD && best.map(|(_, _, prev)| score > prev).unwrap_or(true) {
            best = Some((start, start + old_lines.len(), score));
        }
    }
    let (start_line, end_line, score) = best?;
    let raw_matched: String = doc_lines[start_line..end_line].concat();
    // Strip the trailing line ending so the LLM doesn't have to
    // track EOLs across CRLF / LF files. The original line ending
    // stays in place; we only replace the content.
    let matched_text: String = raw_matched.trim_end_matches(&['\r', '\n'][..]).to_owned();
    Some(MatchResult::Edit {
        matched: TextMatch {
            start: offset_of_line(&doc_lines, start_line),
            length: matched_text.len(),
            matched_text,
        },
        layer: MatchLayer::Fuzzy {
            similarity: (score * 100.0_f32).round() as u32,
        },
    })
}

fn match_trimmed(doc: &str, old: &str) -> Option<MatchResult> {
    let trimmed_old: String = old
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    if trimmed_old == old {
        return None;
    }
    let occurrences = count_occurrences(doc, &trimmed_old);
    match occurrences {
        1 => {
            let start = doc.find(&trimmed_old).expect("single match");
            Some(MatchResult::Edit {
                matched: TextMatch {
                    start,
                    length: trimmed_old.len(),
                    matched_text: trimmed_old,
                },
                layer: MatchLayer::Trimmed,
            })
        }
        n if n > 1 => Some(MatchResult::Ambiguous { occurrences: n }),
        _ => None,
    }
}

/// Apply an ordered, non-overlapping set of matches to `doc`,
/// returning the new string. Edits must already be conflict-checked
/// (callers that produce them via [`find_unique_match`] should use
/// [`detect_conflicts`] first).
pub fn apply_edits(doc: &str, edits: &[(usize, usize, &str)]) -> String {
    if edits.is_empty() {
        return doc.to_owned();
    }
    let mut sorted: Vec<(usize, usize, &str)> = edits.to_vec();
    sorted.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(doc.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in sorted {
        out.push_str(&doc[cursor..start]);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&doc[cursor..]);
    out
}

/// Return the first conflict (overlapping ranges) in `edits`, or `None`
/// when the list is conflict-free after sorting by start.
pub fn detect_conflicts(edits: &[(usize, usize)]) -> Option<(usize, usize)> {
    if edits.len() < 2 {
        return None;
    }
    let mut sorted: Vec<(usize, usize)> = edits.to_vec();
    sorted.sort_by_key(|(start, _)| *start);
    for window in sorted.windows(2) {
        let (_, prev_end) = window[0];
        let (next_start, _) = window[1];
        if next_start < prev_end {
            return Some((prev_end, next_start));
        }
    }
    None
}

/// Convenience helper used by tests and other modules to surface a
/// `serde_json::Value` describing the match outcome — matches the
/// shape used by the Copilot telemetry payload.
pub fn telemetry_attrs(result: &MatchResult) -> serde_json::Value {
    match result {
        MatchResult::Edit { layer, .. } => match layer {
            MatchLayer::Exact => json!({"layer": "exact"}),
            MatchLayer::LineNormalised => json!({"layer": "line_normalised"}),
            MatchLayer::Fuzzy { similarity } => {
                json!({"layer": "fuzzy", "similarity": similarity})
            }
            MatchLayer::Trimmed => json!({"layer": "trimmed"}),
        },
        MatchResult::NoMatch { .. } => json!({"layer": "no_match"}),
        MatchResult::Ambiguous { occurrences } => {
            json!({"layer": "ambiguous", "occurrences": occurrences})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_match_returns_layer_exact() {
        let r = find_unique_match("hello world", "world", "rust");
        assert_eq!(r.layer_name(), "exact");
    }

    #[test]
    fn empty_old_is_rejected() {
        assert!(matches!(
            find_unique_match("foo", "", "x"),
            MatchResult::NoMatch { .. }
        ));
    }

    #[test]
    fn identical_old_and_new_is_rejected() {
        assert!(matches!(
            find_unique_match("foo", "foo", "foo"),
            MatchResult::NoMatch { .. }
        ));
    }

    #[test]
    fn multiple_occurrences_are_ambiguous() {
        let r = find_unique_match("aaa", "a", "b");
        assert!(matches!(r, MatchResult::Ambiguous { occurrences: 3 }));
    }

    #[test]
    fn line_normalised_handles_crlf() {
        // doc has CRLF, old has LF — exact match fails, layer 2 wins.
        let doc = "alpha\r\nbeta\r\ngamma\r\n";
        let old = "beta\n";
        let r = find_unique_match(doc, old, "BETA");
        assert_eq!(r.layer_name(), "line_normalised");
        let (m, _) = r.into_edit().unwrap();
        // Layer 2 strips the trailing EOL so the LLM doesn't have to
        // track CRLF vs LF across files; the original line ending
        // stays in place.
        assert_eq!(m.matched_text, "beta");
        assert_eq!(m.length, 4);
    }

    #[test]
    fn fuzzy_match_picks_close_enough_block() {
        let doc = "alpha\nbeta\ngamma\ndelta\n";
        // Replace beta → BETA with a one-character drift.
        let r = find_unique_match(doc, "betx", "BETA");
        assert!(matches!(r.layer_name(), "fuzzy"));
    }

    #[test]
    fn trimmed_match_handles_trailing_whitespace() {
        let doc = "alpha   \nbeta\n";
        let r = find_unique_match(doc, "alpha\n", "ALPHA");
        assert_eq!(r.layer_name(), "trimmed");
    }

    #[test]
    fn no_match_returns_no_match_variant() {
        let r = find_unique_match("hello", "missing", "x");
        assert_eq!(r.layer_name(), "no_match");
    }

    #[test]
    fn apply_edits_replaces_in_order() {
        let doc = "abcdef";
        // Two non-overlapping replacements.
        let out = apply_edits(doc, &[(2, 4, "CC"), (0, 2, "AA")]);
        assert_eq!(out, "AACCef");
    }

    #[test]
    fn detect_conflicts_flags_overlap() {
        assert!(detect_conflicts(&[(0, 5), (3, 8)]).is_some());
        assert!(detect_conflicts(&[(0, 5), (5, 8)]).is_none());
    }

    #[test]
    fn count_occurrences_handles_overlap() {
        assert_eq!(count_occurrences("aaaa", "aa"), 2);
    }
}
