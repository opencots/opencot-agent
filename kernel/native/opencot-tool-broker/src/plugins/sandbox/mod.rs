// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `SandboxRunner` — spawn an untrusted plugin as a subprocess and
//! communicate over stdio JSON-RPC.
//!
//! The wire shape is line-delimited JSON. The single source of truth
//! lives in `opencot_protocol::plugins`; this module re-exports the
//! canonical frame types and ships the broker-local executor on top.
//!
//! Threading: a dedicated reader task owns the child's stdout and
//! routes frames through [`ResponseMultiplexer`]. API methods
//! ([`SandboxRunner::invoke_intent`], [`SandboxRunner::invoke`], etc.)
//! register a per-invocation channel, send a request on stdin, then
//! `await` their own receiver.

pub mod end_to_end;
pub mod end_to_end_intent;
pub mod intent_validation;
pub mod manifest;
pub mod multiplexer;
pub mod protocol;
pub mod registry_bridge;
pub mod runner;

pub use intent_validation::validate_intent_output;
pub use manifest::{
    PluginIntentManifest, PluginManifest, PluginManifestCore, PluginManifestFile,
    PluginToolManifest,
};
pub use multiplexer::ResponseMultiplexer;
pub use protocol::{PluginError, PluginRequest, PluginResponse};
pub use registry_bridge::{load_sandbox_plugins_from_dir, LoadedSandboxPlugin, SandboxManifest};
pub use runner::{PluginProcess, SandboxConfig, SandboxRunner, CANCEL_DEADLINE};
