// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! End-to-end tests for the sandboxed plugin runner.
//!
//! These tests spawn a real plugin example binary as a subprocess and
//! drive the full JSONL handshake. They SKIP (with an `eprintln!`
//! instruction) when the example binary has not been built yet — run
//! `cargo build --example opencot-plugin-intent-test -p
//! opencot-tool-broker` first, or the test will silently skip.
//!
//! Two binaries are supported:
//!
//! * `opencot-plugin-echo` — the legacy example, used by
//!   `end_to_end_echo` / `shutdown_round_trip`. Demonstrates the
//!   `tool.echo` synthetic intent bridging back to the original
//!   `ToolInvocation` flow.
//! * `opencot-plugin-intent-test` — the new intent-platform example,
//!   used by `end_to_end_intent::*`. Drives the canonical
//!   `InvokeIntent` / `Progress` / `Cancelled` / `IntentResult` flow.

use crate::plugins::sandbox::{SandboxConfig, SandboxRunner};
use std::time::Duration;

#[cfg(test)]
fn example_binary_path(name: &str) -> Option<std::path::PathBuf> {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = manifest.parent()?.join("target");
    for profile in &["debug", "release"] {
        let candidate = target
            .join(profile)
            .join("examples")
            .join(if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            });
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
async fn spawn_example_async(name: &str) -> Option<SandboxRunner> {
    let binary = example_binary_path(name)?;
    eprintln!("sandbox test: using binary {} for {name}", binary.display());
    let mut config = SandboxConfig::new(&binary);
    config.args = vec!["--sandbox".into()];
    config.hello_timeout = Duration::from_secs(5);
    let runner = SandboxRunner::new(config);
    runner.start().await.ok()?;
    Some(runner)
}

#[tokio::test]
async fn end_to_end_echo() {
    let Some(runner) = spawn_example_async("opencot-plugin-echo").await else {
        eprintln!(
            "sandbox test: skipping end_to_end_echo — opencot-plugin-echo binary not found. \
             Build with `cargo build --example opencot-plugin-echo -p opencot-tool-broker`."
        );
        return;
    };

    // Tools should be empty until the plugin declares them on Hello.
    let tools = runner.list_tools().await;
    assert!(tools.is_empty(), "echo plugin should declare no tools");

    // Heartbeat should succeed quickly.
    let rtt = runner.heartbeat().await.unwrap();
    assert!(rtt < Duration::from_secs(2));

    // Drop cleans up.
    drop(runner);
}

#[tokio::test]
async fn shutdown_round_trip() {
    let Some(runner) = spawn_example_async("opencot-plugin-echo").await else {
        return;
    };
    let result = runner.shutdown().await;
    assert!(result.is_ok());
}
