// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Query understanding: what is this question actually asking for?
//!
//! A search box and a conversation are different inputs. "上周我们定了什么"
//! shares no keyword with any stored fact, and "那个项目怎么样了" names nothing at
//! all — both would return nothing from a term-based index, which reads as "I
//! have no memory of that" rather than "I could not parse the question".
//!
//! So the query is parsed into the three hints a memory store can act on:
//!
//! - **entity** — the question names something we have an entity for. Recall
//!   anchors on it instead of searching text.
//! - **time** — the question is about a window. Recall filters by `observed_at`
//!   rather than by relevance.
//! - **coreference** — the question says "that one" and names nothing. Recall
//!   falls back to the thread's recent entities.
//!
//! Everything is a heuristic and none of it calls a model: this runs before
//! every turn, so it has to be cheap and it has to fail open — an unparsed
//! query is a topical search, which is what we did before this existed.

use regex::Regex;
use std::sync::OnceLock;

/// An entity the store knows about, in the shape the parser needs.
pub struct EntityHint {
    pub id: String,
    pub canonical_name: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedQuery {
    /// The text as typed.
    pub text: String,
    /// Search terms, already through the CJK segmenter.
    pub tokens: Vec<String>,
    /// Entity ids the question appears to name.
    pub entity_hints: Vec<String>,
    /// Half-open window `[start, end)` in epoch milliseconds.
    pub time_window: Option<(i64, i64)>,
    /// True when the window came from a word that names a period ("昨天", "上周",
    /// a date) rather than a vague one ("最近"). A vague word must not outrank a
    /// coreference: 「那个项目最近怎么样」 is a question about *that project*.
    pub time_is_explicit: bool,
    /// True when the question depends on something said earlier.
    pub coreference: bool,
}

/// What kind of recall this question needs.
#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    /// Anchor on these entities and take their recent facts.
    Entity(Vec<String>),
    /// A window: relevance matters less than "did it happen then".
    TimeWindow(i64, i64),
    /// "That project" — use the thread's recent entities.
    Coreference,
    /// Ordinary topical search.
    Topical,
}

fn time_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Only the shapes that carry a usable number. Bare "昨天" and friends
        // are matched by substring below.
        Regex::new(r"(?i)(?:最近|过去|近|last)\s*(\d+)\s*(天|日|小时|个小时|days?|hours?)|(\d{4})-(\d{1,2})-(\d{1,2})")
            .expect("static regex")
    })
}

/// Words that make a question depend on context. Deliberately short: a false
/// positive sends recall to the thread stack, which is a decent fallback, while
/// a false negative loses the question entirely.
const COREFERENCE_MARKERS: &[&str] = &[
    "那个", "这个", "那次", "这次", "前面", "刚才", "上述", "它", "他们", "她们",
    "该项目", "这事儿", "那事儿", "that one", "those", "it ", "the above",
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Window {
    Today,
    Yesterday,
    DayBefore,
    ThisWeek,
    LastWeek,
    ThisMonth,
    LastMonth,
    /// "刚才", "刚刚" — minutes to hours.
    Recent,
    /// "最近", "recently" — somewhere in the past few weeks. Bounds a period but
    /// does not name one, which is why it yields to a coreference.
    Vague,
}

fn relative_window(kind: Window, now: i64) -> (i64, i64) {
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 86_400_000;
    // Windows are relative offsets, not calendar boundaries. Recall only needs
    // "roughly that period", and a calendar-correct answer would drag in a date
    // library for a boundary nobody will notice.
    match kind {
        Window::Today => (now - DAY, now),
        Window::Yesterday => (now - 2 * DAY, now - DAY),
        Window::DayBefore => (now - 3 * DAY, now - 2 * DAY),
        Window::ThisWeek => (now - 7 * DAY, now),
        Window::LastWeek => (now - 14 * DAY, now - 7 * DAY),
        Window::ThisMonth => (now - 30 * DAY, now),
        Window::LastMonth => (now - 60 * DAY, now - 30 * DAY),
        Window::Recent => (now - 3 * HOUR, now),
        Window::Vague => (now - 30 * DAY, now),
    }
}

/// Turn one `YYYY-MM-DD` into a day-long window.
///
/// Approximated as "midnight UTC of that date ± 12h", computed from the epoch
/// day count. Good enough to bound a recall; not a calendar.
fn date_window(year: i64, month: i64, day: i64) -> Option<(i64, i64)> {
    if !(1970..=2200).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm, the compact form).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let start = days * 86_400_000;
    Some((start, start + 86_400_000))
}

