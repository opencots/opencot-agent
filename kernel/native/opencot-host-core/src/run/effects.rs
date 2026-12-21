// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Recoverable,
    ManualIntervention,
}

impl EffectStatus {
    fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "recoverable" => Ok(Self::Recoverable),
            "manual_intervention" => Ok(Self::ManualIntervention),
            other => Err(anyhow::anyhow!("unknown effect status: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectRecovery {
    FailClosed,
    Recoverable,
}

#[derive(Debug, Clone)]
pub struct EffectRequest {
    pub run_id: String,
    pub operation_id: String,
    pub effect_type: String,
    pub idempotency_key: String,
    pub request_json: Value,
    pub recovery: EffectRecovery,
}

impl EffectRequest {
    pub fn new(
        run_id: impl Into<String>,
        operation_id: impl Into<String>,
        effect_type: impl Into<String>,
        idempotency_key: impl Into<String>,
        request_json: Value,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            operation_id: operation_id.into(),
            effect_type: effect_type.into(),
            idempotency_key: idempotency_key.into(),
            request_json,
            recovery: EffectRecovery::FailClosed,
        }
    }

    pub fn with_recovery(mut self, recovery: EffectRecovery) -> Self {
        self.recovery = recovery;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectRecord {
    pub idempotency_key: String,
    pub run_id: String,
    pub operation_id: String,
    pub effect_type: String,
    pub status: EffectStatus,
    pub request_json: Value,
    pub result_json: Option<Value>,
    pub error_json: Option<Value>,
    pub recovery: EffectRecovery,
}

pub struct EffectLedger;

impl EffectLedger {
    pub fn begin(connection: &mut Connection, request: EffectRequest) -> Result<EffectRecord> {
        Ok(Self::begin_with_claim(connection, request)?.0)
    }

    pub fn begin_with_claim(
        connection: &mut Connection,
        request: EffectRequest,
    ) -> Result<(EffectRecord, bool)> {
        let recovery = request.recovery;
        let request_json = request.request_json.clone();
        let inserted = connection.execute(
            "INSERT OR IGNORE INTO effect_ledger
                (idempotency_key, run_id, operation_id, effect_type, status,
                 request_json, recovery, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7, ?7)",
            params![
                request.idempotency_key,
                request.run_id,
                request.operation_id,
                request.effect_type,
                serde_json::to_string(&request_json)?,
                serde_json::to_string(&recovery)?,
                now_ms()
            ],
        )? == 1;
        let record = Self::get(connection, &request.idempotency_key)?
            .ok_or_else(|| anyhow::anyhow!("effect was not created"))?;
        if !inserted
            && (record.run_id != request.run_id
                || record.operation_id != request.operation_id
                || record.effect_type != request.effect_type
                || record.request_json != request_json
                || record.recovery != recovery)
        {
            return Err(anyhow::anyhow!(
                "idempotency key reused with different request: {}",
                request.idempotency_key
            ));
        }
        Ok((record, inserted))
    }

    pub fn complete(
        connection: &mut Connection,
        idempotency_key: &str,
        result_json: Value,
    ) -> Result<EffectRecord> {
        let existing = Self::get(connection, idempotency_key)?
            .ok_or_else(|| anyhow::anyhow!("effect not found: {idempotency_key}"))?;
        if existing.status == EffectStatus::Completed {
            return if existing.result_json.as_ref() == Some(&result_json) {
                Ok(existing)
            } else {
                Err(anyhow::anyhow!(
                    "effect already completed with a different result: {idempotency_key}"
                ))
            };
        }
        if matches!(
            existing.status,
            EffectStatus::Failed | EffectStatus::ManualIntervention
        ) {
            return Err(anyhow::anyhow!(
                "effect cannot complete from {:?}: {idempotency_key}",
                existing.status
            ));
        }
        let changed = connection.execute(
            "UPDATE effect_ledger SET status='completed', result_json=?2, updated_at=?3
             WHERE idempotency_key=?1 AND status IN ('pending', 'running', 'recoverable')",
            params![
                idempotency_key,
                serde_json::to_string(&result_json)?,
                now_ms()
            ],
        )?;
        if changed == 0 {
            return Self::complete(connection, idempotency_key, result_json);
        }
        Self::get(connection, idempotency_key)?
            .ok_or_else(|| anyhow::anyhow!("effect not found: {idempotency_key}"))
    }

    pub fn fail(
        connection: &mut Connection,
        idempotency_key: &str,
        error_json: Value,
    ) -> Result<EffectRecord> {
        let existing = Self::get(connection, idempotency_key)?
            .ok_or_else(|| anyhow::anyhow!("effect not found: {idempotency_key}"))?;
        if existing.status == EffectStatus::Failed {
            return if existing.error_json.as_ref() == Some(&error_json) {
                Ok(existing)
            } else {
                Err(anyhow::anyhow!(
                    "effect already failed with a different error: {idempotency_key}"
                ))
            };
        }
        if matches!(
            existing.status,
            EffectStatus::Completed | EffectStatus::ManualIntervention
        ) {
            return Err(anyhow::anyhow!(
                "effect cannot fail from {:?}: {idempotency_key}",
                existing.status
            ));
        }
        let changed = connection.execute(
            "UPDATE effect_ledger SET status='failed', error_json=?2, updated_at=?3
             WHERE idempotency_key=?1 AND status IN ('pending', 'running', 'recoverable')",
            params![
                idempotency_key,
                serde_json::to_string(&error_json)?,
                now_ms()
            ],
        )?;
        if changed == 0 {
            return Self::fail(connection, idempotency_key, error_json);
        }
        Self::get(connection, idempotency_key)?
            .ok_or_else(|| anyhow::anyhow!("effect not found: {idempotency_key}"))
    }

    pub fn get(connection: &Connection, idempotency_key: &str) -> Result<Option<EffectRecord>> {
        connection
            .query_row(
                "SELECT idempotency_key, run_id, operation_id, effect_type, status,
                        request_json, result_json, error_json, recovery
                 FROM effect_ledger WHERE idempotency_key=?1",
                params![idempotency_key],
                |row| {
                    let request_json: String = row.get(5)?;
                    let result_json: Option<String> = row.get(6)?;
                    let error_json: Option<String> = row.get(7)?;
                    let recovery: String = row.get(8)?;
                    Ok(EffectRecord {
                        idempotency_key: row.get(0)?,
                        run_id: row.get(1)?,
                        operation_id: row.get(2)?,
                        effect_type: row.get(3)?,
                        status: EffectStatus::parse(&row.get::<_, String>(4)?).map_err(
                            |error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    4,
                                    rusqlite::types::Type::Text,
                                    Box::new(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        error.to_string(),
                                    )),
                                )
                            },
                        )?,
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
                        error_json: error_json
                            .map(|value| serde_json::from_str(&value))
                            .transpose()
                            .map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    7,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })?,
                        recovery: serde_json::from_str(&recovery).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                8,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn reconcile_pending(connection: &mut Connection) -> Result<Vec<EffectRecord>> {
        let keys: Vec<String> = {
            let mut statement = connection.prepare(
                "SELECT idempotency_key FROM effect_ledger
                 WHERE status IN ('pending', 'running')
                 ORDER BY created_at ASC",
            )?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let mut reconciled = Vec::with_capacity(keys.len());
        for key in keys {
            let record = Self::get(connection, &key)?
                .ok_or_else(|| anyhow::anyhow!("effect disappeared: {key}"))?;
            let status = match record.recovery {
                EffectRecovery::Recoverable => EffectStatus::Recoverable,
                EffectRecovery::FailClosed => EffectStatus::ManualIntervention,
            };
            connection.execute(
                "UPDATE effect_ledger SET status=?2, updated_at=?3 WHERE idempotency_key=?1",
                params![key, status.as_str(), now_ms()],
            )?;
            reconciled.push(
                Self::get(connection, &record.idempotency_key)?
                    .ok_or_else(|| anyhow::anyhow!("effect disappeared after reconciliation"))?,
            );
        }
        Ok(reconciled)
    }
}

impl EffectStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Recoverable => "recoverable",
            Self::ManualIntervention => "manual_intervention",
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
