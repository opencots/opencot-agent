// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Provider-neutral agent runtime contracts for OpenCoT.

pub mod agent;
pub mod background;
pub mod context;
pub mod error;
pub mod execution;
pub mod expert_catalog;
pub mod intent;
pub mod ports;
pub mod prompts;
pub mod runtime;

/// Returns the stable crate identifier used by smoke tests and diagnostics.
pub const fn crate_name() -> &'static str {
    "opencot-agent-core"
}
