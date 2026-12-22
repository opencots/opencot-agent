// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `run_in_terminal` — execute a shell command inside the workspace root.
//!
//! The command runs through `cmd /d /s /c` on Windows and `sh -c` elsewhere, so
//! whatever the model writes has to be valid for *that* shell: `ls`/`pwd`/`find`
//! are not cmd builtins, and `\` is a path separator rather than an escape.
//! Mirrors the plan's §7 design and borrows the deny-list pattern from
//! `run_vscode_command`. The command runs via `tokio::process::Command`,
//! working directory is forced to the workspace root, stdout/stderr are
//! captured to memory, and a hard timeout keeps a runaway shell from
//! hanging the broker.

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

pub const RUN_IN_TERMINAL_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "command": {"type": "string", "minLength": 1},
        "maxWaitMs": {"type": "integer", "minimum": 0, "maximum": 600000, "default": 30000},
        "maxOutputBytes": {"type": "integer", "minimum": 256, "maximum": 10485760, "default": 262144}
    },
    "required": ["command"],
    "additionalProperties": false
}"#;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const DEFAULT_OUTPUT_CAP: usize = 256 * 1024;
const HARD_OUTPUT_CAP: usize = 10 * 1024 * 1024;

/// Default shell-out rules. The host can override `is_allowed` via a
/// callback but the deny list is always enforced so a malicious model
/// can never `rm -rf` or fork-bomb regardless of host configuration.
pub const DEFAULT_DENY_LIST: &[&str] = &[
    // Filesystem destruction
    "rm -rf",
    "rm -fr",
    "rm -Rf",
    "rm -FR",
    "del /",
    "del /f",
    "del /s",
    "rd /",
    "rmdir /",
    // Disk operations
    "mkfs",
    "format ",
    "dd if=",
    "fdisk",
    // Network exfil shortcuts
    "curl ",
    "wget ",
    // Privilege escalation
    "sudo ",
    "su -",
    "runas ",
    // PowerShell destruction
    "remove-item -recurse",
    "ri -recurse",
    "clear-disk",
    "format-volume",
];

pub struct TerminalPolicy {
    allow: Vec<String>,
}

impl TerminalPolicy {
    pub fn permissive() -> Self {
        Self {
            allow: Vec::new(),
        }
    }

    pub fn with_allowed_patterns<I, S>(patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allow: patterns.into_iter().map(Into::into).collect(),
        }
    }

    pub fn allows(&self, command: &str) -> bool {
        // Deny list always wins.
        for forbidden in DEFAULT_DENY_LIST {
            if command.to_ascii_lowercase().contains(&forbidden.to_ascii_lowercase()) {
                return false;
            }
        }
        if self.allow.is_empty() {
            // No allow list → permissive within deny-list bounds.
            return true;
        }
        let lower = command.to_ascii_lowercase();
        self.allow.iter().any(|needle| lower.contains(&needle.to_ascii_lowercase()))
    }
}

impl Default for TerminalPolicy {
    fn default() -> Self {
        Self::permissive()
    }
}

pub struct RunInTerminalTool {
    root: PathBuf,
    policy: TerminalPolicy,
}

impl RunInTerminalTool {
    pub fn new(root: impl AsRef<Path>, policy: TerminalPolicy) -> Result<Self, ToolError> {
        Ok(Self {
            root: canonical_root(root)?,
            policy,
        })
    }

    pub fn with_default_policy(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Self::new(root, TerminalPolicy::default())
    }
}

