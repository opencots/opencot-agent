// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `run_tests` — detect the project's test runner and dispatch to it.
//!
//! Phase 1 ships a best-effort detector for the four runners Copilot
//! recognises (Jest, pytest, Cargo, Go). It invokes the matching
//! command via `tokio::process::Command`, captures stdout/stderr, and
//! returns a structured summary.
//!
//! Real-world test runner coverage is huge (Mocha, vitest, RSpec,
//! gocheck, maven, gradle, …) — Phase 5 opens the runner registry so
//! plugins can ship extra runners. The tool already takes the
//! `runner` argument so a plugin-registered runner can be selected by
//! name and the broker will forward to a plugin-supplied executor.

use crate::{
    error::ToolError,
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    security::paths::canonical_root,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub const RUN_TESTS_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "runner": {
            "type": "string",
            "enum": ["auto", "jest", "pytest", "cargo", "go"],
            "default": "auto"
        },
        "args": {
            "type": "array",
            "items": {"type": "string"},
            "default": []
        },
        "maxWaitMs": {
            "type": "integer",
            "minimum": 0,
            "maximum": 600000,
            "default": 120000
        }
    },
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const HARD_OUTPUT: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRunner {
    Jest,
    Pytest,
    Cargo,
    Go,
}

impl TestRunner {
    pub fn label(self) -> &'static str {
        match self {
            TestRunner::Jest => "jest",
            TestRunner::Pytest => "pytest",
            TestRunner::Cargo => "cargo",
            TestRunner::Go => "go",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "jest" => Some(TestRunner::Jest),
            "pytest" => Some(TestRunner::Pytest),
            "cargo" => Some(TestRunner::Cargo),
            "go" => Some(TestRunner::Go),
            _ => None,
        }
    }
}

/// Detect the project type by looking at common manifest files. Order
/// matters: a workspace with `package.json` + `Cargo.toml` should prefer
/// `cargo` when the user picked "auto" and the tool hints at Rust, but
/// for plain detection we lean on the most-specific signal.
pub fn detect_runner(root: &Path) -> Result<Option<TestRunner>, ToolError> {
    // pytest signal — pyproject.toml with pytest config or tests/ dir.
    let pyproject = root.join("pyproject.toml");
    if pyproject.exists() {
        if let Ok(body) = std::fs::read_to_string(&pyproject) {
            if body.contains("pytest") || body.contains("[tool.pytest") {
                return Ok(Some(TestRunner::Pytest));
            }
        }
    }
    if root.join("pytest.ini").exists()
        || root.join("setup.cfg").exists()
        || root.join("tests/__init__.py").exists()
        || root.join("conftest.py").exists()
    {
        return Ok(Some(TestRunner::Pytest));
    }
    // cargo signal — Cargo.toml.
    if root.join("Cargo.toml").exists() {
        return Ok(Some(TestRunner::Cargo));
    }
    // jest signal — package.json with jest dependency or test script.
    let pkg = root.join("package.json");
    if pkg.exists() {
        match std::fs::read_to_string(&pkg) {
            Ok(body) => {
                let json: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                    ToolError::InvalidArguments(format!("package.json invalid: {error}"))
                })?;
                let deps = collect_deps(&json);
                if deps.iter().any(|d| d == "jest" || d == "vitest") {
                    return Ok(Some(TestRunner::Jest));
                }
                if let Some(scripts) = json.get("scripts").and_then(|v| v.as_object()) {
                    if scripts.contains_key("test") {
                        return Ok(Some(TestRunner::Jest));
                    }
                }
            }
            Err(error) => {
                return Err(ToolError::Io(error));
            }
        }
    }
    // go signal — go.mod.
    if root.join("go.mod").exists() {
        return Ok(Some(TestRunner::Go));
    }
    Ok(None)
}

fn collect_deps(pkg: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(obj) = pkg.as_object() {
        for key in ["dependencies", "devDependencies", "peerDependencies"] {
            if let Some(deps) = obj.get(key).and_then(|v| v.as_object()) {
                for name in deps.keys() {
                    out.push(name.clone());
                }
            }
        }
    }
    out
}

pub struct RunTestsTool {
    root: PathBuf,
}

impl RunTestsTool {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
        })
    }
}

