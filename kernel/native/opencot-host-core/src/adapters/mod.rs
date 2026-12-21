// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Host-owned adapters that assemble the provider-neutral agent core.

pub mod agent;
pub mod camera;
pub mod llm;
pub mod protocol;
pub mod registry;
pub mod tools;

pub use agent::{SharedHostState, SqliteEventSink, SqliteRunStore};
pub use camera::{DesktopCameraBridge, CAMERA_CAPTURE_METHOD};
pub use llm::{LlmPortFactory, LlmRsPort, ProviderRuntime};
pub use registry::{ProviderRecord, ProviderRegistry};
pub use tools::{BrokerToolPort, DurableToolPort, EditorToolExecutor};
