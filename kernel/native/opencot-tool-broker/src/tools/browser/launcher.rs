// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Launching a local Chrome or Edge with a remote debugging port.
//!
//! The browser is started on demand, with a throwaway profile directory, and
//! is torn down together with the session that owns it. The DevTools
//! endpoint is discovered by polling `/json/version` until it answers, which
//! is the only readiness signal a freshly spawned browser gives.

use crate::tools::browser::contract::{
    BrowserError, ERROR_INTERNAL, ERROR_NOT_CONNECTED, ERROR_TIMEOUT,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

/// How long the browser gets to open its debugging port.
pub const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the readiness poll runs.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A running browser plus the DevTools port it listens on.
///
/// Dropping the handle kills the browser and removes the throwaway profile.
pub struct BrowserLaunch {
    pub port: u16,
    pub executable: PathBuf,
    /// The `/json/version` payload, kept for `browser_info`.
    pub version: Value,
    child: Option<Child>,
    user_data_dir: PathBuf,
}

impl Drop for BrowserLaunch {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
        let _ = std::fs::remove_dir_all(&self.user_data_dir);
    }
}

/// The command line the managed browser is started with.
///
/// The combination is the one that has been proven against a local Chrome:
/// a loopback-only debugging port, a throwaway profile, no first-run
/// wizards and no background networking.
pub fn browser_args(port: u16, user_data_dir: &Path) -> Vec<String> {
    vec![
        format!("--remote-debugging-port={port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--lang=zh-CN".to_string(),
    ]
}

/// Every executable that could serve as the managed browser, in probe order.
///
/// Chrome comes first (ProgramFiles, ProgramFiles(x86), LOCALAPPDATA), then
/// Edge through the same three roots.
pub fn candidate_executables() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("OPENCOT_BROWSER_PATH") {
        candidates.push(PathBuf::from(path));
    }
    candidates.extend(default_executables());
    candidates
}

/// The first candidate that exists on disk.
pub fn find_browser_executable() -> Option<PathBuf> {
    candidate_executables()
        .into_iter()
        .find(|path| path.is_file())
}

#[cfg(windows)]
fn default_executables() -> Vec<PathBuf> {
    let program_files = std::env::var_os("ProgramFiles");
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)");
    let local_app_data = std::env::var_os("LOCALAPPDATA");
    let roots = [&program_files, &program_files_x86, &local_app_data];

    let mut candidates = Vec::new();
    for root in roots {
        if let Some(root) = root {
            candidates.push(
                PathBuf::from(root)
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
    }
    for root in roots {
        if let Some(root) = root {
            candidates.push(
                PathBuf::from(root)
                    .join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
        }
    }
    candidates
}

#[cfg(not(windows))]
fn default_executables() -> Vec<PathBuf> {
    [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Ask the OS for a free loopback port.
///
/// The listener is released immediately afterwards, so the port is free but
/// not reserved — the browser binds it a moment later.
pub fn free_port() -> Result<u16, BrowserError> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("cannot reserve a debugging port: {error}"),
        )
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot read the reserved port: {error}"),
            )
        })?
        .port();
    drop(listener);
    Ok(port)
}

/// Start the browser and wait for its DevTools endpoint.
pub async fn launch() -> Result<BrowserLaunch, BrowserError> {
    let executable = find_browser_executable().ok_or_else(|| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            "no Chrome or Edge executable was found; set OPENCOT_BROWSER_PATH to point at one",
        )
    })?;

    let port = free_port()?;
    let user_data_dir = std::env::temp_dir().join(format!(
        "opencot-browser-{}-{}",
        std::process::id(),
        port
    ));
    std::fs::create_dir_all(&user_data_dir).map_err(|error| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("cannot create the browser profile directory: {error}"),
        )
    })?;

    let args = browser_args(port, &user_data_dir);
    let child = Command::new(&executable)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot start {}: {error}", executable.display()),
            )
        })?;

    let version = match wait_until_ready(port).await {
        Ok(version) => version,
        Err(error) => {
            // The child is dropped here, and `kill_on_drop` takes the browser
            // with it — a half-started browser must not outlive the attempt.
            return Err(error);
        }
    };

    Ok(BrowserLaunch {
        port,
        executable,
        version,
        child: Some(child),
        user_data_dir,
    })
}

