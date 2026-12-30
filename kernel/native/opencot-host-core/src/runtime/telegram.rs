// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT Agent contributors
// Modified 2026-12-21 by OpenCoT Agent contributors for scoped memory recall.
// Modified 2026-12-21 by OpenCoT Agent contributors for channel isolation.
// Modified 2026-12-22 by OpenCoT Agent contributors for paired adapter DMs.

//! Only the local supervisor owns stdio. Its Bot API client supplies the
//! platform envelope. Never accept an owner flag, session or run from a chat.
use super::HostRuntime;
use crate::agent_gateway::operations::{PendingOperation, PendingOperationStore};
use crate::run::{repository::RunStore, transitions::RunStatus};
use anyhow::{anyhow, ensure, Result};
use opencot_protocol::{
    commands::RunStart,
    ids::{RunId, SessionId},
    OperationId,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Binding {
    id: String,
    owner_id: u64,
    bot_id: u64,
    since: u64,
    ttl: i64,
}

impl Binding {
    fn authorize(&self, bot: &Value, msg: &Value) -> bool {
        self.owner_id > 0
            && self.bot_id > 0
            && self.id.len() == 32
            && self.id.bytes().all(|b| b.is_ascii_hexdigit())
            && (5..=300).contains(&self.ttl)
            && bot.as_u64() == Some(self.bot_id)
            && msg["chat"]["type"] == "private"
            && msg["chat"]["id"].as_u64() == Some(self.owner_id)
            && msg["from"]["id"].as_u64() == Some(self.owner_id)
            && msg["from"]["is_bot"] == false
            && msg["date"].as_u64().is_some_and(|t| t >= self.since)
            && msg["message_id"].as_u64().is_some_and(|id| id > 0)
            && msg["text"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 20000)
            && [
                "forward_origin",
                "forward_from",
                "forward_date",
                "via_bot",
                "sender_chat",
                "business_connection_id",
                "sender_business_bot",
                "is_automatic_forward",
            ]
            .iter()
            .all(|key| msg.get(*key).is_none())
    }

    fn approval(&self, op: &PendingOperation) -> Result<Value> {
        let record = &op.request_json;
        ensure!(
            record["toolName"] == "create_file"
                && record["operationId"] == op.operation_id
                && record["runId"].as_str() == op.run_id.as_deref(),
            "invalid approval record"
        );
        let args = &record["request"]["arguments"];
        ensure!(
            args["filePath"].is_string() && args["content"].is_string(),
            "invalid file request"
        );
        let expires = record["expiresAtMs"]
            .as_i64()
            .ok_or_else(|| anyhow!("missing expiration"))?
            .min(op.created_at.saturating_add(self.ttl * 1000));
        // A short reference for the owner, not an authentication mechanism.
        let digest = Sha256::digest(serde_json::to_vec(&json!([
            self.id,
            op.run_id,
            op.operation_id,
            op.created_at,
            args,
            expires
        ]))?);
        let code = hex::encode(digest);
        Ok(
            json!({"code": &code[..16], "tool": "create_file", "arguments": args, "expires": expires}),
        )
    }
}

// Serialize the lookup and creation of a stable run. Even a lost response to
// telegram.start can be retried without launching a second model turn.
static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// The trusted supervisor supplies the binding on its private stdio pipe.
// No channel receives that pipe. Only normalized, unprivileged fields cross
// from an adapter, never its choice of owner, tool, session or run id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChannelMessage {
    message_id: String,
    conversation_id: String,
    conversation_kind: String,
    sender_id: String,
    text: String,
    #[serde(default)]
    topic: String,
}

fn component_id(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}

// A paired adapter is limited to its locally enrolled sender *and* DM.
// Never grant group, topic, injected memory or approval access on this path.
fn paired_dm(channel: &str, binding: &Value, msg: &ChannelMessage) -> bool {
    let Some(name) = channel.strip_prefix("adapter-") else {
        return false;
    };
    (2..=40).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && msg.conversation_kind == "dm"
        && msg.topic.is_empty()
        && binding["owner"].as_str() == Some(msg.sender_id.as_str())
        && binding["conversation"].as_str() == Some(msg.conversation_id.as_str())
}

