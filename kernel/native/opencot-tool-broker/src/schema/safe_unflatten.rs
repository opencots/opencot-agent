// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `safe_unflatten` rebuilds a nested JSON value from a `HashMap<String,
//! Value>` whose keys may use dotted / bracket notation (e.g.
//! `"files[0].path"`). Ported from VS Code's
//! [`safeUnflatten`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/common/toolsService.ts)
//! — see `toolsService.ts:137-203` for the original. We keep the same
//! invariants:
//!
//! - Reject prototype-pollution keys (`__proto__`, `constructor`,
//!   `prototype`) at every nesting level.
//! - Cap numeric array indices at [`MAX_ARRAY_INDEX`] so pathological
//!   inputs (`"foo[1000000]"`) cannot exhaust memory.

use serde_json::{Map, Value};
use std::collections::HashMap;

/// Keys that must never appear at any nesting level. These are the
/// three vectors for prototype pollution in JS; the Rust side surfaces
/// the same names because tooling authors sometimes pattern-match them.
pub const UNSAFE_KEYS: &[&str] = &["__proto__", "constructor", "prototype"];

/// Maximum numeric index allowed inside `[]`. Matches the Copilot
/// ceiling. Beyond this the input is treated as malformed.
pub const MAX_ARRAY_INDEX: usize = 1000;

#[derive(Debug, thiserror::Error)]
pub enum SafeUnflattenError {
    #[error("unsafe key in path: {0}")]
    UnsafeKey(String),
    #[error("array index out of range: {index} (max {max})")]
    IndexOutOfRange { index: usize, max: usize },
    #[error("malformed path segment: {0}")]
    MalformedSegment(String),
    #[error("path collides with a non-object/non-array parent: {0}")]
    ParentCollision(String),
}

/// Inverse of `flatten`-style key encoding.
///
/// Accepted segment shapes:
/// - `name`         → object key
/// - `name[idx]`    → object key, then array index (numeric, ≤ 1000)
/// - `name.subname` → object key, then object key
/// - `name[0].sub`  → object key, then array index, then object key
pub fn safe_unflatten(flat: &HashMap<String, Value>) -> Result<Value, SafeUnflattenError> {
    let mut root = Value::Object(Map::new());
    for (raw_path, value) in flat {
        let segments = parse_path(raw_path)?;
        insert_at_path(&mut root, &segments, value.clone())?;
    }
    Ok(root)
}

