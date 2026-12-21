// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Browser snapshot / ref contract — the Rust source of truth.
//!
//! The TypeScript side mirrors this file as
//! `apps/desktop/src/main/browser/browser-snapshot-contract.ts`; a consistency
//! test parses the operation-name list below and compares it item by item.
//! Nothing in here may drift without the mirror following.
//!
//! # Where the semantics live
//!
//! The split is deliberate and load-bearing:
//!
//! * The **page** collects raw facts (tag, explicit `role`, `type`, href,
//!   contenteditability, bounding box, computed style bits, accessible-name
//!   candidate). It never decides what a node *is*.
//! * **Rust** decides: role inference, visibility filtering, name
//!   normalisation, ref numbering, truncation and staleness. Those rules are
//!   pure functions over the facts, which is what makes them unit-testable
//!   without a browser.
//!
//! `window.__opencotRefs` is the only place element handles live: the host
//! process never holds one, so a navigation invalidates every ref for free.
//!
//! # Ref format
//!
//! `e<N>` with no `@` prefix, `N` starting at 1 and increasing monotonically
//! inside one snapshot.

use crate::error::ToolError;
use serde::{Deserialize, Serialize};

// ── Tool names ──────────────────────────────────────────────────────────────

pub const TOOL_SNAPSHOT: &str = "browser_snapshot";
pub const TOOL_CLICK: &str = "browser_click";
pub const TOOL_FILL: &str = "browser_fill";
pub const TOOL_TYPE: &str = "browser_type";
pub const TOOL_PRESS: &str = "browser_press";
pub const TOOL_HOVER: &str = "browser_hover";
pub const TOOL_SCROLL: &str = "browser_scroll";
pub const TOOL_NAVIGATE: &str = "browser_navigate";
pub const TOOL_READ: &str = "browser_read";
pub const TOOL_SCREENSHOT: &str = "browser_screenshot";
pub const TOOL_INFO: &str = "browser_info";

/// Every browser tool this crate registers, in registration order.
///
/// The TS consistency test scrapes this list out of the Rust source; keep the
/// one-name-per-line shape.
pub const BROWSER_TOOL_NAMES: &[&str] = &[
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_type",
    "browser_press",
    "browser_hover",
    "browser_scroll",
    "browser_navigate",
    "browser_read",
    "browser_screenshot",
    "browser_info",
];

/// Semantic operation names. These are the vocabulary the relay surface uses
/// (`browser.page.snapshot`, `browser.page.click`, …) and they must line up
/// one-to-one with [`BROWSER_TOOL_NAMES`].
pub const OP_SNAPSHOT: &str = "snapshot";
pub const OP_CLICK: &str = "click";
pub const OP_FILL: &str = "fill";
pub const OP_TYPE: &str = "type";
pub const OP_PRESS: &str = "press";
pub const OP_HOVER: &str = "hover";
pub const OP_SCROLL: &str = "scroll";
pub const OP_NAVIGATE: &str = "navigate";
pub const OP_READ: &str = "read";
pub const OP_SCREENSHOT: &str = "screenshot";
pub const OP_INFO: &str = "info";

pub const BROWSER_OPERATION_NAMES: &[&str] = &[
    "snapshot",
    "click",
    "fill",
    "type",
    "press",
    "hover",
    "scroll",
    "navigate",
    "read",
    "screenshot",
    "info",
];

/// Rust tool name → relay tool name. The two surfaces describe the same
/// action; only the spelling differs.
pub const RELAY_TOOL_MAPPING: &[(&str, &str)] = &[
    (TOOL_SNAPSHOT, "browser.page.snapshot"),
    (TOOL_CLICK, "browser.page.click"),
    (TOOL_FILL, "browser.page.fill"),
    (TOOL_TYPE, "browser.page.type"),
    (TOOL_PRESS, "browser.page.press"),
    (TOOL_HOVER, "browser.page.hover"),
    (TOOL_SCROLL, "browser.page.scroll"),
    (TOOL_NAVIGATE, "browser.page.navigate"),
    (TOOL_READ, "browser.page.read"),
    (TOOL_SCREENSHOT, "browser.page.screenshot"),
    (TOOL_INFO, "browser.page.info"),
];

// ── Error codes ─────────────────────────────────────────────────────────────

