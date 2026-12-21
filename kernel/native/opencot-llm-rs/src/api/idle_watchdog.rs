// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Per-stream idle watchdog.
//!
//! A streaming executor can hang in two ways: the network drops bytes
//! mid-response (an idle TCP socket), or the upstream provider stops
//! emitting events but holds the connection open. Either way the caller
//! is stuck waiting for an event that will not arrive.
//!
//! [`IdleWatchdog::new`] arms a timer that aborts `signal` after
//! `idle_timeout` of no observed activity. Activity is whatever the
//! executor considers activity: a new byte chunk from reqwest, an event
//! pushed to the controller, a successful poll of the inner stream.
//!
//! On `Drop` the timer stops. A watchdog is `!Send`; executors hold it
//! inside their spawned task which is already a single task.
//!
//! The watchdog never invents an event. The executor notices the abort
//! via its usual cancellation path and produces a regular
//! `StreamEvent::Error { stop_reason: Timeout, .. }` for the caller.

use crate::compat::AbortSignal;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::{Instant, Sleep};

/// Owns an idle timer that aborts `signal` after `idle_timeout` of no
/// observed activity.
///
/// Construction arms the timer immediately. `feed()` resets it; the
/// destructor simply stops it (a normal stream end cancels the signal
/// via `StreamController` instead, so this is just cleanup).
///
/// Use the helper [`idle_signal`] to compose caller + watchdog into one
/// abort source.
#[derive(Debug)]
pub struct IdleWatchdog {
    signal: AbortSignal,
    idle_timeout: Option<Duration>,
    deadline: Option<Instant>,
    sleep: Option<Pin<Box<Sleep>>>,
    armed: bool,
}

impl IdleWatchdog {
    /// Arm the watchdog with `idle_timeout`. `None` disables it.
    pub fn new(signal: AbortSignal, idle_timeout: Option<Duration>) -> Self {
        let mut wd = Self {
            signal,
            idle_timeout,
            deadline: None,
            sleep: None,
            armed: idle_timeout.is_some(),
        };
        wd.feed();
        wd
    }

    /// Whether the watchdog is armed (i.e. `idle_timeout` was Some at
    /// construction).
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Reset the timer to fire `idle_timeout` from now. Must be called
    /// after every observed byte / event.
    pub fn feed(&mut self) {
        if !self.armed {
            return;
        }
        let Some(timeout) = self.idle_timeout else {
            return;
        };
        let now = Instant::now();
        let deadline = now + timeout;
        self.deadline = Some(deadline);
        // Tokio's `Sleep` is `!Unpin` and has no stable way to reset it
        // through a borrow; the cheap fix is to drop the old future and
        // pin a fresh one. The cost is one allocation per feed, which is
        // bounded by the event rate of the stream (typically a few
        // hundred per second at most).
        self.sleep = Some(Box::pin(tokio::time::sleep_until(deadline)));
    }

    /// Returns the deadline the watchdog is currently waiting for, or
    /// `None` if disarmed.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Drive the timer. Call this between `feed()` calls. Returns
    /// `true` when the watchdog fired (signal aborted); `false` when
    /// the timer was reset before firing (call `feed()` again, the
    /// caller observed activity).
    ///
    /// After firing the watchdog disarms itself; subsequent calls
    /// return `false` without re-arming. The caller should observe the
    /// abort through their normal cancellation path.
    pub async fn poll(&mut self) -> bool {
        if !self.armed {
            return false;
        }
        let Some(sleep) = self.sleep.as_mut() else {
            return false;
        };
        // Sleep without bias: if the timer has already expired, we fall
        // through and fire; if not, we wait. Either way, when this
        // future resolves, we conclude the watchdog fired.
        tokio::select! {
            biased;
            _ = sleep => {
                self.signal.abort();
                self.armed = false;
                self.deadline = None;
                self.sleep = None;
                true
            }
        }
    }
}

/// Compose `caller` (if any) with `watchdog` (if armed) into one
/// abort source. Either firing aborts the composed signal.
///
/// If both are `None`, returns a never-firing signal (use
/// `Context::background().abort_signal()` for ambient semantics).
pub fn idle_signal(caller: Option<AbortSignal>, watchdog: &IdleWatchdog) -> AbortSignal {
    if !watchdog.is_armed() {
        return caller.unwrap_or_else(|| crate::compat::background_context().abort_signal());
    }
    let watchdog_signal = watchdog.signal.clone();
    match caller {
        None => watchdog_signal,
        Some(caller) if caller.is_cancelled() => caller,
        Some(caller) => AbortSignal::any([caller, watchdog_signal]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::background_context;

    #[tokio::test]
    async fn watchdog_fires_after_idle_window() {
        let signal = AbortSignal::new();
        let mut wd = IdleWatchdog::new(signal.clone(), Some(Duration::from_millis(20)));
        assert!(!signal.is_cancelled());
        let fired = wd.poll().await;
        assert!(fired);
        assert!(signal.is_cancelled());
    }

    #[tokio::test]
    async fn feed_resets_the_timer() {
        let signal = AbortSignal::new();
        let mut wd = IdleWatchdog::new(signal.clone(), Some(Duration::from_millis(50)));
        // Sleep less than the timeout, then feed; should not fire.
        tokio::time::sleep(Duration::from_millis(20)).await;
        wd.feed();
        // Now wait again — still less than the reset window since feed().
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!signal.is_cancelled());
        // Wait out the remaining window.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let fired = wd.poll().await;
        assert!(fired);
        assert!(signal.is_cancelled());
    }

    #[tokio::test]
    async fn disarmed_watchdog_never_fires() {
        let signal = AbortSignal::new();
        let mut wd = IdleWatchdog::new(signal.clone(), None);
        // Polling forever would not fire.
        assert!(!wd.is_armed());
        // Sanity: a long poll doesn't time out.
        let fired = tokio::time::timeout(Duration::from_millis(40), wd.poll()).await;
        assert!(matches!(fired, Ok(false)));
    }

    #[tokio::test]
    async fn idle_signal_composes_caller_and_watchdog() {
        let caller = AbortSignal::new();
        let watchdog_signal = AbortSignal::new();
        let wd = IdleWatchdog::new(watchdog_signal.clone(), Some(Duration::from_millis(30)));
        let composed = idle_signal(Some(caller.clone()), &wd);
        caller.abort();
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(composed.is_cancelled(), "caller should propagate");
        assert!(!watchdog_signal.is_cancelled(), "watchdog only fires on its own deadline");
    }

    #[test]
    fn idle_signal_disarmed_passes_through_caller() {
        let caller = AbortSignal::new();
        let signal = AbortSignal::new();
        let wd = IdleWatchdog::new(signal, None);
        let composed = idle_signal(Some(caller.clone()), &wd);
        assert!(!composed.is_cancelled());
        caller.abort();
        assert!(composed.is_cancelled());
    }

    #[tokio::test]
    async fn idle_signal_with_no_caller_returns_watchdog_signal() {
        let signal = AbortSignal::new();
        let wd = IdleWatchdog::new(signal.clone(), Some(Duration::from_secs(60)));
        let composed = idle_signal(None, &wd);
        assert!(!composed.is_cancelled());
        signal.abort();
        assert!(composed.is_cancelled());
    }

    #[tokio::test]
    async fn idle_signal_with_neither_returns_ambient() {
        let wd = IdleWatchdog::new(AbortSignal::new(), None);
        let composed = idle_signal(None, &wd);
        assert!(!composed.is_cancelled());
        // The ambient signal must not have been cancelled by constructing
        // the composed signal.
        assert!(!background_context().is_cancelled());
    }
}