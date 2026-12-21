// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::{field, B64};
use anyhow::{bail, ensure, Result};
use base64::Engine;
use reqwest::{blocking::Client, Url};
use serde_json::{json, Value};
use std::{io::Read, time::Duration};

const MAX: usize = 10 << 20;
const FILES: &str = "https://dev.opencot.ai/api/desktop/files";

fn identifier<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    let id = field(data, key)?;
    ensure!(
        id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
        "invalid id"
    );
    Ok(id)
}

// Only the main process handles local paths and file dialogs.
pub(super) fn request(client: &Client, access: &str, account: &str) -> Result<Value> {
    let input: Value = serde_json::from_reader(std::io::stdin().lock().take(15 << 20))?;
    ensure!(field(&input, "accountId")? == account, "account changed");
    let op = field(&input, "op")?;
    let mut url = Url::parse(FILES)?;
    let req = match op {
        "list" => client.get(url),
        "manage" => {
            let data = input["command"].clone();
            let cmd = field(&data, "op")?;
            ensure!(
                matches!(
                    cmd,
                    "mkdir"
                        | "rename"
                        | "rmdir"
                        | "move"
                        | "share"
                        | "revoke"
                        | "trash"
                        | "restore"
                        | "purge"
                ),
                "invalid action"
            );
            if matches!(cmd, "trash" | "restore" | "purge") {
                identifier(&data, "id")?;
                identifier(&data, "parent")?;
                if cmd != "trash" {
                    ensure!(
                        field(&data, "trashedAt")?.len() <= 64,
                        "invalid trash entry"
                    );
                }
            }
            for key in ["id", "parent", "version", "from", "folder"] {
                if data.get(key).is_some() && data[key] != "" {
                    identifier(&data, key)?;
                }
            }
            url.query_pairs_mut().append_pair("op", "manage");
            client.post(url).json(&data)
        }
        "upload" => {
            let name = field(&input, "name")?;
            ensure!(name.len() <= 240, "invalid file name");
            url.query_pairs_mut().append_pair("name", name);
            if input.get("folder").is_some() {
                url.query_pairs_mut()
                    .append_pair("folder", identifier(&input, "folder")?);
            }
            if input.get("parent").is_some() {
                url.query_pairs_mut()
                    .append_pair("parent", identifier(&input, "parent")?);
            }
            let body = B64.decode(field(&input, "data")?)?;
            ensure!(!body.is_empty() && body.len() <= MAX, "size");
            client
                .post(url)
                .header("Content-Type", "application/octet-stream")
                .body(body)
        }
        "download" => client.get(format!("{FILES}/{}", identifier(&input, "version")?)),
        _ => bail!("unknown drive command"),
    };
    let res = req
        .bearer_auth(access)
        .timeout(Duration::from_secs(90))
        .send()?;
    if !res.status().is_success() {
        return Ok(json!({"status":res.status().as_u16()}));
    }
    match op {
        "manage" => {
            let value: Value = serde_json::from_reader(res.take(4096))?;
            Ok(
                json!({"status":200,"token":value.get("token"),"folder":value.get("folder"),"id":value.get("id")}),
            )
        }
        "list" => {
            let value: Value = serde_json::from_reader(res.take(8 << 20))?;
            Ok(json!({"status":200,"listing":value}))
        }
        "download" => {
            let mut body = Vec::new();
            res.take((MAX + 1) as u64).read_to_end(&mut body)?;
            ensure!(!body.is_empty() && body.len() <= MAX, "size");
            Ok(json!({"status":200,"data":B64.encode(&body)}))
        }
        _ => Ok(json!({"status":res.status().as_u16()})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_change_endpoint() {
        for bad in ["", "..", "/a", "a?x", "a#b", "a%2fb", "a b"] {
            assert!(identifier(&json!({"id":bad}), "id").is_err());
        }
        assert!(identifier(&json!({"id":"a_B-2"}), "id").is_ok());
    }
}