pub const ERROR_UNAUTHORIZED: &str = "unauthorized";
pub const ERROR_FORBIDDEN: &str = "forbidden";
pub const ERROR_NOT_FOUND: &str = "not_found";
pub const ERROR_INVALID_REQUEST: &str = "invalid_request";
pub const ERROR_UNSUPPORTED_METHOD: &str = "unsupported_method";
pub const ERROR_TIMEOUT: &str = "timeout";
pub const ERROR_NOT_CONNECTED: &str = "not_connected";
pub const ERROR_TAB_NOT_ATTACHED: &str = "tab_not_attached";
pub const ERROR_TAB_CRASHED: &str = "tab_crashed";
pub const ERROR_INTERNAL: &str = "internal";
/// The ref belongs to a snapshot that is no longer current, or the element it
/// pointed at is gone.
pub const ERROR_STALE_REF: &str = "stale_ref";
/// `requireStableLocator` re-check failed: the element no longer matches the
/// snapshot it came from.
pub const ERROR_LOCATOR_UNSTABLE: &str = "locator_unstable";

/// The full error vocabulary, relay codes first, then the two additions this
/// contract introduces.
pub const RELAY_ERROR_CODES: &[&str] = &[
    "unauthorized",
    "forbidden",
    "not_found",
    "invalid_request",
    "unsupported_method",
    "timeout",
    "not_connected",
    "tab_not_attached",
    "tab_crashed",
    "internal",
    "stale_ref",
    "locator_unstable",
];

/// Whether a failure is a business outcome or an infrastructure failure.
///
/// Business failures map to [`ToolError::InvalidArguments`] and carry the
/// error code so the caller can branch on it. Infrastructure failures map to
/// [`ToolError::ExecutorUnavailable`]: the browser would not start, the
/// socket died, the page never answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserErrorKind {
    Business,
    Transport,
}

/// A browser failure carrying one of the codes above.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct BrowserError {
    pub kind: BrowserErrorKind,
    pub code: &'static str,
    pub message: String,
}

impl BrowserError {
    pub fn business(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: BrowserErrorKind::Business,
            code,
            message: message.into(),
        }
    }

    pub fn transport(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: BrowserErrorKind::Transport,
            code,
            message: message.into(),
        }
    }

    pub fn is_transport(&self) -> bool {
        self.kind == BrowserErrorKind::Transport
    }

    /// Project the failure onto the broker's error type.
    pub fn to_tool_error(&self) -> ToolError {
        let text = format!("{}: {}", self.code, self.message);
        match self.kind {
            BrowserErrorKind::Business => ToolError::InvalidArguments(text),
            BrowserErrorKind::Transport => ToolError::ExecutorUnavailable(text),
        }
    }
}

// ── Ref / snapshot identity ─────────────────────────────────────────────────

/// Format a node index as a ref: `1` → `e1`.
pub fn format_ref(index: u32) -> String {
    format!("e{index}")
}

/// Parse a ref back into its index. `e12` → `Some(12)`.
pub fn parse_ref(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('e')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|index| *index > 0)
}

/// Format the 8 raw bytes of a snapshot id as `s-<16 hex>`.
pub fn format_snapshot_id(bytes: &[u8; 8]) -> String {
    let mut out = String::with_capacity(2 + 16);
    out.push_str("s-");
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Mint a fresh snapshot id.
///
/// The id only has to be unique per browser session, so it is derived from
/// the clock, the process id and the OS-seeded hasher rather than from a
/// random-number crate the workspace does not depend on.
pub fn new_snapshot_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|delta| delta.as_nanos() as u64)
        .unwrap_or_default();
    hasher.write_u64(nanos);
    hasher.write_u32(std::process::id());
    format_snapshot_id(&hasher.finish().to_be_bytes())
}

// ── Limits ──────────────────────────────────────────────────────────────────

/// Default number of nodes a snapshot keeps.
pub const DEFAULT_MAX_NODES: usize = 500;
/// Hard ceiling on `maxNodes`; a caller asking for more is clamped.
pub const HARD_MAX_NODES: usize = 5_000;
/// Maximum number of DOM nodes walked while extracting one accessible name.
pub const MAX_NAME_NODES: usize = 256;
/// Maximum number of characters kept in one accessible name.
pub const MAX_NAME_CHARS: usize = 240;
/// Default number of characters `browser_read` returns.
pub const DEFAULT_READ_MAX_CHARS: usize = 20_000;
/// Hard ceiling for `browser_read`.
pub const HARD_READ_MAX_CHARS: usize = 200_000;

// ── Snapshot wire shape ─────────────────────────────────────────────────────

