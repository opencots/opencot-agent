// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The model-facing contract for desktop automation: names, schemas, error codes.
//!
//! Built on the UIA bridge (`apps/desktop/resources/uia-bridge/bridge.ps1`), the
//! same way the browser tools are built on the CDP relay. The vocabulary is
//! deliberately the browser's: an element id goes stale, a coordinate belongs to
//! exactly one window, and "dispatched" is not "verified".

/// Read tools: they observe and never change the desktop.
pub const TOOL_SESSION: &str = "computer_session";
pub const TOOL_APPS: &str = "computer_apps";
pub const TOOL_OBSERVE: &str = "computer_observe";
pub const TOOL_ELEMENT: &str = "computer_element";
pub const TOOL_SCREENSHOT: &str = "computer_screenshot";
pub const TOOL_HIT_TEST: &str = "computer_hit_test";
pub const TOOL_FOREGROUND: &str = "computer_foreground";

/// Write tools: they click, type or move focus, so a person is asked first.
pub const TOOL_FOCUS: &str = "computer_focus";
pub const TOOL_CLICK: &str = "computer_click";
pub const TOOL_TYPE: &str = "computer_type";
pub const TOOL_KEY: &str = "computer_key";

/// Scroll only moves a viewport. It is a read of the page, not a change of data.
pub const TOOL_SCROLL: &str = "computer_scroll";

/// Stable error codes, matching the bridge's own so the model learns one set.
pub const ERROR_STALE_REF: &str = "stale_ref";
pub const ERROR_WINDOW_OCCLUDED: &str = "window_occluded";
pub const ERROR_FOREGROUND_REQUIRED: &str = "foreground_required";
pub const ERROR_NOT_FOUND: &str = "not_found";
pub const ERROR_INVALID_REQUEST: &str = "invalid_request";
pub const ERROR_BRIDGE_UNAVAILABLE: &str = "bridge_unavailable";
/// A coordinate click that never went through approval, or already used its one
/// approval. Named separately so "ask a person" is distinguishable from a typo.
pub const ERROR_APPROVAL_REQUIRED: &str = "approval_required";

/// A coordinate action on a window nobody has captured since the last action on
/// it. Named on its own because the recovery is specific: capture that window,
/// look at the picture, then act on the pixels it shows.
pub const ERROR_SCREENSHOT_REQUIRED: &str = "screenshot_required";

/// The machine is locked: no input desktop, so nothing can be seen or clicked.
/// A distinct code because the recovery is outside the tool — a person has to
/// unlock, and no retry or different argument will help.
pub const ERROR_SESSION_LOCKED: &str = "session_locked";

/// Every tool, in registration order. Used by tests and by host-core.
pub const COMPUTER_TOOL_NAMES: [&str; 12] = [
    TOOL_SESSION,
    TOOL_APPS,
    TOOL_OBSERVE,
    TOOL_ELEMENT,
    TOOL_SCREENSHOT,
    TOOL_HIT_TEST,
    TOOL_FOREGROUND,
    TOOL_SCROLL,
    TOOL_FOCUS,
    TOOL_CLICK,
    TOOL_TYPE,
    TOOL_KEY,
];

/// One window selectors. `windowId` wins when both are present (the bridge
/// refuses to guess between several windows of one app).
const TARGET: &str = r#"
    "app": {"type": "string", "minLength": 1, "description": "Application name or pid, from computer_apps."},
    "windowId": {"type": "integer", "minimum": 1, "description": "Window handle from computer_apps / computer_observe. Preferred over app."}"#;

pub const SESSION_SCHEMA: &str = r#"{"type":"object","properties":{},"additionalProperties":false}"#;

pub const APPS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "query": {"type": "string", "minLength": 1, "description": "Filter by process name or window title. Omit to list everything running."}
    },
    "additionalProperties": false
}"#;

pub const OBSERVE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "maxDepth": {"type": "integer", "minimum": 0, "maximum": 100, "description": "Tree depth limit. Default 12."},
        "maxElements": {"type": "integer", "minimum": 1, "maximum": 10000, "description": "Node limit. Default 500; truncated=true when hit."},
        "includeMenus": {"type": "boolean", "description": "Expand menu contents. Default false (menus are large)."},
        "details": {"type": "boolean", "description": "Include automationId and className. Needed to target keys by stable id."}
    },
    "additionalProperties": false
}"#;

pub const ELEMENT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "elementId": {"type": "string", "minLength": 1, "description": "Element id from the latest computer_observe."}
    },
    "required": ["elementId"],
    "additionalProperties": false
}"#;

