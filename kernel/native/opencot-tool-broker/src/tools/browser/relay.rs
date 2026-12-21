// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The relay transport: the same DevTools conversation, carried to a tab the
//! person actually has open.
//!
//! The browser family speaks DevTools. Until now the only way to get a socket was
//! to launch a browser of our own (`launcher::launch`), which is safe but blind to
//! the tabs somebody is already signed in to. The desktop's relay can carry those
//! same calls: `POST /api/tool {tool:"browser.page.cdp"}` → relay → extension →
//! `chrome.debugger` on the attached tab → the page.
//!
//! Because it is the same DevTools conversation on the far side, nothing else in
//! this crate changes: the snapshot collector, the ref scheme, the staleness rules
//! and every tool's argument handling are shared. That is the whole point of
//! tunnelling CDP instead of re-implementing the page model in the extension.
//!
//! Differences that are real, and therefore handled here:
//!
//! * **A relayed browser has many tabs; ours has one.** The tab is pinned with
//!   `OPENCOT_RELAY_TAB`, or resolved once from `browser.tab.list` (the active tab
//!   first). Picking "whatever is attached" without saying so is how an automation
//!   navigates somebody's half-written mail.
//! * **Authorisation is the relay's.** A missing or stale token comes back as
//!   `unauthorized`, not as a broken socket.
//! * **The extension only forwards a named set of methods** (Page / Input /
//!   Runtime / Emulation). Anything else is a business error, not a transport one.

use std::sync::Mutex;

use serde_json::{json, Value};

use crate::tools::browser::contract::{
    BrowserError, ERROR_FORBIDDEN, ERROR_INTERNAL, ERROR_INVALID_REQUEST, ERROR_NOT_CONNECTED,
    ERROR_NOT_FOUND, ERROR_TAB_CRASHED, ERROR_TAB_NOT_ATTACHED, ERROR_TIMEOUT, ERROR_UNAUTHORIZED,
    ERROR_UNSUPPORTED_METHOD,
};

/// A DevTools caller that reaches the page through the desktop relay.
pub struct RelayCdp {
    base: String,
    token: String,
    /// The default tab from Settings (`OPENCOT_RELAY_TAB`), or `None`.
    ///
    /// Never mutated after construction: a call's target must not leak into the next
    /// call. `None` here means every call has to name its tab.
    default_tab: Option<i64>,
    /// The tab the call in flight named, or `None`.
    ///
    /// Set (and cleared) by [`RelayCdp::use_tab`] once per call, so "no tabId" means
    /// "nothing named", not "the tab the previous call used". Carrying the last target
    /// over is the same class of implicit rule as following the active tab: it looks
    /// right until somebody assumes a call lands where they pointed it.
    call_tab: Option<i64>,
    http: reqwest::Client,
}

