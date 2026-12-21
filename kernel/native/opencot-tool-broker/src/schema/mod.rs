// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! JSON Schema validation + prototype-pollution defence.
//!
//! Ported from VS Code's [`toolsService.ts:137-203`](../../../vscode-1.138.0/extensions/copilot/src/extension/tools/common/toolsService.ts)
//! which validates tool arguments against the registered `inputSchema`
//! before dispatch. We:
//!
//! 1. Compile each tool's `input_schema` once and cache it (the same
//!    schema is invoked many times).
//! 2. Reject prototype-pollution keys (`__proto__`, `constructor`,
//!    `prototype`) before validation — these are not technically
//!    reachable through `serde_json::Value`, but tool implementations
//!    that pass the value across a `v8` boundary or
//!    `serde_json::from_value::<HashMap<String, _>>()` to native code
//!    must be guarded against injection.
//! 3. Cap array indices at 1000 to bound the work `jsonschema` does on
//!    pathological inputs (matches the Copilot ceiling).

pub mod safe_unflatten;
pub mod validate;

pub use safe_unflatten::{safe_unflatten, SafeUnflattenError, MAX_ARRAY_INDEX, UNSAFE_KEYS};
pub use validate::{SchemaValidator, ValidationFailure};
