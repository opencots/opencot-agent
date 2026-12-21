// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::error::ToolError;
use jsonschema::Validator;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Per-tool schema validator with a process-wide cache. The cache key is
/// the raw schema JSON; identical schemas (e.g. several tools sharing the
/// same `{"type":"object"}` body) compile once and are reused.
#[derive(Default, Clone)]
pub struct SchemaValidator {
    cache: Arc<RwLock<HashMap<String, Arc<Validator>>>>,
}

/// Aggregated validation failures for a single invocation. Carries the
/// full set so the host can show every problem at once instead of
/// surfacing them one-at-a-time.
#[derive(Debug, Clone)]
pub struct ValidationFailure {
    pub errors: Vec<String>,
}

impl ValidationFailure {
    pub fn into_error(self, tool: impl Into<String>) -> ToolError {
        ToolError::SchemaRejected {
            tool: tool.into(),
            errors: self.errors.join("; "),
        }
    }
}

impl SchemaValidator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Compile `schema` (cached on first use) and validate `instance`
    /// against it. Returns `Ok(())` when the instance matches the schema
    /// or when no schema has been registered for the tool yet.
    pub fn validate(&self, schema: &Value, instance: &Value) -> Result<(), ValidationFailure> {
        // Empty / null / non-object schemas mean "accept anything"; this
        // matches VS Code's behaviour where missing schemas opt the tool
        // out of structural validation.
        if !schema.is_object() || schema.as_object().is_none_or(|o| o.is_empty()) {
            return Ok(());
        }
        let compiled = self.compile(schema);
        let errors: Vec<_> = compiled
            .iter_errors(instance)
            .map(|error| error.to_string())
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ValidationFailure { errors })
        }
    }

    fn compile(&self, schema: &Value) -> Arc<Validator> {
        let key = schema.to_string();
        if let Some(compiled) = self.cache.read().unwrap().get(&key) {
            return compiled.clone();
        }
        let mut cache = self.cache.write().unwrap();
        if let Some(compiled) = cache.get(&key) {
            return compiled.clone();
        }
        // `Validator::new` returns `Result<Validator, Error>` in
        // jsonschema 0.29. A malformed schema is treated as a
        // permissive validator so the broker never panics.
        let compiled = Validator::new(schema).unwrap_or_else(|_| {
            Validator::new(&Value::Object(Default::default()))
                .expect("empty schema always compiles")
        });
        let compiled = Arc::new(compiled);
        cache.insert(key, compiled.clone());
        compiled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_schema_accepts_anything() {
        let v = SchemaValidator::new();
        for schema in [json!({}), json!(null), json!("not-an-object")] {
            v.validate(&schema, &json!({"any": "thing"})).unwrap();
        }
    }

    #[test]
    fn missing_required_field_is_reported() {
        let v = SchemaValidator::new();
        let schema = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
            "additionalProperties": false,
        });
        let err = v.validate(&schema, &json!({})).unwrap_err();
        assert!(!err.errors.is_empty());
        assert!(err.errors[0].contains("path"));
    }

    #[test]
    fn additional_properties_is_rejected() {
        let v = SchemaValidator::new();
        let schema = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "additionalProperties": false,
        });
        let err = v
            .validate(&schema, &json!({"path": "x", "evil": 1}))
            .unwrap_err();
        assert!(err.errors.iter().any(|e| e.contains("evil")));
    }

    #[test]
    fn compile_is_cached() {
        let v = SchemaValidator::new();
        let schema = json!({"type": "object"});
        let a = v.compile(&schema);
        let b = v.compile(&schema);
        assert!(Arc::ptr_eq(&a, &b));
    }
}