/// Poll `/json/version` until the DevTools endpoint answers.
pub async fn wait_until_ready(port: u16) -> Result<Value, BrowserError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot build the devtools HTTP client: {error}"),
            )
        })?;
    let url = format!("http://127.0.0.1:{port}/json/version");
    let deadline = std::time::Instant::now() + READY_TIMEOUT;

    while std::time::Instant::now() < deadline {
        if let Ok(response) = client.get(&url).send().await {
            if response.status().is_success() {
                if let Ok(body) = response.text().await {
                    if let Ok(version) = serde_json::from_str::<Value>(&body) {
                        return Ok(version);
                    }
                }
            }
        }
        tokio::time::sleep(READY_POLL_INTERVAL).await;
    }

    Err(BrowserError::transport(
        ERROR_TIMEOUT,
        format!("the browser devtools endpoint did not answer within {READY_TIMEOUT:?}"),
    ))
}

/// List the DevTools targets the browser exposes.
pub async fn list_targets(port: u16) -> Result<Vec<Value>, BrowserError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot build the devtools HTTP client: {error}"),
            )
        })?;
    let url = format!("http://127.0.0.1:{port}/json/list");
    let response = client.get(&url).send().await.map_err(|error| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("cannot list the browser targets: {error}"),
        )
    })?;
    let body = response.text().await.map_err(|error| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("cannot read the target list: {error}"),
        )
    })?;
    let targets: Vec<Value> = serde_json::from_str(&body).map_err(|error| {
        BrowserError::transport(
            ERROR_INTERNAL,
            format!("the target list is not valid JSON: {error}"),
        )
    })?;
    Ok(targets)
}

/// Open a new page target.
pub async fn create_target(port: u16, url: &str) -> Result<Value, BrowserError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot build the devtools HTTP client: {error}"),
            )
        })?;
    let endpoint = format!("http://127.0.0.1:{port}/json/new?{url}");
    // Newer Chrome requires PUT on /json/new; older builds only answer GET.
    let put = client.put(&endpoint).send().await;
    let response = match put {
        Ok(response) if response.status().is_success() => response,
        _ => client.get(&endpoint).send().await.map_err(|error| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                format!("cannot open a browser tab: {error}"),
            )
        })?,
    };
    if !response.status().is_success() {
        return Err(BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("the browser refused to open a tab: {}", response.status()),
        ));
    }
    let body = response.text().await.map_err(|error| {
        BrowserError::transport(
            ERROR_NOT_CONNECTED,
            format!("cannot read the new target: {error}"),
        )
    })?;
    serde_json::from_str(&body).map_err(|error| {
        BrowserError::transport(
            ERROR_INTERNAL,
            format!("the new target is not valid JSON: {error}"),
        )
    })
}

/// The WebSocket URL of a page target, creating one when the browser has
/// none.
pub async fn find_page_target(port: u16) -> Result<String, BrowserError> {
    let targets = list_targets(port).await?;
    let page = targets
        .iter()
        .find(|target| {
            target.get("type").and_then(Value::as_str) == Some("page")
                && target
                    .get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.is_empty())
        })
        .and_then(|target| {
            target
                .get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    if let Some(url) = page {
        return Ok(url);
    }

    let created = create_target(port, "about:blank").await?;
    created
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            BrowserError::transport(
                ERROR_NOT_CONNECTED,
                "the browser created a tab without a devtools socket",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_carry_the_documented_switches() {
        let profile = Path::new("C:/tmp/profile");
        let args = browser_args(9333, profile);
        assert!(args.contains(&"--remote-debugging-port=9333".to_string()));
        assert!(args.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(args.contains(&format!("--user-data-dir={}", profile.display())));
        assert!(args.contains(&"--no-first-run".to_string()));
        assert!(args.contains(&"--no-default-browser-check".to_string()));
        assert!(args.contains(&"--disable-background-networking".to_string()));
        assert!(args.contains(&"--lang=zh-CN".to_string()));
    }

    #[test]
    fn a_free_port_is_usable() {
        let port = free_port().unwrap();
        assert!(port > 0);
        // The listener is released, so the port can be bound again.
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        drop(listener);
    }

    #[test]
    fn chrome_is_probed_before_edge() {
        let candidates = candidate_executables();
        let chrome = candidates
            .iter()
            .position(|path| path.to_string_lossy().contains("Chrome"))
            .unwrap_or(usize::MAX);
        let edge = candidates
            .iter()
            .position(|path| path.to_string_lossy().contains("Edge"))
            .unwrap_or(usize::MAX);
        assert!(chrome < edge, "Chrome must be probed before Edge");
    }
}
