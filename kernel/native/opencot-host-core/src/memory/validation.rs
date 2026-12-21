// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

pub(crate) const MAX_MEMORY_CONTENT_CHARS: usize = 64_000;

/// External providers must never be allowed to persist obvious credentials.
/// This is intentionally conservative; callers can retry with a redacted
/// fragment rather than leaking a secret into the memory database.
pub(crate) fn reject_external_secret(content: &str) -> Result<(), &'static str> {
    if content.chars().count() > MAX_MEMORY_CONTENT_CHARS {
        return Err("external memory content exceeds 64000 characters");
    }
    let lower = content.to_ascii_lowercase();
    for marker in [
        "api_key=",
        "api-key=",
        "apikey=",
        "access_token=",
        "token=",
        "password=",
        "secret=",
        "authorization: bearer ",
        "-----begin private key-----",
    ] {
        if lower.contains(marker) {
            return Err("external memory content appears to contain a secret");
        }
    }
    Ok(())
}
