// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Double-axis exponential backoff for transient failures.
//!
//! When the LLM port or the tool port returns a retryable error
//! (`RetryClass::Transient` — 429 / 5xx / timeout / connection reset),
//! `BackOffTracker` decides whether the caller should immediately
//! retry, wait, or give up.
//!
//! Two axes:
//!
//! - **wall-clock** — how much time has elapsed since the first
//!   failure of this run. Hard cap (`max_elapsed`) prevents indefinite
//!   backoff.
//! - **attempt count** — independent ceiling (`max_attempts`).
//!
//! Delay = `base_delay * 2^attempt`, capped at `max_delay`, then
//! jittered by a deterministic ±25% so concurrent runs don't lockstep.
//! `BackOffDecision::Wait(deadline)` returns an absolute `Instant`
//! that callers can race against their cancellation token.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    /// Permanent — retrying with the same input will fail identically.
    Permanent,
    /// Transient — the network/provider hiccuped; retry may succeed.
    Transient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackOffAction {
    /// Retry immediately.
    RetryNow,
    /// Wait until the given instant, then retry.
    Wait(Instant),
    /// Backoff exhausted; surface the error to the caller.
    GiveUp,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackOffDecision {
    pub action: BackOffAction,
    pub attempt: u32,
    pub elapsed: Duration,
    pub next_delay: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct BackOffTracker {
    started_at: Option<Instant>,
    attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub max_attempts: u32,
    pub max_elapsed: Duration,
    pub jitter_ratio: f64,
}

impl Default for BackOffTracker {
    fn default() -> Self {
        Self {
            started_at: None,
            attempts: 0,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
            max_attempts: 6,
            max_elapsed: Duration::from_secs(120),
            jitter_ratio: 0.25,
        }
    }
}

impl BackOffTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn reset(&mut self) {
        self.started_at = None;
        self.attempts = 0;
    }

    /// Classify the failure. Permanent errors short-circuit to GiveUp
    /// without consuming an attempt slot.
    pub fn record(&mut self, class: RetryClass, now: Instant) -> BackOffDecision {
        if matches!(class, RetryClass::Permanent) {
            return BackOffDecision {
                action: BackOffAction::GiveUp,
                attempt: self.attempts,
                elapsed: self.elapsed(now),
                next_delay: None,
            };
        }
        let started_at = self.started_at.get_or_insert(now);
        self.attempts = self.attempts.saturating_add(1);
        let elapsed = now.saturating_duration_since(*started_at);

        if self.attempts >= self.max_attempts {
            return BackOffDecision {
                action: BackOffAction::GiveUp,
                attempt: self.attempts,
                elapsed,
                next_delay: None,
            };
        }
        if elapsed >= self.max_elapsed {
            return BackOffDecision {
                action: BackOffAction::GiveUp,
                attempt: self.attempts,
                elapsed,
                next_delay: None,
            };
        }

        let exp = self
            .base_delay
            .checked_mul(1u32 << self.attempts.min(20))
            .unwrap_or(self.max_delay);
        let bounded = exp.min(self.max_delay);
        let jitter = jitter_for(self.attempts, self.jitter_ratio);
        let delay = apply_jitter(bounded, jitter);

        let deadline = now
            .checked_add(delay)
            .unwrap_or(now)
            .min(started_at.checked_add(self.max_elapsed).unwrap_or(now));

        BackOffDecision {
            action: BackOffAction::Wait(deadline),
            attempt: self.attempts,
            elapsed,
            next_delay: Some(delay),
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.started_at
            .map(|started| now.saturating_duration_since(started))
            .unwrap_or(Duration::ZERO)
    }
}

/// Deterministic ±25% jitter. We avoid `rand` to keep the dep tree
/// tight — the jitter formula is `±ratio * delay` based on the
/// attempt counter, which is good enough to break lockstep across
/// concurrent runs that start at different offsets.
fn jitter_for(attempt: u32, ratio: f64) -> f64 {
    // Attempt 1 → +ratio, 2 → -ratio, 3 → +ratio/2, 4 → -ratio/2, …
    let sign = if attempt % 2 == 0 { -1.0 } else { 1.0 };
    let decay = 2f64.powi(-((attempt / 2) as i32));
    sign * ratio * decay
}

fn apply_jitter(base: Duration, jitter_ratio: f64) -> Duration {
    let nanos = base.as_nanos() as f64;
    let jittered = nanos * (1.0 + jitter_ratio);
    Duration::from_nanos(jittered.max(0.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker() -> BackOffTracker {
        BackOffTracker {
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(10),
            max_attempts: 4,
            max_elapsed: Duration::from_secs(60),
            jitter_ratio: 0.0, // disable jitter for deterministic math
            ..BackOffTracker::default()
        }
    }

    #[test]
    fn first_transient_wait_is_base_times_two() {
        let mut t = tracker();
        let now = Instant::now();
        let decision = t.record(RetryClass::Transient, now);
        assert!(matches!(decision.action, BackOffAction::Wait(_)));
        // attempt 1 → base * 2 = 200ms (no jitter).
        assert_eq!(decision.next_delay, Some(Duration::from_millis(200)));
        assert_eq!(decision.attempt, 1);
    }

    #[test]
    fn delay_grows_exponentially_then_caps() {
        let mut t = tracker();
        let now = Instant::now();
        // attempt 1 → 200ms, 2 → 400ms, 3 → 800ms, 4 → give up (max_attempts).
        let d1 = t.record(RetryClass::Transient, now);
        let d2 = t.record(RetryClass::Transient, now);
        let d3 = t.record(RetryClass::Transient, now);
        assert_eq!(d1.next_delay, Some(Duration::from_millis(200)));
        assert_eq!(d2.next_delay, Some(Duration::from_millis(400)));
        assert_eq!(d3.next_delay, Some(Duration::from_millis(800)));
        let d4 = t.record(RetryClass::Transient, now);
        assert!(matches!(d4.action, BackOffAction::GiveUp));
    }

    #[test]
    fn permanent_class_skips_attempt_counter() {
        let mut t = tracker();
        let now = Instant::now();
        let decision = t.record(RetryClass::Permanent, now);
        assert!(matches!(decision.action, BackOffAction::GiveUp));
        assert_eq!(decision.attempt, 0);
        assert_eq!(t.attempts(), 0);
    }

    #[test]
    fn max_elapsed_short_circuits_to_giveup() {
        let mut t = BackOffTracker {
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_secs(1),
            max_attempts: 100,
            max_elapsed: Duration::from_millis(50),
            jitter_ratio: 0.0,
            ..BackOffTracker::default()
        };
        let start = Instant::now();
        let _ = t.record(RetryClass::Transient, start);
        // Advance virtual clock past max_elapsed.
        let later = start + Duration::from_millis(60);
        let decision = t.record(RetryClass::Transient, later);
        assert!(matches!(decision.action, BackOffAction::GiveUp));
        assert!(decision.elapsed >= Duration::from_millis(50));
    }

    #[test]
    fn reset_clears_attempt_counter_and_clock() {
        let mut t = tracker();
        let now = Instant::now();
        let _ = t.record(RetryClass::Transient, now);
        let _ = t.record(RetryClass::Transient, now);
        assert_eq!(t.attempts(), 2);
        t.reset();
        assert_eq!(t.attempts(), 0);
        let decision = t.record(RetryClass::Transient, now);
        assert_eq!(decision.attempt, 1);
    }

    #[test]
    fn jitter_stays_within_ratio_window() {
        // Sanity-check the jitter helper itself: ±25% of 1s.
        for attempt in 1..=8 {
            let j = jitter_for(attempt, 0.25);
            assert!(j.abs() <= 0.25);
        }
        // Positive attempt → non-zero jitter (until decay zeros it).
        assert!(jitter_for(1, 0.25) > 0.0);
        assert!(jitter_for(2, 0.25) < 0.0);
    }
}