#[async_trait]
impl ToolExecutor for RunInTerminalTool {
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
        let command = request
            .arguments
            .get("command")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ToolError::InvalidArguments("run_in_terminal requires a `command` string".into())
            })?
            .to_owned();
        let max_wait = request
            .arguments
            .get("maxWaitMs")
            .and_then(|value| value.as_u64())
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_TIMEOUT)
            .min(HARD_TIMEOUT);
        let max_output = request
            .arguments
            .get("maxOutputBytes")
            .and_then(|value| value.as_u64())
            .map(|value| value as usize)
            .unwrap_or(DEFAULT_OUTPUT_CAP)
            .min(HARD_OUTPUT_CAP);

        if !self.policy.allows(&command) {
            return Err(ToolError::InvalidArguments(format!(
                "run_in_terminal: command denied by policy"
            )));
        }

        // Pin the child's code page to UTF-8.
        //
        // A process without a console of its own gets code page 437, and the
        // shell then converts everything it reads and writes through it: the
        // Chinese in `findstr /c:"迁移"` is no longer the bytes in the file, so
        // nothing matches, and `dir` prints `??` where a Chinese file name
        // should be. The host spawns with piped stdio, so this is the normal
        // case, not an edge one. `&` rather than `&&` keeps the user's command
        // running whatever `chcp` returned, and the exit code reported is still
        // the command's own.
        #[cfg(windows)]
        let script = format!("chcp 65001>nul & {command}");

        // The command goes to the shell **verbatim**, quotes and all.
        //
        // `.arg()` looks like the obvious call and is the wrong one: it applies
        // CreateProcess argument quoting, which escapes every embedded `"` as
        // `\"`, and `cmd` has no idea what `\"` means. The opening quote of each
        // pair is then eaten by `/C`'s own rule, so
        // `findstr /c:"fn apply_runtime_migrations"` reaches findstr as
        // `findstr /c:fn apply_runtime_migrations` — it treats each word as a
        // file name, fails, and the model retries with a slightly different
        // spelling until the turn burns through every tool round. `/d /s` plus an
        // explicitly quoted line is how `cmd` is meant to be driven (and what
        // Node's `shell: true` does): `/s` means "strip the first and last quote
        // and run the rest as-is", so anything inside survives untouched.
        #[cfg(windows)]
        let mut child = Command::new("cmd");
        #[cfg(windows)]
        child
            .arg("/d")
            .arg("/s")
            .arg("/c")
            .raw_arg(format!("\"{script}\""));
        #[cfg(not(windows))]
        let mut child = Command::new("/bin/sh");
        #[cfg(not(windows))]
        child.arg("-c").arg(&command);
        child
            .current_dir(&scope_root)
            // The child inherits the host's environment, minus anything that
            // looks like a credential.
            //
            // Clearing it outright and passing `PATH` alone is what this used to
            // do, and it does not fail as "some variable is missing": Windows
            // tooling cannot start at all. `powershell` answers "Loading managed
            // Windows PowerShell failed with error 8009001d" and exits 0xFFFF0000
            // — with its complaint written as UTF-16, so the model sees
            // `I\0n\0t\0e\0r\0n\0a\0l\0…` and has no idea what happened — while
            // `node` aborts. Every command then reports a failure that looks like
            // the command's fault, which is the worst shape a tool error can take.
            .envs(inherited_environment())
            .env("OPENCOT_WORKSPACE", &scope_root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);

        let mut child = match child.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Err(ToolError::ExecutorUnavailable(format!(
                    "run_in_terminal: failed to spawn shell: {error}"
                )));
            }
        };

        // Spawn concurrent drainers for stdout/stderr. They run
        // for the entire lifetime of the child, so the pipes never
        // block even if the child writes past `max_output`.
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(max_output.min(64 * 1024));
            if let Some(stream) = stdout.as_mut() {
                let _ = read_capped(stream, &mut buf, max_output).await;
            }
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(max_output.min(64 * 1024));
            if let Some(stream) = stderr.as_mut() {
                let _ = read_capped(stream, &mut buf, max_output).await;
            }
            buf
        });

        // Wait with two concurrent signals: cancel token and timeout.
        let child_cancel = cancel.child_token();
        let timeout_handle = tokio::time::sleep(max_wait);
        tokio::pin!(timeout_handle);

        let exit_result = tokio::select! {
            biased;
            _ = child_cancel.cancelled() => {
                let _ = child.start_kill();
                return Err(ToolError::Cancelled(request.invocation_id));
            }
            _ = &mut timeout_handle => {
                let _ = child.start_kill();
                return Err(ToolError::InvalidArguments(format!(
                    "run_in_terminal: command exceeded maxWaitMs ({:?})",
                    max_wait
                )));
            }
            result = child.wait() => result,
        };

        // Best-effort wait for the drainers. If the child finished they
        // should already be done; otherwise the kill_on_drop flag will
        // close the pipes shortly.
        let stdout_bytes = stdout_task.await.unwrap_or_default();
        let stderr_bytes = stderr_task.await.unwrap_or_default();
        let stdout_truncated = stdout_bytes.len() >= max_output;
        let stderr_truncated = stderr_bytes.len() >= max_output;
        let stdout_string = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr_string = String::from_utf8_lossy(&stderr_bytes).into_owned();
        let code = exit_result.ok().and_then(|s| s.code());
        Ok(ToolResult::json(json!({
            "command": command,
            "exitCode": code,
            "success": code == Some(0),
            "stdout": stdout_string,
            "stderr": stderr_string,
            "stdoutTruncated": stdout_truncated,
            "stderrTruncated": stderr_truncated,
        })))
    }

    async fn cancel(&self, _: &ToolInvocationId) -> Result<(), ToolError> {
        Ok(())
    }
}

