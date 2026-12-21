// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Minimal `{{ inputs.x }}` template renderer used by every intent.
//!
//! The renderer is deliberately tiny — only `{{inputs.<path>}}` and
//! `{{input}}` placeholders are supported. Anything else is left alone.
//! Skill bodies and intent prompts must not embed arbitrary Jinja /
//! Liquid — this prevents prompt injection via template features.

use crate::intent::expert::IntentError;
use serde_json::Value;

/// Render `template` against the JSON `inputs` value. Returns the input
/// unchanged when it contains no recognised placeholder.
pub fn render_template(template: &str, inputs: &Value) -> Result<String, IntentError> {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"{{input}}") {
            // Slash-command shorthand — replaced with the entire inputs
            // serialised as compact JSON.
            out.push_str(&compact(inputs));
            i += "{{input}}".len();
            continue;
        }
        if bytes[i..].starts_with(b"{{inputs.") {
            // Find the closing `}}`.
            let close = template[i + 2..]
                .find("}}")
                .ok_or_else(|| IntentError::Template(format!("unterminated placeholder at byte {i}")))?;
            let path = &template[i + "{{inputs.".len()..i + 2 + close];
            // Trim whitespace inside the placeholder.
            let path = path.trim();
            let resolved = match lookup_path(inputs, path) {
                Some(value) => value.clone(),
                None => Value::Null,
            };
            out.push_str(&stringify(&resolved));
            i += 2 + close + 2;
            continue;
        }
        // Push the next char (UTF-8 safe because we slice at char boundaries).
        let ch_end = template[i..]
            .char_indices()
            .nth(1)
            .map(|(n, _)| i + n)
            .unwrap_or(template.len());
        out.push_str(&template[i..ch_end]);
        i = ch_end;
    }
    Ok(out)
}

/// Same as [`render_template`] but consumes the template string.
pub fn render_template_owned(template: String, inputs: &Value) -> Result<String, IntentError> {
    render_template(&template, inputs)
}

fn lookup_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in path.split('.') {
        match current {
            Value::Object(map) => {
                current = map.get(segment)?;
            }
            Value::Array(arr) => {
                let idx: usize = segment.parse().ok()?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn stringify(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_inputs_path() {
        let out = render_template("hello {{inputs.name}}", &json!({"name": "world"})).unwrap();
        assert_eq!(out, "hello world");
    }

    #[test]
    fn renders_nested_path() {
        let out = render_template(
            "host={{inputs.user.host}}",
            &json!({"user": {"host": "127.0.0.1"}}),
        )
        .unwrap();
        assert_eq!(out, "host=127.0.0.1");
    }

    #[test]
    fn missing_path_becomes_empty_string() {
        let out = render_template("a={{inputs.x}}b", &json!({})).unwrap();
        assert_eq!(out, "a=b");
    }

    #[test]
    fn renders_input_shorthand_as_compact_json() {
        let out = render_template(
            "data: {{input}}",
            &json!({"query": "TODO", "max": 10}),
        )
        .unwrap();
        // The compact form keeps whatever order serde_json picked;
        // assert shape, not insertion order.
        assert!(out.starts_with("data: "));
        let body = &out["data: ".len()..];
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["query"], "TODO");
        assert_eq!(parsed["max"], 10);
    }

    #[test]
    fn leaves_unrelated_text_alone() {
        let out = render_template(
            "{% if foo %}bar{% endif %}",
            &json!({"foo": true}),
        )
        .unwrap();
        assert_eq!(out, "{% if foo %}bar{% endif %}");
    }

    #[test]
    fn unterminated_placeholder_errors() {
        let err = render_template("hello {{inputs.x", &json!({})).unwrap_err();
        assert!(matches!(err, IntentError::Template(_)));
    }
}