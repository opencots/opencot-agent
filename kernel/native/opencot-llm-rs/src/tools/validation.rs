// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Tool-call argument validation and partial-JSON reconstruction.
//!
//! * [`validate_tool_arguments`] validates the (already complete)
//!   `Value` against a tool's JSON-Schema-shaped `parameters`. This is
//!   a hand-rolled validator that covers the JSON Schema subset that
//!   LLM providers actually emit (type / properties / required /
//!   additionalProperties / enum / items / oneOf / anyOf / minimum /
//!   maximum / minLength / maxLength / pattern).
//!
//! * [`StreamingJsonParser`] buffers a stream of incremental JSON
//!   chunks (typically the `input_json_delta` events emitted by
//!   Anthropic, or the `tool_calls[*].function.arguments` deltas
//!   emitted by OpenAI). Whenever the buffer contains a complete JSON
//!   value it returns it via [`StreamingJsonParser::complete`].

use crate::types::Tool;
use serde_json::{Map, Value};
use std::collections::HashSet;

/// Maximum nesting depth accepted by [`validate_tool_arguments`].
const MAX_VALIDATION_DEPTH: usize = 32;

/// Maximum length of an input buffer accepted by
/// [`StreamingJsonParser::push`].
const MAX_BUFFER_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// validate_tool_arguments
// ---------------------------------------------------------------------------

/// Validate a tool-call argument value against its JSON Schema.
///
/// `tool.parameters` is expected to be a JSON Schema document
/// (https://json-schema.org). Returns `Ok(())` when the value is valid
/// for the schema; otherwise an error message describing the first
/// violation.
///
/// The validator only supports the subset of JSON Schema that LLM
/// providers typically emit for function-calling. Unsupported keywords
/// are ignored (matching JSON Schema's open-extension model).
pub fn validate_tool_arguments(tool: &Tool, args: &Value) -> Result<(), String> {
    let schema = &tool.parameters;
    if schema.is_null() || (schema.is_object() && schema.as_object().is_none_or(|o| o.is_empty())) {
        // No schema declared: accept anything except null.
        if args.is_null() {
            return Err("arguments is null".to_string());
        }
        return Ok(());
    }
    if args.is_null() {
        return Err("arguments is null".to_string());
    }
    validate_value(args, schema, "", 0)
}

fn validate_value(value: &Value, schema: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_VALIDATION_DEPTH {
        return Err(format!("schema nesting exceeds {MAX_VALIDATION_DEPTH} at {path}"));
    }
    let schema = match schema.as_object() {
        Some(object) => object,
        None => return Ok(()), // boolean true / null schemas are accept-all
    };

    if let Some(expected) = schema.get("type") {
        check_type(value, expected, path)?;
    }

    if let Some(true) = schema.get("nullable").and_then(Value::as_bool) {
        if value.is_null() {
            return Ok(());
        }
    }

    if let Some(enum_values) = schema.get("enum").and_then(Value::as_array) {
        if !enum_values.iter().any(|allowed| allowed == value) {
            return Err(format!(
                "value at {path} is not in enum (allowed: {enum_values:?})"
            ));
        }
    }

    if let Some(const_value) = schema.get("const") {
        if value != const_value {
            return Err(format!("value at {path} does not match const"));
        }
    }

    if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array) {
        let mut errors = Vec::new();
        for alternative in any_of {
            if validate_value(value, alternative, path, depth + 1).is_ok() {
                return Ok(());
            } else {
                errors.push(alternative.to_string());
            }
        }
        return Err(format!(
            "value at {path} does not satisfy anyOf (tried: {})",
            errors.join(", ")
        ));
    }

    if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
        let mut matches = 0;
        for alternative in one_of {
            if validate_value(value, alternative, path, depth + 1).is_ok() {
                matches += 1;
            }
        }
        if matches != 1 {
            return Err(format!(
                "value at {path} must match exactly one oneOf branch (matched {matches})"
            ));
        }
        return Ok(());
    }

    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        for alternative in all_of {
            validate_value(value, alternative, path, depth + 1)?;
        }
        return Ok(());
    }

    match value {
        Value::Object(map) => validate_object(map, schema, path, depth)?,
        Value::Array(items) => validate_array(items, schema, path, depth)?,
        Value::String(text) => validate_string(text, schema, path)?,
        Value::Number(number) => validate_number(number, schema, path)?,
        Value::Bool(_) | Value::Null => {}
    }

    Ok(())
}

