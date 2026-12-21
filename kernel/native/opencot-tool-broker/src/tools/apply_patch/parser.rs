// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Patch text parser — line splitting + section peeking + parser state
//! machine. Modelled on `srd/patch.go` (`textToPatch`, `Parser.parse`,
//! `parseUpdateFile`, `parseAddFile`, `peekNextSection`).
//!
//! The parser is **lenient by design**:
//! * missing `*** Begin Patch` / `*** End Patch` are auto-prepended
//!   / appended;
//! * lines that don't start with `+`/`-`/`<space>` are folded into
//!   context (a leading space is prepended);
//! * unknown `*** …` lines and bare `@@` lines inside an Update
//!   body are silently skipped;
//! * `*** End of File` is accepted as an EOF anchor for the
//!   current section.
//!
//! Output: a [`Patch`] — a `BTreeMap<PathBuf, PatchAction>`, where
//! each [`PatchAction`] carries one of three action kinds (Add,
//! Delete, Update) with the right associated payload.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// The three primitive patch actions. `Update` always carries chunks
/// of `orig_index` + `del_lines` + `ins_lines`; `Add` carries the full
/// file content; `Delete` is parameterless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionType {
    Add,
    Delete,
    Update,
}

impl fmt::Display for ActionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Add => f.write_str("add"),
            Self::Delete => f.write_str("delete"),
            Self::Update => f.write_str("update"),
        }
    }
}

/// One edit chunk inside an Update body. `orig_index` is the line
/// index in the original file (0-based, after `split('\n')`) where
/// the deletion / insertion is anchored. `del_lines` are the lines
/// that must match the original file at that index; `ins_lines` are
/// the lines that replace them (or are inserted when no
/// `del_lines` are present).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub orig_index: usize,
    pub del_lines: Vec<String>,
    pub ins_lines: Vec<String>,
}

/// One file's worth of patch intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchAction {
    pub action_type: ActionType,
    /// Full file content — only populated for `Add`.
    pub new_file: Option<String>,
    /// Sequence of edit chunks — only populated for `Update`.
    pub chunks: Vec<Chunk>,
    /// Optional `*** Move to:` rename — only populated for `Update`.
    pub move_path: Option<PathBuf>,
}

/// A fully-parsed patch. Indexed by the source path so duplicate
/// `*** Update / Delete / Add File:` references for the same path
/// are caught at parse time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Patch {
    pub actions: BTreeMap<PathBuf, PatchAction>,
}

