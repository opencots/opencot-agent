// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! One long-lived desktop-automation bridge process, spoken to over NDJSON.
//!
//! Why a child process instead of native accessibility calls in Rust: the
//! workspace may not take on new crate dependencies (see `tools/browser/cdp.rs`),
//! and COM/UIA from Rust would mean at least a `windows` crate. Windows already
//! ships `System.Windows.Automation`, so the bridge owns the COM side and this
//! module only speaks JSON to it — the same division the browser tools use for
//! CDP.
//!
//! **The protocol is platform-neutral; only the launch is not.** `{id, method,
//! params}` in, `{id, ok, data|error}` out, one JSON object per line — that is the
//! contract in `apps/desktop/resources/uia-bridge/README.md`. Everything above it
//! (tool schemas, error codes, approval tiers, the single-use click token) is
//! shared. A second platform therefore supplies a *program that speaks the same
//! lines* and one arm in [`bridge_command`]; it does not need a second tool
//! surface. macOS would use the Accessibility API (`AXUIElement`) for the element
//! half and `CGEvent` for the pixel fallback.
//!
//! The process is kept alive because a cold start costs about a second: each
//! launch reloads the accessibility stack. One bridge per broker process is
//! enough — a desktop is one machine, and the bridge serialises calls through its
//! stdin anyway.
//!
//! Failure is not fatal: a bridge that died (user closed the window, script error,
//! host reboot) is killed, forgotten, and respawned once for the next call. If
//! that also fails, the caller gets `bridge_unavailable` rather than a hang.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use super::contract::ERROR_BRIDGE_UNAVAILABLE;

/// How long one bridge request may take before it is treated as a hang.
///
/// UIA reads on a busy application can block; the bridge itself has no timeout,
/// so the ceiling lives here. 20 s is far longer than any observation on this
/// machine and still short enough that a wedged COM call does not eat a turn.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// The bridge's file name for this platform.
///
/// Windows runs `bridge.ps1`. macOS has no bridge yet — naming the file the port
/// is expected to provide keeps the seam honest: the resolver, the error message
/// and the README all point at the same path a new backend has to fill.
#[cfg(windows)]
const BRIDGE_FILE: &str = "bridge.ps1";
#[cfg(target_os = "macos")]
const BRIDGE_FILE: &str = "bridge-macos";
#[cfg(not(any(windows, target_os = "macos")))]
const BRIDGE_FILE: &str = "bridge";

/// What a platform without a bridge to start should be told.
///
/// A named reason beats a spawn failure: the caller sees which file would be
/// expected and where the protocol is written down.
#[cfg(target_os = "macos")]
const NO_BRIDGE: &str =
    "no macOS bridge yet: add apps/desktop/resources/uia-bridge/bridge-macos speaking the same \
     NDJSON protocol as bridge.ps1 (apps/desktop/resources/uia-bridge/README.md) and point \
     bridge_command() at it";
#[cfg(not(any(windows, target_os = "macos")))]
const NO_BRIDGE: &str =
    "no desktop-automation bridge for this platform: the computer_* tools need an accessibility \
     backend (Windows: bridge.ps1, macOS: bridge-macos) — see \
     apps/desktop/resources/uia-bridge/README.md";

/// Where this platform's bridge script lives.
///
/// Packaged builds set `OPENCOT_UIA_BRIDGE`; in a development tree the script sits
/// next to the desktop app, and the compile-time path makes `cargo test` work
/// without any environment setup.
pub fn bridge_script() -> Result<PathBuf, BridgeError> {
    if let Some(configured) = std::env::var_os("OPENCOT_UIA_BRIDGE") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Ok(path);
        }
        return Err(BridgeError::Unavailable(format!(
            "OPENCOT_UIA_BRIDGE points at {} which is not a file",
            path.display()
        )));
    }
    let local = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/resources/uia-bridge")
        .join(BRIDGE_FILE);
    if local.is_file() {
        return Ok(local);
    }
    Err(BridgeError::Unavailable(format!(
        "{BRIDGE_FILE} not found; set OPENCOT_UIA_BRIDGE to its path"
    )))
}