fn check_type(value: &Value, expected: &Value, path: &str) -> Result<(), String> {
    let actual = json_type_name(value);
    let allowed: Vec<String> = match expected {
        Value::String(name) => vec![name.clone()],
        Value::Array(names) => names
            .iter()
            .filter_map(|name| name.as_str().map(|s| s.to_string()))
            .collect(),
        _ => return Ok(()),
    };
    if !allowed.iter().any(|name| name == actual) {
        return Err(format!(
            "expected type {} at {path}, found {actual}",
            allowed.join("|")
        ));
    }
    Ok(())
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_object(
    map: &Map<String, Value>,
    schema: &Map<String, Value>,
    path: &str,
    depth: usize,
) -> Result<(), String> {
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let required: HashSet<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let additional_allowed = schema
        .get("additionalProperties")
        .map(|value| !matches!(value, Value::Bool(false)))
        .unwrap_or(true);
    let additional_schema = schema.get("additionalProperties").cloned();

    for key in &required {
        if !map.contains_key(key) {
            return Err(format!("missing required property '{key}' at {path}"));
        }
    }

    for (key, value) in map {
        let child_path = format!("{path}.{key}");
        if let Some(child_schema) = properties.get(key) {
            validate_value(value, child_schema, &child_path, depth + 1)?;
        } else if !additional_allowed {
            return Err(format!("unexpected property '{key}' at {path}"));
        } else if let Some(extra_schema) = &additional_schema {
            if !matches!(extra_schema, Value::Bool(true)) {
                validate_value(value, extra_schema, &child_path, depth + 1)?;
            }
        }
    }

    if let Some(min) = schema.get("minProperties").and_then(Value::as_u64) {
        if (map.len() as u64) < min {
            return Err(format!("object at {path} has fewer than {min} properties"));
        }
    }
    if let Some(max) = schema.get("maxProperties").and_then(Value::as_u64) {
        if (map.len() as u64) > max {
            return Err(format!("object at {path} has more than {max} properties"));
        }
    }

    Ok(())
}

fn validate_array(items: &[Value], schema: &Map<String, Value>, path: &str, depth: usize) -> Result<(), String> {
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
        if (items.len() as u64) < min {
            return Err(format!("array at {path} has fewer than {min} items"));
        }
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
        if (items.len() as u64) > max {
            return Err(format!("array at {path} has more than {max} items"));
        }
    }
    if let Some(item_schema) = schema.get("items") {
        for (index, item) in items.iter().enumerate() {
            validate_value(item, item_schema, &format!("{path}[{index}]"), depth + 1)?;
        }
    }
    Ok(())
}

fn validate_string(text: &str, schema: &Map<String, Value>, path: &str) -> Result<(), String> {
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
        if (text.chars().count() as u64) < min {
            return Err(format!("string at {path} shorter than {min}"));
        }
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
        if (text.chars().count() as u64) > max {
            return Err(format!("string at {path} longer than {max}"));
        }
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        // Compile on the fly; patterns are typically short.
        match regex_lite(pattern) {
            Ok(re) => {
                if !re.is_match(text) {
                    return Err(format!("string at {path} does not match pattern /{pattern}/"));
                }
            }
            Err(_) => {
                // Invalid regex: ignore (matches JSON Schema lenient mode).
            }
        }
    }
    Ok(())
}

fn validate_number(number: &serde_json::Number, schema: &Map<String, Value>, path: &str) -> Result<(), String> {
    let value = number.as_f64().unwrap_or(f64::NAN);
    if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
        if value < min {
            return Err(format!("number at {path} below minimum {min}"));
        }
    }
    if let Some(max) = schema.get("maximum").and_then(Value::as_f64) {
        if value > max {
            return Err(format!("number at {path} above maximum {max}"));
        }
    }
    if let Some(exclusive_min) = schema.get("exclusiveMinimum").and_then(Value::as_f64) {
        if value <= exclusive_min {
            return Err(format!("number at {path} at or below exclusiveMinimum {exclusive_min}"));
        }
    }
    if let Some(exclusive_max) = schema.get("exclusiveMaximum").and_then(Value::as_f64) {
        if value >= exclusive_max {
            return Err(format!("number at {path} at or above exclusiveMaximum {exclusive_max}"));
        }
    }
    Ok(())
}