/// Structured parse error. The `Display` impl renders the same
/// shape as `srd/patch.go::DiffError` so error messages stay
/// readable for operators used to either surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// `*** Update / Add / Delete File:` for a path that already
    /// has an action in the same patch.
    DuplicateAction { path: PathBuf, kind: &'static str },
    /// `*** Delete File:` for a path that does not exist on disk.
    DeleteMissingFile { path: PathBuf },
    /// `*** Update File:` for a path that doesn't exist on disk
    /// AND contains context or deletions — only pure additions are
    /// allowed to "create" a missing file.
    UpdateMissingWithContext { path: PathBuf },
    /// `peek_next_section` returned without consuming a single
    /// line. Indicates a body that's only sentinels / blank lines.
    EmptySection,
    /// Catch-all for unknown directives the parser can't classify.
    UnknownLine { line: String },
    /// Two `*** Move to:` lines following one `*** Update File:`.
    /// Small deliberate deviation from the Go reference, which
    /// silently swallows the second rename via `peek_next_section`.
    DuplicateMoveTo { path: PathBuf },
    /// `*** End Patch` could not be located — should be unreachable
    /// after the auto-append step in [`text_to_patch`].
    MissingEndSentinel,
    /// `find_context` failed for a section — the body didn't match
    /// any position in the original file. `prefix` is `"EOF "` when
    /// the section was anchored to EOF, `""` otherwise.
    InvalidContext {
        prefix: String,
        index: usize,
        context: String,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateAction { path, kind } => {
                write!(f, "Duplicate {kind} for file: {}", path.display())
            }
            Self::DeleteMissingFile { path } => {
                write!(f, "Delete File Error - missing file: {}", path.display())
            }
            Self::UpdateMissingWithContext { path } => write!(
                f,
                "Update File Error - missing file: {} (and update contains context/deletions)",
                path.display()
            ),
            Self::EmptySection => f.write_str("Nothing in this section"),
            Self::UnknownLine { line } => {
                write!(f, "Unknown line while parsing: {line}")
            }
            Self::DuplicateMoveTo { path } => write!(
                f,
                "duplicate `*** Move to:` after Update File for `{}`",
                path.display()
            ),
            Self::MissingEndSentinel => f.write_str("Missing *** End Patch sentinel"),
            Self::InvalidContext {
                prefix,
                index,
                context,
            } => write!(f, "Invalid {prefix}context at {index}:\n{context}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Public entry point — split, auto-pad sentinels, parse, return
/// the assembled [`Patch`] plus the cumulative fuzz score.
pub fn text_to_patch(
    text: &str,
    current_files: &std::collections::HashMap<PathBuf, String>,
) -> Result<(Patch, u32), ParseError> {
    let mut lines = split_lines_like_python(text);
    if lines.is_empty() || !lines[0].starts_with("*** Begin Patch") {
        lines.insert(0, "*** Begin Patch".to_owned());
    }
    let last_is_end = lines
        .last()
        .map(|line| norm(line) == "*** End Patch")
        .unwrap_or(false);
    if !last_is_end {
        lines.push("*** End Patch".to_owned());
    }
    let mut parser = Parser::new(current_files, lines);
    parser.parse()?;
    Ok((parser.patch, parser.fuzz))
}

/// Split `text` into lines using Python `str.splitlines(keepends=False)`
/// semantics: split on `\n`, `\r\n`, and `\r`, do NOT retain any
/// separator, and emit the trailing fragment if the input doesn't
/// end with a line break.
pub fn split_lines_like_python(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(text[start..i].to_owned());
                i += 1;
                start = i;
            }
            b'\r' => {
                lines.push(text[start..i].to_owned());
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        lines.push(text[start..].to_owned());
    }
    lines
}

/// Strip a trailing `\r` if present. Used inside the parser so the
/// CR-safe sentinel checks below tolerate CRLF input.
pub fn norm(line: &str) -> String {
    if let Some(stripped) = line.strip_suffix('\r') {
        stripped.to_owned()
    } else {
        line.to_owned()
    }
}

// --- Parser ---------------------------------------------------------

struct Parser {
    current_files: std::collections::HashMap<PathBuf, String>,
    lines: Vec<String>,
    index: usize,
    patch: Patch,
    fuzz: u32,
}

impl Parser {
    fn new(current_files: &std::collections::HashMap<PathBuf, String>, lines: Vec<String>) -> Self {
        Self {
            current_files: current_files.clone(),
            lines,
            index: 1, // skip the auto-prepended Begin sentinel
            patch: Patch::default(),
            fuzz: 0,
        }
    }

    fn is_done(&self, prefixes: &[&str]) -> bool {
        if self.index >= self.lines.len() {
            return true;
        }
        if !prefixes.is_empty() {
            let cl = norm(&self.lines[self.index]);
            return prefixes.iter().any(|pre| cl.starts_with(pre));
        }
        false
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.lines
            .get(self.index)
            .map(|line| norm(line).starts_with(prefix))
            .unwrap_or(false)
    }

    /// Try to consume the current line as `prefix<suffix>`; return
    /// `Some(suffix)` (raw, not normalised) on success and advance
    /// the index, or `None` if the prefix doesn't match.
    fn read_str(&mut self, prefix: &str) -> Option<String> {
        let line = self.lines.get(self.index)?;
        if norm(line).starts_with(prefix) {
            let suffix = line[prefix.len()..].to_owned();
            self.index += 1;
            Some(suffix)
        } else {
            None
        }
    }

    /// Consume the current line verbatim.
    fn read_line(&mut self) -> Result<String, ParseError> {
        if self.index >= self.lines.len() {
            return Err(ParseError::MissingEndSentinel);
        }
        let line = self.lines[self.index].clone();
        self.index += 1;
        Ok(line)
    }

    fn parse(&mut self) -> Result<(), ParseError> {
        while !self.is_done(&["*** End Patch"]) {
            if let Some(path) = self.read_str("*** Update File: ") {
                self.parse_update_action(path)?;
                continue;
            }
            if let Some(path) = self.read_str("*** Delete File: ") {
                self.parse_delete_action(path)?;
                continue;
            }
            if let Some(path) = self.read_str("*** Add File: ") {
                self.parse_add_action(path)?;
                continue;
            }
            let cl = self
                .lines
                .get(self.index)
                .cloned()
                .unwrap_or_else(|| "<eof>".to_owned());
            return Err(ParseError::UnknownLine { line: cl });
        }
        if !self.starts_with("*** End Patch") {
            return Err(ParseError::MissingEndSentinel);
        }
        self.index += 1; // consume the End sentinel
        Ok(())
    }

    fn parse_update_action(&mut self, path: String) -> Result<(), ParseError> {
        let path_buf = PathBuf::from(path.trim());
        if self.patch.actions.contains_key(&path_buf) {
            return Err(ParseError::DuplicateAction {
                path: path_buf,
                kind: "update",
            });
        }
        // Read at most one `*** Move to:`; a second one is a
        // hard error (small deviation from `srd/patch.go`, which
        // silently skips the extra line via `peek_next_section`).
        // Explicit error is the more useful behaviour for both
        // humans and agents authoring patches.
        let mut move_to: Option<PathBuf> = None;
        if let Some(target) = self.read_str("*** Move to: ") {
            move_to = Some(PathBuf::from(target.trim()));
            if self.read_str("*** Move to: ").is_some() {
                return Err(ParseError::DuplicateMoveTo { path: path_buf });
            }
        }
        let (text, file_exists) = match self.current_files.get(&path_buf) {
            Some(content) => (content.clone(), true),
            None => (String::new(), false),
        };
        let mut action = self.parse_update_file(&text)?;
        if !file_exists {
            if is_only_additions(&action) {
                let content = build_content_from_additions(&action);
                action = PatchAction {
                    action_type: ActionType::Add,
                    new_file: Some(content),
                    chunks: Vec::new(),
                    move_path: None,
                };
            } else {
                return Err(ParseError::UpdateMissingWithContext { path: path_buf });
            }
        }
        action.move_path = move_to;
        self.patch.actions.insert(path_buf, action);
        Ok(())
    }

    fn parse_delete_action(&mut self, path: String) -> Result<(), ParseError> {
        let path_buf = PathBuf::from(path.trim());
        if self.patch.actions.contains_key(&path_buf) {
            return Err(ParseError::DuplicateAction {
                path: path_buf,
                kind: "delete",
            });
        }
        if !self.current_files.contains_key(&path_buf) {
            return Err(ParseError::DeleteMissingFile { path: path_buf });
        }
        self.patch.actions.insert(
            path_buf,
            PatchAction {
                action_type: ActionType::Delete,
                new_file: None,
                chunks: Vec::new(),
                move_path: None,
            },
        );
        Ok(())
    }

    fn parse_add_action(&mut self, path: String) -> Result<(), ParseError> {
        let path_buf = PathBuf::from(path.trim());
        if self.patch.actions.contains_key(&path_buf) {
            return Err(ParseError::DuplicateAction {
                path: path_buf,
                kind: "add",
            });
        }
        let action = self.parse_add_file()?;
        self.patch.actions.insert(path_buf, action);
        Ok(())
    }

    fn parse_update_file(&mut self, text: &str) -> Result<PatchAction, ParseError> {
        let mut action = PatchAction {
            action_type: ActionType::Update,
            new_file: None,
            chunks: Vec::new(),
            move_path: None,
        };
        let lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        let mut index = 0usize;
        while !self.is_done(&[
            "*** End Patch",
            "*** Update File:",
            "*** Delete File:",
            "*** Add File:",
            "*** End of File",
        ]) {
            let (old, chunks, end_idx, eof, err) = peek_next_section(&self.lines, self.index);
            if let Some(parse_err) = err {
                return Err(parse_err);
            }
            let (new_index, fuzz) = match find_context(&lines, &old, index, eof) {
                Some(pair) => pair,
                None => {
                    return Err(ParseError::InvalidContext {
                        prefix: if eof {
                            "EOF ".to_owned()
                        } else {
                            String::new()
                        },
                        index,
                        context: old.join("\n"),
                    });
                }
            };
            self.fuzz = self.fuzz.saturating_add(fuzz);
            for mut chunk in chunks {
                chunk.orig_index += new_index;
                action.chunks.push(chunk);
            }
            index = new_index + old.len();
            self.index = end_idx;
        }
        Ok(action)
    }

    fn parse_add_file(&mut self) -> Result<PatchAction, ParseError> {
        let mut lines: Vec<String> = Vec::new();
        while !self.is_done(&[
            "*** End Patch",
            "*** Update File:",
            "*** Delete File:",
            "*** Add File:",
        ]) {
            let raw = self.read_line()?;
            let normalised = norm(&raw);
            // Silently skip `@@` markers for error tolerance.
            if normalised == "@@" || normalised.starts_with("@@") {
                continue;
            }
            let line = raw;
            // Lines without a recognised prefix are folded as
            // content (mirror of the srd Go reference: prepend `+`,
            // then strip it back off).
            let body = line
                .strip_prefix('+')
                .map(str::to_owned)
                .unwrap_or_else(|| line.clone());
            lines.push(body);
        }
        let content = lines.join("\n");
        Ok(PatchAction {
            action_type: ActionType::Add,
            new_file: Some(content),
            chunks: Vec::new(),
            move_path: None,
        })
    }
}

// --- peek_next_section ----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Keep,
    Add,
    Delete,
}

/// Scan one hunk section from `lines[index..]` and return the
/// accumulated context (`old`), the produced chunks, the new index,
/// and whether the section was anchored to EOF.
///
/// Mirrors `srd/patch.go::peekNextSection`:
/// * `*** End Patch` / `*** Update File:` / `*** Delete File:` /
///   `*** Add File:` / `*** End of File` / bare `***` → break
/// * `@@` lines → silently skipped (continue)
/// * unknown `***` lines → silently skipped (continue)
/// * empty / unprefixed lines → context (line becomes ` `)
pub fn peek_next_section(
    lines: &[String],
    index: usize,
) -> (Vec<String>, Vec<Chunk>, usize, bool, Option<ParseError>) {
    let mut old: Vec<String> = Vec::new();
    let mut del_lines: Vec<String> = Vec::new();
    let mut ins_lines: Vec<String> = Vec::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut mode = Mode::Keep;
    let orig_index = index;
    let mut index = index;

    while index < lines.len() {
        let raw = lines[index].clone();
        let s = norm(&raw);

        // Sentinel / structural break.
        if s.starts_with("*** End Patch")
            || s.starts_with("*** Update File:")
            || s.starts_with("*** Delete File:")
            || s.starts_with("*** Add File:")
            || s.starts_with("*** End of File")
            || s == "***"
        {
            break;
        }
        if s.starts_with("@@") || s == "@@" {
            index += 1;
            continue;
        }
        if s.starts_with("***") {
            // Unknown `***` directive — silently skip.
            index += 1;
            continue;
        }

        index += 1;
        let last_mode = mode;

        // Decide mode by the first character. Empty or unknown
        // prefixes fold into context — store the raw line (no
        // artificial leading space) in `old` so the chunk's old
        // context mirrors the file byte-for-byte. Mirrors
        // `srd/patch.go::peekNextSection` exactly.
        let (new_mode, body): (Mode, String) = if raw.is_empty() {
            (Mode::Keep, String::new())
        } else {
            let mut chars = raw.chars();
            match chars.next() {
                Some('+') => (Mode::Add, chars.collect()),
                Some('-') => (Mode::Delete, chars.collect()),
                Some(' ') => (Mode::Keep, chars.collect()),
                _ => (Mode::Keep, raw.clone()),
            }
        };
        mode = new_mode;

        // Cut a chunk when transitioning out of Keep after
        // accumulating deltas.
        if mode == Mode::Keep
            && last_mode != Mode::Keep
            && (!ins_lines.is_empty() || !del_lines.is_empty())
        {
            chunks.push(Chunk {
                orig_index: old.len() - del_lines.len(),
                del_lines: std::mem::take(&mut del_lines),
                ins_lines: std::mem::take(&mut ins_lines),
            });
        }

        match mode {
            Mode::Delete => {
                del_lines.push(body.clone());
                old.push(body);
            }
            Mode::Add => {
                ins_lines.push(body);
            }
            Mode::Keep => {
                old.push(body);
            }
        }
    }

    if !ins_lines.is_empty() || !del_lines.is_empty() {
        chunks.push(Chunk {
            orig_index: old.len() - del_lines.len(),
            del_lines: std::mem::take(&mut del_lines),
            ins_lines: std::mem::take(&mut ins_lines),
        });
    }

    // EOF anchor detection (CR-safe).
    let eof = lines
        .get(index)
        .map(|line| norm(line) == "*** End of File")
        .unwrap_or(false);
    if eof {
        index += 1;
    }

    if index == orig_index {
        return (
            Vec::new(),
            Vec::new(),
            index,
            eof,
            Some(ParseError::EmptySection),
        );
    }
    (old, chunks, index, eof, None)
}

/// Update action with no deletions and no leading context (every
/// chunk has `orig_index == 0`).
pub fn is_only_additions(action: &PatchAction) -> bool {
    if action.action_type != ActionType::Update {
        return false;
    }
    action
        .chunks
        .iter()
        .all(|chunk| chunk.del_lines.is_empty() && chunk.orig_index == 0)
}

/// Join the `ins_lines` of every chunk back into the file content
/// (used when an Update on a missing file is converted to Add).
pub fn build_content_from_additions(action: &PatchAction) -> String {
    let mut lines: Vec<String> = Vec::new();
    for chunk in &action.chunks {
        lines.extend(chunk.ins_lines.iter().cloned());
    }
    lines.join("\n")
}

// --- find_context (3-level strip / rstrip / strict) ----------------

/// Returns `(index, fuzz)` for the first matching position, or
/// `None` if no level succeeded.
fn find_context(
    lines: &[String],
    context: &[String],
    start: usize,
    eof: bool,
) -> Option<(usize, u32)> {
    if context.is_empty() {
        return Some((start, 0));
    }
    if eof {
        let pos = lines.len().saturating_sub(context.len());
        if let Some(pair) = find_context_core(lines, context, pos) {
            return Some(pair);
        }
        if let Some((idx, fuzz)) = find_context_core(lines, context, start) {
            return Some((idx, fuzz.saturating_add(10_000)));
        }
        return None;
    }
    find_context_core(lines, context, start)
}

/// Three-level fallback: strip (fuzz 0) → rstrip (fuzz 1) → strict
/// (fuzz 100). Mirrors `srd/patch.go::findContextCore`.
fn find_context_core(lines: &[String], context: &[String], start: usize) -> Option<(usize, u32)> {
    if context.len() > lines.len() {
        return None;
    }
    let last = lines.len() - context.len();
    for i in start..=last {
        if slices_equal_strip(&lines[i..i + context.len()], context) {
            return Some((i, 0));
        }
    }
    for i in start..=last {
        if slices_equal_rstrip(&lines[i..i + context.len()], context) {
            return Some((i, 1));
        }
    }
    for i in start..=last {
        if slices_equal(&lines[i..i + context.len()], context) {
            return Some((i, 100));
        }
    }
    None
}

fn slices_equal(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

fn slices_equal_rstrip(a: &[String], b: &[String]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| rstrip_spaces(x) == rstrip_spaces(y))
}

fn slices_equal_strip(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.trim() == y.trim())
}

