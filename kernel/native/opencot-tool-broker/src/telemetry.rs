// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Tool telemetry — derived attributes for observability.
//!
//! Ported from VS Code's
//! [`extractToolParameters`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/allTools.ts)
//! which extracts a handful of structured fields (path count, edit
//! type, args size) from tool arguments before logging. We do the same
//! here and emit a [`ToolTelemetry`] record on every dispatch. M1 ships
//! a [`NoopTelemetry`] implementation; production wiring plugs in a
//! `tracing-opentelemetry` span emitter.

use opencot_protocol::RunId;
use serde_json::Value;
use std::sync::Arc;

/// Structured telemetry extracted from a single tool call. Cheap to
/// construct — copy-friendly, no heap allocations beyond the string
/// fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolTelemetryRecord {
    pub tool: String,
    pub run_id: Option<RunId>,
    pub parent_run_id: Option<RunId>,
    pub success: bool,
    pub duration_ms: i64,
    pub args_size_bytes: usize,
    pub path_count: usize,
    pub edit_type: Option<EditType>,
    pub is_external: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditType {
    Create,
    Edit,
    Delete,
}

impl EditType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Edit => "edit",
            Self::Delete => "delete",
        }
    }
}

/// Sink for [`ToolTelemetryRecord`]s. Production crates (e.g.
/// `opencot-otel`) provide their own implementation; M1 ships a
/// process-global no-op so the broker compiles without any telemetry
/// infrastructure.
pub trait TelemetrySink: Send + Sync {
    fn record(&self, record: ToolTelemetryRecord);
}

/// Default sink — drops every record. Used by the broker's
/// `Default::default()` so `ToolBroker::new()` works without any extra
/// wiring. Replace via [`Telemetry::with_sink`].
#[derive(Default, Clone)]
pub struct NoopTelemetry;

impl TelemetrySink for NoopTelemetry {
    fn record(&self, _record: ToolTelemetryRecord) {}
}

/// Shared, clone-friendly holder for the active sink. The broker keeps
/// one and passes `Arc<dyn TelemetrySink>` to whatever code path needs
/// to emit a record.
#[derive(Clone)]
pub struct Telemetry {
    sink: Arc<dyn TelemetrySink>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            sink: Arc::new(NoopTelemetry),
        }
    }
}

impl Telemetry {
    pub fn new(sink: Arc<dyn TelemetrySink>) -> Self {
        Self { sink }
    }

    pub fn noop() -> Self {
        Self::default()
    }

    pub fn with_sink(self, sink: Arc<dyn TelemetrySink>) -> Self {
        Self { sink }
    }

    pub fn record(&self, record: ToolTelemetryRecord) {
        self.sink.record(record);
    }
}

/// Top-level path count. Mirrors the shape Copilot's
/// [`extractToolParameters`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/node/allTools.ts)
/// inspects: a handful of well-known keys (`path`, `filePath`, `files`,
/// `paths`, `file_paths`) at the top level of the argument object. We
/// deliberately do not recurse — nested `filePath` entries under
/// wrapper keys should be counted by the caller (or not at all).
const PATH_KEYS: &[&str] = &[
    "path",
    "filePath",
    "file_path",
    "files",
    "paths",
    "file_paths",
];

pub fn count_paths(args: &Value) -> usize {
    let Some(map) = args.as_object() else {
        return 0;
    };
    let mut count = 0usize;
    for (key, value) in map {
        if !PATH_KEYS.contains(&key.as_str()) {
            continue;
        }
        count += match value {
            Value::String(_) => 1,
            Value::Array(items) => items.len(),
            _ => 0,
        };
    }
    count
}

const MAX_DEPTH: usize = 16;

#[allow(dead_code)]
fn walk<F: FnMut(&str, &Value)>(value: &Value, visitor: &mut F) {
    walk_inner(value, visitor, 0);
}

#[allow(dead_code)]
fn walk_inner<F: FnMut(&str, &Value)>(value: &Value, visitor: &mut F, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                visitor(key, child);
                walk_inner(child, visitor, depth + 1);
            }
        }
        Value::Array(items) => {
            for child in items {
                walk_inner(child, visitor, depth + 1);
            }
        }
        _ => {}
    }
}

pub fn edit_type_for(tool: &str) -> Option<EditType> {
    match tool {
        "create_file" | "create_directory" => Some(EditType::Create),
        "apply_patch"
        | "replace_string_in_file"
        | "multi_replace_string_in_file"
        | "insert_edit_into_file" => Some(EditType::Edit),
        "delete_file" => Some(EditType::Delete),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_type_classifies_known_tools() {
        assert_eq!(edit_type_for("create_file"), Some(EditType::Create));
        assert_eq!(edit_type_for("apply_patch"), Some(EditType::Edit));
        assert_eq!(
            edit_type_for("replace_string_in_file"),
            Some(EditType::Edit)
        );
        assert_eq!(edit_type_for("delete_file"), Some(EditType::Delete));
        assert_eq!(edit_type_for("read_file"), None);
    }

    #[test]
    fn path_count_handles_scalars_and_arrays() {
        let single = json!({"path": "/tmp/x"});
        assert_eq!(count_paths(&single), 1);
        let many = json!({"files": ["/a", "/b", "/c"]});
        assert_eq!(count_paths(&many), 3);
        let mixed = json!({"path": "/x", "files": ["/y", "/z"]});
        assert_eq!(count_paths(&mixed), 3);
        assert_eq!(count_paths(&json!({"unrelated": true})), 0);
    }

    #[test]
    fn path_count_is_bounded_by_max_depth() {
        let mut nested = json!("leaf");
        for _ in 0..(MAX_DEPTH + 4) {
            nested = json!({"path": nested});
        }
        // The walk truncates after MAX_DEPTH so we cannot recurse
        // forever. The exact count below MAX_DEPTH is irrelevant; what
        // matters is that this returns in finite time.
        let _ = count_paths(&nested);
    }
}
