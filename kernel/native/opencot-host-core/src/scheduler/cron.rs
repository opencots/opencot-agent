// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A deliberately small cron parser for the host's scheduled-job loop.
//!
//! Five fields (`minute hour day-of-month month day-of-week`), minute
//! granularity, no external dependency. The supported syntax per field is `*`,
//! `N`, `*/N`, and comma-separated lists of those. Ranges (`a-b`), month/day
//! names, `?`, `L`, `W`, `#`, and seconds are **not** supported and are
//! rejected rather than approximated.
//!
//! Day-of-month / day-of-week follow the standard cron rule: when both fields
//! are restricted a day matches if *either* matches, when only one is
//! restricted only that one must match, and when both are `*` every day
//! matches. `7` is accepted as Sunday and normalised to `0`.

use std::fmt;

/// One minute, in milliseconds.
const MINUTE_MS: i64 = 60_000;
/// How far [`CronExpr::next_run`] searches before giving up. Four years covers
/// the longest legitimate gap (February 29th), and is far past the point where
/// a never-firing expression (e.g. `0 0 30 2 *`, 30 February) must be declared
/// dead rather than searched forever.
const HORIZON_MINUTES: i64 = 4 * 366 * 24 * 60;

/// A parsed five-field cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: Field,
    hours: Field,
    days_of_month: Field,
    months: Field,
    days_of_week: Field,
}

/// One cron field: either "every value" or a sorted, deduplicated value set.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Field {
    Any,
    Values(Vec<u32>),
}

impl Field {
    fn matches(&self, value: u32) -> bool {
        match self {
            Field::Any => true,
            Field::Values(values) => values.binary_search(&value).is_ok(),
        }
    }

    fn is_any(&self) -> bool {
        matches!(self, Field::Any)
    }

    /// `7` (Sunday) is accepted on the day-of-week field but internally the
    /// week is `0..=6` (0 = Sunday), so a parsed `7` must fold onto `0`.
    fn normalize_dow(self) -> Field {
        match self {
            Field::Any => Field::Any,
            Field::Values(mut values) => {
                for value in values.iter_mut() {
                    if *value == 7 {
                        *value = 0;
                    }
                }
                values.sort_unstable();
                values.dedup();
                Field::Values(values)
            }
        }
    }
}

/// Why a cron string could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronError(String);

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for CronError {}

impl CronExpr {
    /// Parse a five-field expression. Any unsupported or malformed token is an
    /// error; nothing is silently widened or dropped.
    pub fn parse(expr: &str) -> Result<Self, CronError> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(CronError(format!(
                "cron must have five fields (minute hour day-of-month month day-of-week), got {}",
                parts.len()
            )));
        }
        Ok(Self {
            minutes: parse_field(parts[0], 0, 59)?,
            hours: parse_field(parts[1], 0, 23)?,
            days_of_month: parse_field(parts[2], 1, 31)?,
            months: parse_field(parts[3], 1, 12)?,
            days_of_week: parse_field(parts[4], 0, 7)?.normalize_dow(),
        })
    }

    /// The first minute-aligned epoch-millisecond timestamp strictly after
    /// `from_ms` that matches, or `None` when nothing matches within the
    /// search horizon.
    ///
    /// "Strictly after" is what the loop needs on both sides of a fire: the
    /// initial `next_run_at` is the next future minute, and the one computed
    /// after a run is the next future minute after the one that just fired —
    /// so the same minute can never fire twice.
    pub fn next_run(&self, from_ms: i64) -> Option<i64> {
        let start = from_ms.div_euclid(MINUTE_MS).checked_add(1)?.checked_mul(MINUTE_MS)?;
        let end = start.checked_add(HORIZON_MINUTES.checked_mul(MINUTE_MS)?)?;
        let mut candidate = start;
        while candidate <= end {
            if self.matches(candidate) {
                return Some(candidate);
            }
            candidate = candidate.checked_add(MINUTE_MS)?;
        }
        None
    }

    fn matches(&self, epoch_ms: i64) -> bool {
        let total_minutes = epoch_ms.div_euclid(MINUTE_MS);
        let days = total_minutes.div_euclid(24 * 60);
        let minute_of_day = total_minutes.rem_euclid(24 * 60);
        let hour = (minute_of_day / 60) as u32;
        let minute = (minute_of_day % 60) as u32;

        if !self.minutes.matches(minute) || !self.hours.matches(hour) {
            return false;
        }

        let (_, month, day) = civil_from_days(days);
        if !self.months.matches(month) {
            return false;
        }

        // 1970-01-01 was a Thursday; with 0 = Sunday that is day-of-week 4.
        let dow = (days.rem_euclid(7) + 4).rem_euclid(7) as u32;

        match (self.days_of_month.is_any(), self.days_of_week.is_any()) {
            (true, true) => true,
            (true, false) => self.days_of_week.matches(dow),
            (false, true) => self.days_of_month.matches(day),
            (false, false) => {
                self.days_of_month.matches(day) || self.days_of_week.matches(dow)
            }
        }
    }
}

