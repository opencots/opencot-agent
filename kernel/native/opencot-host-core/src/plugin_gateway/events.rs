// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLifecycleEvent {
    #[serde(default)]
    pub event_id: Option<i64>,
    pub event_type: String,
    pub plugin_id: String,
    pub package_id: String,
    pub generation: u64,
    pub payload: Value,
    #[serde(default)]
    pub created_at: Option<i64>,
}
