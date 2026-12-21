// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The browser tools: one executor per semantic operation.
//!
//! Every tool shares one [`BrowserSession`], which owns the browser process
//! and the DevTools socket. The session is the only thing that may hold a
//! connection; element handles never leave the page.

use crate::tools::browser::cdp::CdpClient;
use crate::tools::browser::contract::{
    self, BrowserError, Snapshot, SnapshotViewport, ERROR_INVALID_REQUEST, ERROR_LOCATOR_UNSTABLE,
    ERROR_STALE_REF,
};
use crate::tools::browser::launcher::{self, BrowserLaunch};
use crate::tools::browser::snapshot::{self, CollectedPage, ElementFacts, RawRect};
use crate::{
    definition::ToolCapability,
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use opencot_protocol::ToolInvocationId;
use serde::Deserialize;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The boxed future the session hands to a tool body.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, BrowserError>> + Send + 'a>>;

/// The semantic operation behind a tool name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserOp {
    Snapshot,
    Click,
    Fill,
    Type,
    Press,
    Hover,
    Scroll,
    Navigate,
    Read,
    Screenshot,
    Info,
}

/// One registration entry: what the broker should publish and what should
/// answer when the tool is called.
#[derive(Debug, Clone)]
pub struct BrowserToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    pub capability: ToolCapability,
    pub requires_approval: bool,
    pub op: BrowserOp,
}

