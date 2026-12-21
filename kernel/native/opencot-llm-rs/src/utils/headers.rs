// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use std::collections::BTreeMap;

pub fn normalize_headers(headers: &mut BTreeMap<String, String>) {
    let original = std::mem::take(headers);
    for (name, value) in original {
        headers.insert(name.to_ascii_lowercase(), value);
    }
}

pub fn merge_headers(
    base: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = base.clone();
    normalize_headers(&mut merged);
    let mut normalized_overrides = overrides.clone();
    normalize_headers(&mut normalized_overrides);
    merged.extend(normalized_overrides);
    merged
}
