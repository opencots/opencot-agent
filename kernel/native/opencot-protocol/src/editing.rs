// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Working-set + editing session wire types.
//!
//! `EditRange::validate()` enforces `start <= end` and non-negative
//! offsets; filesystem boundary checks (does the path resolve, is it
//! inside the workspace root, etc.) are the host executor's job.

use crate::{
    errors::{ProtocolError, ProtocolErrorCode, ProtocolResult},
    ids::{ConversationId, EditingSessionId, RunId, WorkingSetId},
};
use serde::{Deserialize, Serialize};

fn require_id(name: &str, value: impl AsRef<str>) -> ProtocolResult<()> {
    if value.as_ref().trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

fn require_text(name: &str, value: &str) -> ProtocolResult<()> {
    if value.trim().is_empty() {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must not be blank"
        )));
    }
    Ok(())
}

/// Byte or line range. Either field can be used; both is also valid
/// when the host wants to constrain on both axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditRange {
    /// Inclusive byte start. -1 means "from start of file".
    pub start_byte: i64,
    /// Exclusive byte end. -1 means "to end of file".
    pub end_byte: i64,
    /// 1-based line start. -1 means "from start of file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i32>,
    /// 1-based line end (inclusive). -1 means "to end of file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<i32>,
}

impl EditRange {
    pub fn validate(&self) -> ProtocolResult<()> {
        // "start <= end" applies to both byte and line ranges. -1 means
        // "from/to beginning/end" — only legal at the *end* side, never
        // for `start_byte`/`start_line`.
        if self.start_byte < 0 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "startByte must be non-negative",
                false,
            ));
        }
        if self.end_byte < 0 {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "endByte must be non-negative",
                false,
            ));
        }
        if self.start_byte > self.end_byte {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "startByte must not exceed endByte",
                false,
            ));
        }
        if let (Some(s), Some(e)) = (self.start_line, self.end_line) {
            if s < 0 || e < 0 {
                return Err(ProtocolError::new(
                    ProtocolErrorCode::InvalidRequest,
                    "line indices must be non-negative",
                    false,
                ));
            }
            if s == 0 || e == 0 {
                return Err(ProtocolError::new(
                    ProtocolErrorCode::InvalidRequest,
                    "line indices are 1-based",
                    false,
                ));
            }
            if s > e {
                return Err(ProtocolError::new(
                    ProtocolErrorCode::InvalidRequest,
                    "startLine must not exceed endLine",
                    false,
                ));
            }
        }
        Ok(())
    }

    /// Convenience: build a range covering `[start_byte, end_byte)`.
    pub fn bytes(start_byte: i64, end_byte: i64) -> Self {
        Self {
            start_byte,
            end_byte,
            start_line: None,
            end_line: None,
        }
    }
}

/// One logical edit. The wire shape is internally tagged so the host's
/// reducer can dispatch with a single `match` and the `range`/`payload`
/// fields appear only on the variants that need them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EditOperation {
    Insert {
        path: String,
        range: EditRange,
        text: String,
    },
    Replace {
        path: String,
        range: EditRange,
        text: String,
    },
    Delete {
        path: String,
        range: EditRange,
    },
    Rename {
        from_path: String,
        to_path: String,
    },
}

impl EditOperation {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Insert { path, range, text } | Self::Replace { path, range, text } => {
                require_text("path", path)?;
                range.validate()?;
                if matches!(self, Self::Insert { .. }) && text.is_empty() {
                    return Err(ProtocolError::new(
                        ProtocolErrorCode::InvalidRequest,
                        "insert operations must include text",
                        false,
                    ));
                }
                Ok(())
            }
            Self::Delete { path, range } => {
                require_text("path", path)?;
                range.validate()
            }
            Self::Rename { from_path, to_path } => {
                require_text("fromPath", from_path)?;
                require_text("toPath", to_path)?;
                if from_path == to_path {
                    return Err(ProtocolError::new(
                        ProtocolErrorCode::InvalidRequest,
                        "rename must change the path",
                        false,
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Single entry in a working set: which file, which operations, and a
/// free-form summary the UI shows in the diff panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkingSetEntry {
    pub working_set_id: WorkingSetId,
    pub path: String,
    pub operations: Vec<EditOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl WorkingSetEntry {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("workingSetId", &self.working_set_id)?;
        require_text("path", &self.path)?;
        if self.operations.is_empty() {
            return Err(ProtocolError::new(
                ProtocolErrorCode::InvalidRequest,
                "working set entries must declare at least one operation",
                false,
            ));
        }
        for op in &self.operations {
            op.validate()?;
        }
        Ok(())
    }
}

/// Why the host refused to apply a working set. The discriminator is
/// the `reason` kind; the `details` blob carries typed payload so the
/// UI can render a helpful message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    content = "details"
)]
pub enum EditRejection {
    /// The diff collides with a concurrent edit. Carries the conflicting
    /// session ID and the working set ID that won the race.
    Conflict {
        conflicting_session: EditingSessionId,
        conflicting_working_set: WorkingSetId,
    },
    /// The user (or policy) said no. `reason` is shown verbatim.
    UserDenied { reason: String },
    /// Path resolved outside the workspace root.
    OutsideWorkspace { resolved_path: String },
    /// Some other host-side rule rejected the edit.
    Other { reason: String },
}

impl EditRejection {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Conflict {
                conflicting_session,
                conflicting_working_set,
            } => {
                require_id("conflictingSession", conflicting_session)?;
                require_id("conflictingWorkingSet", conflicting_working_set)
            }
            Self::UserDenied { reason } | Self::Other { reason } => require_text("reason", reason),
            Self::OutsideWorkspace { resolved_path } => require_text("resolvedPath", resolved_path),
        }
    }
}