pub(super) async fn channel(runtime: &HostRuntime, method: &str, params: Value) -> Result<Value> {
    let binding = &params["binding"];
    let channel = binding["channel"].as_str().unwrap_or_default();
    let id = binding["id"].as_str().unwrap_or_default();
    let Ok(msg) = serde_json::from_value::<ChannelMessage>(params["message"].clone()) else {
        return Ok(json!({"authorized":false}));
    };
    let allowed = match msg.conversation_kind.as_str() {
        "dm" => msg.topic.is_empty(),
        "group" => binding["groups"].as_array().is_some_and(|groups| {
            groups.iter().any(|g| g.as_str() == Some(msg.conversation_id.as_str()))
        }),
        _ => false,
    };
    let paired = paired_dm(channel, binding, &msg);
    if !allowed
        || !(paired || matches!(channel, "feishu" | "wechat" | "wecom" | "dingtalk" | "loopback"))
        || id.len() != 32
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || binding["owner"].as_str() != Some(msg.sender_id.as_str())
        || ![&msg.message_id, &msg.conversation_id, &msg.sender_id].iter().all(|s| component_id(s))
        || (!msg.topic.is_empty() && !component_id(&msg.topic))
        || msg.text.trim().is_empty()
        || msg.text.len() > 24000
    {
        return Ok(json!({"authorized":false}));
    }
    let scope = json!([channel, id, msg.conversation_kind, msg.conversation_id, msg.topic]);
    let session = format!("channel-{}", hex::encode(Sha256::digest(serde_json::to_vec(&scope)?)));
    let identity = json!([session, msg.message_id]);
    let run = RunId::new(format!("delivery-{}", hex::encode(Sha256::digest(serde_json::to_vec(&identity)?))));
    if method == "channel.inspect" {
        return Ok(json!({"authorized":true,"sessionId":session,"runId":run}));
    }
    let _guard = START.lock().await;
    let existing = {
        let state = runtime.state();
        let state = state.lock().map_err(|_| anyhow!("host state unavailable"))?;
        RunStore::get(&state.runtime, &run)?
    };
    if let Some(record) = existing {
        ensure!(record.session_id.as_str() == session, "wrong channel session");
        return Ok(serde_json::to_value(record)?);
    }
    let grant = super::authority::channel(&session, false);
    let input = RunStart {
        session_id: SessionId::new(session),
        lane_id: None,
        prompt: msg.text,
        model: Some(params["model"].as_str().ok_or_else(|| anyhow!("missing model"))?.to_owned()),
        metadata: Some(json!({"workspaceId":"agent","providerId":params["providerId"],
            "injectedContext": if !paired && msg.conversation_kind == "dm" { params["injectedContext"].clone() } else { Value::Null }})),
    };
    Ok(serde_json::to_value(runtime.start_scoped_run(input, run, grant).await?)?)
}

