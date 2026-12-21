// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Tokenization, phrase quoting and HTML text extraction for the knowledge
//! base.
//!
//! The index stores space-separated normalized tokens. CJK ideographs become
//! one token each so multi-character bridge terms are matched as FTS5 phrases
//! (`"核 心"`); Latin/digit runs stay whole lowercase tokens. This is the
//! dependency-free approximation of SAG-Wiki's jieba tokenizer used for P1.

use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

pub fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() && !is_cjk(ch)
}

/// Tokens for the FTS index. CJK characters are separate tokens; Latin words
/// shorter than two characters are dropped.
pub fn index_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut run = String::new();
    let flush = |run: &mut String, tokens: &mut Vec<String>| {
        if !run.is_empty() {
            let value = run.to_lowercase();
            if value.chars().count() >= 2 {
                tokens.push(value);
            }
            run.clear();
        }
    };
    for ch in text.chars() {
        if is_cjk(ch) {
            flush(&mut run, &mut tokens);
            tokens.push(ch.to_string());
        } else if is_word_char(ch) {
            run.push(ch);
        } else {
            flush(&mut run, &mut tokens);
        }
    }
    flush(&mut run, &mut tokens);
    tokens
}

pub fn index_text(text: &str) -> String {
    index_tokens(text).join(" ")
}

/// Query terms: Latin words plus CJK bigrams (falling back to a single CJK
/// character for a one-character run). Phrases are matched against the
/// tokenized index.
pub fn query_terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    let mut run = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    fn flush_latin(run: &mut String, terms: &mut Vec<String>, seen: &mut HashSet<String>) {
        if !run.is_empty() {
            let value = run.to_lowercase();
            if value.chars().count() >= 2 && seen.insert(value.clone()) {
                terms.push(value);
            }
            run.clear();
        }
    }
    fn flush_cjk(
        cjk_run: &mut Vec<char>,
        terms: &mut Vec<String>,
        seen: &mut HashSet<String>,
    ) {
        if cjk_run.is_empty() {
            return;
        }
        if cjk_run.len() == 1 {
            let value = cjk_run[0].to_string();
            if seen.insert(value.clone()) {
                terms.push(value);
            }
        } else {
            for pair in cjk_run.windows(2) {
                let value = format!("{} {}", pair[0], pair[1]);
                if seen.insert(value.clone()) {
                    terms.push(value);
                }
            }
        }
        cjk_run.clear();
    }

    for ch in text.chars() {
        if is_cjk(ch) {
            flush_latin(&mut run, &mut terms, &mut seen);
            cjk_run.push(ch);
        } else if is_word_char(ch) {
            flush_cjk(&mut cjk_run, &mut terms, &mut seen);
            run.push(ch);
        } else {
            flush_latin(&mut run, &mut terms, &mut seen);
            flush_cjk(&mut cjk_run, &mut terms, &mut seen);
        }
    }
    flush_latin(&mut run, &mut terms, &mut seen);
    flush_cjk(&mut cjk_run, &mut terms, &mut seen);
    terms.truncate(80);
    terms
}

/// Candidate terms extracted from seed text, preserving repeated occurrences so
/// term frequency can be counted. Includes Latin words, CJK bigrams/trigrams
/// and capitalized Latin name phrases.
pub fn seed_terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut run = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    fn flush_latin(run: &mut String, terms: &mut Vec<String>) {
        if !run.is_empty() {
            let value = run.to_lowercase();
            if value.chars().count() >= 2 {
                terms.push(value);
            }
            run.clear();
        }
    }
    fn flush_cjk(cjk_run: &mut Vec<char>, terms: &mut Vec<String>) {
        match cjk_run.len() {
            0 => {}
            1 => {}
            2 => terms.push(format!("{} {}", cjk_run[0], cjk_run[1])),
            _ => {
                for pair in cjk_run.windows(2) {
                    terms.push(format!("{} {}", pair[0], pair[1]));
                }
                for triple in cjk_run.windows(3) {
                    terms.push(format!("{} {} {}", triple[0], triple[1], triple[2]));
                }
            }
        }
        cjk_run.clear();
    }

    for ch in text.chars() {
        if is_cjk(ch) {
            flush_latin(&mut run, &mut terms);
            cjk_run.push(ch);
        } else if is_word_char(ch) {
            flush_cjk(&mut cjk_run, &mut terms);
            run.push(ch);
        } else {
            flush_latin(&mut run, &mut terms);
            flush_cjk(&mut cjk_run, &mut terms);
        }
    }
    flush_latin(&mut run, &mut terms);
    flush_cjk(&mut cjk_run, &mut terms);

    for phrase in name_phrases(text) {
        let tokens = index_tokens(&phrase);
        if tokens.len() >= 2 {
            terms.push(tokens.join(" "));
        }
    }
    terms
}

