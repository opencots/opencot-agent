// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Effect-ledger writes for plugin intent invocations.
//!
//! Every `intent.invoke` that lands at the plugin dispatcher emits a
//! `intent_invoke` effect record. The companion reconciler in
//! [`super::reconcile_pending_intent_invoke`] validates those records
//! on host restart, so the writer is the producer half of the recovery
//! contract Task 8 wired up: write the record on dispatch, fail closed
//! if any of the gates fail on the next boot.
//!
//! The record shape mirrors what the reconciler expects:
//!
//! * `request_json.pluginId` — the plugin id (empty for builtin)
//! * `request_json.intentId` — the dispatched intent id
//! * `request_json.invocationId` — the registry-tracking id
//! * `request_json.generation` — the registry's current generation for
//!   the plugin at dispatch time
//! * `request_json.trust` — the policy's `tool_minimum_trust` rank
//!   serialised as `untrusted | development | workspace | trusted`
//! * `request_json.mountScope` — `"session" | "workspace" | "user"`
//! * `request_json.runId` — the run the invocation belonged to
//!
//! We stamp the row in `running` status with `recovery = "fail_closed"`
//! (the default) — that's the conservative posture: until the next
//! boot claims the run-loop completes the record, treat it as
//! potentially interrupted and reconcile accordingly.

use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

use opencot_protocol::permissions::TrustLevel;
use opencot_protocol::{IntentContribution, IntentInvocation, PluginId, RunId};

use crate::run::effects::{EffectLedger, EffectRequest};

/// Minimal write surface — record the dispatch intent so recovery can
/// validate on restart. Returns the inserted effect record's
/// `idempotency_key` (computed here from `run_id + intent_id +
/// invocation_id`); the caller may use this for `complete` / `fail`
/// follow-up writes if it wants to drive the row to a terminal state.
pub fn record_intent_invoke_effect(
    connection: &mut Connection,
    invocation: &IntentInvocation,
    invocation_id: &str,
    contribution: Option<&IntentContribution>,
    mount_scope: &str,
    policy_minimum_trust: TrustLevel,
) -> Result<String> {
    let plugin_id = contribution
        .map(|c| c.plugin_id.as_str().to_owned())
        .unwrap_or_default();
    let generation = contribution.map(|c| c.generation.value()).unwrap_or(0);
    let trust = trust_label(policy_minimum_trust);
    let request_json = json!({
        "invocationId": invocation_id,
        "intentId": invocation.intent_id.as_str(),
        "pluginId": plugin_id,
        "generation": generation,
        "trust": trust,
        "mountScope": mount_scope,
        "runId": invocation.run_id.as_str(),
    });
    let idempotency_key = format!(
        "intent_invoke::{}::{}::{}",
        invocation.run_id.as_str(),
        invocation.intent_id.as_str(),
        invocation_id,
    );
    let request = EffectRequest::new(
        invocation.run_id.as_str(),
        format!("intent_invoke:{}", invocation_id),
        "intent_invoke",
        idempotency_key.clone(),
        request_json,
    );
    EffectLedger::begin(connection, request)?;
    Ok(idempotency_key)
}

/// Mark a previously-written effect record as completed with the
/// supplied JSON-serialisable outcome. No-op if the record was never
/// written (defensive — keeps callers from crashing on missing rows
/// during hot-path invariant relaxations).
pub fn complete_intent_invoke_effect(
    connection: &mut Connection,
    idempotency_key: &str,
    result: Value,
) -> Result<()> {
    if EffectLedger::get(connection, idempotency_key)?.is_none() {
        return Ok(());
    }
    EffectLedger::complete(connection, idempotency_key, result)?;
    Ok(())
}

/// Mark a previously-written effect record as failed. No-op when the
/// record is missing — same defensive contract as `complete_…`.
pub fn fail_intent_invoke_effect(
    connection: &mut Connection,
    idempotency_key: &str,
    code: &str,
    message: &str,
    plugin_id: &PluginId,
    invocation_id: &str,
) -> Result<()> {
    if EffectLedger::get(connection, idempotency_key)?.is_none() {
        return Ok(());
    }
    let error = json!({
        "code": code,
        "message": message,
        "pluginId": plugin_id.as_str(),
        "invocationId": invocation_id,
    });
    EffectLedger::fail(connection, idempotency_key, error)?;
    Ok(())
}

/// Compose an idempotency key without writing anything. Exposed so
/// callers can pre-allocate the key in async contexts where the
/// connection isn't available, then flush the row once the dispatch
/// resolves.
pub fn compose_idempotency_key(
    run_id: &RunId,
    invocation: &IntentInvocation,
    invocation_id: &str,
) -> String {
    format!(
        "intent_invoke::{}::{}::{}",
        run_id.as_str(),
        invocation.intent_id.as_str(),
        invocation_id
    )
}