/// Every browser tool, in registration order.
pub fn tool_specs() -> Vec<BrowserToolSpec> {
    vec![
        BrowserToolSpec {
            name: contract::TOOL_SNAPSHOT,
            description:
                "Capture the page as an addressable snapshot. Returns a snapshotId and a node \
                 list; every node carries a ref (`e1`, `e2`, …) that the other browser tools \
                 accept. Refs go stale as soon as the page changes — snapshot again after a \
                 navigation.",
            schema: schema_value(contract::SNAPSHOT_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: BrowserOp::Snapshot,
        },
        BrowserToolSpec {
            name: contract::TOOL_CLICK,
            description:
                "Click an element from the latest snapshot. Pass `requireStableLocator` to \
                 refuse the click when the element's role, name or position changed since the \
                 snapshot.",
            schema: schema_value(contract::CLICK_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: BrowserOp::Click,
        },
        BrowserToolSpec {
            name: contract::TOOL_FILL,
            description:
                "Write a value into a field from the latest snapshot. The whole value is \
                 written in one go, replacing whatever was there.",
            schema: schema_value(contract::FILL_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: BrowserOp::Fill,
        },
        BrowserToolSpec {
            name: contract::TOOL_TYPE,
            description:
                "Type text into a field from the latest snapshot, one character at a time. Use \
                 `browser_fill` unless the page needs real key events.",
            schema: schema_value(contract::TYPE_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: BrowserOp::Type,
        },
        BrowserToolSpec {
            name: contract::TOOL_PRESS,
            description:
                "Press a key on the page, e.g. Enter, Escape, Tab, ArrowDown, or a single \
                 character. This is page-level: it does not need a ref. Enter and Tab commit \
                 forms, so this asks a person first — same rule as clicking the submit button.",
            schema: schema_value(contract::PRESS_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: true,
            op: BrowserOp::Press,
        },
        BrowserToolSpec {
            name: contract::TOOL_HOVER,
            description: "Move the mouse over an element from the latest snapshot.",
            schema: schema_value(contract::HOVER_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: false,
            op: BrowserOp::Hover,
        },
        BrowserToolSpec {
            name: contract::TOOL_SCROLL,
            description:
                "Scroll the page. Pass a `ref` to bring that element into view, or `deltaX` / \
                 `deltaY` to wheel the page by an amount.",
            schema: schema_value(contract::SCROLL_SCHEMA),
            capability: ToolCapability::Write,
            requires_approval: false,
            op: BrowserOp::Scroll,
        },
        BrowserToolSpec {
            name: contract::TOOL_NAVIGATE,
            description: "Open an absolute http(s) URL in the managed browser tab.",
            schema: schema_value(contract::NAVIGATE_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: BrowserOp::Navigate,
        },
        BrowserToolSpec {
            name: contract::TOOL_READ,
            description: "Read the visible text of the current page.",
            schema: schema_value(contract::READ_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: BrowserOp::Read,
        },
        BrowserToolSpec {
            name: contract::TOOL_SCREENSHOT,
            description: "Capture the current page as a PNG (or JPEG) data URL.",
            schema: schema_value(contract::SCREENSHOT_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: BrowserOp::Screenshot,
        },
        BrowserToolSpec {
            name: contract::TOOL_INFO,
            description:
                "Report the browser and the current page: version, URL, title and viewport.",
            schema: schema_value(contract::INFO_SCHEMA),
            capability: ToolCapability::Read,
            requires_approval: false,
            op: BrowserOp::Info,
        },
    ]
}

/// Parse one of the schema constants.
fn schema_value(schema: &str) -> Value {
    serde_json::from_str(schema).expect("browser tool schemas are valid JSON")
}

// ── Connection ──────────────────────────────────────────────────────────────

/// A live browser plus its DevTools session.
pub struct Connection {
    /// `None` when the page lives in the person's own browser: there is nothing of
    /// ours to shut down, and no launch to describe in `browser_info`.
    pub launch: Option<BrowserLaunch>,
    pub transport: Transport,
}

/// Where the DevTools calls go: a socket we opened, or the desktop relay.
pub enum Transport {
    Devtools(CdpClient),
    Relay(super::relay::RelayCdp),
}

impl Connection {
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, BrowserError> {
        match &mut self.transport {
            Transport::Devtools(client) => client.call(method, params).await,
            Transport::Relay(relay) => relay.call(method, params).await,
        }
    }

    pub async fn evaluate(&mut self, expression: &str) -> Result<Value, BrowserError> {
        match &mut self.transport {
            Transport::Devtools(client) => client.evaluate(expression).await,
            Transport::Relay(relay) => relay.evaluate(expression).await,
        }
    }
}

// ── Session ─────────────────────────────────────────────────────────────────

/// The shared browser session: one browser, one page, one snapshot.
pub struct BrowserSession {
    connection: tokio::sync::Mutex<Option<Connection>>,
    snapshot: tokio::sync::Mutex<Option<Snapshot>>,
}

impl Default for BrowserSession {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserSession {
    pub fn new() -> Self {
        Self {
            connection: tokio::sync::Mutex::new(None),
            snapshot: tokio::sync::Mutex::new(None),
        }
    }

    /// Run one operation against the browser, starting it if needed.
    ///
    /// A transport failure drops the connection so the next call starts a
    /// fresh browser instead of failing against a dead socket.
    pub async fn with_client<T, F>(&self, body: F) -> Result<T, BrowserError>
    where
        F: for<'a> FnOnce(&'a mut Connection) -> BoxFuture<'a, T>,
    {
        self.with_client_for(None, body).await
    }

    /// Same, but aimed at one tab for this call.
    ///
    /// `tabId` is a tool argument (the relay transport drives whichever tab the person
    /// has open; a launched browser has exactly one page). Setting it per call is how a
    /// caller names its target instead of inheriting whatever was configured at start.
    /// Passing one to the launched browser is refused rather than ignored: silently
    /// dropping a target the caller named would operate the wrong page.
    pub async fn with_client_for<T, F>(
        &self,
        tab_id: Option<i64>,
        body: F,
    ) -> Result<T, BrowserError>
    where
        F: for<'a> FnOnce(&'a mut Connection) -> BoxFuture<'a, T>,
    {
        let mut guard = self.connection.lock().await;
        if guard.is_none() {
            *guard = Some(connect_browser().await?);
        }
        {
            let connection = guard.as_mut().expect("connection present");
            match &mut connection.transport {
                // Set *and cleared* on every call: a target must not outlive the call
                // that named it, or "no tabId" silently means "the previous one".
                Transport::Relay(relay) => relay.use_tab(tab_id)?,
                Transport::Devtools(_) => {
                    if let Some(tab_id) = tab_id {
                        return Err(BrowserError::business(
                            contract::ERROR_INVALID_REQUEST,
                            format!(
                                "tabId {tab_id} names a tab in a browser OpenCoT does not own; the \
                                 browser it launches has exactly one page, so tabId only applies to \
                                 the relay transport"
                            ),
                        ));
                    }
                }
            }
        }
        let outcome = {
            let connection = guard.as_mut().expect("connection present");
            body(connection).await
        };
        if let Err(error) = &outcome {
            if error.is_transport() {
                *guard = None;
            }
        }
        outcome
    }

    /// The snapshot the refs on the page belong to.
    pub async fn last_snapshot(&self) -> Option<Snapshot> {
        self.snapshot.lock().await.clone()
    }

    pub async fn set_last_snapshot(&self, snapshot: Snapshot) {
        *self.snapshot.lock().await = Some(snapshot);
    }
}

/// Attach to a page: through the desktop relay when one is configured, otherwise by
/// launching a browser of our own.
///
/// The relay is opt-in (`OPENCOT_BROWSER_TRANSPORT=relay` + a URL and token from the
/// desktop). It acts on a tab the person is signed in to, which is the whole reason
/// to offer it and the whole reason it is not the default.
async fn connect_browser() -> Result<Connection, BrowserError> {
    if let Some(relay) = super::relay::RelayCdp::from_env() {
        let mut relay = relay?;
        // Same prologue as the launched browser: input goes to whatever the browser
        // considers active, and a background tab simply never answers.
        relay.prepare().await?;
        return Ok(Connection {
            launch: None,
            transport: Transport::Relay(relay),
        });
    }
    let launch = launcher::launch().await?;
    let ws_url = launcher::find_page_target(launch.port).await?;
    let mut client = CdpClient::connect(&ws_url).await?;
    // Bring the page to the front before anything touches it.
    //
    // `Input.dispatchMouseEvent` / `dispatchKeyEvent` are routed by the browser
    // to what it considers the active page. A target that was opened behind
    // another window — which is what happens when the desktop is busy or the
    // launch inherits someone else's foreground — silently swallows the events:
    // the click never fires a listener and `selectAll` never reaches the
    // editor, so `fill` degrades into an append. Measured: the same smoke run
    // alternated between "OpenCoT" and "OpenCoTEXISTING" purely on window
    // focus. `Page.bringToFront` makes that deterministic.
    client
        .call("Page.bringToFront", json!({}))
        .await
        .map_err(|error| {
            BrowserError::transport(
                contract::ERROR_INTERNAL,
                format!("cannot bring the page to the front: {error}"),
            )
        })?;
    // Tell the renderer to behave as if it were focused, even when the window
    // is not the foreground one.
    //
    // `bringToFront` asks the *browser* to raise the target; it does not make
    // the renderer believe it has focus, and a renderer that believes it does
    // not skips work it considers invisible: `Input.dispatchMouseEvent` lands
    // on nothing and the `selectAll` editor command is dropped, so `fill`
    // degrades into an append. Measured: the smoke run alternated between
    // "OpenCoT" and "OpenCoTEXISTING" on window focus alone until this was
    // added. Failure to enable it is tolerated — an older browser that does not
    // know the method still gets the `bringToFront` above.
    let _ = client
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        )
        .await;
    Ok(Connection {
        launch: Some(launch),
        transport: Transport::Devtools(client),
    })
}

// ── Page helpers ───────────────────────────────────────────────────────────

/// Install the injection script. It is idempotent, and it has to be
/// re-installed after every navigation because a new document loses the
/// global.
async fn ensure_injected(connection: &mut Connection) -> Result<(), BrowserError> {
    connection.evaluate(snapshot::SNAPSHOT_INJECT_JS).await?;
    Ok(())
}

/// Render a Rust value as a JavaScript literal.
fn js_literal<T: serde::Serialize>(value: &T) -> Result<String, BrowserError> {
    serde_json::to_string(value).map_err(|error| {
        BrowserError::business(
            ERROR_INVALID_REQUEST,
            format!("cannot encode the page argument: {error}"),
        )
    })
}

/// The page's answer to a ref lookup.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveResult {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    recorded_snapshot_id: Option<String>,
    #[serde(default)]
    current_snapshot_id: Option<String>,
    #[serde(default)]
    facts: Option<ElementFacts>,
}

/// The page's answer to a focus / scroll request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionResult {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    rect: Option<RawRect>,
}

/// Look a ref up in the page.
async fn resolve_ref(
    connection: &mut Connection,
    reference: &str,
) -> Result<ResolveResult, BrowserError> {
    ensure_injected(connection).await?;
    let expression = format!(
        "window.__opencotBrowser.resolve({})",
        js_literal(&reference)?
    );
    let value = connection.evaluate(&expression).await?;
    serde_json::from_value(value).map_err(|error| {
        BrowserError::transport(
            contract::ERROR_INTERNAL,
            format!("the page answered with an unusable resolve payload: {error}"),
        )
    })
}

/// Resolve a ref into the live element, enforcing the staleness and the
/// stability rules.
async fn require_element(
    session: &BrowserSession,
    connection: &mut Connection,
    reference: &str,
    require_stable: bool,
) -> Result<ElementFacts, BrowserError> {
    let resolved = resolve_ref(connection, reference).await?;

    if !resolved.found {
        // A ref the page cannot resolve is stale by definition: the page
        // either never issued it, or the snapshot that issued it is gone. The
        // fix is the same in both cases — take a new snapshot.
        let reason = resolved.reason.unwrap_or_else(|| "unknown".into());
        return Err(BrowserError::business(
            ERROR_STALE_REF,
            format!(
                "ref `{reference}` cannot be used ({reason}); take a new browser_snapshot"
            ),
        ));
    }

    if contract::is_stale(
        resolved.recorded_snapshot_id.as_deref(),
        resolved.current_snapshot_id.as_deref(),
    ) {
        return Err(BrowserError::business(
            ERROR_STALE_REF,
            format!("ref `{reference}` is stale; take a new browser_snapshot"),
        ));
    }

    let facts = resolved.facts.ok_or_else(|| {
        BrowserError::business(
            ERROR_STALE_REF,
            format!("ref `{reference}` no longer points at an element"),
        )
    })?;

    if require_stable {
        let snapshot = session.last_snapshot().await.ok_or_else(|| {
            BrowserError::business(
                ERROR_STALE_REF,
                format!("ref `{reference}` cannot be checked: there is no snapshot any more"),
            )
        })?;
        let recorded = snapshot
            .nodes
            .iter()
            .find(|node| node.reference == reference)
            .ok_or_else(|| {
                BrowserError::business(
                    ERROR_STALE_REF,
                    format!("ref `{reference}` is not part of the current snapshot"),
                )
            })?;
        if !snapshot::locator_is_stable(recorded, &facts) {
            return Err(BrowserError::business(
                ERROR_LOCATOR_UNSTABLE,
                format!(
                    "ref `{reference}` no longer matches the snapshot it came from (role, name or \
                     position changed); take a new browser_snapshot"
                ),
            ));
        }
    }

    Ok(facts)
}

/// Bring an element into view and report its new box.
async fn scroll_into_view(
    connection: &mut Connection,
    reference: &str,
) -> Result<RawRect, BrowserError> {
    ensure_injected(connection).await?;
    let expression = format!(
        "window.__opencotBrowser.scrollIntoView({})",
        js_literal(&reference)?
    );
    let value = connection.evaluate(&expression).await?;
    let result: ActionResult = serde_json::from_value(value).map_err(|error| {
        BrowserError::transport(
            contract::ERROR_INTERNAL,
            format!("the page answered with an unusable scroll payload: {error}"),
        )
    })?;
    if !result.ok {
        return Err(BrowserError::business(
            ERROR_STALE_REF,
            format!(
                "ref `{reference}` cannot be scrolled into view ({})",
                result.reason.unwrap_or_else(|| "unknown".into())
            ),
        ));
    }
    result.rect.ok_or_else(|| {
        BrowserError::transport(
            contract::ERROR_INTERNAL,
            "the page did not report a box after scrolling".to_string(),
        )
    })
}

/// Focus an element so keyboard input lands in it.
async fn focus_ref(connection: &mut Connection, reference: &str) -> Result<(), BrowserError> {
    ensure_injected(connection).await?;
    let expression = format!("window.__opencotBrowser.focus({})", js_literal(&reference)?);
    let value = connection.evaluate(&expression).await?;
    let result: ActionResult = serde_json::from_value(value).map_err(|error| {
        BrowserError::transport(
            contract::ERROR_INTERNAL,
            format!("the page answered with an unusable focus payload: {error}"),
        )
    })?;
    if !result.ok {
        return Err(BrowserError::business(
            ERROR_STALE_REF,
            format!(
                "ref `{reference}` cannot be focused ({})",
                result.reason.unwrap_or_else(|| "unknown".into())
            ),
        ));
    }
    Ok(())
}

/// The bitmask of the mouse buttons that are held down.
fn buttons_for(button: &str) -> u32 {
    match button {
        "right" => 2,
        "middle" => 4,
        _ => 1,
    }
}

/// CDP modifier bitmask for Ctrl (Alt=1, Ctrl=2, Meta=4, Shift=8).
///
/// Used only by `browser_fill`'s select-all step. It is spelled out rather than
/// derived from the platform because the modifier is about the *editor*
/// command, not about which physical key the user would press: `selectAll`
/// behaves identically on every platform.
const SELECT_ALL_MODIFIERS: u32 = 2;

/// A key and the CDP fields that describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDescriptor {
    pub key: String,
    pub code: String,
    pub key_code: u32,
    pub text: Option<String>,
}
/// Describe a key name the way CDP expects it.
pub fn key_descriptor(name: &str) -> KeyDescriptor {
    match name {
        "Enter" => KeyDescriptor {
            key: "Enter".into(),
            code: "Enter".into(),
            key_code: 13,
            text: Some("\r".into()),
        },
        "Escape" | "Esc" => KeyDescriptor {
            key: "Escape".into(),
            code: "Escape".into(),
            key_code: 27,
            text: None,
        },
        "Tab" => KeyDescriptor {
            key: "Tab".into(),
            code: "Tab".into(),
            key_code: 9,
            text: Some("\t".into()),
        },
        "Backspace" => KeyDescriptor {
            key: "Backspace".into(),
            code: "Backspace".into(),
            key_code: 8,
            text: None,
        },
        "Delete" => KeyDescriptor {
            key: "Delete".into(),
            code: "Delete".into(),
            key_code: 46,
            text: None,
        },
        "ArrowUp" => KeyDescriptor {
            key: "ArrowUp".into(),
            code: "ArrowUp".into(),
            key_code: 38,
            text: None,
        },
        "ArrowDown" => KeyDescriptor {
            key: "ArrowDown".into(),
            code: "ArrowDown".into(),
            key_code: 40,
            text: None,
        },
        "ArrowLeft" => KeyDescriptor {
            key: "ArrowLeft".into(),
            code: "ArrowLeft".into(),
            key_code: 37,
            text: None,
        },
        "ArrowRight" => KeyDescriptor {
            key: "ArrowRight".into(),
            code: "ArrowRight".into(),
            key_code: 39,
            text: None,
        },
        "Home" => KeyDescriptor {
            key: "Home".into(),
            code: "Home".into(),
            key_code: 36,
            text: None,
        },
        "End" => KeyDescriptor {
            key: "End".into(),
            code: "End".into(),
            key_code: 35,
            text: None,
        },
        "PageUp" => KeyDescriptor {
            key: "PageUp".into(),
            code: "PageUp".into(),
            key_code: 33,
            text: None,
        },
        "PageDown" => KeyDescriptor {
            key: "PageDown".into(),
            code: "PageDown".into(),
            key_code: 34,
            text: None,
        },
        " " | "Space" | "Spacebar" => KeyDescriptor {
            key: " ".into(),
            code: "Space".into(),
            key_code: 32,
            text: Some(" ".into()),
        },
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(character), None) => KeyDescriptor {
                    key: character.to_string(),
                    code: String::new(),
                    key_code: character.to_ascii_uppercase() as u32,
                    text: Some(character.to_string()),
                },
                _ => KeyDescriptor {
                    key: other.to_string(),
                    code: String::new(),
                    key_code: 0,
                    text: None,
                },
            }
        }
    }
}

// ── Executor ────────────────────────────────────────────────────────────────

/// The executor behind every browser tool.
pub struct BrowserToolExecutor {
    session: Arc<BrowserSession>,
    op: BrowserOp,
}

impl BrowserToolExecutor {
    pub fn new(session: Arc<BrowserSession>, op: BrowserOp) -> Self {
        Self { session, op }
    }

    pub fn session(&self) -> &Arc<BrowserSession> {
        &self.session
    }
}

#[async_trait]
impl ToolExecutor for BrowserToolExecutor {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let outcome = match self.op {
            BrowserOp::Snapshot => self.snapshot_op(&request).await,
            BrowserOp::Click => self.click_op(&request).await,
            BrowserOp::Fill => self.fill_op(&request).await,
            BrowserOp::Type => self.type_op(&request).await,
            BrowserOp::Press => self.press_op(&request).await,
            BrowserOp::Hover => self.hover_op(&request).await,
            BrowserOp::Scroll => self.scroll_op(&request).await,
            BrowserOp::Navigate => self.navigate_op(&request).await,
            BrowserOp::Read => self.read_op(&request).await,
            BrowserOp::Screenshot => self.screenshot_op(&request).await,
            BrowserOp::Info => self.info_op(&request).await,
        };
        outcome.map_err(|error| error.to_tool_error())
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

impl BrowserToolExecutor {
    fn arg_string<'a>(&self, request: &'a ToolInvocation, key: &str) -> Option<&'a str> {
        request.arguments.get(key).and_then(Value::as_str)
    }

    fn required_string<'a>(
        &self,
        request: &'a ToolInvocation,
        key: &str,
    ) -> Result<&'a str, BrowserError> {
        self.arg_string(request, key)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                BrowserError::business(
                    ERROR_INVALID_REQUEST,
                    format!("{} requires a non-empty `{key}`", request.tool_name),
                )
            })
    }

    fn arg_bool(&self, request: &ToolInvocation, key: &str) -> bool {
        request
            .arguments
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn arg_u64(&self, request: &ToolInvocation, key: &str) -> Option<u64> {
        request.arguments.get(key).and_then(Value::as_u64)
    }

    fn arg_f64(&self, request: &ToolInvocation, key: &str) -> Option<f64> {
        request.arguments.get(key).and_then(Value::as_f64)
    }

    /// The tab this call names, if it names one.
    ///
    /// `tabId` is transport routing, not a DevTools parameter: it never reaches
    /// `translate()`, so no CDP method can be handed a field it does not understand.
    fn tab_arg(&self, request: &ToolInvocation) -> Option<i64> {
        request
            .arguments
            .get("tabId")
            .and_then(Value::as_i64)
            .filter(|tab_id| *tab_id > 0)
    }

    async fn snapshot_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let max_nodes = self
            .arg_u64(request, "maxNodes")
            .map(|value| (value as usize).clamp(1, contract::HARD_MAX_NODES))
            .unwrap_or(contract::DEFAULT_MAX_NODES);

        let session = self.session.clone();
        let inner = session.clone();
        let built = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    ensure_injected(connection).await?;
                    let collected = collect_page(connection).await?;
                    let snapshot_id = contract::new_snapshot_id();
                    let built = snapshot::build_snapshot(&collected, max_nodes, &snapshot_id);
                    let expression = format!(
                        "window.__opencotBrowser.commit({}, {})",
                        js_literal(&snapshot_id)?,
                        js_literal(&built.plan)?
                    );
                    connection.evaluate(&expression).await?;
                    Ok(built)
                })
            })
            .await?;

        inner.set_last_snapshot(built.snapshot.clone()).await;
        Ok(ToolResult::json(
            serde_json::to_value(&built.snapshot).map_err(|error| {
                BrowserError::transport(
                    contract::ERROR_INTERNAL,
                    format!("cannot encode the snapshot: {error}"),
                )
            })?,
        ))
    }

    async fn click_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let reference = self.required_string(request, "ref")?.to_string();
        let button = self
            .arg_string(request, "button")
            .unwrap_or("left")
            .trim()
            .to_ascii_lowercase();
        if !matches!(button.as_str(), "left" | "right" | "middle") {
            return Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("`button` must be left, right or middle, not `{button}`"),
            ));
        }
        let click_count = self
            .arg_u64(request, "clickCount")
            .map(|value| value.clamp(1, 3) as u32)
            .unwrap_or(1);
        let require_stable = self.arg_bool(request, "requireStableLocator");

        let session = self.session.clone();
        let inner = session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    require_element(&inner, connection, &reference, require_stable).await?;
                    let rect = scroll_into_view(connection, &reference).await?;
                    let (x, y) = rect.center();
                    let buttons = buttons_for(&button);
                    for index in 0..click_count {
                        let count = index + 1;
                        connection
                            .call(
                                "Input.dispatchMouseEvent",
                                json!({
                                    "type": "mousePressed",
                                    "x": x,
                                    "y": y,
                                    "button": button,
                                    "buttons": buttons,
                                    "clickCount": count,
                                }),
                            )
                            .await?;
                        connection
                            .call(
                                "Input.dispatchMouseEvent",
                                json!({
                                    "type": "mouseReleased",
                                    "x": x,
                                    "y": y,
                                    "button": button,
                                    "buttons": 0,
                                    "clickCount": count,
                                }),
                            )
                            .await?;
                    }
                    Ok(json!({
                        "ref": reference,
                        "x": x,
                        "y": y,
                        "button": button,
                        "clickCount": click_count,
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn fill_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let reference = self.required_string(request, "ref")?.to_string();
        let value = request
            .arguments
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let require_stable = self.arg_bool(request, "requireStableLocator");

        let session = self.session.clone();
        let inner = session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    require_element(&inner, connection, &reference, require_stable).await?;
                    focus_ref(connection, &reference).await?;
                    // `fill` replaces, it does not append. Without selecting the
                    // existing content first, `Input.insertText` lands at the
                    // caret and the old value survives (verified against Chrome
                    // 158: filling "OpenCoT" into a field holding "EXISTING"
                    // left "OpenCoTEXISTING"). `commands: ["selectAll"]` is the
                    // editor-level select-all CDP exposes, and it works for
                    // <input>, <textarea> and contenteditable alike.
                    connection
                        .call(
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "rawKeyDown",
                                "modifiers": SELECT_ALL_MODIFIERS,
                                "key": "a",
                                "code": "KeyA",
                                "windowsVirtualKeyCode": 65,
                                "nativeVirtualKeyCode": 65,
                                "commands": ["selectAll"],
                            }),
                        )
                        .await?;
                    connection
                        .call(
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "keyUp",
                                "modifiers": SELECT_ALL_MODIFIERS,
                                "key": "a",
                                "code": "KeyA",
                                "windowsVirtualKeyCode": 65,
                                "nativeVirtualKeyCode": 65,
                            }),
                        )
                        .await?;
                    connection
                        .call("Input.insertText", json!({ "text": value }))
                        .await?;
                    Ok(json!({ "ref": reference, "value": value }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn type_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let reference = self.required_string(request, "ref")?.to_string();
        let text = request
            .arguments
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let delay_ms = self
            .arg_u64(request, "delayMs")
            .map(|value| value.min(5_000))
            .unwrap_or(0);

        let session = self.session.clone();
        let inner = session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    require_element(&inner, connection, &reference, false).await?;
                    focus_ref(connection, &reference).await?;
                    let mut typed = 0u64;
                    for character in text.chars() {
                        let key = character.to_string();
                        // `rawKeyDown`, not `keyDown`: a `keyDown` carrying
                        // `text` already inserts the character, so pairing it
                        // with the `char` event below typed every character
                        // twice (verified against Chrome 158: "ab" produced
                        // "aabb"). `rawKeyDown` produces the key event without
                        // the insertion, leaving `char` as the only writer.
                        connection
                            .call(
                                "Input.dispatchKeyEvent",
                                json!({
                                    "type": "rawKeyDown",
                                    "key": key,
                                }),
                            )
                            .await?;
                        connection
                            .call(
                                "Input.dispatchKeyEvent",
                                json!({
                                    "type": "char",
                                    "key": key,
                                    "text": key,
                                    "unmodifiedText": key,
                                }),
                            )
                            .await?;
                        connection
                            .call(
                                "Input.dispatchKeyEvent",
                                json!({ "type": "keyUp", "key": key }),
                            )
                            .await?;
                        typed += 1;
                        if delay_ms > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        }
                    }
                    Ok(json!({ "ref": reference, "typed": typed }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn press_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let key = self.required_string(request, "key")?.to_string();
        let descriptor = key_descriptor(&key);

        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let mut down = json!({
                        "type": "keyDown",
                        "key": descriptor.key,
                        "code": descriptor.code,
                        "windowsVirtualKeyCode": descriptor.key_code,
                        "nativeVirtualKeyCode": descriptor.key_code,
                    });
                    if let Some(text) = &descriptor.text {
                        down["text"] = json!(text);
                        down["unmodifiedText"] = json!(text);
                    }
                    connection.call("Input.dispatchKeyEvent", down).await?;
                    connection
                        .call(
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "keyUp",
                                "key": descriptor.key,
                                "code": descriptor.code,
                                "windowsVirtualKeyCode": descriptor.key_code,
                                "nativeVirtualKeyCode": descriptor.key_code,
                            }),
                        )
                        .await?;
                    Ok(json!({ "key": descriptor.key }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn hover_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let reference = self.required_string(request, "ref")?.to_string();
        let require_stable = self.arg_bool(request, "requireStableLocator");

        let session = self.session.clone();
        let inner = session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let facts = require_element(&inner, connection, &reference, require_stable).await?;
                    let (x, y) = facts.rect.center();
                    connection
                        .call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseMoved",
                                "x": x,
                                "y": y,
                                "button": "none",
                                "buttons": 0,
                            }),
                        )
                        .await?;
                    Ok(json!({ "ref": reference, "x": x, "y": y }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn scroll_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let reference = self.arg_string(request, "ref").map(str::to_string);
        let delta_x = self.arg_f64(request, "deltaX").unwrap_or(0.0);
        let delta_y = self.arg_f64(request, "deltaY").unwrap_or(0.0);

        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    if let Some(reference) = reference {
                        let rect = scroll_into_view(connection, &reference).await?;
                        return Ok(json!({
                            "ref": reference,
                            "mode": "scrollIntoView",
                            "rect": rect,
                        }));
                    }
                    let (width, height) = request_viewport(connection).await?;
                    let x = width / 2.0;
                    let y = height / 2.0;
                    connection
                        .call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseWheel",
                                "x": x,
                                "y": y,
                                "deltaX": delta_x,
                                "deltaY": delta_y,
                            }),
                        )
                        .await?;
                    Ok(json!({
                        "mode": "wheel",
                        "x": x,
                        "y": y,
                        "deltaX": delta_x,
                        "deltaY": delta_y,
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn navigate_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let url = self.required_string(request, "url")?.to_string();
        let parsed = url::Url::parse(&url).map_err(|error| {
            BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("`url` is not a valid URL: {error}"),
            )
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("`url` must use http or https, not `{}`", parsed.scheme()),
            ));
        }

        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let result = connection.call("Page.navigate", json!({ "url": url })).await?;
                    wait_until_loaded(connection).await?;
                    let error_text = result
                        .get("errorText")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    Ok(json!({
                        "url": url,
                        "errorText": error_text,
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn read_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let max_chars = self
            .arg_u64(request, "maxChars")
            .map(|value| (value as usize).clamp(1, contract::HARD_READ_MAX_CHARS))
            .unwrap_or(contract::DEFAULT_READ_MAX_CHARS);

        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let value = connection
                        .evaluate(
                            "({ url: String(location.href), title: String(document.title), \
                             text: document.body ? String(document.body.innerText) : '' })",
                        )
                        .await?;
                    let text = value
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let truncated = text.chars().count() > max_chars;
                    let clipped: String = text.chars().take(max_chars).collect();
                    Ok(json!({
                        "url": value.get("url").and_then(Value::as_str).unwrap_or_default(),
                        "title": value.get("title").and_then(Value::as_str).unwrap_or_default(),
                        "text": clipped,
                        "truncated": truncated,
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn screenshot_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let format = self
            .arg_string(request, "format")
            .unwrap_or("png")
            .trim()
            .to_ascii_lowercase();
        if !matches!(format.as_str(), "png" | "jpeg") {
            return Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("`format` must be png or jpeg, not `{format}`"),
            ));
        }
        let quality = self
            .arg_u64(request, "quality")
            .map(|value| value.clamp(1, 100) as u64);

        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let mut params = json!({ "format": format, "captureBeyondViewport": false });
                    if format == "jpeg" {
                        if let Some(quality) = quality {
                            params["quality"] = json!(quality);
                        }
                    }
                    let result = connection.call("Page.captureScreenshot", params).await?;
                    let data = result
                        .get("data")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            BrowserError::transport(
                                contract::ERROR_INTERNAL,
                                "the browser returned no screenshot data".to_string(),
                            )
                        })?
                        .to_string();
                    let bytes = BASE64_STANDARD.decode(data.as_bytes()).map_err(|error| {
                        BrowserError::transport(
                            contract::ERROR_INTERNAL,
                            format!("the screenshot data is not valid base64: {error}"),
                        )
                    })?;
                    let mime = if format == "jpeg" {
                        "image/jpeg"
                    } else {
                        "image/png"
                    };
                    Ok(json!({
                        "format": format,
                        "mime": mime,
                        "sizeBytes": bytes.len(),
                        "dataUrl": format!("data:{mime};base64,{data}"),
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }

    async fn info_op(&self, request: &ToolInvocation) -> Result<ToolResult, BrowserError> {
        let session = self.session.clone();
        let output = session
            .with_client_for(self.tab_arg(request), |connection| {
                Box::pin(async move {
                    let page = connection
                        .evaluate(
                            "({ url: String(location.href), title: String(document.title), \
                             viewport: { width: window.innerWidth, height: window.innerHeight } })",
                        )
                        .await?;
                    let version = match connection.launch.as_ref() {
                        Some(launch) => launch.version.clone(),
                        // A relayed page belongs to the person's own browser, so there
                        // is no launch of ours to describe.
                        None => json!({ "transport": "relay", "Browser": "relayed tab" }),
                    };
                    let viewport = page.get("viewport").cloned().unwrap_or(Value::Null);
                    let viewport = serde_json::from_value::<SnapshotViewport>(viewport).ok();
                    Ok(json!({
                        "url": page.get("url").and_then(Value::as_str).unwrap_or_default(),
                        "title": page.get("title").and_then(Value::as_str).unwrap_or_default(),
                        "viewport": viewport,
                        "browser": version.get("Browser").and_then(Value::as_str).unwrap_or_default(),
                        "protocolVersion": version.get("Protocol-Version").and_then(Value::as_str).unwrap_or_default(),
                        "userAgent": version.get("User-Agent").and_then(Value::as_str).unwrap_or_default(),
                    }))
                })
            })
            .await?;
        Ok(ToolResult::json(output))
    }
}

/// Collect the page's facts.
async fn collect_page(connection: &mut Connection) -> Result<CollectedPage, BrowserError> {
    let value = connection.evaluate("window.__opencotBrowser.collect()").await?;
    serde_json::from_value(value).map_err(|error| {
        BrowserError::transport(
            contract::ERROR_INTERNAL,
            format!("the page answered with an unusable snapshot payload: {error}"),
        )
    })
}

/// The viewport size, used as the default wheel position.
async fn request_viewport(connection: &mut Connection) -> Result<(f64, f64), BrowserError> {
    let value = connection
        .evaluate("({ width: window.innerWidth, height: window.innerHeight })")
        .await?;
    let width = value.get("width").and_then(Value::as_f64).unwrap_or(0.0);
    let height = value.get("height").and_then(Value::as_f64).unwrap_or(0.0);
    Ok((width, height))
}

/// Wait until the document finished loading, so a snapshot taken right after
/// a navigation sees the new page and not the old one.
async fn wait_until_loaded(connection: &mut Connection) -> Result<(), BrowserError> {
    for _ in 0..100 {
        let value = connection
            .evaluate("String(document.readyState)")
            .await
            .unwrap_or_else(|_| Value::String(String::new()));
        if value.as_str() == Some("complete") {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_specs_cover_every_contract_tool() {
        let specs = tool_specs();
        let names: Vec<&str> = specs.iter().map(|spec| spec.name).collect();
        assert_eq!(names, contract::BROWSER_TOOL_NAMES);
    }

    #[test]
    fn interaction_primitives_are_write_tools() {
        for spec in tool_specs() {
            let expected = match spec.op {
                BrowserOp::Snapshot
                | BrowserOp::Navigate
                | BrowserOp::Read
                | BrowserOp::Screenshot
                | BrowserOp::Info => ToolCapability::Read,
                _ => ToolCapability::Write,
            };
            assert_eq!(spec.capability, expected, "{} has the wrong capability", spec.name);
        }
    }

    #[test]
    fn irreversible_primitives_ask_for_approval() {
        for spec in tool_specs() {
            let expected = matches!(
                spec.op,
                BrowserOp::Click | BrowserOp::Fill | BrowserOp::Type | BrowserOp::Press
            );
            assert_eq!(
                spec.requires_approval, expected,
                "{} has the wrong approval policy",
                spec.name
            );
        }
    }

    #[test]
    fn every_schema_is_valid_json_with_a_type() {
        for spec in tool_specs() {
            assert!(spec.schema.is_object(), "{} has no schema", spec.name);
            assert_eq!(spec.schema["type"], "object", "{} is not an object schema", spec.name);
        }
    }

    #[test]
    fn key_names_map_to_cdp_fields() {
        let enter = key_descriptor("Enter");
        assert_eq!(enter.key, "Enter");
        assert_eq!(enter.code, "Enter");
        assert_eq!(enter.key_code, 13);
        assert_eq!(enter.text.as_deref(), Some("\r"));

        assert_eq!(key_descriptor("Escape").key_code, 27);
        assert_eq!(key_descriptor("Tab").key_code, 9);
        assert_eq!(key_descriptor("ArrowDown").key_code, 40);

        let letter = key_descriptor("a");
        assert_eq!(letter.key, "a");
        assert_eq!(letter.text.as_deref(), Some("a"));

        let unknown = key_descriptor("F13");
        assert_eq!(unknown.key, "F13");
        assert_eq!(unknown.text, None);
    }

    #[test]
    fn mouse_buttons_map_to_their_bitmask() {
        assert_eq!(buttons_for("left"), 1);
        assert_eq!(buttons_for("right"), 2);
        assert_eq!(buttons_for("middle"), 4);
    }
}