fn name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b[A-Z][A-Za-z]{1,}(?:[ \t]+[A-Z][A-Za-z]{1,})+\b").expect("static regex")
    })
}

pub fn name_phrases(text: &str) -> Vec<String> {
    name_regex()
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Quote one token/phrase for an FTS5 MATCH expression. Terms are stored as
/// space-separated tokens, so `"a b"` is an FTS5 phrase over adjacent tokens.
pub fn quote_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

pub fn match_query(text: &str) -> String {
    query_terms(text)
        .iter()
        .map(|term| quote_phrase(term))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Split into sentence-like chunks for expansion-context scoring.
pub fn sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    for (index, ch) in chars.iter().enumerate() {
        current.push(*ch);
        let end = match ch {
            '。' | '！' | '？' | '!' | '?' | '\n' => true,
            '.' => {
                let followed_by_space = chars
                    .get(index + 1)
                    .map(|next| next.is_whitespace())
                    .unwrap_or(true);
                if !followed_by_space {
                    false
                } else {
                    // "J. R. Smith" is one sentence: a single-letter initial
                    // before the period does not end it.
                    let before = current[..current.len() - 1].trim_end();
                    let last_word = before.rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
                    !(last_word.chars().count() == 1
                        && last_word.chars().all(|c| c.is_ascii_uppercase()))
                }
            }
            _ => false,
        };
        if end {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            current.clear();
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

pub fn html_title(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("regex"));
    re.captures(html)
        .and_then(|caps| caps.get(1))
        .map(|m| decode_entities(m.as_str()).trim().to_string())
        .filter(|value| !value.is_empty())
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}

/// Strip scripts/styles/tags and decode the common entities. Good enough for
/// fetched HTML documents; heavy DOM extraction is a later refinement.
pub fn html_to_text(html: &str) -> String {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static STYLE: OnceLock<Regex> = OnceLock::new();
    static TAGS: OnceLock<Regex> = OnceLock::new();
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let script = SCRIPT.get_or_init(|| Regex::new(r"(?is)<script[^>]*>.*?</script>").unwrap());
    let style = STYLE.get_or_init(|| Regex::new(r"(?is)<style[^>]*>.*?</style>").unwrap());
    let tags = TAGS.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());
    let space = SPACE.get_or_init(|| Regex::new(r"[ \t]+").unwrap());
    let stripped = script.replace_all(html, " ");
    let stripped = style.replace_all(&stripped, " ");
    let stripped = tags.replace_all(&stripped, "\n");
    let decoded = decode_entities(&stripped);
    let normalized = space.replace_all(&decoded, " ");
    normalized
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_terms_are_phrases_over_character_tokens() {
        assert_eq!(index_text("核心组件 v2"), "核 心 组 件 v2");
        assert_eq!(query_terms("核心组件"), vec!["核 心", "心 组", "组 件"]);
        assert!(seed_terms("核心组件").contains(&"核 心".to_string()));
        assert!(seed_terms("核心组件").contains(&"核 心 组".to_string()));
        assert_eq!(quote_phrase("核 心"), "\"核 心\"");
    }

    #[test]
    fn latin_names_and_hyphenated_words_survive() {
        let terms = seed_terms("New York and SQLite-FTS5");
        assert!(terms.contains(&"new york".to_string()));
        assert!(terms.contains(&"sqlite".to_string()));
        assert!(terms.contains(&"fts5".to_string()));
    }

    #[test]
    fn sentence_split_keeps_chinese_and_english_boundaries() {
        assert_eq!(
            sentences("J. R. Smith arrived. Help! 这是中文。下一句"),
            vec!["J. R. Smith arrived.", "Help!", "这是中文。", "下一句"]
        );
        assert_eq!(
            sentences("J. R. Smith arrived. Help!"),
            vec!["J. R. Smith arrived.", "Help!"]
        );
    }

    #[test]
    fn html_to_text_drops_scripts_and_keeps_body() {
        let html = "<html><head><title>Doc</title><style>x{}</style></head><body><h1>Hi</h1><p>Hello &amp; bye</p><script>bad()</script></body></html>";
        assert_eq!(html_title(html).as_deref(), Some("Doc"));
        let text = html_to_text(html);
        assert!(text.contains("Hi"));
        assert!(text.contains("Hello & bye"));
        assert!(!text.contains("bad()"));
        assert!(!text.contains("<h1>"));
    }
}
