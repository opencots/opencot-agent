// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The desktop tools: one executor per semantic operation, over the UIA bridge.
//!
//! The rules are the ones the browser family already follows, so a model does not
//! have to learn a second dialect:
//!
//! * **element actions before pointer actions** — `computer_click` with an
//!   `elementId` invokes the element and works on a background window; a pixel
//!   click has to reach the point and is refused when another window owns it;
//! * **writing a value before typing it** — `computer_type` uses the control's
//!   value pattern when it has one, and only sends keystrokes when the window is
//!   in front;
//! * **dispatch is not completion** — every action returns `verified: false`;
//!   the caller observes again to see whether the application reacted.
//!
//! Approval tiers live in [`tool_specs`]. Read tools never ask; anything that
//! changes the desktop does, and a coordinate click additionally needs the
//! single-use grant from [`super::token`].

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    definition::ToolCapability,
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
};
use opencot_protocol::ToolInvocationId;

use super::client::{BridgeClient, BridgeError};
use super::contract::{self, schema, ERROR_APPROVAL_REQUIRED};
use super::sight::SightRegistry;
use super::token;

/// Which operation a registered tool performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerOp {
    Session,
    Apps,
    Observe,
    Element,
    Screenshot,
    HitTest,
    Foreground,
    Scroll,
    Focus,
    Click,
    Type,
    Key,
}

/// One registration entry: what the broker publishes and what answers it.
#[derive(Debug, Clone)]
pub struct ComputerToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    pub capability: ToolCapability,
    pub requires_approval: bool,
    pub op: ComputerOp,
}

