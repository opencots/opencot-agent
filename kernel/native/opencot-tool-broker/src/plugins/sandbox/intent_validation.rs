// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Output schema validation for plugin intent invocations.
//!
//! Task 8 closes the loop on [`super::runner::SandboxRunner::invoke_intent`]:
//! once the runner returns an [`opencot_protocol::IntentResult`], the host
//! wrapper calls `validate_intent_output` to confirm the plugin's `output`
//! matches the declared `outputSchema` before it leaves the IPC boundary.
//!
//! The same `jsonschema 0.29` engine backs [`crate::schema::validate`] for
//! tool inputs — we reuse the same `Validator::new` API and the same
//! permissive-fallback semantics (a malformed descriptor schema is treated
//! as "no validation" rather than a hard error, so the broker never panics
//! on a third-party manifest bug).

use crate::error::ToolError;
use opencot_protocol::intents::{IntentDescriptor, IntentResult};
use serde_json::Value;

/// Validate `result.output` against `descriptor.output_schema`.
///
/// * `descriptor.output_schema` empty/null/non-object → accept anything
///   (matches the broker's input-validation rule and the VS Code tool
///   framework convention where missing schemas opt out of structural
///   validation).
/// * `descriptor.output_schema` is a valid object → compile and check.
///   Mismatch → [`ToolError::InvalidArguments`] with the JSON-pointer
///   style error message; the host maps this to `INTENT_SCHEMA_VIOLATION`
///   on the wire side.
/// * `descriptor.output_schema` fails to compile → accept anything
///   (permissive fallback so a manifest bug never wedges the dispatch
///   pipeline).
pub fn validate_intent_output(
    descriptor: &IntentDescriptor,
    result: &IntentResult,
) -> Result<(), ToolError> {
    if !should_validate(&descriptor.output_schema) {
        return Ok(());
    }
    let validator = match jsonschema::Validator::new(&descriptor.output_schema) {
        Ok(validator) => validator,
        Err(error) => {
            eprintln!(
                "opencot.tool_broker.intent_validation: schema failed to compile for \
                 intent `{}`: {error}; accepting output as-is",
                descriptor.intent_id.as_str()
            );
            return Ok(());
        }
    };
    let errors: Vec<String> = validator
        .iter_errors(&result.output)
        .map(|error| error.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ToolError::InvalidArguments(format!(
            "intent `{}` output violates outputSchema: {}",
            descriptor.intent_id.as_str(),
            errors.join("; ")
        )))
    }
}

fn should_validate(schema: &Value) -> bool {
    schema.is_object()
        && !schema
            .as_object()
            .unwrap_or(&serde_json::Map::new())
            .is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::{
        intents::IntentDescriptor, IntentId, PluginGeneration, PluginId, RunId,
    };
    use serde_json::json;

    fn descriptor_with_output_schema(schema: Value) -> IntentDescriptor {
        let mut descriptor = IntentDescriptor::default();
        descriptor.intent_id = IntentId::from("test.jest");
        descriptor.owner_plugin = PluginId::from("opencot-plugin-intent-test");
        descriptor.generation = PluginGeneration::new(1);
        descriptor.display_name = "Jest".into();
        descriptor.description = "Round-trip echo".into();
        descriptor.output_schema = schema;
        descriptor
    }

    fn result_with_output(output: Value) -> IntentResult {
        IntentResult {
            intent_id: IntentId::from("test.jest"),
            run_id: RunId::from("run-1"),
            output,
            contribution: None,
        }
    }

    #[test]
    fn accepts_output_matching_required_field_schema() {
        let descriptor =
            descriptor_with_output_schema(json!({"type": "object", "required": ["ok"]}));
        let result = result_with_output(json!({"ok": 1}));
        validate_intent_output(&descriptor, &result).expect("matching output must pass");
    }

    #[test]
    fn rejects_output_missing_required_field() {
        let descriptor =
            descriptor_with_output_schema(json!({"type": "object", "required": ["ok"]}));
        let result = result_with_output(json!({}));
        let err = validate_intent_output(&descriptor, &result).unwrap_err();
        match err {
            ToolError::InvalidArguments(message) => {
                assert!(
                    message.contains("ok"),
                    "error must name the missing field, got: {message}"
                );
                assert!(
                    message.contains("outputSchema"),
                    "error must reference the schema being violated, got: {message}"
                );
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_object_descriptor_output_schema() {
        // Per protocol contract `outputSchema` must be a JSON object,
        // but `validate_intent_output` is defensive: anything that is
        // not an object → opt out of validation (permissive).
        for schema in [json!(null), json!("not-an-object"), json!([])] {
            let descriptor = descriptor_with_output_schema(schema);
            let result = result_with_output(json!({"anything": "goes"}));
            validate_intent_output(&descriptor, &result)
                .expect("non-object schemas must opt out of validation");
        }
    }

    #[test]
    fn empty_descriptor_output_schema_accepts_anything() {
        let descriptor = descriptor_with_output_schema(json!({}));
        let result = result_with_output(json!({"anything": "goes"}));
        validate_intent_output(&descriptor, &result).expect("empty schema opts out");
    }

    #[test]
    fn descriptor_with_unparseable_schema_falls_back_to_permissive() {
        // `{"type": "not-a-real-type"}` is invalid JSON Schema — the
        // validator must NOT panic, just skip validation.
        let descriptor = descriptor_with_output_schema(json!({"type": "not-a-real-type"}));
        let result = result_with_output(json!({"any": "thing"}));
        validate_intent_output(&descriptor, &result)
            .expect("unparseable schema falls back to permissive");
    }

    #[test]
    fn rejects_output_of_wrong_type() {
        let descriptor =
            descriptor_with_output_schema(json!({"type": "object", "required": ["ok"]}));
        let result = result_with_output(json!({"ok": "string-not-int"}));
        // The above still passes (`required` only checks presence).
        // Use a stricter schema for the actual type assertion.
        let descriptor = descriptor_with_output_schema(
            json!({"type": "object", "properties": {"ok": {"type": "integer"}}}),
        );
        let result = result_with_output(json!({"ok": "not-an-integer"}));
        let err = validate_intent_output(&descriptor, &result).unwrap_err();
        match err {
            ToolError::InvalidArguments(message) => {
                assert!(
                    message.contains("ok") || message.contains("integer"),
                    "type mismatch error must point to the field, got: {message}"
                );
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }
}