fn parse_path(path: &str) -> Result<Vec<Segment>, SafeUnflattenError> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut current = String::new();
    let mut iter = path.chars().peekable();
    while let Some(ch) = iter.next() {
        match ch {
            '.' => {
                if !current.is_empty() {
                    segments.push(Segment::Key(current.clone()));
                    current.clear();
                }
            }
            '[' => {
                if !current.is_empty() {
                    segments.push(Segment::Key(current.clone()));
                    current.clear();
                }
                let mut digits = String::new();
                let mut closed = false;
                for c in iter.by_ref() {
                    if c == ']' {
                        closed = true;
                        break;
                    }
                    digits.push(c);
                }
                if !closed {
                    return Err(SafeUnflattenError::MalformedSegment(path.to_owned()));
                }
                let index: usize = digits
                    .parse()
                    .map_err(|_| SafeUnflattenError::MalformedSegment(path.to_owned()))?;
                if index > MAX_ARRAY_INDEX {
                    return Err(SafeUnflattenError::IndexOutOfRange {
                        index,
                        max: MAX_ARRAY_INDEX,
                    });
                }
                segments.push(Segment::Index(index));
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        segments.push(Segment::Key(current));
    }
    for segment in &segments {
        if let Segment::Key(key) = segment {
            if UNSAFE_KEYS.contains(&key.as_str()) {
                return Err(SafeUnflattenError::UnsafeKey(key.clone()));
            }
        }
    }
    if segments.is_empty() {
        return Err(SafeUnflattenError::MalformedSegment(path.to_owned()));
    }
    Ok(segments)
}

#[derive(Debug, Clone)]
enum Segment {
    Key(String),
    Index(usize),
}

fn insert_at_path(
    root: &mut Value,
    segments: &[Segment],
    value: Value,
) -> Result<(), SafeUnflattenError> {
    debug_assert!(!segments.is_empty());
    let last = segments.len() - 1;
    let mut cursor: &mut Value = root;
    for (i, segment) in segments.iter().enumerate() {
        let is_last = i == last;
        let next_segment = segments.get(i + 1);
        let needs_array_next = matches!(next_segment, Some(Segment::Index(_)));
        if is_last {
            match segment {
                Segment::Key(key) => {
                    let map = cursor
                        .as_object_mut()
                        .ok_or_else(|| SafeUnflattenError::ParentCollision(key.clone()))?;
                    map.insert(key.clone(), value);
                }
                Segment::Index(idx) => {
                    let array = cursor
                        .as_array_mut()
                        .ok_or_else(|| SafeUnflattenError::ParentCollision(format!("[{idx}]")))?;
                    while array.len() <= *idx {
                        // Last-segment pad: the leaf is a scalar write, so
                        // padding siblings as null matches JSON conventions
                        // without breaking the assignment below.
                        array.push(Value::Null);
                    }
                    array[*idx] = value;
                }
            }
            return Ok(());
        }
        match segment {
            Segment::Key(key) => {
                let map = cursor
                    .as_object_mut()
                    .ok_or_else(|| SafeUnflattenError::ParentCollision(key.clone()))?;
                let existing_type_ok = match map.get(key) {
                    Some(Value::Array(_)) => needs_array_next,
                    Some(Value::Object(_)) => !needs_array_next,
                    Some(_) => false,
                    None => true,
                };
                if !existing_type_ok {
                    return Err(SafeUnflattenError::ParentCollision(key.clone()));
                }
                if !map.contains_key(key) {
                    let placeholder = if needs_array_next {
                        Value::Array(Vec::new())
                    } else {
                        Value::Object(Map::new())
                    };
                    map.insert(key.clone(), placeholder);
                }
                cursor = map.get_mut(key).expect("just inserted");
            }
            Segment::Index(idx) => {
                let array = cursor
                    .as_array_mut()
                    .ok_or_else(|| SafeUnflattenError::ParentCollision(format!("[{idx}]")))?;
                while array.len() <= *idx {
                    array.push(Value::Object(Map::new()));
                }
                cursor = &mut array[*idx];
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn flat(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn nested_object_keys_are_rebuilt() {
        let input = flat(&[("a.b.c", json!("leaf"))]);
        let out = safe_unflatten(&input).unwrap();
        assert_eq!(out, json!({"a": {"b": {"c": "leaf"}}}));
    }

    #[test]
    fn array_indices_are_preserved() {
        let input = flat(&[("files[0].path", json!("a")), ("files[1].path", json!("b"))]);
        let out = safe_unflatten(&input).unwrap();
        assert_eq!(out, json!({"files": [{"path": "a"}, {"path": "b"}]}));
    }

    #[test]
    fn prototype_pollution_keys_are_rejected() {
        for key in UNSAFE_KEYS {
            let input = flat(&[(*key, json!("x"))]);
            assert!(matches!(
                safe_unflatten(&input),
                Err(SafeUnflattenError::UnsafeKey(_))
            ));
        }
        for key in UNSAFE_KEYS {
            let input = flat(&[(&format!("files[0].{key}"), json!("x"))]);
            assert!(matches!(
                safe_unflatten(&input),
                Err(SafeUnflattenError::UnsafeKey(_))
            ));
        }
    }

    #[test]
    fn out_of_range_index_is_rejected() {
        let input = flat(&[(&format!("files[{}]", MAX_ARRAY_INDEX + 1), json!("x"))]);
        assert!(matches!(
            safe_unflatten(&input),
            Err(SafeUnflattenError::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn mixed_object_and_array_segments() {
        let input = flat(&[
            ("files[0].content[1]", json!("deep")),
            ("files[1].content[0]", json!("also")),
        ]);
        let out = safe_unflatten(&input).unwrap();
        assert_eq!(
            out,
            json!({
                "files": [
                    {"content": [null, "deep"]},
                    {"content": ["also"]}
                ]
            })
        );
    }
}