fn parse_time_window(text: &str, now: i64) -> Option<((i64, i64), bool)> {
    let lower = text.to_lowercase();
    // Explicit shapes first: they carry a number and cannot be confused.
    if let Some(caps) = time_regex().captures(&lower) {
        if let (Some(amount), Some(unit)) = (caps.get(1), caps.get(2)) {
            if let Ok(value) = amount.as_str().parse::<i64>() {
                let unit = unit.as_str();
                let span = if unit.starts_with('小') || unit.starts_with("hour") {
                    value * 3_600_000
                } else {
                    value * 86_400_000
                };
                return Some(((now - span, now), true));
            }
        }
        if let (Some(y), Some(m), Some(d)) = (caps.get(3), caps.get(4), caps.get(5)) {
            if let (Ok(y), Ok(m), Ok(d)) = (
                y.as_str().parse::<i64>(),
                m.as_str().parse::<i64>(),
                d.as_str().parse::<i64>(),
            ) {
                return date_window(y, m, d).map(|window| (window, true));
            }
        }
    }
    // Then the words. Longest first, or "前天" would never be reached after
    // "今天" matched inside it.
    let table: &[(&str, Window)] = &[
        ("前天", Window::DayBefore),
        ("昨天", Window::Yesterday),
        ("昨天", Window::Yesterday),
        ("今天", Window::Today),
        ("今早", Window::Today),
        ("刚才", Window::Recent),
        ("刚刚", Window::Recent),
        ("上周", Window::LastWeek),
        ("上星期", Window::LastWeek),
        ("本周", Window::ThisWeek),
        ("这周", Window::ThisWeek),
        ("这星期", Window::ThisWeek),
        ("上个月", Window::LastMonth),
        ("上月", Window::LastMonth),
        ("当月", Window::ThisMonth),
        ("最近", Window::Vague),
        ("yesterday", Window::Yesterday),
        ("today", Window::Today),
        ("last week", Window::LastWeek),
        ("this week", Window::ThisWeek),
        ("last month", Window::LastMonth),
        ("recently", Window::Vague),
    ];
    for (needle, kind) in table {
        if lower.contains(needle) {
            // "刚才 / 最近 / recently" bound a period but do not name one; they
            // are a hint about freshness, not about what the question is after.
            let explicit = !matches!(kind, Window::Recent | Window::Vague);
            return Some((relative_window(*kind, now), explicit));
        }
    }
    None
}