fn trust_label(level: TrustLevel) -> &'static str {
    match level {
        TrustLevel::Untrusted => "untrusted",
        TrustLevel::Development => "development",
        TrustLevel::Workspace => "workspace",
        TrustLevel::Trusted => "trusted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::permissions::TrustLevel;
    use opencot_protocol::{
        ChatMessage, ChatRole, ConversationId, IntentContribution, IntentId, PluginGeneration,
        PluginId, RunId,
    };
    use serde_json::json;

    fn fixture_invocation() -> IntentInvocation {
        IntentInvocation {
            invocation_id: "recovery-invocation".into(),
            intent_id: IntentId::from("test.jest".to_string()),
            run_id: RunId::from("run-test-1"),
            conversation_id: ConversationId::from("conv-test"),
            user_message: ChatMessage {
                message_id: None,
                role: ChatRole::User,
                content: "go".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: json!({"hello": "world"}),
            contribution: Some(IntentContribution {
                plugin_id: PluginId::from("opencot-plugin-intent-test"),
                generation: PluginGeneration::new(1),
            }),
        }
    }

    fn fresh_connection() -> Connection {
        let connection = Connection::open_in_memory().expect("in-memory connection");
        // Borrow the canonical migrations the host uses; the EffectLedger
        // depends on the `effect_ledger` table being present.
        crate::storage::migrations::apply_runtime_migrations(&connection)
            .expect("runtime migrations");
        connection
    }

    #[test]
    fn record_writes_expected_row_shape() {
        let mut connection = fresh_connection();
        let invocation = fixture_invocation();
        let key = record_intent_invoke_effect(
            &mut connection,
            &invocation,
            "inv-roundtrip",
            invocation.contribution.as_ref(),
            "session",
            TrustLevel::Untrusted,
        )
        .expect("writer");
        let record = crate::run::effects::EffectLedger::get(&connection, &key)
            .expect("get")
            .expect("record exists");
        assert_eq!(record.effect_type, "intent_invoke");
        assert_eq!(record.run_id, "run-test-1");
        assert_eq!(
            record.request_json.get("pluginId").and_then(Value::as_str),
            Some("opencot-plugin-intent-test")
        );
        assert_eq!(
            record.request_json.get("intentId").and_then(Value::as_str),
            Some("test.jest")
        );
        assert_eq!(
            record.request_json.get("invocationId").and_then(Value::as_str),
            Some("inv-roundtrip")
        );
        assert_eq!(
            record.request_json.get("generation").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            record.request_json.get("trust").and_then(Value::as_str),
            Some("untrusted")
        );
        assert_eq!(
            record.request_json.get("mountScope").and_then(Value::as_str),
            Some("session")
        );
    }

    #[test]
    fn record_is_idempotent_under_duplicate_calls() {
        let mut connection = fresh_connection();
        let invocation = fixture_invocation();
        let first = record_intent_invoke_effect(
            &mut connection,
            &invocation,
            "inv-dup",
            invocation.contribution.as_ref(),
            "session",
            TrustLevel::Untrusted,
        )
        .expect("first write");
        let second = record_intent_invoke_effect(
            &mut connection,
            &invocation,
            "inv-dup",
            invocation.contribution.as_ref(),
            "session",
            TrustLevel::Untrusted,
        )
        .expect("second write");
        assert_eq!(first, second);
    }

    #[test]
    fn complete_marks_record_succeeded() {
        let mut connection = fresh_connection();
        let invocation = fixture_invocation();
        let key = record_intent_invoke_effect(
            &mut connection,
            &invocation,
            "inv-complete",
            invocation.contribution.as_ref(),
            "session",
            TrustLevel::Untrusted,
        )
        .expect("writer");
        complete_intent_invoke_effect(
            &mut connection,
            &key,
            json!({"intentId": "test.jest", "status": "ok"}),
        )
        .expect("complete");
        let record = crate::run::effects::EffectLedger::get(&connection, &key)
            .expect("get")
            .expect("exists");
        assert_eq!(record.status, crate::run::effects::EffectStatus::Completed);
        assert_eq!(
            record
                .result_json
                .as_ref()
                .and_then(|v| v.get("status"))
                .and_then(Value::as_str),
            Some("ok")
        );
    }

    #[test]
    fn fail_marks_record_failed() {
        let mut connection = fresh_connection();
        let invocation = fixture_invocation();
        let key = record_intent_invoke_effect(
            &mut connection,
            &invocation,
            "inv-fail",
            invocation.contribution.as_ref(),
            "session",
            TrustLevel::Untrusted,
        )
        .expect("writer");
        fail_intent_invoke_effect(
            &mut connection,
            &key,
            "process_dead",
            "plugin process is not registered",
            &PluginId::from("opencot-plugin-intent-test"),
            "inv-fail",
        )
        .expect("fail");
        let record = crate::run::effects::EffectLedger::get(&connection, &key)
            .expect("get")
            .expect("exists");
        assert_eq!(record.status, crate::run::effects::EffectStatus::Failed);
        assert_eq!(
            record
                .error_json
                .as_ref()
                .and_then(|v| v.get("code"))
                .and_then(Value::as_str),
            Some("process_dead")
        );
    }

    #[test]
    fn complete_on_missing_record_is_noop() {
        let mut connection = fresh_connection();
        // No prior write — should not panic.
        complete_intent_invoke_effect(
            &mut connection,
            "intent_invoke::run-test-1::test.jest::missing",
            json!({"status": "ok"}),
        )
        .expect("missing complete");
    }
}
