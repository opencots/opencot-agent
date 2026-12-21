// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOperation {
    pub operation_id: String,
    pub session_id: String,
    pub run_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub request_json: Value,
    pub result_json: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
    pub resolved_at: Option<i64>,
}

pub struct PendingOperationStore;

impl PendingOperationStore {
    pub fn begin(
        connection: &mut Connection,
        operation_id: &str,
        session_id: &str,
        run_id: Option<&str>,
        kind: &str,
        request_json: &Value,
    ) -> Result<(PendingOperation, bool)> {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = transaction.execute(
            "INSERT OR IGNORE INTO agent_pending_operations
             (operation_id, session_id, run_id, kind, status, request_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?6)",
            params![
                operation_id,
                session_id,
                run_id,
                kind,
                serde_json::to_string(request_json)?,
                now_ms()
            ],
        )? == 1;
        let record = Self::get(&transaction, operation_id)?
            .ok_or_else(|| anyhow!("pending operation disappeared: {operation_id}"))?;
        if !inserted
            && (record.session_id != session_id
                || record.run_id.as_deref() != run_id
                || record.kind != kind
                || record.request_json != *request_json)
        {
            return Err(anyhow!("DUPLICATE_OPERATION: {operation_id}"));
        }
        transaction.commit()?;
        Ok((record, inserted))
    }

    pub fn get(connection: &Connection, operation_id: &str) -> Result<Option<PendingOperation>> {
        connection
            .query_row(
                "SELECT operation_id, session_id, run_id, kind, status, request_json,
                        result_json, created_at, updated_at, resolved_at
                 FROM agent_pending_operations WHERE operation_id=?1",
                [operation_id],
                row_to_operation,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn claim(connection: &mut Connection, operation_id: &str) -> Result<bool> {
        let changed = connection.execute(
            "UPDATE agent_pending_operations
             SET status='claimed', updated_at=?2
             WHERE operation_id=?1 AND status='pending'",
            params![operation_id, now_ms()],
        )?;
        Ok(changed == 1)
    }

    /// Return a claimed operation to its prior pending state after a decision
    /// executor or checkpoint commit fails. The decision can then be retried.
    pub fn restore_pending(connection: &mut Connection, operation_id: &str) -> Result<bool> {
        let changed = connection.execute(
            "UPDATE agent_pending_operations
             SET status='pending', result_json=NULL, resolved_at=NULL, updated_at=?2
             WHERE operation_id=?1 AND status='claimed'",
            params![operation_id, now_ms()],
        )?;
        Ok(changed == 1)
    }

    pub fn resolve(
        connection: &mut Connection,
        operation_id: &str,
        status: &str,
        result_json: &Value,
    ) -> Result<PendingOperation> {
        connection.execute(
            "UPDATE agent_pending_operations
             SET status=?2, result_json=?3, updated_at=?4, resolved_at=?4
             WHERE operation_id=?1 AND status='claimed'",
            params![
                operation_id,
                status,
                serde_json::to_string(result_json)?,
                now_ms()
            ],
        )?;
        Self::get(connection, operation_id)?
            .ok_or_else(|| anyhow!("pending operation disappeared: {operation_id}"))
    }

    pub fn mark_cancelled(
        connection: &mut Connection,
        operation_id: &str,
        result_json: &Value,
    ) -> Result<PendingOperation> {
        connection.execute(
            "UPDATE agent_pending_operations
             SET status='cancelled', result_json=?2, updated_at=?3, resolved_at=?3
             WHERE operation_id=?1 AND status IN ('pending','claimed')",
            params![operation_id, serde_json::to_string(result_json)?, now_ms()],
        )?;
        Self::get(connection, operation_id)?
            .ok_or_else(|| anyhow!("pending operation disappeared: {operation_id}"))
    }

    pub fn recover(connection: &mut Connection) -> Result<Vec<PendingOperation>> {
        connection.execute(
            "UPDATE agent_pending_operations SET status='pending', updated_at=?1
             WHERE status='claimed'",
            [now_ms()],
        )?;
        connection.execute(
            "UPDATE agent_pending_operations
             SET status='expired', updated_at=?1, resolved_at=?1
             WHERE status IN ('pending','claimed') AND run_id IN
               (SELECT id FROM runs WHERE status IN ('completed','failed','cancelled'))",
            [now_ms()],
        )?;
        let mut statement = connection.prepare(
            "SELECT operation_id, session_id, run_id, kind, status, request_json,
                    result_json, created_at, updated_at, resolved_at
             FROM agent_pending_operations
             WHERE status='pending' ORDER BY created_at ASC",
        )?;
        let rows = statement
            .query_map([], row_to_operation)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 一个会话里还悬着的操作（等批准的工具、等回答的提问）。
    ///
    /// 与 [`Self::recover`] 的区别：那个是全库恢复、顺带把孤儿记录过期掉；这里只回答
    /// "这个会话现在卡在什么上"，因此**不写库**，也不会把别的会话的行带出来。
    ///
    /// 只认**还活着**的 run：`interrupted` / `completed` / `failed` / `cancelled` 的 run
    /// 已经不会再等谁来批准了，它的批准记录只是没人清理的尸体。把它们当成"还在等"
    /// 的后果是死锁 —— 实测出现过：一次被中断的运行留下两条 pending 批准，
    /// 界面上永远显示"需要你批准"，而批准它什么也不会发生，新的消息还被挡在门外。
    pub fn list_for_session(
        connection: &Connection,
        session_id: &str,
    ) -> Result<Vec<PendingOperation>> {
        let mut statement = connection.prepare(
            "SELECT o.operation_id, o.session_id, o.run_id, o.kind, o.status, o.request_json,
                    o.result_json, o.created_at, o.updated_at, o.resolved_at
             FROM agent_pending_operations o
             LEFT JOIN runs r ON r.id = o.run_id
             WHERE o.session_id=?1
               AND o.status IN ('pending','claimed')
               AND (o.run_id IS NULL OR r.status IN ('queued','running','waiting_approval'))
             ORDER BY o.created_at ASC",
        )?;
        let rows = statement
            .query_map([session_id], row_to_operation)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn cancel_for_run(connection: &mut Connection, run_id: &str) -> Result<usize> {
        Ok(connection.execute(
            "UPDATE agent_pending_operations
             SET status='cancelled', result_json=?2,
                 updated_at=?3, resolved_at=?3
             WHERE run_id=?1 AND status IN ('pending','claimed')",
            params![
                run_id,
                serde_json::json!({"status":"cancelled"}).to_string(),
                now_ms()
            ],
        )?)
    }
}

fn row_to_operation(row: &rusqlite::Row<'_>) -> rusqlite::Result<PendingOperation> {
    let request_json: String = row.get(5)?;
    let result_json: Option<String> = row.get(6)?;
    Ok(PendingOperation {
        operation_id: row.get(0)?,
        session_id: row.get(1)?,
        run_id: row.get(2)?,
        kind: row.get(3)?,
        status: row.get(4)?,
        request_json: serde_json::from_str(&request_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
        result_json: result_json
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        resolved_at: row.get(9)?,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