pub const SCREENSHOT_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "format": {"type": "string", "enum": ["png", "jpeg"], "description": "Default png."},
        "scale": {"type": "number", "exclusiveMinimum": 0, "maximum": 1, "description": "Downscale factor for the saved image. Default 1."}
    },
    "additionalProperties": false
}"#;

pub const HIT_TEST_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "x": {"type": "number", "description": "Screen pixel x (physical)."},
        "y": {"type": "number", "description": "Screen pixel y (physical)."}
    },
    "required": ["x", "y"],
    "additionalProperties": false
}"#;

pub const FOREGROUND_SCHEMA: &str = r#"{"type":"object","properties":{},"additionalProperties":false}"#;

pub const FOCUS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": { __TARGET__ },
    "additionalProperties": false
}"#;

pub const CLICK_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "elementId": {"type": "string", "minLength": 1, "description": "Preferred: click the element itself (no focus needed, cannot drift)."},
        "x": {"type": "number", "description": "Screen pixel x. Take computer_screenshot of that window first: a coordinate click is refused with screenshot_required unless a capture of that window is newer than the last pixel action on it. Coordinate clicks also need a person's approval; one approval = one click. The pointer is moved there and returned to where it was afterwards (`restoredTo` in the result)."},
        "y": {"type": "number", "description": "Screen pixel y."},
        "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Default left."},
        "clickCount": {"type": "integer", "minimum": 1, "maximum": 3, "description": "Default 1; 2 is a double click."}
    },
    "additionalProperties": false
}"#;

pub const TYPE_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "elementId": {"type": "string", "minLength": 1, "description": "Focus this element first (and use its value pattern when it has one)."},
        "text": {"type": "string", "description": "Text to write."}
    },
    "required": ["text"],
    "additionalProperties": false
}"#;

pub const KEY_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "key": {"type": "string", "minLength": 1, "description": "Enter, Tab, Escape, Backspace, Delete, Home, End, PageUp, PageDown, arrows, F1-F12, or one character."},
        "modifiers": {"type": "array", "items": {"type": "string", "enum": ["shift", "control", "alt"]}, "maxItems": 3}
    },
    "required": ["key"],
    "additionalProperties": false
}"#;

pub const SCROLL_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        __TARGET__,
        "elementId": {"type": "string", "minLength": 1, "description": "Scroll at this element's centre."},
        "x": {"type": "number", "description": "Or scroll at this screen pixel; a capture of that window has to be newer than the last pixel action on it (`screenshot_required` otherwise). The pointer is moved there for the wheel and returned afterwards (`restoredTo`)."},
        "y": {"type": "number", "description": "Screen pixel y."},
        "lines": {"type": "integer", "minimum": -10, "maximum": 10, "description": "Positive scrolls down. Default 3, zero is refused."}
    },
    "additionalProperties": false
}"#;

/// `__TARGET__` is spliced in at build time by [`schema`] so the two window
/// selectors are written once. Keeping them in one place is the same rule the
/// browser contract follows for `ref`: a duplicated field drifts.
pub fn schema(raw: &str) -> serde_json::Value {
    let expanded = raw.replace("__TARGET__", TARGET);
    serde_json::from_str(&expanded).unwrap_or_else(|error| {
        panic!("computer tool schema is not valid JSON: {error}\n{expanded}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_parses_and_is_an_object() {
        for raw in [
            SESSION_SCHEMA,
            APPS_SCHEMA,
            OBSERVE_SCHEMA,
            ELEMENT_SCHEMA,
            SCREENSHOT_SCHEMA,
            HIT_TEST_SCHEMA,
            FOREGROUND_SCHEMA,
            FOCUS_SCHEMA,
            CLICK_SCHEMA,
            TYPE_SCHEMA,
            KEY_SCHEMA,
            SCROLL_SCHEMA,
        ] {
            let value = schema(raw);
            assert!(value.is_object(), "schema must be an object: {value}");
            assert_eq!(value["type"], "object");
        }
    }

    #[test]
    fn the_target_selectors_are_present_where_they_belong() {
        let observe = schema(OBSERVE_SCHEMA);
        assert!(observe["properties"]["windowId"].is_object());
        assert!(observe["properties"]["app"].is_object());
        // A tool that takes no window must not grow one by accident.
        assert!(schema(SESSION_SCHEMA).get("properties").is_some());
        assert!(schema(FOREGROUND_SCHEMA).get("properties").is_some());
    }

    #[test]
    fn names_are_unique_and_ordered() {
        let mut names = COMPUTER_TOOL_NAMES.to_vec();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "computer tool names must be unique");
        assert!(COMPUTER_TOOL_NAMES.iter().all(|name| name.starts_with("computer_")));
    }
}