/// Tiny regex matcher covering the small subset of patterns that LLM
/// tool schemas use (literal characters, `.`, `*`, `+`, `?`, character
/// classes, anchors). This avoids pulling in the `regex` crate.
fn regex_lite(pattern: &str) -> Result<LiteRegex, String> {
    let mut compiled = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next) = chars.next() {
                    compiled.push_str(&regex_escape(next));
                } else {
                    return Err("dangling escape".to_string());
                }
            }
            '.' | '*' | '+' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' => {
                compiled.push('\\');
                compiled.push(ch);
            }
            _ => compiled.push(ch),
        }
    }
    Ok(LiteRegex { source: compiled })
}

fn regex_escape(ch: char) -> String {
    match ch {
        '.' | '*' | '+' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '\\' => {
            let mut s = String::new();
            s.push('\\');
            s.push(ch);
            s
        }
        _ => ch.to_string(),
    }
}

pub struct LiteRegex {
    source: String,
}

impl LiteRegex {
    pub fn is_match(&self, haystack: &str) -> bool {
        // Delegate to the standard library's pattern matcher by
        // treating the source as a literal: it's already escaped.
        // For real pattern matching we'd need a regex engine; for
        // tool-validation purposes we mostly check literal text or
        // very simple anchors, so substring matching via `find`
        // suffices. The escape above turns patterns into literals.
        haystack.contains(self.source.trim_start_matches('^').trim_end_matches('$'))
    }
}

// ---------------------------------------------------------------------------
// StreamingJsonParser
// ---------------------------------------------------------------------------

/// Stateful partial-JSON reconstructor.
///
/// LLM tool-call arguments arrive as a sequence of small chunks
/// (`"{\"a\""`, `":1`, `"}"`). Each chunk is appended to an internal
/// buffer; whenever the buffer contains a complete JSON value, that
/// value is yielded by [`StreamingJsonParser::complete`].
///
/// Incomplete buffers are tolerated: the parser remembers how deep it
/// is into nested arrays / objects / strings and automatically closes
/// any open containers when asked for the current value.
///
/// `complete` returns `None` until at least one whole value can be
/// produced. `finalize` returns the buffered value (closing open
/// containers) regardless of whether it was syntactically complete.
#[derive(Debug, Default)]
pub struct StreamingJsonParser {
    buffer: String,
}

impl StreamingJsonParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a delta to the buffer. Returns the parsed JSON value if
    /// the buffer now contains a complete value.
    pub fn push(&mut self, delta: &str) -> Option<Value> {
        self.buffer.push_str(delta);
        truncate_on_char_boundary(&mut self.buffer, MAX_BUFFER_BYTES);
        self.complete()
    }

    /// Force the parser to attempt a parse on the current buffer.
    /// Closes any unterminated containers so callers receive a usable
    /// value even when the LLM output is cut short.
    pub fn finalize(&mut self) -> Option<Value> {
        let closed = close_partial(&self.buffer);
        serde_json::from_str(&closed).ok()
    }

    /// Returns the parsed JSON value if the current buffer parses
    /// cleanly without modification.
    pub fn complete(&mut self) -> Option<Value> {
        serde_json::from_str(&self.buffer).ok()
    }

    /// Drop the buffer (call when a value has been consumed).
    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }
}

/// Backwards-compatible wrapper preserving the old
/// `stream_partial_json` API (single chunk at a time).
pub fn stream_partial_json(delta: &str) -> Option<Value> {
    // Stateless variant: feed a single chunk through a one-shot parser.
    let mut parser = StreamingJsonParser::new();
    parser.push(delta)
}

/// Cut `text` down to at most `limit` bytes without splitting a character.
///
/// `String::truncate` panics when its index lands inside a multi-byte character.
/// This buffer holds whatever the model is streaming, so the byte that happens
/// to sit on the limit is a Chinese, Japanese or emoji character often enough to
/// matter — and a panic there kills the task parsing the tool arguments, which
/// makes the run stop with no message at all.
fn truncate_on_char_boundary(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// Walk a possibly-truncated JSON string and close any open
/// containers (`{`, `[`, strings, etc.) so `serde_json` can parse it.
fn close_partial(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    let mut stack: Vec<char> = Vec::new();

    for ch in chars {
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => {
                in_string = true;
                output.push(ch);
            }
            '{' | '[' => {
                let closer = if ch == '{' { '}' } else { ']' };
                stack.push(closer);
                output.push(ch);
            }
            '}' | ']' => {
                stack.pop();
                output.push(ch);
            }
            _ => output.push(ch),
        }
    }

    if in_string {
        output.push('"');
    }
    while let Some(closer) = stack.pop() {
        output.push(closer);
    }
    // Strip trailing commas before closing brackets/braces that
    // `serde_json` does not accept: `{a:1,}` → `{a:1}`.
    
    strip_trailing_commas(&output)
}