/// The program and arguments that start this platform's bridge.
///
/// This struct is the whole platform seam: everything else in this module, in
/// `contract.rs`, in `ops.rs` and in the broker's approval path works on the JSON
/// lines the program reads and writes. A new platform is a new arm below plus the
/// program it names — not a new tool surface.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct BridgeCommand {
    pub program: String,
    /// Arguments as the OS spells them: a script path is not necessarily valid
    /// Unicode, and `Path::display()` would turn such a path into a different one.
    pub args: Vec<OsString>,
}

#[cfg(windows)]
fn bridge_command(script: &Path) -> Result<BridgeCommand, BridgeError> {
    Ok(BridgeCommand {
        // `-NonInteractive` matters: without it a redirected stdin can make the
        // host print its banner first, and that line is not a reply.
        program: "powershell.exe".to_owned(),
        args: vec![
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-ExecutionPolicy"),
            OsString::from("Bypass"),
            OsString::from("-File"),
            script.as_os_str().to_os_string(),
        ],
    })
}

#[cfg(target_os = "macos")]
fn bridge_command(_script: &Path) -> Result<BridgeCommand, BridgeError> {
    Err(BridgeError::Unavailable(NO_BRIDGE.to_owned()))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn bridge_command(_script: &Path) -> Result<BridgeCommand, BridgeError> {
    Err(BridgeError::Unavailable(NO_BRIDGE.to_owned()))
}

#[derive(Debug, Clone)]
pub enum BridgeError {
    /// The bridge cannot be used at all (missing script, not Windows, spawn failed).
    Unavailable(String),
    /// The bridge answered with `{"ok":false}`. `code` is its stable error code.
    Refused { code: String, message: String },
    /// The bridge answered something that is not the protocol.
    Protocol(String),
}

impl BridgeError {
    pub fn code(&self) -> &str {
        match self {
            BridgeError::Refused { code, .. } => code,
            BridgeError::Unavailable(_) | BridgeError::Protocol(_) => ERROR_BRIDGE_UNAVAILABLE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            BridgeError::Unavailable(message) => message.clone(),
            BridgeError::Refused { code, message } => format!("{code}: {message}"),
            BridgeError::Protocol(message) => message.clone(),
        }
    }
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

pub struct BridgeClient {
    script: Result<PathBuf, BridgeError>,
    session: Mutex<Option<Session>>,
}

impl BridgeClient {
    pub fn new() -> Self {
        Self {
            script: bridge_script(),
            session: Mutex::new(None),
        }
    }

    /// One request/response round trip, respawning once if the child is gone.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, BridgeError> {
        let mut guard = self.session.lock().await;
        if guard.is_none() {
            *guard = Some(self.spawn()?);
        }
        match self.exchange(guard.as_mut().expect("session"), method, params.clone()).await {
            Ok(value) => Ok(value),
            Err(BridgeError::Protocol(_)) => {
                // A dead or desynchronised child: drop it and retry once with a
                // fresh one. Anything else (a refusal, a timeout) is a real answer
                // and must not be turned into a second attempt.
                if let Some(session) = guard.take() {
                    let mut session = session;
                    let _ = session.child.kill().await;
                }
                *guard = Some(self.spawn()?);
                self.exchange(guard.as_mut().expect("session"), method, params).await
            }
            Err(error) => Err(error),
        }
    }

    fn spawn(&self) -> Result<Session, BridgeError> {
        let script = self.script.clone()?;
        let command = bridge_command(&script)?;
        let mut child = Command::new(&command.program)
            .args(&command.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                BridgeError::Unavailable(format!(
                    "could not start {} via {}: {error}",
                    script.display(),
                    command.program
                ))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| BridgeError::Unavailable("bridge stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BridgeError::Unavailable("bridge stdout unavailable".to_owned()))?;
        Ok(Session {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    async fn exchange(
        &self,
        session: &mut Session,
        method: &str,
        params: Value,
    ) -> Result<Value, BridgeError> {
        let id = session.next_id;
        session.next_id += 1;
        let request = json!({ "id": id, "method": method, "params": params });
        let mut line = serde_json::to_vec(&request)
            .map_err(|error| BridgeError::Protocol(error.to_string()))?;
        line.push(b'\n');
        session
            .stdin
            .write_all(&line)
            .await
            .map_err(|error| BridgeError::Protocol(format!("writing to the bridge failed: {error}")))?;
        session
            .stdin
            .flush()
            .await
            .map_err(|error| BridgeError::Protocol(format!("flushing to the bridge failed: {error}")))?;

        let mut response = String::new();
        let read = tokio::time::timeout(REQUEST_TIMEOUT, session.stdout.read_line(&mut response)).await;
        let bytes = match read {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error)) => {
                return Err(BridgeError::Protocol(format!("reading from the bridge failed: {error}")))
            }
            Err(_) => {
                return Err(BridgeError::Protocol(format!(
                    "the bridge did not answer {method} within {}s",
                    REQUEST_TIMEOUT.as_secs()
                )))
            }
        };
        if bytes == 0 {
            return Err(BridgeError::Protocol("the bridge closed its pipe".to_owned()));
        }

        let parsed: Value = serde_json::from_str(response.trim())
            .map_err(|error| BridgeError::Protocol(format!("bridge reply was not JSON: {error}")))?;
        if parsed.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(BridgeError::Protocol(format!(
                "bridge replied to the wrong request id: {}",
                response.trim()
            )));
        }
        if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(parsed.get("data").cloned().unwrap_or(Value::Null));
        }
        let error = parsed.get("error").cloned().unwrap_or(Value::Null);
        Err(BridgeError::Refused {
            code: error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the bridge refused the request")
                .to_owned(),
        })
    }
}

impl Default for BridgeClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_resolves_in_a_development_tree() {
        // No environment needed in a checkout: the compile-time path points at the
        // desktop app's resources directory.
        if std::env::var_os("OPENCOT_UIA_BRIDGE").is_some() {
            return;
        }
        let path = bridge_script().expect("the bridge script must resolve from the repo");
        assert!(
            path.ends_with(BRIDGE_FILE),
            "{} should end with {BRIDGE_FILE}",
            path.display()
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_bridge_is_started_by_powershell_with_the_script_as_its_file() {
        // The launch is the only platform-specific part; pin it so a refactor
        // cannot quietly drop `-ExecutionPolicy Bypass` or pass the script as an
        // argument instead of `-File`.
        let command = bridge_command(Path::new("C:/repo/bridge.ps1")).expect("windows has a bridge");
        assert_eq!(command.program, "powershell.exe");
        assert_eq!(
            command.args,
            vec![
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-ExecutionPolicy"),
                OsString::from("Bypass"),
                OsString::from("-File"),
                OsString::from("C:/repo/bridge.ps1"),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_platform_without_a_bridge_names_what_is_missing_instead_of_failing_to_spawn() {
        let error = bridge_command(Path::new("bridge")).expect_err("no bridge on this platform yet");
        assert_eq!(error.code(), ERROR_BRIDGE_UNAVAILABLE);
        assert!(
            error.message().contains(BRIDGE_FILE),
            "the error has to name the file a port would provide: {}",
            error.message()
        );
    }

    #[test]
    fn a_missing_script_is_reported_as_unavailable_not_as_a_refusal() {
        let error = BridgeError::Unavailable("nope".to_owned());
        assert_eq!(error.code(), ERROR_BRIDGE_UNAVAILABLE);
        assert!(error.message().contains("nope"));
    }
}
