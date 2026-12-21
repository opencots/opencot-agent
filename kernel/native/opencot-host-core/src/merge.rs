// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Three-way line merge, for files a person may have edited.
//!
//! The shape of the problem: we ship `agents/<name>.md`, the user edits their
//! copy, and a later version wants to install a new one. Overwriting silently
//! throws their edit away; keeping theirs forever means the product can never
//! fix a shipped file. A three-way merge is the only answer that does not have
//! to choose — the baseline (what we shipped last time) is what separates "they
//! changed this" from "we changed this".
//!
//! Deliberately line-based and deliberately refusing to guess: when both sides
//! touched the same region and disagree, this returns [`Merge::Conflict`] rather
//! than a file with conflict markers. The caller keeps the user's copy and
//! writes ours beside it, which is recoverable; markers inside a markdown file
//! the agent reads are not.

/// What a merge decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merge {
    /// The two sides combined cleanly. The string is the merged file.
    Clean(String),
    /// Both sides changed the same region differently.
    Conflict,
}

/// A contiguous run of `base` lines that one side replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    start: usize,
    end: usize,
    lines: Vec<String>,
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// `table[i][j]` is the LCS length of `base[i..]` and `other[j..]`.
fn lcs_table(base: &[String], other: &[String]) -> Vec<Vec<usize>> {
    let mut table = vec![vec![0usize; other.len() + 1]; base.len() + 1];
    for i in (0..base.len()).rev() {
        for j in (0..other.len()).rev() {
            table[i][j] = if base[i] == other[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    table
}

/// The regions of `base` that `other` replaces, in base order.
fn changes(base: &[String], other: &[String]) -> Vec<Change> {
    let table = lcs_table(base, other);
    let mut out: Vec<Change> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    let mut current: Option<Change> = None;

    while i < base.len() || j < other.len() {
        if i < base.len() && j < other.len() && base[i] == other[j] {
            if let Some(change) = current.take() {
                out.push(change);
            }
            i += 1;
            j += 1;
            continue;
        }
        let change = current.get_or_insert(Change {
            start: i,
            end: i,
            lines: Vec::new(),
        });
        let consume_base = j >= other.len() || (i < base.len() && table[i + 1][j] >= table[i][j + 1]);
        if consume_base {
            i += 1;
            change.end = i;
        } else {
            change.lines.push(other[j].clone());
            j += 1;
        }
    }
    if let Some(change) = current {
        out.push(change);
    }
    out
}

fn overlaps(left: &Change, right: &Change) -> bool {
    // Two insertions at the same point count as overlapping: two different texts
    // claiming the same spot is exactly the case a person has to decide.
    left.start == right.start || (left.start < right.end && right.start < left.end)
}

/// Merge `local` and `incoming`, both derived from `base`.
pub fn three_way(base: &str, local: &str, incoming: &str) -> Merge {
    let base_lines = lines(base);
    let mut local_changes = changes(&base_lines, &lines(local)).into_iter().peekable();
    let mut incoming_changes = changes(&base_lines, &lines(incoming))
        .into_iter()
        .peekable();

    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    loop {
        let take_local = match (local_changes.peek(), incoming_changes.peek()) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(left), Some(right)) => {
                if overlaps(left, right) {
                    if left.lines == right.lines {
                        // Agreement: emit once and skip both.
                        out.extend_from_slice(&base_lines[cursor..left.start]);
                        out.extend(left.lines.iter().cloned());
                        cursor = left.end.max(right.end);
                        local_changes.next();
                        incoming_changes.next();
                        continue;
                    }
                    return Merge::Conflict;
                }
                left.start <= right.start
            }
        };
        let change = if take_local {
            local_changes.next().expect("local change")
        } else {
            incoming_changes.next().expect("incoming change")
        };
        if change.start < cursor {
            // The earlier side already rewrote this region; applying this one on
            // top would duplicate lines rather than merge them.
            return Merge::Conflict;
        }
        out.extend_from_slice(&base_lines[cursor..change.start]);
        out.extend(change.lines.iter().cloned());
        cursor = change.end;
    }
    out.extend_from_slice(&base_lines[cursor..]);

    let mut text = out.join("\n");
    if local.ends_with('\n') || incoming.ends_with('\n') {
        text.push('\n');
    }
    Merge::Clean(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "name: explore\ntools: [a, b]\n\nBe careful.\n";

    #[test]
    fn neither_side_changed_keeps_the_base() {
        assert_eq!(three_way(BASE, BASE, BASE), Merge::Clean(BASE.to_owned()));
    }

    #[test]
    fn one_side_alone_wins() {
        let local = "name: explore\ntools: [a, b, c]\n\nBe careful.\n";
        let incoming = "name: explore\ntools: [a, b]\n\nBe careful, always.\n";
        assert_eq!(three_way(BASE, local, BASE), Merge::Clean(local.to_owned()));
        assert_eq!(
            three_way(BASE, BASE, incoming),
            Merge::Clean(incoming.to_owned())
        );
    }

    #[test]
    fn different_regions_from_both_sides_are_combined() {
        let local = "name: explore\ntools: [a, b, c]\n\nBe careful.\n";
        let incoming = "name: explore\ntools: [a, b]\n\nBe careful, always.\n";
        assert_eq!(
            three_way(BASE, local, incoming),
            Merge::Clean("name: explore\ntools: [a, b, c]\n\nBe careful, always.\n".to_owned())
        );
    }

    #[test]
    fn the_same_edit_on_both_sides_is_not_a_conflict() {
        let same = "name: explore\ntools: [a, b, z]\n\nBe careful.\n";
        assert_eq!(three_way(BASE, same, same), Merge::Clean(same.to_owned()));
    }

    #[test]
    fn different_edits_to_the_same_line_conflict_rather_than_guess() {
        let local = "name: explore\ntools: [a]\n\nBe careful.\n";
        let incoming = "name: explore\ntools: [a, b, c]\n\nBe careful.\n";
        assert_eq!(three_way(BASE, local, incoming), Merge::Conflict);
    }

    #[test]
    fn an_append_on_one_side_survives_the_other_sides_edit() {
        let local = format!("{BASE}\n## Local note\nkeep this\n");
        let incoming = "name: explore\ntools: [a, b]\n\nBe careful, always.\n";
        match three_way(BASE, &local, incoming) {
            Merge::Clean(merged) => {
                assert!(merged.contains("## Local note"), "{merged}");
                assert!(merged.contains("Be careful, always."), "{merged}");
            }
            Merge::Conflict => panic!("an append should not conflict with an earlier edit"),
        }
    }
}
