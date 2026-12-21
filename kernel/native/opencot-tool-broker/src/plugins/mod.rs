// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
pub mod generation;
pub mod registration;
pub mod sandbox;

pub use crate::registry::PluginRegistry;
pub use registration::{load_plugins_from_dir, PluginDescriptor};
pub use sandbox::{PluginProcess, SandboxConfig, SandboxRunner};