impl RelayCdp {
    /// Build from the environment, when the relay is meant to be the transport.
    ///
    /// Returns `None` when nothing asks for the relay — the caller keeps launching
    /// its own browser, which stays the default on purpose: driving a tab a person
    /// is signed in to is a bigger blast radius than a throwaway profile.
    pub fn from_env() -> Option<Result<Self, BrowserError>> {
        let base = std::env::var("OPENCOT_RELAY_URL").ok()?.trim().to_owned();
        let wants = std::env::var("OPENCOT_BROWSER_TRANSPORT")
            .map(|value| value.trim().eq_ignore_ascii_case("relay"))
            .unwrap_or(false);
        if base.is_empty() || !wants {
            return None;
        }
        let token = match std::env::var("OPENCOT_RELAY_TOKEN") {
            Ok(token) if !token.trim().is_empty() => token.trim().to_owned(),
            _ => {
                return Some(Err(BrowserError::transport(
                    ERROR_UNAUTHORIZED,
                    "OPENCOT_RELAY_URL is set but OPENCOT_RELAY_TOKEN is empty; the desktop passes \
                     the derived relay token when it starts the host",
                )))
            }
        };
        // The configured tab is a *default*, not a requirement: `tabId` is a tool
        // argument now, so a call that names its tab works even when Settings names
        // none. A call that names nothing and inherits nothing is refused where it
        // happens (see `require_tab`), not at spawn — a host that refuses to start
        // because a target was not picked yet would take the whole browser family down
        // with it.
        let configured = std::env::var("OPENCOT_RELAY_TAB")
            .ok()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .filter(|tab_id| *tab_id > 0);
        // No idle pooling: the relay's HTTP server keeps a connection for five
        // seconds and then closes it, and a request sent down a socket the other end
        // has already closed fails as `error sending request` — which reads like a
        // dead relay. Reconnecting per call is cheap on loopback, and the alternative
        // (retry on send failure) must not be done here: a retried click is a second
        // click.
        let http = match reqwest::Client::builder().pool_max_idle_per_host(0).build() {
            Ok(client) => client,
            Err(error) => {
                return Some(Err(BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    format!("cannot build the relay HTTP client: {error}"),
                )))
            }
        };
        Some(Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token,
            default_tab: configured,
            call_tab: None,
            http,
        }))
    }

    /// Which tab this transport drives when a call names none.
    pub fn tab(&self) -> Option<i64> {
        self.default_tab
    }

    /// The tab this call must use: the one it named, else the configured default.
    ///
    /// Refused per call rather than at startup: a host that will not start because
    /// nobody picked a tab yet would take the whole browser family down with it, and
    /// `tabId` on the call is a perfectly good way to name one.
    pub(crate) fn require_tab(&self) -> Result<i64, BrowserError> {
        self.call_tab.or(self.default_tab).ok_or_else(|| {
            BrowserError::business(
                ERROR_TAB_NOT_ATTACHED,
                "no target tab: pass `tabId` on the call, or choose one in Settings → Browser \
                 Relay (stored as `tabId`, handed to the host on the next start) — nothing is \
                 driven until a tab is named",
            )
        })
    }

    /// Aim this transport at the tab *this call* named, or at nothing.
    ///
    /// Called once per call by `BrowserSession::with_client_for`, including with `None`
    /// when the call named no tab: clearing is what stops one call's target from
    /// becoming the next call's default. Zero and negative ids are refused rather than
    /// dropped, because letting `0` through would turn "no tab" back into "some tab the
    /// browser picks".
    pub fn use_tab(&mut self, tab_id: Option<i64>) -> Result<(), BrowserError> {
        match tab_id {
            None => {
                self.call_tab = None;
                Ok(())
            }
            Some(tab_id) if tab_id > 0 => {
                self.call_tab = Some(tab_id);
                Ok(())
            }
            Some(tab_id) => Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("tabId must be a positive integer, got {tab_id}"),
            )),
        }
    }

    /// Make the tab the one the browser routes input to, before anything types or
    /// clicks at it.
    ///
    /// Measured through the tunnel: `Input.dispatchMouseEvent` (mouseWheel) against a
    /// background tab does not answer for 15 s; the same call after
    /// `Page.bringToFront` answers in 4 ms. The launched browser needs the same
    /// prologue, which is why it lives in `connect_browser` there — a relayed tab is
    /// just as likely to be behind another one, and more likely to be someone's mail.
    pub async fn prepare(&mut self) -> Result<(), BrowserError> {
        if self.default_tab.is_none() {
            // No default tab yet: nothing to raise, and raising "whichever is active"
            // is the guessing this transport no longer does. The first call that names
            // a tab raises it where it matters (before a wheel event).
            return Ok(());
        }
        self.call("Page.bringToFront", json!({})).await.map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!(
                    "cannot bring the relayed tab to the front, so input would go nowhere: {error}"
                ),
            )
        })?;
        // Tolerated: a page that refuses focus emulation still takes the input above.
        let _ = self
            .call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
            .await;
        Ok(())
    }

    /// One DevTools call, forwarded through the relay.
    ///
    /// Wheel events raise the tab first; nothing else does. Two measurements, and the
    /// difference between them is the whole reason this is narrow:
    ///
    /// * `Input.dispatchMouseEvent` with `type: mouseWheel` against a **background**
    ///   tab did not answer for 15 s; the same call after `Page.bringToFront` answered
    ///   in 4 ms (the compositor waits for a frame nobody is producing).
    /// * `mousePressed`/`mouseReleased` on a background tab **do** reach the page: an
    ///   A/B on the demo counter took it 1 → 2 with no raise and 2 → 3 after one.
    ///
    /// So raising on every input call would drag the person's browser to our tab for
    /// nothing. Only the case that provably hangs gets the prologue.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, BrowserError> {
        let is_wheel = method == "Input.dispatchMouseEvent"
            && params.get("type").and_then(Value::as_str) == Some("mouseWheel");
        if is_wheel {
            self.raise().await?;
        }
        let tab_id = self.require_tab()?;
        let body = json!({
            "tool": "browser.page.cdp",
            "args": { "target": "extension", "tabId": tab_id, "method": method, "params": params },
        });
        self.post(&body).await
    }

    /// Bring the relayed tab to the front so it receives input.
    async fn raise(&mut self) -> Result<(), BrowserError> {
        let tab_id = self.require_tab()?;
        let body = json!({
            "tool": "browser.page.cdp",
            "args": { "target": "extension", "tabId": tab_id, "method": "Page.bringToFront", "params": {} },
        });
        self.post(&body).await.map(|_| ())
    }

    /// `Runtime.evaluate`, with the same result extraction the socket transport does.
    pub async fn evaluate(&mut self, expression: &str) -> Result<Value, BrowserError> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .get("exception")
                .and_then(|exception| exception.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("the expression threw");
            return Err(BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("page evaluation failed: {text}"),
            ));
        }
        Ok(result
            .get("result")
            .and_then(|value| value.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }


    /// POST one relay tool call and unwrap `{ok, result}` / `{ok, error}`.
    async fn post(&self, body: &Value) -> Result<Value, BrowserError> {
        let url = format!("{}/api/tool", self.base);
        // `reqwest` here is built without its `json` feature (the workspace keeps
        // dependencies narrow), so the body is serialised by hand.
        let payload = serde_json::to_vec(body).map_err(|error| {
            BrowserError::business(
                ERROR_INVALID_REQUEST,
                format!("cannot serialise the relay request: {error}"),
            )
        })?;
        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.token)
            .header("content-type", "application/json")
            .body(payload)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| {
                // `Display` on a reqwest send error stops at "error sending request";
                // the source chain is where the real cause lives, and a transport
                // failure nobody can diagnose is worse than a noisy one.
                BrowserError::transport(
                    ERROR_NOT_CONNECTED,
                    format!("the relay at {url} did not answer: {error:?}"),
                )
            })?;
        let status = response.status();
        let text = response.text().await.map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("the relay answered {status} with unreadable body: {error}"),
            )
        })?;
        let payload: Value = serde_json::from_str(&text).map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("the relay answered {status} with something that is not JSON: {error}"),
            )
        })?;
        if payload.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(payload.get("result").cloned().unwrap_or(Value::Null));
        }
        let error = payload.get("error").cloned().unwrap_or(Value::Null);
        let code = error.get("code").and_then(Value::as_str).unwrap_or("internal");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the relay refused the call");
        // Authorisation and connectivity are transport problems; everything else is
        // the page or the extension saying no, which the caller can act on.
        let kind = if matches!(code, "unauthorized" | "not_connected" | "timeout") {
            BrowserError::transport(known_code(code), message)
        } else {
            BrowserError::business(known_code(code), message)
        };
        Err(kind)
    }
}

