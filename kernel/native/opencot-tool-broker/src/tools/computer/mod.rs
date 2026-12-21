// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Desktop automation tools, spoken to a PowerShell UIA bridge.
//!
//! The browser family talks CDP to a relay; this family talks NDJSON to
//! `apps/desktop/resources/uia-bridge/bridge.ps1`. Both keep the same promises:
//! snapshot-scoped element ids, coordinates that belong to exactly one window,
//! and "dispatched" never reported as "verified".

pub mod contract;
mod client;
mod ops;
mod sight;
mod token;

pub use client::{bridge_script, BridgeClient, BridgeError};
pub use contract::{
    COMPUTER_TOOL_NAMES, ERROR_APPROVAL_REQUIRED, ERROR_BRIDGE_UNAVAILABLE, ERROR_FOREGROUND_REQUIRED,
    ERROR_INVALID_REQUEST, ERROR_NOT_FOUND, ERROR_SCREENSHOT_REQUIRED, ERROR_SESSION_LOCKED,
    ERROR_STALE_REF, ERROR_WINDOW_OCCLUDED, TOOL_APPS, TOOL_CLICK, TOOL_ELEMENT, TOOL_FOCUS,
    TOOL_FOREGROUND, TOOL_HIT_TEST, TOOL_KEY, TOOL_OBSERVE, TOOL_SCREENSHOT, TOOL_SCROLL,
    TOOL_SESSION, TOOL_TYPE,
};
pub use ops::{tool_specs, ComputerOp, ComputerToolExecutor, ComputerToolSpec};
pub use sight::SightRegistry;
pub use token::{note_approval, APPROVAL_TTL};