fn rstrip_spaces(line: &str) -> &str {
    line.trim_end()
}

// --- inline tests ---------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_like_python_handles_lf_crlf_cr() {
        let lines = split_lines_like_python("a\nb\r\nc\rd");
        assert_eq!(lines, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn split_lines_like_python_keeps_trailing_fragment() {
        let lines = split_lines_like_python("a\nb");
        assert_eq!(lines, vec!["a", "b"]);
    }

    #[test]
    fn text_to_patch_auto_prepends_begin_sentinel() {
        let text = "*** Add File: a.txt\n+hello\n*** End Patch\n";
        let (patch, _fuzz) = text_to_patch(text, &std::collections::HashMap::new()).unwrap();
        assert!(patch.actions.contains_key(&PathBuf::from("a.txt")));
    }

    #[test]
    fn text_to_patch_auto_appends_end_sentinel() {
        let text = "*** Begin Patch\n*** Add File: a.txt\n+hello\n";
        let (patch, _fuzz) = text_to_patch(text, &std::collections::HashMap::new()).unwrap();
        assert!(patch.actions.contains_key(&PathBuf::from("a.txt")));
    }

    #[test]
    fn text_to_patch_rejects_unknown_action_header() {
        let text = "*** Begin Patch\n*** Frobnicate: a.txt\n*** End Patch\n";
        let err = text_to_patch(text, &std::collections::HashMap::new()).unwrap_err();
        assert!(matches!(err, ParseError::UnknownLine { .. }));
    }

    #[test]
    fn update_on_missing_file_with_only_additions_becomes_add() {
        let files = std::collections::HashMap::new();
        let text = "*** Begin Patch\n*** Update File: new.txt\n+brand new\n*** End Patch\n";
        let (patch, _fuzz) = text_to_patch(text, &files).unwrap();
        let action = &patch.actions[&PathBuf::from("new.txt")];
        assert_eq!(action.action_type, ActionType::Add);
        assert_eq!(action.new_file.as_deref(), Some("brand new"));
    }

    #[test]
    fn update_on_missing_file_with_context_is_rejected() {
        // A blank line in the patch body becomes a single-element
        // context (matches the empty original via strip). The
        // subsequent `+ins` produces a chunk whose orig_index is
        // 1, so `is_only_additions` is false → fires
        // `UpdateMissingWithContext` because the file is absent
        // from `current_files`.
        let text = "*** Begin Patch\n*** Update File: ghost.txt\n\n+ins\n*** End Patch\n";
        let err = text_to_patch(text, &std::collections::HashMap::new()).unwrap_err();
        assert!(matches!(err, ParseError::UpdateMissingWithContext { .. }));
    }

    #[test]
    fn peek_next_section_skips_unknown_sentinels_and_at_at() {
        let lines = split_lines_like_python("@@ header\n*** Mystery: x\n context\n-foo\n+bar\n");
        let (old, chunks, _end, _eof, err) = peek_next_section(&lines, 0);
        assert!(err.is_none());
        // `old` accumulates both context AND deletion lines —
        // it represents the section's anchor text in the
        // original file (matching `srd/patch.go::peekNextSection`).
        assert_eq!(old, vec!["context", "foo"]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].del_lines, vec!["foo"]);
        assert_eq!(chunks[0].ins_lines, vec!["bar"]);
    }

    #[test]
    fn peek_next_section_collects_eof_anchor() {
        let lines = split_lines_like_python(" context\n-foo\n+bar\n*** End of File\n");
        let (_old, _chunks, end, eof, err) = peek_next_section(&lines, 0);
        assert!(err.is_none());
        assert!(eof);
        // EOF sentinel consumed.
        assert_eq!(end, lines.len());
    }

    #[test]
    fn peek_next_section_treats_unprefixed_lines_as_context() {
        // Two unprefixed lines, no deletes or insertions — they
        // both fold into `old` as raw content (no artificial
        // leading space; mirrors the Go reference).
        let lines = split_lines_like_python("alpha\nbeta\n");
        let (old, chunks, _end, _eof, err) = peek_next_section(&lines, 0);
        assert!(err.is_none());
        assert_eq!(old, vec!["alpha", "beta"]);
        assert!(chunks.is_empty());
    }

    #[test]
    fn find_context_strip_layer_wins_when_whitespace_differs() {
        // The strip layer trims both sides, so a context line
        // whose trailing whitespace differs from the file still
        // matches at fuzz=0.
        let lines = vec!["a".to_owned(), "b   ".to_owned(), "c".to_owned()];
        let context = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let (idx, fuzz) = find_context_core(&lines, &context, 0).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(fuzz, 0);
    }

    #[test]
    fn find_context_strip_layer_handles_whitespace_padding() {
        // Padding-only differences still match at fuzz=0 —
        // locks the layer-order invariant from the Go reference
        // (strip ⊇ rstrip ⊇ strict).
        let lines = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let context = vec![" b ".to_owned(), " c ".to_owned()];
        let (idx, fuzz) = find_context_core(&lines, &context, 1).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(fuzz, 0);
    }

    #[test]
    fn find_context_returns_none_when_nothing_matches() {
        let lines = vec!["alpha".to_owned(), "beta".to_owned()];
        let context = vec!["x".to_owned(), "y".to_owned(), "z".to_owned()];
        assert!(find_context_core(&lines, &context, 0).is_none());
    }

    #[test]
    fn find_context_eof_anchor_uses_eof_position() {
        let lines = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let context = vec!["b".to_owned(), "c".to_owned()];
        let (idx, _fuzz) = find_context(&lines, &context, 0, true).unwrap();
        assert_eq!(idx, 1);
    }

    #[test]
    fn find_context_eof_anchor_falls_back_to_start_with_penalty() {
        let lines = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        // Match only exists at index 0 but we anchor to EOF.
        let context = vec!["a".to_owned(), "b".to_owned()];
        let (idx, fuzz) = find_context(&lines, &context, 0, true).unwrap();
        assert_eq!(idx, 0);
        assert!(fuzz >= 10_000);
    }

    #[test]
    fn duplicate_action_is_rejected() {
        // Two `*** Add File:` for the same path reaches the
        // duplicate check before any matching error.
        let text = "*** Begin Patch\n*** Add File: a.txt\n+first\n*** Add File: a.txt\n+second\n*** End Patch\n";
        let err = text_to_patch(text, &std::collections::HashMap::new()).unwrap_err();
        assert!(matches!(err, ParseError::DuplicateAction { .. }));
    }

    #[test]
    fn delete_missing_file_is_rejected() {
        let text = "*** Begin Patch\n*** Delete File: ghost.txt\n*** End Patch\n";
        let err = text_to_patch(text, &std::collections::HashMap::new()).unwrap_err();
        assert!(matches!(err, ParseError::DeleteMissingFile { .. }));
    }
}
