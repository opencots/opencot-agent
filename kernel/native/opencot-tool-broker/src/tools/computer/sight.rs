// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! "Has this window been looked at since we last acted on it?"
//!
//! D4 of the RPA plan: a coordinate action is only meaningful against a picture of
//! *that* window. A pixel click names pixels, not a control, so the rule is
//! capture-then-act: after a pixel action the window is unseen again, and the next
//! pixel action on it is refused with `screenshot_required` until it is captured
//! once more.
//!
//! Element actions are exempt. An `elementId` names its target and goes stale with
//! its snapshot, so there is nothing to look at before using it.
//!
//! Counters, not timestamps: the rule is "a capture newer than the last action",
//! and comparing counts cannot be fooled by a clock that jumps or by two events
//! landing in the same millisecond.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use super::contract::ERROR_SCREENSHOT_REQUIRED;

#[derive(Debug, Clone, Copy, Default)]
struct Window {
    screenshots: u64,
    pixel_actions: u64,
}

/// Per-window record of captures and pixel actions.
///
/// One registry is shared by every `computer_*` executor of a broker, because "this
/// window was captured" is a fact about the desktop, not about one tool. It is a
/// plain struct rather than a process global: a test can own one, and two brokers
/// cannot see each other's pictures.
#[derive(Debug, Default)]
pub struct SightRegistry {
    windows: Mutex<HashMap<i64, Window>>,
}

impl SightRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that this window has been captured.
    pub fn note_screenshot(&self, window_id: i64) {
        let mut windows = self.lock();
        windows.entry(window_id).or_default().screenshots += 1;
    }

    /// Record that pixels of this window were acted on.
    ///
    /// Everything captured before this moment is a picture of the past: the screen
    /// may now show a different window, a scrolled list, or nothing at all.
    pub fn note_pixel_action(&self, window_id: i64) {
        let mut windows = self.lock();
        windows.entry(window_id).or_default().pixel_actions += 1;
    }

    /// Refuse a pixel action on a window nobody has looked at since the last one.
    ///
    /// The message says what to do next: a model reads this error and has to be
    /// able to recover from it without guessing.
    pub fn require_fresh(&self, window_id: i64) -> Result<(), String> {
        let windows = self.lock();
        let seen = windows.get(&window_id).copied().unwrap_or_default();
        if seen.screenshots > seen.pixel_actions {
            return Ok(());
        }
        Err(format!(
            "{ERROR_SCREENSHOT_REQUIRED}: nothing has captured window {window_id} since the last \
             action on it; take computer_screenshot of that window, look at the picture, and then \
             click at the pixels it shows"
        ))
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<i64, Window>> {
        self.windows
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pixel_action_before_any_capture_is_refused_by_name() {
        let sight = SightRegistry::new();
        let error = sight.require_fresh(1234).expect_err("nothing has been captured");
        assert!(error.starts_with(ERROR_SCREENSHOT_REQUIRED), "{error}");
        assert!(error.contains("computer_screenshot"), "the error says how to recover: {error}");
    }

    #[test]
    fn one_capture_pays_for_exactly_one_action() {
        let sight = SightRegistry::new();
        sight.note_screenshot(7);
        assert_eq!(sight.require_fresh(7), Ok(()));

        sight.note_pixel_action(7);
        let error = sight.require_fresh(7).expect_err("the picture is now of the past");
        assert!(error.starts_with(ERROR_SCREENSHOT_REQUIRED), "{error}");

        sight.note_screenshot(7);
        assert_eq!(sight.require_fresh(7), Ok(()), "a fresh capture reopens the gate");
    }

    #[test]
    fn each_window_has_its_own_picture() {
        let sight = SightRegistry::new();
        sight.note_screenshot(1);
        sight.note_pixel_action(1);
        // Window 1 is used up; window 2 was never captured either.
        assert!(sight.require_fresh(1).is_err());
        assert!(sight.require_fresh(2).is_err());
        sight.note_screenshot(2);
        assert_eq!(sight.require_fresh(2), Ok(()), "capturing 2 does not reopen 1");
        assert!(sight.require_fresh(1).is_err());
    }
}
