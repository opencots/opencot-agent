// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Windows current-user protection. Secret bytes never travel back over RPC.
//! Only the host reads the encrypted slots. A different namespace, provider,
//! endpoint, or Windows account cannot reuse an existing sealed value.
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Copy)]
pub enum Scope {
    Model,
    Account,
    Device,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Account => "account",
            Self::Device => "device",
        }
    }
}

#[cfg(windows)]
fn transform(value: &[u8], binding: &[u8], seal: bool) -> Option<Vec<u8>> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let blob = |bytes: &[u8]| -> Option<CRYPT_INTEGER_BLOB> {
        Some(CRYPT_INTEGER_BLOB {
            cbData: bytes.len().try_into().ok()?,
            pbData: bytes.as_ptr().cast_mut(),
        })
    };
    let input = blob(value)?;
    let entropy = blob(binding)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input buffers remain live and immutable until the synchronous
    // DPAPI call returns. Successful calls allocate the output with LocalAlloc.
    unsafe {
        if seal {
            CryptProtectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .ok()?;
        if output.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let owned = bytes.to_vec();
        for byte in bytes {
            std::ptr::write_volatile(byte, 0);
        }
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Some(owned)
    }
}

#[cfg(not(windows))]
fn transform(_: &[u8], _: &[u8], _: bool) -> Option<Vec<u8>> {
    None
}

fn binding(scope: Scope, id: &str, context: &str) -> Vec<u8> {
    serde_json::to_vec(&("opencot-v1", scope.name(), id, context)).expect("strings serialize")
}

pub fn read(
    conn: &Connection,
    scope: Scope,
    id: &str,
    context: &str,
) -> anyhow::Result<Option<String>> {
    let sealed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT sealed FROM protected_credentials WHERE scope=?1 AND slot=?2",
            params![scope.name(), id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(sealed
        .and_then(|data| transform(&data, &binding(scope, id, context), false))
        .and_then(|data| String::from_utf8(data).ok()))
}

/// The caller owns the outer transaction. A request for durable storage must
/// fail closed, including a failure before INSERT, to roll back any earlier
/// updates to the provider row. Session-only callers never enter this path.
pub fn store(
    conn: &rusqlite::Transaction<'_>,
    scope: Scope,
    id: &str,
    context: &str,
    value: &str,
) -> anyhow::Result<bool> {
    anyhow::ensure!(!value.is_empty() && !id.is_empty(), "empty credential");
    let sealed = transform(value.as_bytes(), &binding(scope, id, context), true)
        .ok_or_else(|| anyhow::anyhow!("system credential store unavailable"))?;
    conn.execute(
        "INSERT OR REPLACE INTO protected_credentials(scope,slot,sealed) VALUES (?1,?2,?3)",
        params![scope.name(), id, sealed],
    )?;
    anyhow::ensure!(
        read(conn, scope, id, context)?.as_deref() == Some(value),
        "credential verification failed"
    );
    Ok(true)
}

pub fn model_context(provider: &super::providers::Provider) -> String {
    serde_json::json!([
        provider.vendor_key,
        provider.base_url,
        provider.protocol,
        provider.api_style
    ])
    .to_string()
}