/// Long-lived editing session. Distinct from a working set: a session
/// may produce multiple working sets (e.g. "draft", "revised") before
/// the user accepts one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditingSession {
    pub session_id: EditingSessionId,
    pub run_id: RunId,
    pub conversation_id: ConversationId,
    pub created_at_ms: i64,
    /// Working sets belonging to this session, in submission order.
    pub working_sets: Vec<WorkingSetEntry>,
    /// Most-recent outcome. Absent while the session is still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<EditingOutcome>,
}

impl EditingSession {
    pub fn validate(&self) -> ProtocolResult<()> {
        require_id("sessionId", &self.session_id)?;
        require_id("runId", &self.run_id)?;
        require_id("conversationId", &self.conversation_id)?;
        if self.created_at_ms < 0 {
            return Err(ProtocolError::invalid_request(
                "createdAtMs must not be negative",
            ));
        }
        for ws in &self.working_sets {
            ws.validate()?;
        }
        if let Some(outcome) = &self.outcome {
            outcome.validate()?;
        }
        Ok(())
    }
}

/// Final outcome of an editing session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    content = "details"
)]
pub enum EditingOutcome {
    /// A working set from the session was applied successfully.
    Applied {
        working_set_id: WorkingSetId,
        applied_at_ms: i64,
    },
    /// The session was rejected wholesale (no partial apply).
    Rejected { reason: EditRejection },
    /// The user dismissed the session without picking a working set.
    Abandoned { reason: Option<String> },
}

impl EditingOutcome {
    pub fn validate(&self) -> ProtocolResult<()> {
        match self {
            Self::Applied {
                working_set_id,
                applied_at_ms,
            } => {
                require_id("workingSetId", working_set_id)?;
                if *applied_at_ms < 0 {
                    return Err(ProtocolError::invalid_request(
                        "appliedAtMs must not be negative",
                    ));
                }
                Ok(())
            }
            Self::Rejected { reason } => reason.validate(),
            Self::Abandoned { reason } => {
                if let Some(r) = reason {
                    require_text("reason", r)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_range_rejects_inverted_bytes() {
        let range = EditRange {
            start_byte: 10,
            end_byte: 5,
            start_line: None,
            end_line: None,
        };
        assert!(range.validate().is_err());
    }

    #[test]
    fn edit_range_accepts_equal_endpoints() {
        let range = EditRange::bytes(5, 5);
        assert!(range.validate().is_ok());
    }

    #[test]
    fn edit_range_rejects_zero_line_indices() {
        let range = EditRange {
            start_byte: 0,
            end_byte: 1,
            start_line: Some(0),
            end_line: Some(1),
        };
        assert!(range.validate().is_err());
    }

    #[test]
    fn rename_rejects_identical_paths() {
        let op = EditOperation::Rename {
            from_path: "a.rs".into(),
            to_path: "a.rs".into(),
        };
        assert!(op.validate().is_err());
    }

    #[test]
    fn working_set_entry_requires_operations() {
        let entry = WorkingSetEntry {
            working_set_id: WorkingSetId::from("ws-1"),
            path: "a.rs".into(),
            operations: vec![],
            summary: None,
        };
        assert!(entry.validate().is_err());
    }

    #[test]
    fn edit_rejection_serializes_adjacently_tagged() {
        let rejection = EditRejection::UserDenied {
            reason: "too risky".into(),
        };
        let json = serde_json::to_string(&rejection).unwrap();
        assert!(json.contains("\"kind\":\"user_denied\""));
        assert!(json.contains("\"reason\":\"too risky\""));
    }
}