/// Bounding box of one node, rounded to whole pixels.
///
/// Whole pixels are deliberate: the stable-locator re-check compares the
/// recorded box against the live one, and sub-pixel jitter would make that
/// comparison flap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// Viewport size in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotViewport {
    pub width: u32,
    pub height: u32,
}

/// One addressable node in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotNode {
    #[serde(rename = "ref")]
    pub reference: String,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub disabled: bool,
    pub focused: bool,
    pub depth: u32,
    pub rect: NodeRect,
}

/// The snapshot document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(rename = "snapshotId")]
    pub snapshot_id: String,
    pub url: String,
    pub title: String,
    pub viewport: SnapshotViewport,
    pub nodes: Vec<SnapshotNode>,
    #[serde(rename = "nodeCount")]
    pub node_count: usize,
    pub truncated: bool,
}

// ── Staleness / stability rules ─────────────────────────────────────────────

/// Whether a ref's recorded snapshot no longer matches the page's latest one.
///
/// A missing id on either side counts as stale: the page lost its snapshot
/// bookkeeping (a navigation wiped the global), so no ref can be trusted.
pub fn is_stale(recorded_snapshot_id: Option<&str>, current_snapshot_id: Option<&str>) -> bool {
    match (recorded_snapshot_id, current_snapshot_id) {
        (Some(recorded), Some(current)) => recorded != current,
        _ => true,
    }
}

// ── Schemas ─────────────────────────────────────────────────────────────────

pub const SNAPSHOT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "maxNodes": {
            "type": "integer",
            "minimum": 1,
            "maximum": 5000,
            "description": "Maximum number of nodes to keep. The default is 500."
        }
    },
    "additionalProperties": false
}"#;

pub const CLICK_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "ref": {"type": "string", "minLength": 2, "description": "Node ref from the latest browser_snapshot."},
        "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button. Defaults to left."},
        "clickCount": {"type": "integer", "minimum": 1, "maximum": 3, "description": "Number of clicks. 2 means a double click."},
        "requireStableLocator": {"type": "boolean", "description": "Re-check role/name/rect before clicking. Defaults to false."}
    },
    "required": ["ref"],
    "additionalProperties": false
}"#;

pub const FILL_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "ref": {"type": "string", "minLength": 2, "description": "Node ref from the latest browser_snapshot."},
        "value": {"type": "string", "description": "Text to write into the field in one go."},
        "requireStableLocator": {"type": "boolean", "description": "Re-check role/name/rect before filling. Defaults to false."}
    },
    "required": ["ref", "value"],
    "additionalProperties": false
}"#;

pub const TYPE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "ref": {"type": "string", "minLength": 2, "description": "Node ref from the latest browser_snapshot."},
        "text": {"type": "string", "description": "Text to type character by character."},
        "delayMs": {"type": "integer", "minimum": 0, "maximum": 5000, "description": "Delay between characters. Defaults to 0."}
    },
    "required": ["ref", "text"],
    "additionalProperties": false
}"#;

pub const PRESS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "key": {"type": "string", "minLength": 1, "description": "Key name, e.g. Enter, Escape, Tab, ArrowDown, or a single character."}
    },
    "required": ["key"],
    "additionalProperties": false
}"#;

pub const HOVER_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "ref": {"type": "string", "minLength": 2, "description": "Node ref from the latest browser_snapshot."},
        "requireStableLocator": {"type": "boolean", "description": "Re-check role/name/rect before hovering. Defaults to false."}
    },
    "required": ["ref"],
    "additionalProperties": false
}"#;

pub const SCROLL_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "ref": {"type": "string", "minLength": 2, "description": "Node ref to scroll into view. Mutually exclusive with deltaX/deltaY."},
        "x": {"type": "number", "description": "Wheel position x. Defaults to the viewport centre."},
        "y": {"type": "number", "description": "Wheel position y. Defaults to the viewport centre."},
        "deltaX": {"type": "number", "description": "Horizontal wheel delta."},
        "deltaY": {"type": "number", "description": "Vertical wheel delta."}
    },
    "additionalProperties": false
}"#;

pub const NAVIGATE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "url": {"type": "string", "minLength": 1, "description": "Absolute http(s) URL to open."}
    },
    "required": ["url"],
    "additionalProperties": false
}"#;

pub const READ_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "maxChars": {
            "type": "integer",
            "minimum": 1,
            "maximum": 200000,
            "description": "Maximum number of characters to return. The default is 20000."
        }
    },
    "additionalProperties": false
}"#;

