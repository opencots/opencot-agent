// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use opencot_protocol::{
    events::EventType,
    ids::{EventId, InvocationId, LaneId, RunId, SessionId},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::event_log::{
    projection::project_run_event,
    store::{EventStore, PendingEvent},
};

pub fn reconcile_orphan_runs(connection: &mut Connection) -> Result<usize> {
    let runs: Vec<(RunId, SessionId, LaneId)> = {
        let mut statement = connection.prepare(
            "SELECT id, session_id, lane_id
             FROM runs
             WHERE status IN ('running', 'waiting_tool', 'waiting_approval', 'waiting_question')",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    RunId::new(row.get::<_, String>(0)?),
                    SessionId::new(row.get::<_, String>(1)?),
                    LaneId::new(row.get::<_, String>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

    for (run_id, session_id, lane_id) in &runs {
        let event = EventStore::append(
            connection,
            PendingEvent {
                event_id: EventId::new(Uuid::new_v4().to_string()),
                session_id: session_id.clone(),
                run_id: run_id.clone(),
                lane_id: lane_id.clone(),
                operation_id: None,
                event_type: EventType::RunInterrupted,
                payload: serde_json::json!({"reason": "host_restart"}),
                occurred_at_ms: now_ms(),
            },
        )?;
        project_run_event(connection, &event)?;
    }
    Ok(runs.len())
}

pub fn validate_context_snapshots(connection: &Connection) -> Result<usize> {
    let mut statement =
        connection.prepare("SELECT snapshot_json FROM contexts ORDER BY context_id")?;
    let snapshots = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for snapshot in &snapshots {
        serde_json::from_str::<serde_json::Value>(snapshot)?;
    }
    Ok(snapshots.len())
}

pub fn count_recoverable_bindings(connection: &mut Connection) -> Result<usize> {
    Ok(connection.execute(
        "UPDATE extension_bindings SET state='recoverable', updated_at=?1
         WHERE state IN ('active', 'suspended')",
        params![now_ms()],
    )?)
}

/// Reconcile pending `intent_invoke` plugin effect records after a
/// host restart. For every pending record we re-validate the four
/// gates the host relies on:
///
/// 1. **process alive** — the plugin's process must be registered
///    (caller passes a snapshot of `plugin_id` strings it knows about).
/// 2. **trust** — the policy's `tool_minimum_trust` must still
///    accept the recorded trust level.
/// 3. **generation** — the registry's current generation for the
///    plugin must be ≥ the recorded generation.
/// 4. **scope** — the recorded `mount_scope` must still be acceptable
///    to the host policy (we accept all scopes for now — the field
///    is reserved for a future ACL).
///
/// Records that fail any check are flipped to `failed` with a typed
/// `error_json` payload and an `intent_invocation_failed` event is
/// emitted so the run loop can surface the cancellation to the user.
pub fn reconcile_pending_intent_invoke(
    connection: &mut Connection,
    alive_plugin_ids: &[String],
    policy_minimum_trust: opencot_protocol::permissions::TrustLevel,
    plugin_generations: &std::collections::HashMap<String, u64>,
) -> Result<usize> {
    let pending: Vec<(String, RunId, String, Value)> = {
        let mut statement = connection.prepare(
            "SELECT idempotency_key, run_id, request_json
             FROM effect_ledger
             WHERE effect_type='intent_invoke' AND status IN ('pending', 'running', 'recoverable')
             ORDER BY created_at ASC",
        )?;
        let rows = statement
            .query_map([], |row| {
                let request_json: String = row.get(2)?;
                let value: Value = serde_json::from_str(&request_json).unwrap_or(Value::Null);
                Ok((
                    row.get::<_, String>(0)?,
                    RunId::new(row.get::<_, String>(1)?),
                    row.get::<_, String>(2)?,
                    value,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

    let mut reconciled = 0;
    for (key, run_id, _raw, payload) in pending {
        let plugin_id = payload
            .get("pluginId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let recorded_generation = payload
            .get("generation")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let recorded_trust = payload
            .get("trust")
            .and_then(Value::as_str)
            .and_then(parse_trust)
            .unwrap_or(opencot_protocol::permissions::TrustLevel::Untrusted);
        let failure = if !alive_plugin_ids.iter().any(|id| id == &plugin_id) {
            Some((
                "process_dead",
                "plugin process is not registered after restart",
            ))
        } else if !policy_allows(policy_minimum_trust, recorded_trust) {
            Some((
                "trust_denied",
                "recorded trust no longer satisfies host policy",
            ))
        } else if plugin_generations
            .get(&plugin_id)
            .is_some_and(|current| *current < recorded_generation)
        {
            Some((
                "generation_stale",
                "plugin generation has advanced past the recorded generation",
            ))
        } else {
            None
        };

        if let Some((code, message)) = failure {
            let invocation_id = payload
                .get("invocationId")
                .and_then(Value::as_str)
                .map(InvocationId::from)
                .unwrap_or_else(|| InvocationId::new(format!("inv-{key}")));
            // Mark the effect failed with a typed error payload.
            connection.execute(
                "UPDATE effect_ledger SET status='failed', error_json=?2, updated_at=?3
                 WHERE idempotency_key=?1",
                params![
                    key,
                    serde_json::to_string(&json!({
                        "code": code,
                        "message": message,
                        "pluginId": plugin_id,
                        "invocationId": invocation_id.as_str(),
                    }))?,
                    now_ms(),
                ],
            )?;
            // Emit a typed `intent_invocation_failed` event so any
            // subscribed run loop surfaces the cancel to the user.
            let session_id = read_session_for_run(connection, &run_id)?
                .unwrap_or_else(|| SessionId::new(format!("session-{run_id}")));
            let event = EventStore::append(
                connection,
                PendingEvent {
                    event_id: EventId::new(Uuid::new_v4().to_string()),
                    session_id,
                    run_id: run_id.clone(),
                    lane_id: LaneId::new("default"),
                    operation_id: None,
                    event_type: EventType::RunInterrupted,
                    payload: json!({
                        "kind": "intent_invocation_failed",
                        "invocationId": invocation_id.as_str(),
                        "pluginId": plugin_id,
                        "code": code,
                        "message": message,
                    }),
                    occurred_at_ms: now_ms(),
                },
            )?;
            project_run_event(connection, &event)?;
            reconciled += 1;
        }
    }
    Ok(reconciled)
}

fn read_session_for_run(connection: &Connection, run_id: &RunId) -> Result<Option<SessionId>> {
    let session_id: Option<String> = connection
        .query_row(
            "SELECT session_id FROM runs WHERE id=?1",
            params![run_id.as_str()],
            |row| row.get(0),
        )
        .ok();
    Ok(session_id.map(SessionId::new))
}

fn parse_trust(value: &str) -> Option<opencot_protocol::permissions::TrustLevel> {
    use opencot_protocol::permissions::TrustLevel;
    match value {
        "untrusted" => Some(TrustLevel::Untrusted),
        "development" => Some(TrustLevel::Development),
        "workspace" => Some(TrustLevel::Workspace),
        "trusted" => Some(TrustLevel::Trusted),
        _ => None,
    }
}

fn policy_allows(
    policy_minimum: opencot_protocol::permissions::TrustLevel,
    recorded: opencot_protocol::permissions::TrustLevel,
) -> bool {
    rank(recorded) >= rank(policy_minimum)
}

fn rank(level: opencot_protocol::permissions::TrustLevel) -> u8 {
    use opencot_protocol::permissions::TrustLevel;
    match level {
        TrustLevel::Untrusted => 0,
        TrustLevel::Development => 1,
        TrustLevel::Workspace => 2,
        TrustLevel::Trusted => 3,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::apply_runtime_migrations;
    use opencot_protocol::permissions::TrustLevel;
    use std::collections::HashMap;

    /// Build a fresh runtime DB with the `effect_ledger` table present.
    /// Each test creates its own connection so they're independent.
    fn fresh_connection() -> Connection {
        let connection = Connection::open_in_memory().expect("in-memory connection");
        apply_runtime_migrations(&connection).expect("runtime migrations");
        connection
    }

    /// Insert a hand-crafted `intent_invoke` ledger row, returning the
    /// idempotency key the reconciler will read.
    fn insert_pending(
        connection: &mut Connection,
        key: &str,
        plugin_id: &str,
        generation: u64,
        trust: TrustLevel,
        invocation_id: &str,
    ) {
        connection
            .execute(
                "INSERT INTO effect_ledger
                    (idempotency_key, run_id, operation_id, effect_type, status,
                     request_json, recovery, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'intent_invoke', 'running', ?4, ?5, ?6, ?6)",
                params![
                    key,
                    "run-test",
                    format!("intent_invoke:{invocation_id}"),
                    serde_json::to_string(&json!({
                        "invocationId": invocation_id,
                        "intentId": "test.jest",
                        "pluginId": plugin_id,
                        "generation": generation,
                        "trust": trust_label(trust),
                        "mountScope": "session",
                        "runId": "run-test",
                    }))
                    .expect("json"),
                    serde_json::to_string(&"fail_closed").expect("recovery"),
                    now_ms(),
                ],
            )
            .expect("insert ledger row");
    }

    fn trust_label(level: TrustLevel) -> &'static str {
        match level {
            TrustLevel::Untrusted => "untrusted",
            TrustLevel::Development => "development",
            TrustLevel::Workspace => "workspace",
            TrustLevel::Trusted => "trusted",
        }
    }

    fn read_error_code(connection: &Connection, key: &str) -> Option<String> {
        let mut statement = connection
            .prepare("SELECT error_json FROM effect_ledger WHERE idempotency_key=?1")
            .expect("prepare");
        let raw: Option<String> = statement
            .query_row(params![key], |row| row.get(0))
            .ok()
            .flatten();
        raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|value| {
                value
                    .get("code")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
    }

    #[test]
    fn flags_process_dead_when_plugin_unknown() {
        let mut connection = fresh_connection();
        insert_pending(
            &mut connection,
            "intent_invoke::run-test::test.jest::inv-1",
            "opencot-plugin-intent-test",
            1,
            TrustLevel::Untrusted,
            "inv-1",
        );
        let reconciled = reconcile_pending_intent_invoke(
            &mut connection,
            &[], // no alive plugins after restart
            TrustLevel::Untrusted,
            &HashMap::new(),
        )
        .expect("reconcile");
        assert_eq!(reconciled, 1);
        assert_eq!(
            read_error_code(&connection, "intent_invoke::run-test::test.jest::inv-1"),
            Some("process_dead".to_string())
        );
    }

    #[test]
    fn flags_trust_denied_when_policy_min_trust_exceeds_record() {
        let mut connection = fresh_connection();
        insert_pending(
            &mut connection,
            "intent_invoke::run-test::test.jest::inv-trust",
            "opencot-plugin-intent-test",
            1,
            TrustLevel::Untrusted,
            "inv-trust",
        );
        // Recorded trust is Untrusted (rank 0); policy now requires Workspace
        // (rank 2). The trust gate must flip the record to failed.
        let reconciled = reconcile_pending_intent_invoke(
            &mut connection,
            &["opencot-plugin-intent-test".to_string()],
            TrustLevel::Workspace,
            &HashMap::from([("opencot-plugin-intent-test".to_string(), 1u64)]),
        )
        .expect("reconcile");
        assert_eq!(reconciled, 1);
        assert_eq!(
            read_error_code(
                &connection,
                "intent_invoke::run-test::test.jest::inv-trust"
            ),
            Some("trust_denied".to_string())
        );
    }

    #[test]
    fn flags_generation_stale_when_registry_demoted() {
        let mut connection = fresh_connection();
        // Recorded generation is 5 (e.g., dispatch was served by the
        // gen-5 plugin handler). After restart the registry reports
        // generation 1 — strictly less than recorded, violating the
        // "current ≥ recorded" gate. The row must be failed.
        insert_pending(
            &mut connection,
            "intent_invoke::run-test::test.jest::inv-gen",
            "opencot-plugin-intent-test",
            5,
            TrustLevel::Untrusted,
            "inv-gen",
        );
        let reconciled = reconcile_pending_intent_invoke(
            &mut connection,
            &["opencot-plugin-intent-test".to_string()],
            TrustLevel::Untrusted,
            &HashMap::from([("opencot-plugin-intent-test".to_string(), 1u64)]),
        )
        .expect("reconcile");
        assert_eq!(reconciled, 1);
        assert_eq!(
            read_error_code(
                &connection,
                "intent_invoke::run-test::test.jest::inv-gen"
            ),
            Some("generation_stale".to_string())
        );
    }

    #[test]
    fn leaves_record_alone_when_all_gates_pass() {
        let mut connection = fresh_connection();
        insert_pending(
            &mut connection,
            "intent_invoke::run-test::test.jest::inv-ok",
            "opencot-plugin-intent-test",
            1,
            TrustLevel::Workspace,
            "inv-ok",
        );
        let reconciled = reconcile_pending_intent_invoke(
            &mut connection,
            &["opencot-plugin-intent-test".to_string()],
            // Policy accepts Workspace records (rank 2 vs rank 2 OK).
            TrustLevel::Workspace,
            // Current generation matches what was recorded → pass.
            &HashMap::from([("opencot-plugin-intent-test".to_string(), 1u64)]),
        )
        .expect("reconcile");
        assert_eq!(reconciled, 0, "no record should fail");
        // Status remains 'running' — no error_json populated.
        assert!(read_error_code(
            &connection,
            "intent_invoke::run-test::test.jest::inv-ok"
        )
        .is_none());
    }

    #[test]
    fn ignores_records_for_unrelated_effect_types() {
        let mut connection = fresh_connection();
        // Manually insert a non-`intent_invoke` row to prove the query
        // filters by effect_type.
        connection
            .execute(
                "INSERT INTO effect_ledger
                    (idempotency_key, run_id, operation_id, effect_type, status,
                     request_json, recovery, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'tool.invoke', 'running', ?4, ?5, ?6, ?6)",
                params![
                    "tool.invoke::other",
                    "run-test",
                    "tool.invoke:other",
                    "{}",
                    serde_json::to_string(&"fail_closed").expect("recovery"),
                    now_ms(),
                ],
            )
            .expect("insert unrelated row");
        let reconciled = reconcile_pending_intent_invoke(
            &mut connection,
            &[],
            TrustLevel::Untrusted,
            &HashMap::new(),
        )
        .expect("reconcile");
        assert_eq!(
            reconciled, 0,
            "tool.invoke rows are outside the reconciler's scope"
        );
    }
}