fn parse_field(text: &str, min: u32, max: u32) -> Result<Field, CronError> {
    if text == "*" {
        return Ok(Field::Any);
    }
    let mut values = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(CronError("empty field in cron expression".to_string()));
        }
        if let Some(step_text) = part.strip_prefix("*/") {
            let step: u32 = step_text
                .parse()
                .map_err(|_| CronError(format!("invalid step `{part}`")))?;
            if step == 0 {
                return Err(CronError(format!("cron step must be positive, got `{part}`")));
            }
            let mut value = min;
            while value <= max {
                values.push(value);
                value += step;
            }
        } else {
            let value: u32 = part
                .parse()
                .map_err(|_| CronError(format!("invalid cron field `{part}`")))?;
            if value < min || value > max {
                return Err(CronError(format!(
                    "cron field `{part}` out of range {min}..={max}"
                )));
            }
            values.push(value);
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok(Field::Values(values))
}

/// Days since 1970-01-01 → (year, month 1-12, day 1-31). Howard Hinnant's
/// `civil_from_days`, kept dependency-free on purpose.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Epoch milliseconds for `days` days after 1970-01-01 at `hour:minute`.
    fn at(days: i64, hour: i64, minute: i64) -> i64 {
        (days * 24 * 60 + hour * 60 + minute) * MINUTE_MS
    }

    #[test]
    fn every_five_minutes_advances_to_the_next_five_minute_mark() {
        let expr = CronExpr::parse("*/5 * * * *").unwrap();
        assert_eq!(expr.next_run(0), Some(at(0, 0, 5)));
        assert_eq!(expr.next_run(at(0, 0, 5)), Some(at(0, 0, 10)));
        assert_eq!(expr.next_run(at(0, 0, 7)), Some(at(0, 0, 10)));
    }

    #[test]
    fn every_five_minutes_crosses_the_hour_boundary() {
        let expr = CronExpr::parse("*/5 * * * *").unwrap();
        assert_eq!(expr.next_run(at(0, 0, 55)), Some(at(0, 1, 0)));
    }

    #[test]
    fn every_five_minutes_crosses_midnight() {
        let expr = CronExpr::parse("*/5 * * * *").unwrap();
        assert_eq!(expr.next_run(at(0, 23, 55)), Some(at(1, 0, 0)));
    }

    #[test]
    fn hourly_at_thirty_is_strictly_after() {
        let expr = CronExpr::parse("30 * * * *").unwrap();
        assert_eq!(expr.next_run(0), Some(at(0, 0, 30)));
        assert_eq!(expr.next_run(at(0, 0, 30)), Some(at(0, 1, 30)));
    }

    #[test]
    fn day_of_month_restriction_is_honoured() {
        // Midnight on the first of every month.
        let expr = CronExpr::parse("0 0 1 * *").unwrap();
        // 1970-01-02 00:00:00 is day 1 (one day after epoch); the next first
        // of the month is 1970-02-01, day 31.
        assert_eq!(expr.next_run(at(1, 0, 0)), Some(at(31, 0, 0)));
    }

    #[test]
    fn day_of_week_seven_is_sunday() {
        // 23:59 every Sunday.
        let expr = CronExpr::parse("59 23 * * 7").unwrap();
        // 1970-01-04 was the first Sunday (day 3). From just after 1970-01-01
        // 00:00, the next Sunday fire is day 3 at 23:59.
        assert_eq!(expr.next_run(0), Some(at(3, 23, 59)));
    }

    #[test]
    fn an_impossible_expression_returns_none() {
        let expr = CronExpr::parse("0 0 30 2 *").unwrap();
        assert_eq!(expr.next_run(0), None);
    }

    #[test]
    fn malformed_expressions_are_rejected() {
        assert!(CronExpr::parse("* * * *").is_err(), "four fields");
        assert!(CronExpr::parse("* * * * * *").is_err(), "six fields");
        assert!(CronExpr::parse("60 * * * *").is_err(), "minute 60");
        assert!(CronExpr::parse("* 24 * * *").is_err(), "hour 24");
        assert!(CronExpr::parse("*/0 * * * *").is_err(), "zero step");
        assert!(CronExpr::parse("*/x * * * *").is_err(), "non-numeric step");
        assert!(CronExpr::parse("1-5 * * * *").is_err(), "range");
        assert!(CronExpr::parse("* * * * mon").is_err(), "day name");
        assert!(CronExpr::parse("").is_err(), "empty");
    }

    #[test]
    fn comma_lists_are_unioned() {
        let expr = CronExpr::parse("0,30 * * * *").unwrap();
        assert_eq!(expr.next_run(0), Some(at(0, 0, 30)));
        assert_eq!(expr.next_run(at(0, 0, 30)), Some(at(0, 1, 0)));
    }
}