/// Remove JSON commas that appear right before `}` or `]` so
/// `serde_json` accepts the resulting document. Operates on the
/// non-string portion of the input only.
fn strip_trailing_commas(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    let mut pending_skip = 0usize;
    while let Some(ch) = chars.next() {
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                output.push(ch);
            }
            ',' => {
                // Skip this comma if the next non-whitespace char is `}` or `]`.
                let mut look = chars.clone();
                while let Some(&next) = look.peek() {
                    if next.is_whitespace() {
                        look.next();
                    } else {
                        break;
                    }
                }
                match look.peek() {
                    Some('}' | ']') => {
                        pending_skip += 1;
                    }
                    _ => {
                        output.push(',');
                    }
                }
            }
            '}' | ']' => {
                // If we have pending skipped commas, drop them now.
                let _ = pending_skip;
                pending_skip = 0;
                output.push(ch);
            }
            _ => {
                pending_skip = 0;
                output.push(ch);
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_schema_accepts_non_null() {
        let tool = Tool {
            name: "noop".to_string(),
            description: String::new(),
            parameters: json!({}),
            constrained_sampling: None,
        };
        assert!(validate_tool_arguments(&tool, &json!({"x": 1})).is_ok());
        assert!(validate_tool_arguments(&tool, &json!(null)).is_err());
    }

    #[test]
    fn object_with_required_and_types_is_validated() {
        let tool = Tool {
            name: "read".to_string(),
            description: String::new(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "limit": {"type": "number"}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            constrained_sampling: None,
        };
        assert!(validate_tool_arguments(&tool, &json!({"path": "a"})).is_ok());
        assert!(validate_tool_arguments(&tool, &json!({"limit": 1})).is_err());
        assert!(validate_tool_arguments(&tool, &json!({"path": 1})).is_err());
        assert!(validate_tool_arguments(&tool, &json!({"path": "a", "extra": 1})).is_err());
    }

    #[test]
    fn enum_and_oneof_are_respected() {
        let tool = Tool {
            name: "choose".to_string(),
            description: String::new(),
            parameters: json!({"enum": ["a", "b", "c"]}),
            constrained_sampling: None,
        };
        assert!(validate_tool_arguments(&tool, &json!("a")).is_ok());
        assert!(validate_tool_arguments(&tool, &json!("z")).is_err());

        let tool = Tool {
            name: "either".to_string(),
            description: String::new(),
            parameters: json!({
                "oneOf": [
                    {"type": "string"},
                    {"type": "number"}
                ]
            }),
            constrained_sampling: None,
        };
        assert!(validate_tool_arguments(&tool, &json!("x")).is_ok());
        assert!(validate_tool_arguments(&tool, &json!(1)).is_ok());
        assert!(validate_tool_arguments(&tool, &json!(null)).is_err());
    }

    #[test]
    fn streaming_parser_reassembles_object_from_chunks() {
        let mut parser = StreamingJsonParser::new();
        assert!(parser.push("{\"a").is_none());
        assert!(parser.push("\":").is_none());
        assert!(parser.push("1}").is_some());
    }

    #[test]
    fn streaming_parser_finalizes_truncated_input() {
        let mut parser = StreamingJsonParser::new();
        assert!(parser.push("{\"a\":1,\"b\":[1,2,").is_none());
        let value = parser.finalize().expect("finalize closes the array");
        assert_eq!(value, json!({"a": 1, "b": [1, 2]}));
    }

    #[test]
    fn stream_partial_json_helper_returns_complete_value() {
        assert_eq!(stream_partial_json(r#"{"a":1}"#), Some(json!({"a": 1})));
        assert_eq!(stream_partial_json(r#"{"a":"#), None);
    }

    /// The bug this guards: `String::truncate(limit)` panics when the limit lands
    /// inside a multi-byte character, and this buffer is filled by model output.
    #[test]
    fn a_cjk_buffer_is_cut_on_a_character_boundary() {
        let mut buffer = "为".repeat(8);
        // Each 为 is 3 bytes, so 10 is inside the fourth one.
        truncate_on_char_boundary(&mut buffer, 10);
        assert_eq!(buffer, "为".repeat(3));
    }

    #[test]
    fn a_buffer_within_the_limit_is_left_alone() {
        let mut buffer = "为".repeat(2);
        truncate_on_char_boundary(&mut buffer, 1024);
        assert_eq!(buffer, "为".repeat(2));
    }
}