/// Every desktop tool, in registration order.
pub fn tool_specs() -> Vec<ComputerToolSpec> {
    vec![
        ComputerToolSpec {
            name: contract::TOOL_SESSION,
            description:
                "Report what desktop automation can do here: platform, whether the bridge is \
                 DPI-aware, whether the session is locked, and the method list. Read-only; call it \
                 first when a computer_* tool behaves unexpectedly. While `sessionLocked` is true \
                 there is no input desktop, so observe/click/type/key/scroll/screenshot/hit_test/\
                 focus/foreground are all refused with `session_locked` instead of hanging — a \
                 person has to unlock the machine, and computer_apps still answers.",
            schema: schema(contract::SESSION_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Session,
        },
        ComputerToolSpec {
            name: contract::TOOL_APPS,
            description:
                "List running applications and their top-level windows (windowId, title, class, \
                 bounds, isOnScreen). Pass `query` to filter by process name or window title. A \
                 windowId is what every other computer_* tool accepts.",
            schema: schema(contract::APPS_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Apps,
        },
        ComputerToolSpec {
            name: contract::TOOL_OBSERVE,
            description:
                "Flatten one window into an addressable element tree. Returns a snapshotId and \
                 nodes with `elementId` (valid only for this snapshot), role, name, value, bounds. \
                 Pass `details` to include `automationId` — the stable, language-independent id \
                 worth targeting (a Chinese Windows calculator names its keys 零/一/加).",
            schema: schema(contract::OBSERVE_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Observe,
        },
        ComputerToolSpec {
            name: contract::TOOL_ELEMENT,
            description:
                "Resolve one elementId against the current snapshot. Returns the node, or \
                 `stale=true` when the id came from an earlier observation — observe again rather \
                 than guessing what sits there now.",
            schema: schema(contract::ELEMENT_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Element,
        },
        ComputerToolSpec {
            name: contract::TOOL_SCREENSHOT,
            description:
                "Capture one window to a file and return the path plus pixel size and origin. \
                 The image is physical pixels: image (0,0) is (originX, originY) on screen. \
                 Refused with window_occluded when another window covers the target — it will not \
                 hand you a picture of a different application.",
            schema: schema(contract::SCREENSHOT_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Screenshot,
        },
        ComputerToolSpec {
            name: contract::TOOL_HIT_TEST,
            description:
                "Ask which element and which top-level window own a screen point. Use it to check \
                 a coordinate before clicking, or to find out what is covering a window.",
            schema: schema(contract::HIT_TEST_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::HitTest,
        },
        ComputerToolSpec {
            name: contract::TOOL_FOREGROUND,
            description:
                "Report the window that is in front right now (windowId, title, class, pid, dpi \
                 scale). Useful before keystrokes: they only reach the foreground window.",
            schema: schema(contract::FOREGROUND_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Foreground,
        },
        ComputerToolSpec {
            name: contract::TOOL_SCROLL,
            description:
                "Scroll the wheel at a point or at an element's centre. Only moves a viewport, so \
                 it is not gated — but a point owned by another window is refused.",
            schema: schema(contract::SCROLL_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: ComputerOp::Scroll,
        },
        ComputerToolSpec {
            name: contract::TOOL_FOCUS,
            description:
                "Ask Windows to bring a window to the front. The reply says whether the request \
                 was accepted: a background process is often refused, and this tool never claims \
                 otherwise. Screenshots and keystrokes need the window actually in front.",
            schema: schema(contract::FOCUS_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: ComputerOp::Focus,
        },
        ComputerToolSpec {
            name: contract::TOOL_CLICK,
            description:
                "Click. With `elementId` it invokes the element (buttons, menu items, checkboxes) \
                 — works while the window is in the background and cannot miss. With `x`/`y` it \
                 sends a real pointer click at that screen pixel; those need a person's approval, \
                 one approval covers exactly one click, and the point must belong to the named \
                 window. Capture that window with computer_screenshot before clicking at pixels: \
                 a pixel click is refused with `screenshot_required` when nothing has captured the \
                 window since the last action on it.",
            schema: schema(contract::CLICK_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: ComputerOp::Click,
        },
        ComputerToolSpec {
            name: contract::TOOL_TYPE,
            description:
                "Write text into a control. It prefers the control's value pattern (works in the \
                 background) and falls back to real keystrokes, which are refused unless the \
                 window is in front — typing into whatever happens to be focused is worse than \
                 failing.",
            schema: schema(contract::TYPE_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: ComputerOp::Type,
        },
        ComputerToolSpec {
            name: contract::TOOL_KEY,
            description:
                "Press one key (with optional shift/control/alt). Sent as real keystrokes, so the \
                 target window must be in front; otherwise foreground_required.",
            schema: schema(contract::KEY_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: ComputerOp::Key,
        },
    ]
}

pub struct ComputerToolExecutor {
    client: Arc<BridgeClient>,
    op: ComputerOp,
    /// Shared with every other `computer_*` executor of this broker: "this window
    /// was captured" is a fact about the desktop, not about one tool.
    sight: Arc<SightRegistry>,
}

impl ComputerToolExecutor {
    pub fn new(client: Arc<BridgeClient>, op: ComputerOp, sight: Arc<SightRegistry>) -> Self {
        Self { client, op, sight }
    }
}

#[async_trait]
impl ToolExecutor for ComputerToolExecutor {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        // D4: pixels are only meaningful against a picture of that window. This is
        // checked before `translate`, because translating a coordinate click
        // *consumes* the approval token: a click refused here must not spend the
        // approval it was given, or the person is asked twice for one click.
        let pixel_window = self.pixel_target(&request)?;
        if let Some(window_id) = pixel_window {
            self.sight
                .require_fresh(window_id)
                .map_err(ToolError::InvalidArguments)?;
        }
        let (method, params) = self.translate(&request)?;
        let data = self
            .client
            .call(method, params)
            .await
            .map_err(|error| BridgeError::to_tool_error(&error))?;
        // Only after the action landed: a refused or failed call left the screen as
        // it was, so the picture the caller looked at is still current.
        if let Some(window_id) = pixel_window {
            self.sight.note_pixel_action(window_id);
        }
        if self.op == ComputerOp::Screenshot {
            // The reply names the window it captured, which is authoritative when
            // the call selected it by app name rather than by id.
            if let Some(window_id) = data.get("windowId").and_then(Value::as_i64) {
                self.sight.note_screenshot(window_id);
            }
        }
        Ok(ToolResult {
            output: data,
            operation_id: None,
        })
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }

    /// Decide "this click cannot work" before a person is asked about it.
    ///
    /// Without this the broker parks the call for approval first, the person
    /// approves, and only then does the screenshot rule refuse it — so the same
    /// click asks twice after a screenshot. The check below is the same one
    /// `invoke` runs; it is duplicated on purpose, because `approve` dispatches
    /// directly and must not skip the guard.
    fn precheck(&self, request: &ToolInvocation) -> Result<(), ToolError> {
        if let Some(window_id) = self.pixel_target(request)? {
            self.sight
                .require_fresh(window_id)
                .map_err(ToolError::InvalidArguments)?;
        }
        Ok(())
    }
}

impl ComputerToolExecutor {
    /// The window a pixel action aims at, when it picks pixels instead of naming
    /// an element.
    ///
    /// `Err` when it picks pixels but names no window: an unnamed window cannot be
    /// matched against a picture, and letting that through would make the
    /// screenshot rule optional for anyone who omits one field. Coordinate clicks
    /// already have to name their window for the approval token, so this changes
    /// nothing for a caller that was working.
    fn pixel_target(&self, request: &ToolInvocation) -> Result<Option<i64>, ToolError> {
        let picks_pixels = match self.op {
            ComputerOp::Click | ComputerOp::Scroll => {
                request.arguments.get("elementId").and_then(Value::as_str).is_none()
            }
            _ => false,
        };
        if !picks_pixels {
            return Ok(None);
        }
        match request.arguments.get("windowId").and_then(Value::as_i64) {
            Some(window_id) if window_id != 0 => Ok(Some(window_id)),
            _ => Err(ToolError::InvalidArguments(format!(
                "{}: a coordinate action has to name windowId, so the pixels can be checked against \
                 a screenshot of that window",
                contract::ERROR_INVALID_REQUEST
            ))),
        }
    }

    /// Tool arguments -> the bridge's `{method, params}`.
    ///
    /// Kept in one place so the schema and the wire format cannot drift: every
    /// field named here is a field the schema above allows.
    fn translate(&self, request: &ToolInvocation) -> Result<(&'static str, Value), ToolError> {
        let args = &request.arguments;
        let string = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
        let number = |key: &str| args.get(key).and_then(Value::as_f64);
        let integer = |key: &str| args.get(key).and_then(Value::as_i64);
        let flag = |key: &str| args.get(key).and_then(Value::as_bool);

        let target = |params: &mut Value| {
            if let Some(window) = integer("windowId") {
                params["windowId"] = json!(window);
            } else if let Some(app) = string("app") {
                params["app"] = json!(app);
            }
        };

        match self.op {
            ComputerOp::Session => Ok(("capabilities", json!({}))),
            ComputerOp::Apps => match string("query") {
                Some(query) => Ok(("find_apps", json!({ "query": query }))),
                None => Ok(("list_apps", json!({}))),
            },
            ComputerOp::Foreground => Ok(("foreground", json!({}))),
            ComputerOp::Observe => {
                let mut params = json!({});
                target(&mut params);
                if let Some(depth) = integer("maxDepth") {
                    params["maxDepth"] = json!(depth);
                }
                if let Some(elements) = integer("maxElements") {
                    params["maxElements"] = json!(elements);
                }
                if let Some(include) = flag("includeMenus") {
                    params["includeMenus"] = json!(include);
                }
                if let Some(details) = flag("details") {
                    params["details"] = json!(details);
                }
                Ok(("observe", params))
            }
            ComputerOp::Element => {
                let mut params = json!({ "elementId": required(request, "elementId")? });
                target(&mut params);
                Ok(("element_info", params))
            }
            ComputerOp::Screenshot => {
                let mut params = json!({});
                target(&mut params);
                if let Some(format) = string("format") {
                    params["format"] = json!(format);
                }
                if let Some(scale) = number("scale") {
                    params["scale"] = json!(scale);
                }
                Ok(("screenshot", params))
            }
            ComputerOp::HitTest => {
                let mut params = json!({
                    "x": required_number(request, "x")?,
                    "y": required_number(request, "y")?,
                });
                target(&mut params);
                Ok(("hit_test", params))
            }
            ComputerOp::Scroll => {
                let mut params = json!({});
                target(&mut params);
                if let Some(element) = string("elementId") {
                    params["elementId"] = json!(element);
                }
                if let (Some(x), Some(y)) = (number("x"), number("y")) {
                    params["x"] = json!(x);
                    params["y"] = json!(y);
                }
                if let Some(lines) = integer("lines") {
                    params["lines"] = json!(lines);
                }
                Ok(("scroll", params))
            }
            ComputerOp::Focus => {
                let mut params = json!({});
                target(&mut params);
                Ok(("focus", params))
            }
            ComputerOp::Click => {
                let mut params = json!({});
                target(&mut params);
                if let Some(element) = string("elementId") {
                    // The id names the target, so no pixel approval is needed:
                    // there is nothing to swap between approval and execution.
                    params["elementId"] = json!(element);
                } else {
                    // A pixel click needs the single-use grant that the approval
                    // path recorded for exactly this point.
                    token::consume(args).map_err(|message| {
                        ToolError::InvalidArguments(format!("{}: {message}", ERROR_APPROVAL_REQUIRED))
                    })?;
                    params["x"] = json!(required_number(request, "x")?);
                    params["y"] = json!(required_number(request, "y")?);
                }
                if let Some(button) = string("button") {
                    params["button"] = json!(button);
                }
                if let Some(count) = integer("clickCount") {
                    params["clickCount"] = json!(count);
                }
                Ok(("click", params))
            }
            ComputerOp::Type => {
                let mut params = json!({ "text": required(request, "text")? });
                target(&mut params);
                if let Some(element) = string("elementId") {
                    params["elementId"] = json!(element);
                }
                Ok(("type", params))
            }
            ComputerOp::Key => {
                let mut params = json!({ "key": required(request, "key")? });
                target(&mut params);
                if let Some(modifiers) = args.get("modifiers").and_then(Value::as_array) {
                    let list: Vec<Value> = modifiers
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|value| json!(value))
                        .collect();
                    if !list.is_empty() {
                        params["modifiers"] = Value::Array(list);
                    }
                }
                Ok(("press", params))
            }
        }
    }
}

fn required<'a>(request: &'a ToolInvocation, key: &str) -> Result<&'a str, ToolError> {
    request
        .arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            ToolError::InvalidArguments(format!("{} requires a non-empty `{key}`", request.tool_name))
        })
}

fn required_number(request: &ToolInvocation, key: &str) -> Result<f64, ToolError> {
    request
        .arguments
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| {
            ToolError::InvalidArguments(format!("{} requires a numeric `{key}`", request.tool_name))
        })
}

impl BridgeError {
    /// Bridge failures reach the model as `InvalidArguments` with the stable code
    /// in front, the way `BrowserError::to_tool_error` reports `stale_ref`: the
    /// caller can branch on the code without parsing prose.
    fn to_tool_error(&self) -> ToolError {
        match self {
            BridgeError::Unavailable(message) => ToolError::ExecutorUnavailable(format!(
                "{}: {message}",
                contract::ERROR_BRIDGE_UNAVAILABLE
            )),
            BridgeError::Refused { .. } | BridgeError::Protocol(_) => {
                ToolError::InvalidArguments(self.message())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ComputerToolSpec {
        tool_specs()
            .into_iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("missing spec {name}"))
    }

    #[test]
    fn the_family_is_complete_and_matches_the_contract() {
        let specs = tool_specs();
        assert_eq!(specs.len(), contract::COMPUTER_TOOL_NAMES.len());
        let names: Vec<&str> = specs.iter().map(|spec| spec.name).collect();
        for expected in contract::COMPUTER_TOOL_NAMES {
            assert!(names.contains(&expected), "{expected} is not registered");
        }
    }

    #[test]
    fn only_actions_that_change_the_desktop_ask_a_person() {
        let gated: Vec<&str> = tool_specs()
            .into_iter()
            .filter(|spec| spec.requires_approval)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            gated,
            vec![
                contract::TOOL_FOCUS,
                contract::TOOL_CLICK,
                contract::TOOL_TYPE,
                contract::TOOL_KEY,
            ],
            "reading, listing, hit-testing and scrolling must not prompt"
        );
        // Scrolling moves a viewport, not data: it stays a read.
        assert_eq!(spec(contract::TOOL_SCROLL).capability, ToolCapability::Read);
        assert_eq!(spec(contract::TOOL_CLICK).capability, ToolCapability::Write);
    }

    #[test]
    fn every_spec_schema_is_an_object() {
        for spec in tool_specs() {
            assert_eq!(spec.schema["type"], "object", "{}", spec.name);
            assert!(!spec.description.is_empty(), "{} has no description", spec.name);
        }
    }
}
