// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{PluginGeneration, PluginId, RunId, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginScope {
    pub session_id: SessionId,
    pub run_id: Option<RunId>,
    pub workspace_id: String,
    pub plugin_id: PluginId,
    pub generation: PluginGeneration,
    pub mount_token: String,
    pub permissions: Vec<String>,
}

impl PluginScope {
    pub fn validates(
        &self,
        plugin_id: &PluginId,
        generation: PluginGeneration,
        mount_token: &str,
    ) -> bool {
        &self.plugin_id == plugin_id
            && self.generation == generation
            && self.mount_token == mount_token
    }
}
