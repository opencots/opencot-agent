// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::ids::{RunId, SessionId};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunContext {
    pub run_id: RunId,
    pub session_id: SessionId,
    pub workspace_id: String,
    pub resource_id: Option<String>,
    pub document_id: Option<String>,
    pub editor_id: Option<String>,
    pub surface_id: Option<String>,
    pub context_id: String,
    pub generation: i64,
}

impl RunContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_id: RunId,
        session_id: SessionId,
        workspace_id: impl Into<String>,
        resource_id: Option<String>,
        document_id: Option<String>,
        editor_id: Option<String>,
        surface_id: Option<String>,
        context_id: impl Into<String>,
        generation: i64,
    ) -> Self {
        Self {
            run_id,
            session_id,
            workspace_id: workspace_id.into(),
            resource_id,
            document_id,
            editor_id,
            surface_id,
            context_id: context_id.into(),
            generation,
        }
    }

    pub fn validate(&self, connection: &Connection) -> Result<()> {
        if self.generation <= 0 {
            return Err(anyhow!("INVALID_ARGUMENT: generation must be positive"));
        }
        let (stored_generation, snapshot_json): (i64, String) = connection
            .query_row(
                "SELECT generation, snapshot_json FROM contexts WHERE context_id=?1",
                params![&self.context_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow!("NOT_FOUND: context {}", self.context_id))?;
        if stored_generation != self.generation {
            return Err(anyhow!(
                "GENERATION_STALE: expected {}, received {}",
                stored_generation,
                self.generation
            ));
        }
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot_json)?;
        let expected = [
            ("workspace", Some(self.workspace_id.as_str())),
            ("resource", self.resource_id.as_deref()),
            ("document", self.document_id.as_deref()),
            ("editor", self.editor_id.as_deref()),
            ("surface", self.surface_id.as_deref()),
            ("run", Some(self.run_id.as_str())),
        ];
        for (field, requested) in expected {
            if let Some(requested) = requested {
                let actual = snapshot.get(field).and_then(|value| value.as_str());
                if actual != Some(requested) {
                    return Err(anyhow!(
                        "CONTEXT_SCOPE_MISMATCH: {field} expected {requested}, actual {}",
                        actual.unwrap_or("<none>")
                    ));
                }
            }
        }
        Ok(())
    }
}
