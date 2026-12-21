// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! One approval = one coordinate click, at exactly that point of that window.
//!
//! Why this exists: `requires_approval` gates the *call*, but a person approves
//! "click at (1400, 900) on window 12345". If that approval could be replayed, or
//! reused for a different point, the confirmation would not mean anything. The
//! element-id form does not need a token — the id itself names the target — but a
//! pair of pixels does.
//!
//! The grant is recorded by the broker when the approval is given (see
//! `broker::approve`) and consumed by `computer_click` when the approved call
//! finally executes. There is deliberately **no token in the tool schema**: the
//! model must not be able to mint its own approval, and a token a model can type
//! is not a token.
//!
//! Grants expire, and there are never many: a stale approval from ten minutes ago
//! is not consent for what is on screen now.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long an approval stays usable. Long enough for the approved call to be
/// dispatched, short enough that a forgotten approval does not outlive the screen
/// it was given for.
pub const APPROVAL_TTL: Duration = Duration::from_secs(120);

/// Most grants kept. Approvals are rare; this is a leak guard, not a queue.
pub const MAX_GRANTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Grant {
    window_id: i64,
    x: i64,
    y: i64,
    at: Instant,
}

fn grants() -> &'static Mutex<Vec<Grant>> {
    static GRANTS: OnceLock<Mutex<Vec<Grant>>> = OnceLock::new();
    GRANTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// The exact point an arguments object asks to click, if it asks for one.
fn coordinates(arguments: &Value) -> Option<(i64, i64, i64)> {
    let window_id = arguments.get("windowId").and_then(Value::as_i64)?;
    let x = arguments.get("x").and_then(Value::as_f64)?;
    let y = arguments.get("y").and_then(Value::as_f64)?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((window_id, x.round() as i64, y.round() as i64))
}

/// Record that a person approved this exact coordinate click.
///
/// Returns `false` when the call is not a coordinate click (nothing to record) or
/// when it names no window: a point without a window cannot be checked later, and
/// recording it would hand out a reusable approval.
pub fn note_approval(arguments: &Value) -> bool {
    let Some((window_id, x, y)) = coordinates(arguments) else {
        return false;
    };
    record(Grant {
        window_id,
        x,
        y,
        at: Instant::now(),
    })
}

fn record(grant: Grant) -> bool {
    let mut store = grants().lock().unwrap_or_else(|poison| poison.into_inner());
    store.push(grant);
    while store.len() > MAX_GRANTS {
        store.remove(0);
    }
    true
}

/// Whether a grant is still consent for what is on screen now.
///
/// A predicate rather than a pruning loop inside the consumer, so "old grants
/// stop counting" can be tested without touching the shared store: the store is
/// process-global, and `cargo test` runs tests in parallel in that process. A test
/// that called the consumer with a future `Instant` used to prune *every* other
/// test's live grant — the failure showed up in whichever test happened to run
/// next, which is why it looked like a token bug and was not one.
fn is_live(grant: &Grant, now: Instant) -> bool {
    now.saturating_duration_since(grant.at) < APPROVAL_TTL
}

/// Take the grant for this exact click, if one is still valid.
///
/// Consuming is the point: the same approval must not survive a second click.
pub fn consume(arguments: &Value) -> Result<(), String> {
    let now = Instant::now();
    let (window_id, x, y) = coordinates(arguments).ok_or_else(|| {
        "a coordinate click needs windowId, x and y; use elementId to click an element".to_owned()
    })?;
    let mut store = grants().lock().unwrap_or_else(|poison| poison.into_inner());
    store.retain(|grant| is_live(grant, now));
    match store
        .iter()
        .position(|grant| grant.window_id == window_id && grant.x == x && grant.y == y)
    {
        Some(index) => {
            store.remove(index);
            Ok(())
        }
        None => Err(format!(
            "no approval for a click at ({x}, {y}) on window {window_id}; a person has to approve this \
             coordinate click first, and one approval is good for one click"
        )),
    }
}

/// Live grants for exactly this point. Test-only.
///
/// The store is process-global, and `cargo test` runs tests in parallel in one
/// process, so an assertion on the *total* number of grants says nothing about
/// the test that made it: another test's grant for another point is in the same
/// vector. Counting this point is the question the tests actually ask.
#[cfg(test)]
fn pending_at(window_id: i64, x: i64, y: i64) -> usize {
    let now = Instant::now();
    grants()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .filter(|grant| {
            grant.window_id == window_id
                && grant.x == x
                && grant.y == y
                && now.saturating_duration_since(grant.at) < APPROVAL_TTL
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn click(window_id: i64, x: f64, y: f64) -> Value {
        json!({ "windowId": window_id, "x": x, "y": y })
    }

    #[test]
    fn an_approval_is_good_for_exactly_one_click() {
        let arguments = click(4242, 100.4, 200.6);
        assert!(note_approval(&arguments));
        assert_eq!(pending_at(4242, 100, 201), 1, "the approval is recorded for that point");
        assert_eq!(consume(&arguments), Ok(()));
        assert_eq!(pending_at(4242, 100, 201), 0, "and it is gone once used");
        let second = consume(&arguments).expect_err("one approval must not cover two clicks");
        assert!(second.contains("one approval is good for one click"), "{second}");
    }

    #[test]
    fn an_approval_does_not_transfer_to_another_point_or_window() {
        let approved = click(1, 10.0, 20.0);
        assert!(note_approval(&approved));
        let elsewhere = consume(&click(1, 11.0, 20.0));
        assert!(elsewhere.is_err(), "a different x must not reuse the approval");
        let other_window = consume(&click(2, 10.0, 20.0));
        assert!(other_window.is_err(), "a different window must not reuse it");
        // The untouched grant is still there for the point that was approved.
        assert_eq!(consume(&approved), Ok(()));
    }

    #[test]
    fn an_element_click_needs_no_grant() {
        let element_click = json!({ "windowId": 7, "elementId": "abc.e3" });
        assert!(!note_approval(&element_click), "nothing to record for an element click");
        let error = consume(&element_click).expect_err("consume is only for coordinates");
        assert!(error.contains("use elementId"), "{error}");
    }

    #[test]
    fn an_expired_grant_is_not_consumable() {
        // Tested on the predicate, not through the consumer: the store is shared
        // by every test in this process, so a consumer call with a future clock
        // would prune the other tests' grants (see `is_live`).
        let now = Instant::now();
        let fresh = Grant { window_id: 9, x: 5, y: 6, at: now };
        assert!(is_live(&fresh, now), "a grant just given is usable");
        let later = now + APPROVAL_TTL + Duration::from_secs(1);
        assert!(!is_live(&fresh, later), "a grant past the TTL is not consent any more");
        // The store still drops it on the next consume rather than growing.
        assert!(note_approval(&click(9, 5.0, 6.0)));
        assert_eq!(consume(&click(9, 5.0, 6.0)), Ok(()));
        assert_eq!(pending_at(9, 5, 6), 0);
    }

    #[test]
    fn a_point_without_a_window_is_not_recorded() {
        assert!(!note_approval(&json!({ "x": 1.0, "y": 2.0 })));
        assert!(consume(&json!({ "x": 1.0, "y": 2.0 })).is_err());
    }
}
