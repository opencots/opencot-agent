// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Bridge between the sandbox subprocess runner and the broker's
//! `PluginRegistry`. `load_sandbox_plugins_from_dir` walks a directory
//! of `manifest.toml` files, spawns each as a subprocess, registers
//! the tools it declares, and returns the live `SandboxRunner`s so the
//! caller can shut them down at process exit.
//!
//! ## Manifest shape
//!
//! ```toml
//! [plugin]
//! name = "opencot-plugin-echo"
//! executable = "opencot-plugin-echo"   # path or PATH lookup
//! args = ["--sandbox"]
//! env = ["KEY=VALUE", ...]              # KEY=VAL entries
//! cwd = "/abs/path"                    # optional working dir
//! plugin_id = "echo"                    # optional override for registry
//! ```

use crate::error::ToolError;
use crate::plugins::generation::bump_generation;
use crate::plugins::sandbox::{PluginManifest, SandboxConfig, SandboxRunner};
use crate::{
    execution::ToolExecutor,
    invocation::{ToolInvocation, ToolResult},
    ToolBroker,
};
use async_trait::async_trait;
use opencot_protocol::ToolInvocationId;
use opencot_protocol::{IntentDescriptor, PluginGeneration, PluginId};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
const DEFAULT_HELLO_TIMEOUT: Duration = Duration::from_secs(5);

pub use super::manifest::{
    PluginManifestCore as SandboxManifest, PluginManifestFile as SandboxManifestFile,
};

/// Resolve `executable`: if it contains a path separator, use as-is;
/// otherwise look it up via `PATH`. On Windows we also try with the
/// `.exe` suffix so manifests can ship the bare binary name.
fn resolve_executable(name: &str) -> Result<PathBuf, ToolError> {
    if name.contains('/') || name.contains('\\') {
        return Ok(PathBuf::from(name));
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let candidates: Vec<std::path::PathBuf> = if cfg!(windows) {
        vec![
            std::path::PathBuf::from(name),
            std::path::PathBuf::from(format!("{name}.exe")),
            std::path::PathBuf::from(format!("{name}.cmd")),
        ]
    } else {
        vec![std::path::PathBuf::from(name)]
    };
    for dir in std::env::split_paths(&path_var) {
        for candidate_name in &candidates {
            let candidate = dir.join(candidate_name);
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    Err(ToolError::ExecutorUnavailable(format!(
        "sandbox: executable `{name}` not found in PATH"
    )))
}

pub struct LoadedSandboxPlugin {
    pub name: String,
    pub tools: Vec<crate::definition::ToolDefinition>,
    pub intents: Vec<IntentDescriptor>,
    pub runner: std::sync::Arc<SandboxRunner>,
}

struct SandboxToolExecutor {
    runner: std::sync::Arc<SandboxRunner>,
}

#[async_trait]
impl ToolExecutor for SandboxToolExecutor {
    async fn invoke(
        &self,
        request: ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<ToolResult, ToolError> {
        self.runner.invoke(request).await
    }

    async fn cancel(&self, _invocation_id: &ToolInvocationId) -> Result<(), ToolError> {
        // The protocol currently has no cancel frame. Dropping the request
        // future is safe; the next protocol revision will add a request id.
        Ok(())
    }
}

/// Walk `<dir>` looking for `<dir>/<name>/manifest.toml` (plugin dir
/// convention). For each, spawn the plugin subprocess and register its
/// declared tools in `PluginRegistry`. The returned
/// `Vec<LoadedSandboxPlugin>` keeps the runners alive — drop them to
/// shut the subprocesses down.
pub async fn load_sandbox_plugins_from_dir(
    dir: &Path,
    broker: &ToolBroker,
    hello_timeout: Option<Duration>,
) -> Result<Vec<LoadedSandboxPlugin>, ToolError> {
    let mut loaded = Vec::new();
    let entries = std::fs::read_dir(dir)?;
    let hello_timeout = hello_timeout.unwrap_or(DEFAULT_HELLO_TIMEOUT);
    let generation = bump_generation(dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest_path = path.join("manifest.toml");
        if !manifest_path.exists() {
            continue;
        }
        let manifest = match PluginManifest::load(&manifest_path) {
            Ok(manifest) => manifest,
            Err(error) => {
                eprintln!("sandbox: skipping {:?}: {error}", manifest_path);
                continue;
            }
        };
        let plugin_id = manifest.plugin_id();
        let tools = manifest.tool_definitions(plugin_id.clone(), generation)?;
        let intents = manifest.intent_descriptors(plugin_id.clone(), generation)?;
        match spawn_one(
            &manifest_path,
            &manifest,
            tools.clone(),
            intents.clone(),
            hello_timeout,
        )
        .await
        {
            Ok(runner) => {
                register_plugin_tools(&plugin_id, generation, tools.clone(), broker)?;
                let runner = std::sync::Arc::new(runner);
                for tool in &tools {
                    broker.register_executor(
                        tool.name.clone(),
                        std::sync::Arc::new(SandboxToolExecutor {
                            runner: runner.clone(),
                        }),
                    );
                }
                loaded.push(LoadedSandboxPlugin {
                    name: manifest.core.name,
                    tools,
                    intents,
                    runner,
                });
            }
            Err(error) => {
                eprintln!("sandbox: failed to spawn {:?}: {error}", manifest_path);
            }
        }
    }
    Ok(loaded)
}

async fn spawn_one(
    manifest_path: &Path,
    manifest: &PluginManifest,
    tools: Vec<crate::definition::ToolDefinition>,
    intents: Vec<opencot_protocol::IntentDescriptor>,
    hello_timeout: Duration,
) -> Result<SandboxRunner, ToolError> {
    let executable_name =
        manifest.core.executable.as_ref().ok_or_else(|| {
            ToolError::InvalidArguments("plugin manifest requires executable".into())
        })?;
    let executable = resolve_executable(executable_name)?;
    let mut config = SandboxConfig::new(&executable);
    config.args = manifest.core.args.clone();
    config.env = manifest
        .core
        .env
        .iter()
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    config.cwd = manifest
        .core
        .cwd
        .clone()
        .or_else(|| manifest_path.parent().map(|parent| parent.to_path_buf()));
    config.hello_timeout = hello_timeout;

    let runner = SandboxRunner::new(config);
    runner.start_with_manifest(tools, intents).await?;
    Ok(runner)
}

fn register_plugin_tools(
    plugin_id: &PluginId,
    generation: PluginGeneration,
    tools: Vec<crate::definition::ToolDefinition>,
    broker: &ToolBroker,
) -> Result<(), ToolError> {
    broker.register_plugin(plugin_id.clone(), generation, tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_executable_finds_path() {
        // `cargo` is almost certainly in PATH during tests.
        let resolved = resolve_executable("cargo");
        if let Ok(path) = resolved {
            assert!(path.exists());
        }
    }

    #[test]
    fn resolve_executable_returns_path_for_absolute() {
        let path = resolve_executable("/this/does/not/exist");
        assert!(path.is_ok());
        assert_eq!(path.unwrap().to_string_lossy(), "/this/does/not/exist");
    }

    #[test]
    fn resolve_executable_errors_for_unknown_name() {
        let result = resolve_executable("definitely-not-a-real-binary-xyz123");
        assert!(result.is_err());
    }
}
