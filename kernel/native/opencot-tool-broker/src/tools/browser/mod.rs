// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Browser snapshot / ref interaction layer.
//!
//! The model drives a real browser through eleven tools:
//! `browser_snapshot` captures an addressable picture of the page, and the
//! interaction primitives (`browser_click`, `browser_fill`, `browser_type`,
//! `browser_press`, `browser_hover`, `browser_scroll`) act on the refs that
//! snapshot handed out. `browser_navigate`, `browser_read`,
//! `browser_screenshot` and `browser_info` round the surface out.
//!
//! # How a ref works
//!
//! A ref is `e<N>` — no `@` prefix, `N` starting at 1. It does not travel
//! through the host as a handle: the snapshot script stores it in the page,
//! in `window.__opencotRefs`, as a `Map<ref, {el: WeakRef<Element>, role,
//! name, rect, snapshotId}>`. The host keeps the metadata, never the
//! element. A navigation therefore invalidates every ref for free, and the
//! staleness rule turns that into a `stale_ref` error instead of a click on
//! the wrong thing.
//!
//! # The split between the page and the host
//!
//! * The page (`snapshot-inject.js`, embedded with `include_str!`) reports
//!   raw facts: tag, explicit role, input type, href, contenteditability,
//!   bounding box, computed style bits, accessible-name candidate.
//! * This crate decides what those facts mean: the role, whether the node is
//!   visible, the final name, the ref number, the truncation and the
//!   staleness. Those are pure functions, so they are unit-tested without a
//!   browser.
//!
//! # Browser lifecycle
//!
//! The browser is started on the first call, with a throwaway profile and a
//! loopback debugging port, and is torn down with the session. The DevTools
//! socket is a hand-written WebSocket client (`cdp.rs`): the workspace may
//! not take on new crate dependencies, so the upgrade handshake, the masking
//! and the fragment reassembly are written out here.

pub mod cdp;
pub mod contract;
pub mod launcher;
pub mod ops;
pub mod relay;
pub mod snapshot;

pub use contract::{
    format_ref, new_snapshot_id, parse_ref, BrowserError, BrowserErrorKind, NodeRect, Snapshot,
    SnapshotNode, SnapshotViewport, BROWSER_OPERATION_NAMES, BROWSER_TOOL_NAMES, ERROR_FORBIDDEN,
    ERROR_INTERNAL, ERROR_INVALID_REQUEST, ERROR_LOCATOR_UNSTABLE, ERROR_NOT_CONNECTED,
    ERROR_NOT_FOUND, ERROR_STALE_REF, ERROR_TIMEOUT, ERROR_UNAUTHORIZED,
    ERROR_UNSUPPORTED_METHOD, RELAY_ERROR_CODES, RELAY_TOOL_MAPPING,
};
pub use ops::{
    tool_specs, BrowserOp, BrowserSession, BrowserToolExecutor, BrowserToolSpec, Connection,
};
pub use snapshot::{
    build_snapshot, infer_role, is_visible, locator_is_stable, normalize_name, CollectedPage,
    ElementFacts, PlanEntry, RawRect,
};
