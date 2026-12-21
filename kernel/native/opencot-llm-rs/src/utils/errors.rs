// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

pub fn truncate_error_body(body: &str, max_chars: usize) -> String {
    body.chars().take(max_chars).collect()
}

pub fn redact_secrets(input: &str) -> String {
    let mut output = input.to_string();
    for marker in [
        "authorization: bearer ",
        "authorization:",
        "api_key=",
        "api-key=",
        "token=",
        "access_token=",
        "refresh_token=",
    ] {
        let mut offset = 0;
        while let Some(relative) = find_case_insensitive(&output[offset..], marker) {
            let start = offset + relative + marker.len();
            let end = output[start..]
                .char_indices()
                .find(|(_, ch)| ch.is_whitespace() || matches!(ch, ',' | ';' | '&'))
                .map(|(index, _)| start + index)
                .unwrap_or(output.len());
            output.replace_range(start..end, "<redacted>");
            offset = start + "<redacted>".len();
        }
    }
    output
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let needle = needle.to_ascii_lowercase();
    haystack.char_indices().find_map(|(index, _)| {
        haystack
            .get(index..index + needle.len())
            .and_then(|candidate| (candidate.to_ascii_lowercase() == needle).then_some(index))
    })
}