/// Does the question lean on something said earlier?
pub fn has_coreference(text: &str) -> bool {
    let lower = text.to_lowercase();
    COREFERENCE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Names the question mentions.
///
/// Matching is substring in the normalised form, and only for names of at least
/// two characters: a one-character entity name would match half the language.
fn match_entities(text: &str, entities: &[EntityHint]) -> Vec<String> {
    if entities.is_empty() {
        return Vec::new();
    }
    let haystack = super::store::normalize_for_similarity(text);
    if haystack.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(usize, String)> = Vec::new();
    for entity in entities {
        let mut best: Option<usize> = None;
        for name in std::iter::once(&entity.canonical_name).chain(entity.aliases.iter()) {
            let needle = super::store::normalize_for_similarity(name);
            if needle.chars().count() < 2 {
                continue;
            }
            if let Some(at) = haystack.find(&needle) {
                // Prefer the longest name that matches, so "后端技术栈" does not
                // also report "技术栈" as a separate hit.
                best = Some(best.map_or(needle.chars().count(), |prev| prev.max(needle.chars().count())));
                let _ = at;
            }
        }
        if let Some(length) = best {
            hits.push((length, entity.id.clone()));
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hits.into_iter().map(|(_, id)| id).take(3).collect()
}

pub fn parse(text: &str, now: i64, entities: &[EntityHint]) -> ParsedQuery {
    let trimmed = text.trim();
    let time = parse_time_window(trimmed, now);
    ParsedQuery {
        text: trimmed.to_owned(),
        tokens: super::store::fts_terms(trimmed),
        entity_hints: match_entities(trimmed, entities),
        time_window: time.map(|(window, _)| window),
        time_is_explicit: time.map(|(_, explicit)| explicit).unwrap_or(false),
        coreference: has_coreference(trimmed),
    }
}

/// Pick the recall strategy.
///
/// Order matters. A named entity beats a time window, because "上周 SQLite 那边
/// 怎么样" is a question about SQLite that happens to have a date in it. A time
/// window beats coreference: "昨天那个" is still yesterday. Coreference only wins
/// when nothing else fired — that is when the thread stack is all we have.
pub fn route(parsed: &ParsedQuery) -> Route {
    if !parsed.entity_hints.is_empty() {
        return Route::Entity(parsed.entity_hints.clone());
    }
    if let Some((start, end)) = parsed.time_window {
        // A named period wins over a pronoun; a vague one does not. 「昨天那个」
        // is still yesterday, but 「那个项目最近怎么样」 is about the project.
        if parsed.time_is_explicit || !parsed.coreference {
            return Route::TimeWindow(start, end);
        }
    }
    if parsed.coreference {
        return Route::Coreference;
    }
    Route::Topical
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000; // fixed, so the windows are assertable
    const DAY: i64 = 86_400_000;

    fn entity(id: &str, canonical: &str, aliases: &[&str]) -> EntityHint {
        EntityHint {
            id: id.to_owned(),
            canonical_name: canonical.to_owned(),
            aliases: aliases.iter().map(|value| (*value).to_owned()).collect(),
        }
    }

    #[test]
    fn a_named_entity_routes_to_anchor_recall() {
        let entities = [entity("ent-1", "回复结构", &["回答方式"])];
        let parsed = parse("回答方式那块我改主意了", NOW, &entities);
        assert_eq!(parsed.entity_hints, vec!["ent-1".to_owned()]);
        assert!(matches!(route(&parsed), Route::Entity(_)));
    }

    #[test]
    fn a_named_entity_beats_a_date_in_the_same_sentence() {
        // "上周 SQLite 怎么样" is about SQLite that happens to mention a date.
        let entities = [entity("ent-db", "SQLite", &[])];
        let parsed = parse("上周 SQLite 那边怎么样", NOW, &entities);
        assert!(parsed.time_window.is_some());
        assert!(matches!(route(&parsed), Route::Entity(_)));
    }

    #[test]
    fn time_words_produce_a_window() {
        let yesterday = parse("昨天我们聊了什么", NOW, &[]).time_window.unwrap();
        assert_eq!(yesterday, (NOW - 2 * DAY, NOW - DAY));
        // Longest-first matching: "前天" must not be read as "今天".
        let day_before = parse("前天那个方案", NOW, &[]).time_window.unwrap();
        assert_eq!(day_before, (NOW - 3 * DAY, NOW - 2 * DAY));
        let last_week = parse("上周的进展", NOW, &[]).time_window.unwrap();
        assert_eq!(last_week, (NOW - 14 * DAY, NOW - 7 * DAY));
    }

    #[test]
    fn a_relative_count_beats_a_bare_word() {
        let window = parse("最近 3 天的记录", NOW, &[]).time_window.unwrap();
        assert_eq!(window, (NOW - 3 * DAY, NOW));
        let hours = parse("last 2 hours", NOW, &[]).time_window.unwrap();
        assert_eq!(hours, (NOW - 2 * 3_600_000, NOW));
    }

    #[test]
    fn an_explicit_date_becomes_that_day() {
        let window = parse("2026-03-05 做了什么", NOW, &[]).time_window.unwrap();
        assert_eq!(window.1 - window.0, DAY);
        // 2026-03-05 UTC midnight, checked against the civil-date algorithm.
        assert_eq!(window.0, 1_772_668_800_000);
    }

    #[test]
    fn coreference_is_the_last_resort() {
        let parsed = parse("那个项目怎么样了", NOW, &[]);
        assert!(parsed.coreference);
        assert_eq!(route(&parsed), Route::Coreference);

        // With a named period present, the period wins — "昨天那个" is still
        // yesterday.
        let dated = parse("昨天那个方案", NOW, &[]);
        assert_eq!(route(&dated), Route::TimeWindow(NOW - 2 * DAY, NOW - DAY));

        // A vague word does not: 「那个项目最近怎么样」 asks about the project.
        let vague = parse("那个项目最近怎么样", NOW, &[]);
        assert!(vague.time_window.is_some());
        assert!(!vague.time_is_explicit);
        assert_eq!(route(&vague), Route::Coreference);

        // ...but on its own, "最近" is still a time question.
        let alone = parse("最近的进展", NOW, &[]);
        assert!(matches!(route(&alone), Route::TimeWindow(_, _)));
    }

    #[test]
    fn a_plain_question_stays_topical() {
        let parsed = parse("项目数据库用的什么", NOW, &[]);
        assert_eq!(route(&parsed), Route::Topical);
        assert!(!parsed.tokens.is_empty());
    }

    #[test]
    fn one_character_entities_do_not_match_everything() {
        // A single Han character appears in half the language; matching it would
        // turn every question into an entity lookup.
        let entities = [entity("ent-x", "库", &[])];
        assert!(parse("数据库用的什么", NOW, &entities).entity_hints.is_empty());
    }
}