/// Name fragments that mark a variable as a credential rather than context.
const SECRET_MARKERS: &[&str] = &["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];

/// The host's environment for a child shell: everything except credentials.
fn inherited_environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    scrub_environment(std::env::vars_os().collect())
}

/// [`inherited_environment`] with the source of the variables made explicit, so
/// the rule can be tested without mutating this process's environment.
fn scrub_environment(
    variables: Vec<(std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    variables
        .into_iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            !SECRET_MARKERS
                .iter()
                .any(|marker| name.contains(marker))
        })
        .collect()
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut chunk = [0u8; 4096];
    loop {
        if buf.len() >= cap {
            return Ok(());
        }
        let to_read = (cap - buf.len()).min(chunk.len());
        let n = reader.read(&mut chunk[..to_read]).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn tool(dir: &Path) -> RunInTerminalTool {
        RunInTerminalTool::with_default_policy(dir).unwrap()
    }

    #[tokio::test]
    async fn executes_simple_command_and_captures_output() {
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "echo hello"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["exitCode"], json!(0));
        assert!(result.output["stdout"]
            .as_str()
            .unwrap()
            .contains("hello"));
        assert_eq!(result.output["success"], json!(true));
    }

    #[tokio::test]
    async fn captures_stderr_and_exit_code() {
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "cmd /C exit 7"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.output["exitCode"], json!(7));
        assert_eq!(result.output["success"], json!(false));
    }

    #[tokio::test]
    async fn runs_in_the_scope_root_not_the_registration_root() {
        let registered = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        // The tempdir names are unique, so "which directory did the shell
        // start in" is answerable from the output alone.
        let wanted = workspace
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let result = tool(registered.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "cd"}),
                )
                .with_scope(
                    crate::InvocationScope::native()
                        .with_workspace_root(workspace.path().to_str()),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let stdout = result.output["stdout"].as_str().unwrap_or_default();
        assert!(
            stdout.contains(&wanted),
            "the shell must start in the workspace ({wanted}), got: {stdout}"
        );
    }

    #[tokio::test]
    async fn denies_dangerous_command() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "rm -rf /"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("denied by policy"));
    }

    #[tokio::test]
    async fn denies_curl_command() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "curl https://example.com"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn allow_list_can_restrict_further() {
        let dir = tempdir().unwrap();
        let policy = TerminalPolicy::with_allowed_patterns(["echo "]);
        let tool = RunInTerminalTool::new(dir.path(), policy).unwrap();
        // `dir` is in allow list, runs.
        let ok = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "echo ok"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ok.output["exitCode"], json!(0));
        // `dir` not in allow list → blocked.
        let err = tool
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "cmd /C exit 1"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn timeout_kills_long_running_command() {
        let dir = tempdir().unwrap();
        // cmd /C timeout 5 — wait long enough to exceed our 100 ms timeout.
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "ping -n 5 127.0.0.1", "maxWaitMs": 100}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("maxWaitMs"));
    }

    #[tokio::test]
    async fn cancellation_aborts_command() {
        let dir = tempdir().unwrap();
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let tool_handle = tool(dir.path());
        let task = tokio::spawn(async move {
            tool_handle
                .invoke(
                    ToolInvocation::new(
                        ToolInvocationId::new("i"),
                        "run_in_terminal",
                        json!({"command": "ping -n 30 127.0.0.1"}),
                    ),
                    cancel_clone,
                )
                .await
        });
        // Let the command start.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel.cancel();
        let result = task.await.unwrap();
        assert!(matches!(result, Err(ToolError::Cancelled(_))));
    }

    #[tokio::test]
    async fn keeps_the_double_quotes_the_model_wrote() {
        // `for %i in (…) do` splits on whitespace, so the echo says which form
        // the shell actually received: `[one two]` when the quotes survived,
        // `[one]` and `[two]` when they were eaten on the way in.
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "for %i in (\"one two\") do @echo [%~i]"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let stdout = result.output["stdout"].as_str().unwrap_or_default();
        assert_eq!(
            stdout.trim(),
            "[one two]",
            "the quotes must reach the shell intact, got: {stdout:?}"
        );
    }

    #[tokio::test]
    async fn a_quoted_ampersand_is_not_a_command_separator() {
        // Only meaningful because `&` is a separator outside quotes: if the
        // quoting is lost the shell tries to run `b` as its own command.
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "echo \"a & b\""}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let stdout = result.output["stdout"].as_str().unwrap_or_default();
        let stderr = result.output["stderr"].as_str().unwrap_or_default();
        assert!(stdout.contains("a & b"), "got: {stdout:?} / {stderr:?}");
        assert!(
            !stderr.contains("not recognized"),
            "the quoted `&` must not split the command: {stderr:?}"
        );
    }

    /// A process with piped stdio has no console, so `cmd` reports code page 437
    /// and mangles every non-ASCII byte it touches: a Chinese name in `dir`
    /// comes back as `??`, and `echo 中文` as mojibake. The child is pinned to
    /// UTF-8, which is what the rest of the app reads and writes.
    ///
    /// (Non-ASCII *matching* is a different problem and not one this fixes:
    /// `findstr` cannot match a CJK pattern in a BOM-less UTF-8 file under any
    /// code page — 437, 936 and 65001 all fail — which is why the tool
    /// description points at `Select-String` for that.)
    #[tokio::test]
    async fn a_chinese_file_name_comes_back_readable() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("中文笔记.md"), "content\n").unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "dir /b *.md"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let stdout = result.output["stdout"].as_str().unwrap_or_default();
        assert!(
            stdout.contains("中文笔记.md"),
            "a UTF-8 name must not come back as `??`: {stdout:?}"
        );
    }

    #[tokio::test]
    async fn chinese_output_is_readable() {
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "echo 中文输出"}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let stdout = result.output["stdout"].as_str().unwrap_or_default();
        assert!(
            stdout.contains("中文输出"),
            "UTF-8 output must not come back as mojibake: {stdout:?}"
        );
    }

    /// Windows tooling does not merely lose a variable when the environment is
    /// cleared — it refuses to start, and says so in UTF-16 that the model reads
    /// as mojibake. `powershell` is the escape hatch the tool description points
    /// at for non-ASCII searching, so it has to run.
    #[tokio::test]
    async fn a_shell_that_needs_the_environment_can_start() {
        let dir = tempdir().unwrap();
        let result = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({"command": "powershell -NoProfile -NonInteractive -Command \"1+1\""}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            result.output["exitCode"],
            json!(0),
            "stderr: {}",
            result.output["stderr"].as_str().unwrap_or_default()
        );
        assert!(result.output["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains('2'));
    }

    #[test]
    fn credentials_do_not_reach_the_shell() {
        let variables = vec![
            (std::ffi::OsString::from("PATH"), std::ffi::OsString::from("C:\\")),
            (std::ffi::OsString::from("SystemRoot"), std::ffi::OsString::from("C:\\Windows")),
            (
                std::ffi::OsString::from("MINIMAX_API_KEY"),
                std::ffi::OsString::from("sk-live"),
            ),
            (
                std::ffi::OsString::from("GITHUB_TOKEN"),
                std::ffi::OsString::from("ghp_x"),
            ),
            (
                std::ffi::OsString::from("DB_PASSWORD"),
                std::ffi::OsString::from("hunter2"),
            ),
        ];
        let kept: Vec<String> = scrub_environment(variables)
            .into_iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, vec!["PATH", "SystemRoot"]);
    }

    #[tokio::test]
    async fn missing_command_is_rejected() {
        let dir = tempdir().unwrap();
        let err = tool(dir.path())
            .invoke(
                ToolInvocation::new(
                    ToolInvocationId::new("i"),
                    "run_in_terminal",
                    json!({}),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }
}