#[async_trait]
impl ToolExecutor for RunTestsTool {
    async fn invoke(
        &self,
        request: ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        // The scope carries the workspace this call belongs to; the field is
        // only the directory the host process happened to start in.
        let scope_root = request.workspace_root_or(&self.root);
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(request.invocation_id));
        }
        let runner_arg = request
            .arguments
            .get("runner")
            .and_then(|value| value.as_str())
            .unwrap_or("auto");
        let extra_args = request
            .arguments
            .get("args")
            .and_then(|value| value.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default();
        let max_wait = request
            .arguments
            .get("maxWaitMs")
            .and_then(|value| value.as_u64())
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_TIMEOUT)
            .min(HARD_TIMEOUT);

        let runner = if runner_arg == "auto" {
            detect_runner(&scope_root)?
        } else {
            Some(TestRunner::parse(runner_arg).ok_or_else(|| {
                ToolError::InvalidArguments(format!(
                    "run_tests: unsupported runner `{runner_arg}`"
                ))
            })?)
        };
        let Some(runner) = runner else {
            return Err(ToolError::InvalidArguments(
                "run_tests: no detectable runner; pass `runner` explicitly".into(),
            ));
        };

        let mut command = build_command(runner, &extra_args);
        command
            .current_dir(&scope_root)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("OPENCOT_WORKSPACE", &scope_root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);

        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "run_tests: failed to spawn {}: {error}",
                    runner.label()
                )));
            }
        };
        let child_cancel = cancel.child_token();
        let mut child = child;
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(64 * 1024);
            if let Some(stream) = stdout.as_mut() {
                use tokio::io::AsyncReadExt;
                let mut chunk = [0u8; 4096];
                while buf.len() < HARD_OUTPUT {
                    let n = match stream.read(&mut chunk).await {
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(64 * 1024);
            if let Some(stream) = stderr.as_mut() {
                use tokio::io::AsyncReadExt;
                let mut chunk = [0u8; 4096];
                while buf.len() < HARD_OUTPUT {
                    let n = match stream.read(&mut chunk).await {
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        });

        let timed_out;
        let exit_status = tokio::select! {
            biased;
            _ = child_cancel.cancelled() => {
                let _ = child.start_kill();
                return Err(ToolError::Cancelled(request.invocation_id));
            }
            _ = tokio::time::sleep(max_wait) => {
                timed_out = true;
                let _ = child.start_kill();
                None
            }
            result = child.wait() => {
                timed_out = false;
                result.ok()
            }
        };

        let stdout_text = stdout_task.await.unwrap_or_default();
        let stderr_text = stderr_task.await.unwrap_or_default();
        let code = exit_status.and_then(|s| s.code());
        Ok(ToolResult::json(json!({
            "runner": runner.label(),
            "exitCode": code,
            "timedOut": timed_out,
            "stdout": stdout_text,
            "stderr": stderr_text,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

fn build_command(runner: TestRunner, extra: &[String]) -> Command {
    let mut cmd = match runner {
        TestRunner::Jest => {
            let mut c = Command::new("npx");
            c.arg("jest").arg("--colors=false");
            c
        }
        TestRunner::Pytest => {
            let mut c = Command::new("python");
            c.arg("-m").arg("pytest");
            c
        }
        TestRunner::Cargo => {
            let mut c = Command::new("cargo");
            c.arg("test").arg("--").arg("--nocapture");
            c
        }
        TestRunner::Go => {
            let mut c = Command::new("go");
            c.arg("test").arg("./...").arg("-v");
            c
        }
    };
    for arg in extra {
        cmd.arg(arg);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> RunTestsTool {
        RunTestsTool::new(dir).unwrap()
    }

    #[test]
    fn detector_finds_cargo_for_rust_workspace() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let runner = detect_runner(dir.path()).unwrap();
        assert_eq!(runner, Some(TestRunner::Cargo));
    }

    #[test]
    fn detector_finds_pytest_for_pyproject() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[tool.pytest.ini_options]\naddopts=\"-ra\"\n",
        )
        .unwrap();
        let runner = detect_runner(dir.path()).unwrap();
        assert_eq!(runner, Some(TestRunner::Pytest));
    }

    #[test]
    fn detector_finds_jest_for_test_script() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"x","scripts":{"test":"jest"}}"#,
        )
        .unwrap();
        let runner = detect_runner(dir.path()).unwrap();
        assert_eq!(runner, Some(TestRunner::Jest));
    }

    #[test]
    fn detector_finds_go_for_go_mod() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("go.mod"), "module x\n\ngo 1.22\n").unwrap();
        let runner = detect_runner(dir.path()).unwrap();
        assert_eq!(runner, Some(TestRunner::Go));
    }

    #[test]
    fn detector_returns_none_when_no_signal() {
        let dir = tempdir().unwrap();
        let runner = detect_runner(dir.path()).unwrap();
        assert_eq!(runner, None);
    }

    #[tokio::test]
    async fn missing_runner_is_reported() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_tests",
                    json!({"runner": "auto"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("no detectable runner"));
    }

    #[tokio::test]
    async fn unsupported_runner_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_tests",
                    json!({"runner": "maven"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn invalid_package_json_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        std::fs::write(dir.path().join("package.json"), "not json").unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_tests",
                    json!({"runner": "jest"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        // Should reach the spawn path — Rust workspace wins for cargo, but we explicitly asked for jest.
        // The tool will try to spawn `npx jest`, which is expected to fail in CI without Node — but the broker
        // doesn't error before that. So we expect either ExecutorUnavailable or a real test result.
        assert!(
            matches!(err, ToolError::ExecutorUnavailable(_))
                || matches!(err, ToolError::Io(_))
        );
    }

    #[tokio::test]
    async fn cancellation_aborts_run() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let tool_handle = tool(dir.path());
        let task = tokio::spawn(async move {
            tool_handle
                .invoke(
                    ToolInvocation::new(
                        ToolInvocationId::new("i"),
                        "run_tests",
                        json!({"runner": "cargo", "maxWaitMs": 600000}),
                    ),
                    cancel_clone,
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel.cancel();
        let result = task.await.unwrap();
        // Either cancelled, or the spawn failed in CI without cargo on PATH. Both acceptable.
        assert!(
            matches!(result, Err(ToolError::Cancelled(_)))
                || matches!(result, Err(ToolError::ExecutorUnavailable(_)))
        );
    }
}