/// Relay codes are a superset of ours; anything unrecognised is `internal`, because
/// inventing a new `&'static str` at runtime is not possible and lying is worse.
fn known_code(code: &str) -> &'static str {
    match code {
        "unauthorized" => ERROR_UNAUTHORIZED,
        "forbidden" => ERROR_FORBIDDEN,
        "not_found" => ERROR_NOT_FOUND,
        "invalid_request" => ERROR_INVALID_REQUEST,
        "unsupported_method" => ERROR_UNSUPPORTED_METHOD,
        "timeout" => ERROR_TIMEOUT,
        "not_connected" => ERROR_NOT_CONNECTED,
        "tab_not_attached" => ERROR_TAB_NOT_ATTACHED,
        "tab_crashed" => ERROR_TAB_CRASHED,
        _ => ERROR_INTERNAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The environment is process-wide and `cargo test` runs tests in parallel, so
    /// the two tests that write `OPENCOT_RELAY_*` must take turns. Without this the
    /// "no tab" test can observe the other test's variables and see a working relay
    /// (or the reverse) — the same failure mode that made a token test flake.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    #[test]
    fn known_codes_map_onto_our_vocabulary() {
        assert_eq!(known_code("tab_not_attached"), ERROR_TAB_NOT_ATTACHED);
        assert_eq!(known_code("unauthorized"), ERROR_UNAUTHORIZED);
        assert_eq!(known_code("something-new"), ERROR_INTERNAL);
    }

    /// The rule that replaced "follow the active tab": without a named tab the
    /// transport refuses, because guessing aims the agent at a page nobody chose.
    #[test]
    fn a_relay_without_a_target_tab_refuses_instead_of_guessing() {
        let _env = lock_env();
        let saved = [
            ("OPENCOT_RELAY_URL", std::env::var_os("OPENCOT_RELAY_URL")),
            ("OPENCOT_RELAY_TOKEN", std::env::var_os("OPENCOT_RELAY_TOKEN")),
            ("OPENCOT_BROWSER_TRANSPORT", std::env::var_os("OPENCOT_BROWSER_TRANSPORT")),
            ("OPENCOT_RELAY_TAB", std::env::var_os("OPENCOT_RELAY_TAB")),
        ];
        std::env::set_var("OPENCOT_RELAY_URL", "http://127.0.0.1:18792");
        std::env::set_var("OPENCOT_RELAY_TOKEN", "a".repeat(64));
        std::env::set_var("OPENCOT_BROWSER_TRANSPORT", "relay");
        std::env::remove_var("OPENCOT_RELAY_TAB");

        // No default tab is a *valid* transport: `tabId` is a tool argument, so a call
        // that names its tab needs nothing from Settings. What must not happen is a
        // call that names nothing slipping through.
        let relay = RelayCdp::from_env()
            .expect("the relay was asked for")
            .expect("a relay without a default tab still exists");
        assert_eq!(relay.tab(), None, "no default, and none invented");
        let error = relay
            .require_tab()
            .expect_err("a call that names no tab must be refused");
        assert!(
            error.to_string().contains("tab_not_attached"),
            "the refusal names the rule: {error}"
        );
        assert!(
            error.to_string().contains("tabId"),
            "and says which argument is missing: {error}"
        );

        // A call that names a tab switches the target for that call.
        let mut relay = relay;
        assert!(relay.use_tab(Some(0)).is_err(), "a tab id has to be positive");
        assert_eq!(relay.tab(), None, "a refused id does not become a target");
        relay.use_tab(Some(412142621)).expect("a positive id is accepted");
        assert_eq!(relay.require_tab().expect("named"), 412142621, "and the call uses it");
        relay.use_tab(None).expect("clear");
        assert_eq!(relay.tab(), None, "clearing leaves no default behind");
        assert!(relay.require_tab().is_err(), "and the next call has to name its own");

        // Settings can still provide a default.
        std::env::set_var("OPENCOT_RELAY_TAB", "412142597");
        let configured = RelayCdp::from_env()
            .expect("the relay was asked for")
            .expect("a configured default is fine");
        assert_eq!(configured.tab(), Some(412142597), "the default is read verbatim");

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }


    #[test]
    fn the_transport_stays_off_unless_it_is_asked_for() {
        let _env = lock_env();
        // Serialised by the environment being process-wide; the assertions here only
        // read, and both paths are the "not asked" ones.
        let saved_url = std::env::var_os("OPENCOT_RELAY_URL");
        let saved_flag = std::env::var_os("OPENCOT_BROWSER_TRANSPORT");
        std::env::remove_var("OPENCOT_RELAY_URL");
        std::env::remove_var("OPENCOT_BROWSER_TRANSPORT");
        assert!(RelayCdp::from_env().is_none(), "no URL, no relay");

        std::env::set_var("OPENCOT_RELAY_URL", "http://127.0.0.1:18792");
        assert!(
            RelayCdp::from_env().is_none(),
            "a URL alone is not a request: the transport switch has to say relay"
        );
        std::env::set_var("OPENCOT_BROWSER_TRANSPORT", "relay");
        let built = RelayCdp::from_env().expect("switched on");
        assert!(
            built.is_err(),
            "asking for the relay without a token must fail loudly, not silently launch a browser"
        );

        match saved_url {
            Some(value) => std::env::set_var("OPENCOT_RELAY_URL", value),
            None => std::env::remove_var("OPENCOT_RELAY_URL"),
        }
        match saved_flag {
            Some(value) => std::env::set_var("OPENCOT_BROWSER_TRANSPORT", value),
            None => std::env::remove_var("OPENCOT_BROWSER_TRANSPORT"),
        }
    }
}
