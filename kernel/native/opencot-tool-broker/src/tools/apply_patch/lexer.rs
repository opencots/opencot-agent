// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Lexer for the apply_patch wire format.
//!
//! Grammar (per `docs/agents/plans/m2-m5-tools.md` M3.1):
//!
//! ```text
//! patch       ::= '*** Begin Patch' LF line* '*** End Patch'
//! line        ::= action_line | context_line | '+' | '-' | ' '
//! action_line ::= '*** ' ACTION ' ***'
//! ACTION      ::= 'Add File' ':' PATH
//!              |  'Delete File' ':' PATH
//!              |  'Update File' ':' PATH
//!              |  'Move to' ':' NEW_PATH    (only after Update File)
//! context_line ::= ' ' CONTEXT    (leading space)
//! added_line   ::= '+' CONTENT
//! removed_line ::= '-' CONTENT
//! HUNK_START   ::= '@@' (CLASS | FUNCTION)?           (opt hunk header)
//! ```
//!
//! The lexer is intentionally line-oriented and forgiving: it does
//! not enforce the structural invariants (`*** End Patch` exists,
//! `Move to` only follows `Update File`, etc.) — those are the
//! parser's job.

use std::path::PathBuf;

/// A single logical line in the patch, pre-parse.
///
/// Bare lines without a leading prefix (`+`, `-`, ` `) and that are
/// not action / hunk / `@@` markers are surfaced as [`Token::Blank`]
/// so the parser can fold them into a context line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Begin,
    End,
    ActionAddFile(PathBuf),
    ActionDeleteFile(PathBuf),
    ActionUpdateFile(PathBuf),
    ActionMoveTo(PathBuf),
    HunkHeader(Option<String>),
    Add(String),
    Remove(String),
    Context(String),
    Blank,
    /// Lines that don't fit any of the above — kept around so the
    /// parser can include them in a "did you mean" diagnostic. The
    /// parser never fails the patch solely because of an Unknown
    /// line; it raises a [`ParseError::UnknownAction`] only when an
    /// action marker is malformed.
    Unknown(String),
}

/// Lex a complete patch string. Caller is expected to validate the
/// surrounding `*** Begin Patch` / `*** End Patch` markers.
pub fn lex(patch: &str) -> Vec<Token> {
    let mut out = Vec::new();
    for raw_line in split_keep_eol(patch) {
        // `split_keep_eol` retains the trailing `\n` (or `\r\n`) so
        // we strip it before dispatching on the prefix.
        let (line, had_eol) = strip_trailing_eol(raw_line);
        if !had_eol && line.is_empty() {
            // Trailing blank line after the last `\n` — only the
            // final empty string is treated this way. Patch bodies
            // never legitimately end with a bare empty line.
            continue;
        }
        let token = classify_line(line);
        if matches!(token, Token::Blank) && had_eol {
            out.push(Token::Context(String::new()));
        } else {
            out.push(token);
        }
    }
    out
}

fn classify_line(line: &str) -> Token {
    // Action header — `*** Add File:`, `*** Update File:`, etc.
    if let Some(rest) = line.strip_prefix("*** ") {
        let rest = rest.trim_end();
        if rest == "Begin Patch" {
            return Token::Begin;
        }
        if rest == "End Patch" {
            return Token::End;
        }
        if let Some(path) = rest.strip_prefix("Add File:") {
            return Token::ActionAddFile(PathBuf::from(path.trim()));
        }
        if let Some(path) = rest.strip_prefix("Delete File:") {
            return Token::ActionDeleteFile(PathBuf::from(path.trim()));
        }
        if let Some(path) = rest.strip_prefix("Update File:") {
            return Token::ActionUpdateFile(PathBuf::from(path.trim()));
        }
        if let Some(path) = rest.strip_prefix("Move to:") {
            return Token::ActionMoveTo(PathBuf::from(path.trim()));
        }
        return Token::Unknown(line.to_owned());
    }
    // Optional hunk header — `@@` or `@@ class Foo`.
    if let Some(rest) = line.strip_prefix("@@") {
        let header = rest.trim();
        return Token::HunkHeader(if header.is_empty() {
            None
        } else {
            Some(header.to_owned())
        });
    }
    // Body lines — every body line carries a single-character prefix.
    match line.chars().next() {
        Some('+') => Token::Add(line[1..].to_owned()),
        Some('-') => Token::Remove(line[1..].to_owned()),
        Some(' ') => Token::Context(line[1..].to_owned()),
        _ => {
            // Bare line with no recognised prefix. If it's empty
            // (within the patch body) the caller has already folded
            // it into a Context("") via `lex()`; anything else is
            // surfaced as Unknown so the parser can report it.
            if line.is_empty() {
                Token::Blank
            } else {
                Token::Unknown(line.to_owned())
            }
        }
    }
}

/// Iterate over `text` as lines, retaining the trailing `\n` (or `\r\n`)
/// on each line so callers can distinguish "absent" from "present but
/// empty".
fn split_keep_eol(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            // `i + 1` is the offset just past the `\n`, regardless of
            // whether the previous byte was `\r`. The full slice
            // (including `\r\n` if present) stays attached to the
            // emitted line.
            let end = i + 1;
            lines.push(&text[start..end]);
            start = end;
            i = end;
        } else {
            i += 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Strip the trailing EOL (if any) and return the body + a flag.
fn strip_trailing_eol(line: &str) -> (&str, bool) {
    if let Some(stripped) = line.strip_suffix("\r\n") {
        (stripped, true)
    } else if let Some(stripped) = line.strip_suffix('\n') {
        (stripped, true)
    } else {
        (line, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_a_minimal_add_patch() {
        let patch = "*** Begin Patch
*** Add File: hello.txt
+hello world
*** End Patch
";
        let tokens = lex(patch);
        assert_eq!(
            tokens,
            vec![
                Token::Begin,
                Token::ActionAddFile(PathBuf::from("hello.txt")),
                Token::Add("hello world".to_owned()),
                Token::End,
            ]
        );
    }

    #[test]
    fn lexes_update_with_hunk_header() {
        let patch = "*** Begin Patch
*** Update File: a.rs
@@ fn main
 context
-old
+new
*** End Patch
";
        let tokens = lex(patch);
        assert_eq!(
            &tokens[..],
            &[
                Token::Begin,
                Token::ActionUpdateFile(PathBuf::from("a.rs")),
                Token::HunkHeader(Some("fn main".to_owned())),
                Token::Context("context".to_owned()),
                Token::Remove("old".to_owned()),
                Token::Add("new".to_owned()),
                Token::End,
            ]
        );
    }

    #[test]
    fn empty_body_lines_become_empty_context() {
        let patch = "*** Begin Patch
*** Update File: a.txt

*** End Patch
";
        let tokens = lex(patch);
        assert!(matches!(tokens[2], Token::Context(ref s) if s.is_empty()));
    }

    #[test]
    fn crlf_line_endings_round_trip() {
        let patch = "*** Begin Patch\r\n*** Add File: a.txt\r\n+ line\r\n*** End Patch\r\n";
        let tokens = lex(patch);
        // Each EOL-tagged line should yield a non-Blank token.
        assert!(tokens.iter().all(|t| !matches!(t, Token::Blank)));
        assert_eq!(tokens.len(), 4);
    }

    #[test]
    fn unknown_action_is_flagged_not_silently_dropped() {
        let patch = "*** Begin Patch
*** Frobnicate: x
*** End Patch
";
        let tokens = lex(patch);
        assert!(matches!(tokens[1], Token::Unknown(_)));
    }
}
