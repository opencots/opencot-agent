// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{bail, ensure, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::io::Read;

const ENDPOINT: &str = "https://dev.opencot.ai/api/v1/connect";

fn valid_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn result_request(client: &Client, body: &Value) -> Result<reqwest::blocking::RequestBuilder> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let field = |key: &str| body[key].as_str().unwrap_or_default();
    ensure!(valid_id(field("id")), "invalid task");
    match field("action") {
        "unbind" => {}
        "bind" => ensure!(valid_id(field("version")), "invalid version"),
        "submit" => {
            let name = field("name");
            ensure!(
                !name.is_empty() && name.len() <= 240 && !name.contains(['/', '\\']),
                "invalid name"
            );
            let data = STANDARD.decode(field("data"))?;
            ensure!(!data.is_empty() && data.len() <= 1 << 20, "invalid size");
        }
        _ => bail!("invalid action"),
    }
    Ok(client
        .post(format!("{ENDPOINT}/result"))
        .timeout(std::time::Duration::from_secs(60))
        .json(body))
}

pub fn request(client: &Client, access: &str, args: &[String]) -> Result<Value> {
    ensure!(args.len() == 2 && valid_id(&args[1]), "account required");
    let body: Value = serde_json::from_reader(std::io::stdin().take(2 << 20))?;
    let action = body["action"].as_str().unwrap_or_default();
    let req = match action {
        "list" => {
            let before = body["before"].as_str().unwrap_or_default();
            if before.is_empty() {
                client.get(ENDPOINT)
            } else {
                ensure!(valid_id(before), "invalid cursor");
                client.get(ENDPOINT).query(&[("before", before)])
            }
        }
        "bind" | "submit" | "unbind" => result_request(client, &body)?,
        "invite" | "message" | "task" | "claim" | "accept" | "reject" | "complete" | "cancel" => {
            client.post(ENDPOINT).json(&body)
        }
        _ => bail!("invalid operation"),
    };
    let res = req.bearer_auth(access).send()?;
    let ok = res.status().is_success();
    let data: Value = serde_json::from_reader(res.take(1 << 20))?;
    if !ok {
        return Ok(json!({"signedIn":true,"code":data["code"].as_str().unwrap_or("UNAVAILABLE")}));
    }
    Ok(json!({"signedIn":true,"data":data}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_task_files() {
        let client = Client::new();
        let body = json!({"id":"task","action":"submit","name":"result.txt","data":"YQ=="});
        let req = result_request(&client, &body).unwrap().build().unwrap();
        assert_eq!(req.url().path(), "/api/v1/connect/result");
        for (key, value) in [("id", ""), ("data", "not base64"), ("name", "../a")] {
            let mut bad = body.clone();
            bad[key] = json!(value);
            assert!(result_request(&client, &bad).is_err());
        }
        assert!(result_request(
            &client,
            &json!({"id":"task","action":"bind","version":"v1"})
        )
        .is_ok());
    }

    #[test]
    fn restrict_identifiers() {
        assert!(valid_id("a_9-B"));
        for s in ["", "a/a", "../", "x?y"] {
            assert!(!valid_id(s));
        }
    }
}
