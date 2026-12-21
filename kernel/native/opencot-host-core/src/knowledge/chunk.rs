// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Sentence-aware chunking with heading context and source line anchors.
//!
//! Target size follows SAG-Wiki's knowledge index (~2200 characters); the
//! actual unit is chars here, which is close enough for CJK/Latin mixed text
//! and keeps the chunker dependency-free. A chunk never spans source lines
//! mid-way unless a single line is longer than the target.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChunkDraft {
    pub heading: String,
    pub content: String,
    pub start_line: i64,
    pub end_line: i64,
    pub start_offset: i64,
    pub end_offset: i64,
}

pub const DEFAULT_CHUNK_CHARS: usize = 2200;

fn flush_chunk(
    chunks: &mut Vec<ChunkDraft>,
    heading: &str,
    buffer: &mut String,
    start_line: i64,
    end_line: i64,
    start_offset: i64,
    end_offset: i64,
) {
    let content = buffer.trim();
    if !content.is_empty() {
        chunks.push(ChunkDraft {
            heading: heading.to_string(),
            content: content.to_string(),
            start_line,
            end_line,
            start_offset,
            end_offset,
        });
    }
    buffer.clear();
}

/// Split a long single line into pieces close to `target` characters,
/// preferring sentence punctuation near the cut point.
fn split_long_line(line: &str, target: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut pieces = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + target).min(chars.len());
        if end == chars.len() {
            pieces.push(chars[start..end].iter().collect());
            break;
        }
        let mut cut = end;
        let floor = start + target / 2;
        for index in (floor..end).rev() {
            if matches!(chars[index], '。' | '！' | '？' | '!' | '?' | '.') {
                cut = index + 1;
                break;
            }
        }
        pieces.push(chars[start..cut].iter().collect());
        start = cut;
    }
    pieces
}

pub fn chunk_document(text: &str, target_chars: usize) -> Vec<ChunkDraft> {
    let target = target_chars.max(200);
    let mut chunks = Vec::new();
    let mut headings: Vec<(usize, String)> = Vec::new();
    let mut current_heading = String::new();
    let mut buffer = String::new();
    let mut buffer_chars = 0usize;
    let mut start_line = 0i64;
    let mut end_line = 0i64;
    let mut start_offset = 0i64;
    let mut end_offset = 0i64;

    let mut offset = 0i64;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let line_no = (index + 1) as i64;
        let line_len = raw.len() as i64;
        let line = raw.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix('#') {
            let level = trimmed.chars().take_while(|ch| *ch == '#').count();
            let title = rest.trim().trim_start_matches('#').trim().to_string();
            if !title.is_empty() {
                // A new heading starts a new section: close the previous
                // section so its chunks carry the heading they actually belong to.
                if buffer_chars > 0 {
                    flush_chunk(
                        &mut chunks,
                        &current_heading,
                        &mut buffer,
                        start_line,
                        end_line,
                        start_offset,
                        end_offset,
                    );
                    buffer_chars = 0;
                }
                headings.retain(|(existing, _)| *existing < level);
                headings.push((level, title));
                current_heading = headings
                    .iter()
                    .map(|(_, title)| title.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ");
            }
        }

        let line_chars = line.chars().count();
        if buffer_chars > 0 && buffer_chars + line_chars > target {
            flush_chunk(
                &mut chunks,
                &current_heading,
                &mut buffer,
                start_line,
                end_line,
                start_offset,
                end_offset,
            );
            buffer_chars = 0;
        }

        if line_chars > target {
            flush_chunk(
                &mut chunks,
                &current_heading,
                &mut buffer,
                start_line,
                end_line,
                start_offset,
                end_offset,
            );
            buffer_chars = 0;
            let pieces = split_long_line(line, target);
            for (piece_index, piece) in pieces.iter().enumerate() {
                let piece_start = offset + (piece_index * target) as i64;
                let piece_end = piece_start + piece.len() as i64;
                chunks.push(ChunkDraft {
                    heading: current_heading.clone(),
                    content: piece.trim().to_string(),
                    start_line: line_no,
                    end_line: line_no,
                    start_offset: piece_start,
                    end_offset: piece_end.min(offset + line_len),
                });
            }
            offset += line_len;
            continue;
        }

        if buffer_chars == 0 {
            start_line = line_no;
            start_offset = offset;
            if line.trim().is_empty() {
                offset += line_len;
                continue;
            }
        }
        buffer.push_str(raw);
        buffer_chars += line_chars;
        end_line = line_no;
        end_offset = offset + line_len;
        offset += line_len;
    }

    flush_chunk(
        &mut chunks,
        &current_heading,
        &mut buffer,
        start_line,
        end_line,
        start_offset,
        end_offset,
    );
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_target_and_tracks_heading_and_lines() {
        let text = "# Intro\nline one\n\nline two is here\n\n## Detail\nline three\nline four\n";
        let chunks = chunk_document(text, 200).into_iter().collect::<Vec<_>>();
        assert!(!chunks.is_empty());
        let first = &chunks[0];
        assert_eq!(first.heading, "Intro");
        assert_eq!(first.start_line, 1);
        assert!(first.content.contains("line one"));
        let joined = chunks
            .iter()
            .map(|chunk| chunk.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("line four"));
        assert!(chunks.iter().any(|chunk| chunk.heading == "Intro > Detail"));
    }

    #[test]
    fn long_single_line_is_split_without_loss() {
        let line = "这是一个很长的段落。".repeat(60);
        let chunks = chunk_document(&line, 200);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.content.chars().count() <= 200);
            assert!(!chunk.content.is_empty());
        }
        let total: usize = chunks.iter().map(|c| c.content.chars().count()).sum();
        assert!(total >= 500);
    }

    #[test]
    fn empty_document_yields_no_chunks() {
        assert!(chunk_document("   \n\n", 200).is_empty());
    }
}