pub(super) async fn route(runtime: &HostRuntime, method: &str, params: Value) -> Result<Value> {
    let binding: Binding = serde_json::from_str(&std::env::var("OPENCOT_TELEGRAM_BINDING")?)?;
    let msg = &params["message"];
    if !binding.authorize(&params["botId"], msg) {
        return Ok(json!({"authorized": false}));
    }
    let session = format!("telegram-{}", binding.id);
    let run = RunId::new(format!("{}-{}", session, msg["message_id"]));
    let text = msg["text"].as_str().unwrap_or_default().trim();
    if method == "telegram.inspect" {
        return Ok(json!({"authorized": true, "sessionId": session, "runId": run}));
    }
    ensure!(!text.starts_with('/'), "control messages are not prompts");
    if method == "telegram.start" {
        let _guard = START.lock().await;
        let existing = {
            let state = runtime.state();
            let state = state
                .lock()
                .map_err(|_| anyhow!("host state unavailable"))?;
            RunStore::get(&state.runtime, &run)?
        };
        if let Some(record) = existing {
            ensure!(record.session_id.as_str() == session, "wrong session");
            return Ok(serde_json::to_value(record)?);
        }
        let grant = super::authority::channel(&session, true);
        let input = RunStart {
            session_id: SessionId::new(session),
            lane_id: None,
            prompt: text.to_owned(),
            model: Some(
                params["model"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing model"))?
                    .to_owned(),
            ),
            metadata: Some(json!({"workspaceId": "agent", "providerId": params["providerId"],
                "injectedContext": params["injectedContext"]})),
        };
        return Ok(serde_json::to_value(
            runtime.start_scoped_run(input, run, grant).await?,
        )?);
    }

    let record = runtime.status(&run)?;
    if record.session_id.as_str() != session || record.status != RunStatus::WaitingApproval {
        return Ok(json!({"status": "inactive"}));
    }
    let op = {
        let state = runtime.state();
        let state = state
            .lock()
            .map_err(|_| anyhow!("host state unavailable"))?;
        PendingOperationStore::list_for_session(&state.runtime, &session)?
            .into_iter()
            .find(|op| {
                op.run_id.as_deref() == Some(run.as_str())
                    && op.kind == "approval"
                    && op.status == "pending"
            })
    };
    let Some(op) = op else {
        return Ok(json!({"status": "inactive"}));
    };
    let approval = binding.approval(&op)?;
    let expires = approval["expires"]
        .as_i64()
        .ok_or_else(|| anyhow!("missing expiration"))?;
    if crate::now_ms() >= expires {
        runtime.cancel_run(&run)?;
        return Ok(json!({"status": "expired"}));
    }
    if method == "telegram.pending" {
        return Ok(json!({"status": "pending", "approval": approval}));
    }
    let decision = &params["decision"];
    ensure!(
        binding.authorize(&params["botId"], decision),
        "owner required"
    );
    let code = approval["code"]
        .as_str()
        .ok_or_else(|| anyhow!("missing reference"))?;
    let command = decision["text"].as_str().unwrap_or_default().trim();
    let deny = command == format!("/deny {code}");
    ensure!(deny || command == format!("/approve {code}"), "approval mismatch");
    let claimed = runtime
        .pending_approval(&OperationId::new(&op.operation_id), true)
        .map_err(|_| anyhow!("approval unavailable"))?;
    if claimed.run_id != op.run_id
        || claimed.session_id != session
        || claimed.request_json != op.request_json
        || crate::now_ms() >= expires
    {
        runtime.cancel_run(&run)?;
        return Ok(json!({"status": "expired"}));
    }
    if deny {
        runtime.cancel_run(&run)?;
        return Ok(json!({"status": "denied"}));
    }
    if runtime.answer_approval(&claimed, true).await.is_err() {
        // A failed executor or checkpoint can leave the side effect uncertain.
        // Do not let another message claim the same permission again.
        runtime.cancel_run(&run)?;
        return Ok(json!({"status": "failed"}));
    }
    Ok(json!({"status": "approved"}))
}

#[cfg(test)]
mod adapter_tests {
    use super::*;

    #[test]
    fn adapters_are_bound_to_one_explicit_owner_dm() {
        let mut message: ChannelMessage = serde_json::from_value(json!({
            "messageId": "m1", "conversationId": "owner-inbox", "conversationKind": "dm",
            "senderId": "alice", "text": "hello"
        })).unwrap();
        let binding = json!({"owner": "alice", "conversation": "owner-inbox"});
        assert!(paired_dm("adapter-demo", &binding, &message));
        for invalid in ["demo", "adapter-", "adapter-9x", "adapter-a/b", "adapter-\n"] {
            assert!(!paired_dm(invalid, &binding, &message));
        }
        assert!(!paired_dm("adapter-demo", &json!({"owner": "alice"}), &message));
        message.sender_id = "eve".into();
        assert!(!paired_dm("adapter-demo", &binding, &message));
        message.sender_id = "alice".into();
        message.topic = "thread".into();
        assert!(!paired_dm("adapter-demo", &binding, &message));
        message.topic.clear();
        message.conversation_kind = "group".into();
        assert!(!paired_dm("adapter-demo", &binding, &message));
    }
}