pub const SCREENSHOT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."},
        "format": {"type": "string", "enum": ["png", "jpeg"], "description": "Image format. Defaults to png."},
        "quality": {"type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG quality. Ignored for png."}
    },
    "additionalProperties": false
}"#;

pub const INFO_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "tabId": {"type": "integer", "minimum": 1, "description": "Target tab for the relay transport; overrides the tab chosen in Settings. The launched browser has one page and refuses it."}
    },
    "additionalProperties": false
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_tool_accepts_a_target_tab() {
        // `tabId` is per call: the relay transport can drive any attached tab, so a
        // caller names its target instead of inheriting the one picked at startup. A
        // schema that forgot the field would reject the argument before it is routed.
        for (name, raw) in [
            ("browser_snapshot", SNAPSHOT_SCHEMA),
            ("browser_click", CLICK_SCHEMA),
            ("browser_fill", FILL_SCHEMA),
            ("browser_type", TYPE_SCHEMA),
            ("browser_press", PRESS_SCHEMA),
            ("browser_hover", HOVER_SCHEMA),
            ("browser_scroll", SCROLL_SCHEMA),
            ("browser_navigate", NAVIGATE_SCHEMA),
            ("browser_read", READ_SCHEMA),
            ("browser_screenshot", SCREENSHOT_SCHEMA),
            ("browser_info", INFO_SCHEMA),
        ] {
            let value: serde_json::Value = serde_json::from_str(raw).expect("schema is valid JSON");
            let tab = &value["properties"]["tabId"];
            assert_eq!(tab["type"], "integer", "{name} must accept tabId");
            assert_eq!(tab["minimum"], 1, "{name} tabId is a positive integer");
        }
    }
    #[test]
    fn tool_names_are_unique_and_ordered() {
        let mut names: Vec<&str> = BROWSER_TOOL_NAMES.to_vec();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "browser tool names must be unique");
        assert_eq!(BROWSER_TOOL_NAMES.len(), BROWSER_OPERATION_NAMES.len());
    }

    #[test]
    fn relay_mapping_covers_every_tool() {
        assert_eq!(RELAY_TOOL_MAPPING.len(), BROWSER_TOOL_NAMES.len());
        for (rust_name, relay_name) in RELAY_TOOL_MAPPING {
            assert!(
                BROWSER_TOOL_NAMES.contains(rust_name),
                "{rust_name} is not a registered browser tool"
            );
            assert!(
                relay_name.starts_with("browser.page."),
                "{relay_name} does not follow the browser.page.* convention"
            );
        }
    }

    #[test]
    fn error_vocabulary_carries_the_two_new_codes() {
        assert!(RELAY_ERROR_CODES.contains(&ERROR_STALE_REF));
        assert!(RELAY_ERROR_CODES.contains(&ERROR_LOCATOR_UNSTABLE));
        assert_eq!(RELAY_ERROR_CODES.len(), 12);
    }

    #[test]
    fn refs_round_trip() {
        assert_eq!(format_ref(1), "e1");
        assert_eq!(format_ref(15), "e15");
        assert_eq!(parse_ref("e1"), Some(1));
        assert_eq!(parse_ref("e42"), Some(42));
        assert_eq!(parse_ref("e0"), None);
        assert_eq!(parse_ref("@e1"), None);
        assert_eq!(parse_ref("e"), None);
        assert_eq!(parse_ref("ex"), None);
        assert_eq!(parse_ref(""), None);
    }

    #[test]
    fn snapshot_id_has_the_documented_shape() {
        let id = new_snapshot_id();
        assert!(id.starts_with("s-"));
        assert_eq!(id.len(), 2 + 16);
        assert!(id[2..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn staleness_compares_snapshot_ids() {
        assert!(!is_stale(Some("s-a"), Some("s-a")));
        assert!(is_stale(Some("s-a"), Some("s-b")));
        assert!(is_stale(None, Some("s-a")));
        assert!(is_stale(Some("s-a"), None));
        assert!(is_stale(None, None));
    }

    #[test]
    fn business_and_transport_errors_map_differently() {
        let business = BrowserError::business(ERROR_STALE_REF, "gone");
        assert!(matches!(
            business.to_tool_error(),
            ToolError::InvalidArguments(message) if message.contains("stale_ref")
        ));
        let transport = BrowserError::transport(ERROR_NOT_CONNECTED, "no socket");
        assert!(matches!(
            transport.to_tool_error(),
            ToolError::ExecutorUnavailable(message) if message.contains("not_connected")
        ));
    }
}
