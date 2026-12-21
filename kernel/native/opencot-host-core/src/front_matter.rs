// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The `---` front matter block, parsed once for every file that has one.
//!
//! A deliberately tiny reader: `key: value` lines between two `---` fences, and
//! the body after them. A real YAML dependency would be more surface than the
//! six scalar keys this product writes, and anything it does not understand is
//! ignored rather than rejected — a file with an extra key must still load,
//! because the file is the one a person edits by hand.
//!
//! Two consumers, one parser: `agents` (name / description / model /
//! tool-policy / skills / avatar) and, later, anything else that decides to put
//! metadata in a markdown file. `subagent.rs` still has its own copy; it is left
//! alone on purpose, because rewriting a working parser to share six lines is a
//! worse trade than the duplication.
//!
//! Keys are compared case-insensitively and with `-` folded to `_`, so
//! `tool-policy:`, `tool_policy:` and `Tool-Policy:` are one key. A person
//! writing front matter should not have to remember which spelling the code
//! picked.

use std::collections::BTreeMap;

/// A parsed file: the key/value pairs and the body that follows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatter {
    entries: BTreeMap<String, String>,
    body: String,
}

impl FrontMatter {
    /// Every key, in a stable order — mostly so a test can assert what was read.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// One value, trimmed and unquoted.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(&normalise(key)).map(String::as_str)
    }

    /// The body after the closing fence, with the leading blank lines gone.
    pub fn body(&self) -> &str {
        &self.body
    }

    /// A comma- or bracket-separated list, e.g. `skills: a, b` or `[a, b]`.
    ///
    /// Two spellings because two are natural to type, and a list that silently
    /// failed to split would turn one skill id into `"a, b"` — a value that
    /// looks plausible and matches nothing.
    pub fn list(&self, key: &str) -> Vec<String> {
        let Some(raw) = self.get(key) else {
            return Vec::new();
        };
        raw.trim_matches(|ch| ch == '[' || ch == ']')
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// `Tool-Policy` / `tool_policy` / ` tool-policy ` are one key.
fn normalise(key: &str) -> String {
    key.trim().to_ascii_lowercase().replace('-', "_")
}

/// Parse a file. A file with no front matter is all body and no keys, which is
/// a valid document — not an error.
pub fn parse(text: &str) -> FrontMatter {
    let mut entries = BTreeMap::new();
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return FrontMatter {
            entries,
            body: trimmed.to_string(),
        };
    };
    // The closing fence must start its own line, or a `---` inside a paragraph
    // would end the block early.
    let Some(end) = rest.find("\n---") else {
        // An unterminated fence is a broken header, not a document whose body
        // starts with `---`. Treating it as body keeps the text visible instead
        // of silently discarding the whole file.
        return FrontMatter {
            entries,
            body: trimmed.to_string(),
        };
    };
    let front = &rest[..end];
    let after = &rest[end + 4..];
    for line in front.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'').trim();
        let key = normalise(key);
        if key.is_empty() {
            continue;
        }
        // Last one wins: a duplicated key is a mistake, and taking the later
        // value is what a person editing the file would expect.
        entries.insert(key, value.to_string());
    }
    FrontMatter {
        entries,
        body: after.trim_start_matches(['\r', '\n']).to_string(),
    }
}

/// Wrap `body` in a front matter block carrying `entries`.
///
/// Values that would break the one-line format are flattened rather than
/// escaped: a newline in a description becomes a space. A field that cannot be
/// written must not be silently dropped, so this never omits a key — it writes
/// what it can and the reader sees the flattened value.
pub fn render(entries: &[(&str, String)], body: &str) -> String {
    let mut out = String::from("---\n");
    for (key, value) in entries {
        let flat = value.replace(['\r', '\n'], " ").trim().to_string();
        out.push_str(&format!("{key}: {flat}\n"));
    }
    out.push_str("---\n\n");
    out.push_str(body.trim_start_matches(['\r', '\n']));
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_front_matter_is_all_body() {
        let parsed = parse("# Role\n\nYou review diffs.\n");
        assert_eq!(parsed.get("name"), None);
        assert_eq!(parsed.body(), "# Role\n\nYou review diffs.\n");
    }

    #[test]
    fn keys_are_read_case_and_dash_insensitively() {
        let parsed = parse("---\nName: Reviewer\nTool-Policy: p\nmodel: m\n---\nbody\n");
        assert_eq!(parsed.get("name"), Some("Reviewer"));
        assert_eq!(parsed.get("tool-policy"), Some("p"));
        assert_eq!(parsed.get("tool_policy"), Some("p"));
        assert_eq!(parsed.get("model"), Some("m"));
        assert_eq!(parsed.body(), "body\n");
    }

    #[test]
    fn a_list_splits_in_both_spellings_and_never_yields_one_joined_id() {
        let parsed = parse("---\nskills: a, b\nother: [c, d]\n---\n");
        assert_eq!(parsed.list("skills"), vec!["a", "b"]);
        assert_eq!(parsed.list("other"), vec!["c", "d"]);
        assert!(parsed.list("absent").is_empty());
    }

    #[test]
    fn an_unterminated_fence_keeps_the_text_visible() {
        // A half-written header must not make the whole file disappear.
        let parsed = parse("---\nname: Reviewer\n# Role\n");
        assert_eq!(parsed.get("name"), None);
        assert!(parsed.body().contains("# Role"));
    }

    #[test]
    fn a_horizontal_rule_inside_the_body_does_not_close_the_block() {
        // The closing fence has to start its own line; `---` mid-paragraph is
        // text. Here the first `\n---` is the real fence.
        let parsed = parse("---\nname: R\n---\ntext\n---\nmore\n");
        assert_eq!(parsed.get("name"), Some("R"));
        assert_eq!(parsed.body(), "text\n---\nmore\n");
    }

    #[test]
    fn render_round_trips_and_flattens_newlines() {
        let text = render(
            &[("name", "Reviewer".into()), ("description", "a\nb".into())],
            "# Role\n",
        );
        let parsed = parse(&text);
        assert_eq!(parsed.get("name"), Some("Reviewer"));
        assert_eq!(parsed.get("description"), Some("a b"));
        assert_eq!(parsed.body(), "# Role\n");
    }
}
