// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{
    errors::{ProtocolError, ProtocolResult},
    ids::{PluginGeneration, SeamId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeamDescriptor {
    pub seam_id: SeamId,
    pub name: String,
    pub version: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub permissions: Vec<String>,
    pub lifecycle: String,
    pub generation: PluginGeneration,
}

impl SeamDescriptor {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("seamId", &self.seam_id)?;
        require_id("name", &self.name)?;
        require_id("version", &self.version)?;
        require_id("lifecycle", &self.lifecycle)?;
        for permission in &self.permissions {
            require_id("permission", permission)?;
        }
        Ok(())
    }
}
