// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::error::ToolError;
use opencot_protocol::RunId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub fn checked_len(len: usize, max: usize) -> Result<(), (usize, usize)> {
    if len > max {
        Err((max, len))
    } else {
        Ok(())
    }
}

/// Per-run invocation counter. The broker increments a tool's counter
/// before dispatch and rejects the call when the configured cap
/// (`ToolDefinition::max_invocations_per_run`) is reached. Caps are
/// tool-specific: a tool without a cap is uncapped and never touches
/// this counter.
#[derive(Clone, Default)]
pub struct ToolInvocationCounter {
    counters: Arc<Mutex<HashMap<RunId, HashMap<String, usize>>>>,
}

impl ToolInvocationCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Increment the (run, tool) counter and return `Err` when the
    /// resulting value would exceed `max`. The cap is inclusive: a cap
    /// of `1` means exactly one invocation per run.
    pub fn check_and_increment(
        &self,
        run_id: &RunId,
        tool: &str,
        max: u32,
    ) -> Result<(), ToolError> {
        if max == 0 {
            return Err(ToolError::MaxInvocationsExceeded {
                tool: tool.to_owned(),
                run_id: run_id.clone(),
                max,
                current: 0,
            });
        }
        let mut counters = self.counters.lock().unwrap();
        let run = counters.entry(run_id.clone()).or_default();
        let entry = run.entry(tool.to_owned()).or_insert(0);
        let current = (*entry + 1) as u32;
        if current > max {
            return Err(ToolError::MaxInvocationsExceeded {
                tool: tool.to_owned(),
                run_id: run_id.clone(),
                max,
                current: max,
            });
        }
        *entry += 1;
        Ok(())
    }

    /// Drop a counter once a run finishes. The broker calls this after
    /// the tool emits a terminal progress event so per-run state does
    /// not leak across runs.
    pub fn finish_run(&self, run_id: &RunId) {
        self.counters.lock().unwrap().remove(run_id);
    }

    /// Current value for `(run, tool)` without incrementing.
    pub fn current(&self, run_id: &RunId, tool: &str) -> usize {
        self.counters
            .lock()
            .unwrap()
            .get(run_id)
            .and_then(|run| run.get(tool).copied())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_of_one_allows_first_then_blocks_second() {
        let c = ToolInvocationCounter::new();
        let run = RunId::new("r-1");
        c.check_and_increment(&run, "t", 1).unwrap();
        let err = c.check_and_increment(&run, "t", 1).unwrap_err();
        assert!(matches!(err, ToolError::MaxInvocationsExceeded { .. }));
    }

    #[test]
    fn cap_of_zero_always_rejects() {
        let c = ToolInvocationCounter::new();
        let run = RunId::new("r-1");
        let err = c.check_and_increment(&run, "t", 0).unwrap_err();
        assert!(matches!(
            err,
            ToolError::MaxInvocationsExceeded { max: 0, .. }
        ));
    }

    #[test]
    fn finish_run_clears_state() {
        let c = ToolInvocationCounter::new();
        let run = RunId::new("r-1");
        c.check_and_increment(&run, "t", 5).unwrap();
        assert_eq!(c.current(&run, "t"), 1);
        c.finish_run(&run);
        assert_eq!(c.current(&run, "t"), 0);
    }

    #[test]
    fn counters_are_isolated_per_run() {
        let c = ToolInvocationCounter::new();
        let r1 = RunId::new("r-1");
        let r2 = RunId::new("r-2");
        c.check_and_increment(&r1, "t", 1).unwrap();
        assert!(c.check_and_increment(&r2, "t", 1).is_ok());
        assert!(c.check_and_increment(&r1, "t", 1).is_err());
    }
}
