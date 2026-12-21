// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::PluginGeneration;

#[derive(Debug, Clone)]
pub struct GenerationRecord {
    pub generation: PluginGeneration,
    pub mount_token: String,
    pub active: bool,
}
