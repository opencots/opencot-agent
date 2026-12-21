// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{registry::RegistrySnapshot, ProtocolError, ProtocolResult};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Hash registry content, excluding capture time and the prior hash. Descriptor
/// arrays retain their semantic order; only registry collections are sorted.
pub fn snapshot_hash(snapshot: &RegistrySnapshot) -> ProtocolResult<String> {
    let mut canonical = snapshot.clone();
    sort_collections(&mut canonical);
    let mut content = serde_json::to_value(canonical)
        .map_err(|_| ProtocolError::internal("registry serialization failed"))?;
    let object = content
        .as_object_mut()
        .expect("snapshot serializes as object");
    object.remove("captureTimeMs");
    object.remove("hash");
    sort_object_keys(&mut content);
    let bytes = serde_json::to_vec(&content)
        .map_err(|_| ProtocolError::internal("registry serialization failed"))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn sort_collections(snapshot: &mut RegistrySnapshot) {
    snapshot
        .intents
        .sort_by(|a, b| a.intent_id.cmp(&b.intent_id));
    snapshot.tools.sort_by(|a, b| a.name.cmp(&b.name));
    snapshot
        .endpoints
        .sort_by(|a, b| a.endpoint_id.cmp(&b.endpoint_id));
    snapshot.hooks.sort_by(|a, b| a.hook_id.cmp(&b.hook_id));
}

fn sort_object_keys(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.sort_keys();
            for value in object.values_mut() {
                sort_object_keys(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                sort_object_keys(value);
            }
        }
        _ => {}
    }
}
